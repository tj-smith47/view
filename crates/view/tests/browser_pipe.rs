//! The browser tile's run against a fake browser that speaks the debugging
//! protocol on descriptors 3 and 4: what the browser is started with, what
//! each call of the tile sends it, how frames and page changes reach the
//! loop, and how a run ends.
//!
//! The run's source is compiled in here as it is in the binary, since an
//! integration test cannot link against a binary crate. The fake browser is
//! this test binary itself, started through a link named `chromium`: a
//! `main` that sees `--remote-debugging-pipe` among its arguments serves the
//! protocol, which is why this target runs its own cases (`harness = false`
//! in the manifest). The fake records its arguments, its pid, every command
//! it received and how it ended in `fake-cdp.log` beside the profile
//! folder, and reads what to do differently from `fake-cdp.mode` there.
//!
//! One Linux case starts a real Chrome on a `data:` page instead, and is
//! skipped where the host has none unless `VIEW_BROWSER_TEST_REQUIRE_CHROME`
//! is set.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[cfg(unix)]
#[allow(dead_code)]
#[path = "../src/browser/cdp.rs"]
mod cdp;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../src/browser/input.rs"]
mod input;
// the run's own unit tests are compiled here with their `#[test]` items
// stripped, which leaves their imports unused
#[cfg(unix)]
#[allow(dead_code, unused_imports)]
#[path = "../src/browser/run.rs"]
mod run;

#[cfg(unix)]
fn main() {
    view_proc::prepare_to_tie_children();
    if std::env::args_os().any(|arg| arg == "--fake-helper") {
        fake::helper();
    }
    if std::env::args_os().any(|arg| arg == "--remote-debugging-pipe") {
        fake::serve();
    }
    cases::run_all();
}

#[cfg(not(unix))]
fn main() {
    view_proc::prepare_to_tie_children();
}

/// The fake browser: one page, two frames, and the replies a run waits for.
///
/// It models what a real Chrome was seen to do on the points the tile
/// depends on. It reports the page it opened at start, and its own views
/// and workers, before it answers `Target.setDiscoverTargets`. It holds a
/// page hidden, says so in `Page.screencastVisibilityChanged` and sends no
/// frame while either side of its device metrics is under
/// [`VISIBLE_SIDE`]; a real Chrome held an 80 by 48 page hidden and drew
/// an 800 by 600 one, and the floor between them is a model. It sends no
/// frame larger than `maxWidth` by `maxHeight`. While a page loads its
/// title is its host, and its own title comes back only from
/// `Page.getNavigationHistory`.
#[cfg(unix)]
mod fake {
    use std::fs::{File, OpenOptions};
    use std::io::{Read as _, Write as _};
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::PathBuf;
    use std::time::Instant;

    use base64::Engine as _;
    use serde_json::{json, Value};

    /// The frames the fake draws: two small JPEGs from the image fixtures,
    /// with their width and height.
    const FRAMES: [(&[u8], u32, u32); 2] = [
        (
            include_bytes!("../../view-native/tests/fixtures/image/photo.jpg"),
            4,
            3,
        ),
        (
            include_bytes!("../../view-native/tests/fixtures/image/gray.jpg"),
            16,
            8,
        ),
    ];

    /// The shortest side of a page the fake draws.
    pub(crate) const VISIBLE_SIDE: u64 = 100;

    struct Fake {
        out: File,
        log: File,
        mode: String,
        /// The device metrics the page is laid out at.
        metrics: (u64, u64),
        /// The screencast's `maxWidth` and `maxHeight`.
        max: (u64, u64),
        /// The page's address now.
        url: String,
        /// How many `Page.navigate` commands to the start page it has read.
        navigates: u32,
        /// The id of a `Page.navigate` the fake answers only once the next
        /// one arrives.
        held: Option<Value>,
        /// Whether it has said its mark.
        marked: bool,
        /// A `Page.enable` the fake has not answered yet: its page sends no
        /// document events until it is.
        enabling: Option<Value>,
    }

    impl Fake {
        fn note(&mut self, line: &Value) {
            // one write a line, so a reader never sees half of one
            self.log.write_all(format!("{line}\n").as_bytes()).unwrap();
        }

        fn send(&mut self, message: &Value) {
            let mut bytes = message.to_string().into_bytes();
            bytes.push(0);
            if self.out.write_all(&bytes).is_err() {
                std::process::exit(0);
            }
        }

        /// Sends `text` as it is: a reply `serde_json` would not write.
        fn send_raw(&mut self, text: &str) {
            let mut bytes = text.as_bytes().to_vec();
            bytes.push(0);
            if self.out.write_all(&bytes).is_err() {
                std::process::exit(0);
            }
        }

        /// The value the hint script's evaluation returns under the fake's
        /// mode, as JSON text.
        fn hint_value(&self) -> String {
            match self.mode.as_str() {
                "hostile-many" => {
                    let mut rects = vec!["[-5,-5,-1,-1]", "[1e308,1e308,1e308,1e308]"];
                    rects.extend(std::iter::repeat_n("[1,1,2,2]", 5000));
                    format!("[{}]", rects.join(","))
                }
                "hostile-shapes" => r#"[[-50,-50,60,60],[1e308,1,1e308,1],[0,0,-5,5],
                    [900,10,5,5],[1,2,3],"x",{"a":1},null,[null,1,1,1],[[1],2,3,4],
                    ["1",2,3,4],true,[1,1,1e308,1e308],[-1e308,-1e308,1e308,1e308]]"#
                    .to_owned(),
                "hostile-nonarray" => r#"{"0":[1,1,2,2]}"#.to_owned(),
                "hostile-string" => format!("\"{}\"", "A".repeat(8 * 1024 * 1024)),
                "hostile-range" => "[[1e999,1,1,1],[1,1,2,2]]".to_owned(),
                _ => "[[2,3,4,4],[20,3,6,2],[2,16,4,2]]".to_owned(),
            }
        }

        fn event(&mut self, method: &str, params: Value) {
            self.send(&json!({ "method": method, "sessionId": "S1", "params": params }));
        }

        fn visible(&self) -> bool {
            self.metrics.0 >= VISIBLE_SIDE && self.metrics.1 >= VISIBLE_SIDE
        }

        /// Sends frame `n`: its fixture, or the other one where it is larger
        /// than the screencast's limits, and none while the page is hidden
        /// or neither fits.
        fn frame(&mut self, n: usize) {
            let fits = |&&(_, w, h): &&(&[u8], u32, u32)| {
                u64::from(w) <= self.max.0 && u64::from(h) <= self.max.1
            };
            let picked = [&FRAMES[(n - 1) % 2], &FRAMES[n % 2]]
                .into_iter()
                .find(fits);
            let (Some(&(jpeg, _, _)), true) = (picked, self.visible()) else {
                return;
            };
            let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
            let metadata = json!({
                "offsetTop": 0, "pageScaleFactor": 1, "deviceWidth": self.metrics.0,
                "deviceHeight": self.metrics.1, "scrollOffsetX": 0, "scrollOffsetY": 0
            });
            self.event(
                "Page.screencastFrame",
                json!({ "data": data, "sessionId": n, "metadata": metadata }),
            );
        }

        fn navigated(&mut self, url: &str) {
            if self.mode == "no-nav" {
                return;
            }
            let document = |url: &str| url.split('#').next().unwrap_or(url).to_owned();
            let same_document = url.contains('#') && document(url) == document(&self.url);
            self.url = url.to_owned();
            if same_document {
                self.event(
                    "Page.navigatedWithinDocument",
                    json!({ "frameId": "F1", "url": url }),
                );
                return;
            }
            // a frame's `url` carries no fragment, which a real Chrome sends
            // beside it
            let mut frame = json!({ "id": "F1", "loaderId": "L1", "url": document(url) });
            if let Some((_, fragment)) = url.split_once('#') {
                frame["urlFragment"] = format!("#{fragment}").into();
            }
            self.event("Page.frameNavigated", json!({ "frame": frame }));
            // the host while it loads, the way a real Chrome titles a page
            let host = url
                .split_once("://")
                .map_or(url, |(_, rest)| rest)
                .trim_end_matches('/');
            self.info_changed("T1", host, url);
            self.event("Page.domContentEventFired", json!({ "timestamp": 1.0 }));
            self.event("Page.loadEventFired", json!({ "timestamp": 1.0 }));
            if self.mode == "popup" && url == crate::cases::START {
                self.popups();
            }
            if self.mode == "noopener" && url == crate::cases::START {
                // a `noopener` link's page names no opener, opens blank and
                // is given its address after
                self.created("T9", "", None);
                self.info_changed("T9", "", "https://noopener.example/");
            }
        }

        /// The document's own title at `url`, which a fragment leaves as
        /// it was.
        fn title_of(url: &str) -> String {
            let document = url.split('#').next().unwrap_or(url);
            if document.contains("bell") {
                format!("ring\u{7}{document}")
            } else {
                format!("title of {document}")
            }
        }

        /// The targets a real Chrome reports when discovery is turned on:
        /// a tab it restored where the mode says so, the page it opened at
        /// start unless the mode says it opened none, then its own view and
        /// a worker.
        fn discovered(&mut self) {
            if self.mode == "restored" {
                self.created("T8", "https://restored.example/", None);
            }
            if self.mode != "no-start-page" {
                self.created("T1", "about:blank", None);
            }
            self.created_kind("B1", "browser_ui", "chrome://omnibox-popup.top-chrome/");
            self.created_kind("W1", "service_worker", "chrome-extension://x/thunk.js");
        }

        fn info_changed(&mut self, target: &str, title: &str, url: &str) {
            self.send(&json!({
                "method": "Target.targetInfoChanged",
                "params": { "targetInfo": {
                    "targetId": target, "type": "page", "title": title, "url": url,
                    "attached": true, "canAccessOpener": false
                } }
            }));
        }

        fn created_kind(&mut self, target: &str, kind: &str, url: &str) {
            self.created_by(target, kind, url, None);
        }

        fn created(&mut self, target: &str, url: &str, opener: Option<&str>) {
            self.created_by(target, "page", url, opener);
        }

        fn created_by(&mut self, target: &str, kind: &str, url: &str, opener: Option<&str>) {
            let mut info = json!({
                "targetId": target, "type": kind, "title": "", "url": url,
                "attached": false, "canAccessOpener": opener.is_some()
            });
            if let Some(opener) = opener {
                info["openerId"] = opener.into();
            }
            self.send(&json!({
                "method": "Target.targetCreated",
                "params": { "targetInfo": info }
            }));
        }

        /// Pages the tile's page opens: one at an address the tile admits,
        /// one at an address it refuses, one with no address until it
        /// navigates, and one no page of the tile's opened. Then a worker
        /// the tile's page started, which is no page.
        fn popups(&mut self) {
            self.created("T2", "https://opened.example/", Some("T1"));
            self.created("T3", "file:///etc/passwd", Some("T1"));
            self.created("T4", "https://elsewhere.example/", None);
            self.created("T5", "", Some("T1"));
            self.info_changed("T5", "", "https://later.example/");
            self.created_by("W3", "worker", "https://worker.example/", Some("T1"));
        }

        /// Says a title of no address's own, which a case waits for to know
        /// the fake has sent everything before it. The page's history says
        /// it from then on, since the tile is offered only its latest title.
        fn mark(&mut self) {
            self.marked = true;
            self.info_changed("T1", "marked", "about:blank");
        }

        fn navigate_failed(&mut self, id: &Value, error: &str) {
            self.send(&json!({
                "id": id, "sessionId": "S1",
                "result": { "frameId": "F1", "loaderId": "L1", "errorText": error }
            }));
        }

        fn loaded(&mut self) {
            self.event("Page.loadEventFired", json!({ "timestamp": 1.0 }));
        }

        /// Answers a `Page.navigate` to `url` the way the mode has the
        /// browser fail it, answering whether it did.
        fn fail_navigate(&mut self, id: &Value, url: &str) -> bool {
            const ABORTED: &str = "net::ERR_ABORTED";
            let start = url == crate::cases::START;
            if start {
                self.navigates += 1;
            }
            match self.mode.as_str() {
                "abort-then-load" if start && self.navigates == 1 => {
                    self.navigate_failed(id, ABORTED);
                    self.loaded();
                }
                "load-then-abort" if start && self.navigates == 1 => {
                    self.loaded();
                    self.navigate_failed(id, ABORTED);
                }
                "abort-start-nav" if start => {
                    self.navigate_failed(id, ABORTED);
                    self.loaded();
                    if self.navigates == 3 {
                        self.mark();
                    }
                }
                // a download or a 204 aborts and loads nothing
                "download-start" if start => {
                    self.navigate_failed(id, ABORTED);
                    self.mark();
                }
                "unresolved-start" if start => {
                    self.navigate_failed(id, "net::ERR_NAME_NOT_RESOLVED");
                    self.loaded();
                    self.mark();
                }
                "refuse-nav" if start => {
                    self.send(&json!({
                        "id": id, "sessionId": "S1",
                        "error": { "code": -32000, "message": "Cannot navigate to invalid URL" }
                    }));
                    self.mark();
                }
                "abort-after-commit" if start => {
                    self.navigated(url);
                    self.navigate_failed(id, ABORTED);
                }
                "person-first" if start => self.held = Some(id.clone()),
                // the person's navigation supersedes the start page's, which
                // is answered aborted first
                "person-first" => {
                    if let Some(held) = self.held.take() {
                        self.navigate_failed(&held, ABORTED);
                        self.loaded();
                    }
                    return false;
                }
                _ => return false,
            }
            true
        }

        /// Answers the `Page.enable` it holds, if any.
        fn enabled(&mut self) {
            if let Some(enable) = self.enabling.take() {
                self.send(&json!({ "id": enable["id"], "sessionId": "S1", "result": {} }));
            }
        }

        /// Navigates to `url` before the page's events are on, which a real
        /// Chrome loads and draws without saying the document committed or
        /// loaded, and which it titles with its address.
        fn navigated_unheard(&mut self, id: &Value, url: &str) {
            self.send(&json!({ "id": id, "sessionId": "S1", "result": { "frameId": "F1" } }));
            self.url = url.to_owned();
            self.event(
                "Page.frameStartedNavigating",
                json!({ "frameId": "F1", "url": url }),
            );
            self.event("Page.frameStartedLoading", json!({ "frameId": "F1" }));
            self.info_changed("T1", url, url);
            self.event("Page.frameStoppedLoading", json!({ "frameId": "F1" }));
            self.enabled();
            // a local Chrome said the load once the page's events were on,
            // and still nothing of the commit
            if self.mode == "late-enable-loads" {
                self.event("Page.domContentEventFired", json!({ "timestamp": 1.0 }));
                self.loaded();
            }
        }

        fn answer(&mut self, message: &Value) {
            let id = message["id"].clone();
            let params = &message["params"];
            if self.mode.starts_with("late-enable") {
                match message["method"].as_str() {
                    Some("Page.enable") => {
                        self.enabling = Some(message.clone());
                        return;
                    }
                    Some("Page.navigate") if self.enabling.is_some() => {
                        self.navigated_unheard(&id, params["url"].as_str().unwrap_or_default());
                        return;
                    }
                    _ => {}
                }
            }
            if message["method"] == "Page.navigate"
                && self.fail_navigate(&id, params["url"].as_str().unwrap_or_default())
            {
                return;
            }
            match (message["method"].as_str(), self.mode.as_str()) {
                (Some("Runtime.evaluate"), "eval-error") => {
                    self.send(&json!({
                        "id": id, "sessionId": "S1",
                        "error": { "code": -32000, "message": "Cannot find context" }
                    }));
                    return;
                }
                (Some("Runtime.evaluate"), "silent-eval") => return,
                (Some("Runtime.evaluate"), mode)
                    if params["expression"] != crate::cdp::HINT_SCRIPT =>
                {
                    // the element moved since it was labelled, or is gone
                    let value = if mode == "gone" { "null" } else { "[8,10,4,2]" };
                    self.send_raw(&format!(
                        r#"{{"id":{id},"sessionId":"S1","result":{{"result":{{"type":"object","value":{value}}}}}}}"#
                    ));
                    return;
                }
                (Some("Runtime.evaluate"), "exception") => {
                    self.send_raw(&format!(
                        r#"{{"id":{id},"sessionId":"S1","result":{{"result":{{"type":"object","value":[[1,1,2,2]]}},"exceptionDetails":{{"text":"x"}}}}}}"#
                    ));
                    return;
                }
                (Some("Runtime.evaluate"), _) => {
                    let value = self.hint_value();
                    self.send_raw(&format!(
                        r#"{{"id":{id},"sessionId":"S1","result":{{"result":{{"type":"object","value":{value}}}}}}}"#
                    ));
                    return;
                }
                _ => {}
            }
            match message["method"].as_str().unwrap_or_default() {
                "Target.setDiscoverTargets" => self.discovered(),
                "Target.createTarget" if self.mode == "no-start-page" => {
                    self.created("T1", "about:blank", None);
                }
                "Target.attachToTarget" if params["targetId"] != "T1" => {
                    self.send(&json!({
                        "id": id,
                        "error": { "code": -32602, "message": "No target with given id found" }
                    }));
                    return;
                }
                "Emulation.setDeviceMetricsOverride" => {
                    self.metrics = (
                        params["width"].as_u64().unwrap_or_default(),
                        params["height"].as_u64().unwrap_or_default(),
                    );
                }
                "Page.startScreencast" => {
                    self.max = (
                        params["maxWidth"].as_u64().unwrap_or(u64::MAX),
                        params["maxHeight"].as_u64().unwrap_or(u64::MAX),
                    );
                }
                _ => {}
            }
            let result = match message["method"].as_str().unwrap_or_default() {
                // a second page, so a run that took any page but its own
                // would show the wrong one
                "Target.createTarget" if self.mode == "no-start-page" => {
                    json!({ "targetId": "T1" })
                }
                "Target.createTarget" => json!({ "targetId": "T7" }),
                "Page.createIsolatedWorld" if self.mode == "no-world" => json!({}),
                "Page.createIsolatedWorld" => json!({ "executionContextId": 77 }),
                "Target.attachToTarget" => json!({ "sessionId": "S1" }),
                "Page.getNavigationHistory" => json!({
                    "currentIndex": 1,
                    "entries": [
                        { "id": 10, "url": "https://history.example/10", "title": "ten" },
                        { "id": 11, "url": self.url, "title": if self.marked {
                            "marked".to_owned()
                        } else {
                            Self::title_of(&self.url)
                        } },
                        { "id": 12, "url": "https://history.example/12", "title": "twelve" }
                    ]
                }),
                "Page.navigate" => json!({ "frameId": "F1" }),
                "Browser.close" if self.mode != "ignore-close" => {
                    if self.mode == "slow-save" {
                        // saving a kept profile can take longer than an
                        // ephemeral one's whole quit
                        let until = Instant::now() + crate::cases::SLOW_SAVE;
                        while let Some(left) = until.checked_duration_since(Instant::now()) {
                            std::thread::park_timeout(left);
                        }
                    }
                    self.note(&json!({ "ended": "Browser.close" }));
                    std::process::exit(0);
                }
                _ => json!({}),
            };
            let mut reply = json!({ "id": id, "result": result });
            if let Some(session) = message.get("sessionId") {
                reply["sessionId"] = session.clone();
            }
            self.send(&reply);
            match message["method"].as_str().unwrap_or_default() {
                "Target.attachToTarget" if self.mode == "huge" => {
                    let filler = "A".repeat(crate::cdp::MAX_MESSAGE_BYTES + 1);
                    self.send(&json!({ "method": "Page.filler", "params": { "x": filler } }));
                }
                "Target.attachToTarget" => {
                    // pages and workers no page of the tile's opened
                    self.created("T6", "about:blank", None);
                    self.created_kind("W2", "service_worker", "chrome-extension://y/sw.js");
                }
                "Page.getNavigationHistory" if self.mode == "late-host" => {
                    let url = self.url.clone();
                    let host = url
                        .split_once("://")
                        .map_or(url.as_str(), |(_, rest)| rest)
                        .trim_end_matches('/')
                        .to_owned();
                    self.info_changed("T1", &host, &url);
                }
                "Page.navigate" => self.navigated(params["url"].as_str().unwrap_or_default()),
                "Page.navigateToHistoryEntry" => {
                    let entry = params["entryId"].as_i64().unwrap_or_default();
                    self.navigated(&format!("https://history.example/{entry}"));
                }
                "Page.reload" => self.navigated("https://reloaded.example/"),
                "Page.startScreencast" => {
                    let visible = self.visible();
                    self.event(
                        "Page.screencastVisibilityChanged",
                        json!({ "visible": visible }),
                    );
                    match self.mode.as_str() {
                        "burst" => {
                            self.frame(1);
                            self.frame(2);
                        }
                        "noframes" => {}
                        _ => self.frame(1),
                    }
                }
                "Page.screencastFrameAck" => {
                    match (self.mode.as_str(), params["sessionId"].as_i64()) {
                        ("burst", Some(2)) => self.frame(3),
                        ("burst", Some(3)) => self.navigated("https://start.example/#burst"),
                        ("burst", _) => {}
                        (_, Some(1)) => self.frame(2),
                        ("exit-after-frames", Some(2)) => std::process::exit(0),
                        // the page moves by itself only where the case
                        // waits for it, since a move racing a case's own
                        // navigation replaces the page it waits for
                        ("acked", Some(2)) => self.navigated("https://start.example/#acked"),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// A helper process the fake starts in a group of its own, holding the
    /// fake's descriptors 3 and 4 open until it ends: twice the longest a
    /// case waits for its run, so it holds the pipe through the whole close,
    /// and one a failed case leaves behind still ends by itself.
    pub(crate) fn helper() -> ! {
        let until = Instant::now() + view_test_support::host_deadline(crate::cases::BUDGET) * 2;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            std::thread::park_timeout(left);
        }
        std::process::exit(0);
    }

    /// Serves the protocol until the pipe closes, then exits.
    pub(crate) fn serve() -> ! {
        let args: Vec<String> = std::env::args_os()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let profile = std::env::args_os()
            .find_map(|arg| {
                arg.as_bytes()
                    .strip_prefix(b"--user-data-dir=")
                    .map(|path| PathBuf::from(std::ffi::OsStr::from_bytes(path)))
            })
            .unwrap();
        let dir = profile.parent().unwrap().to_path_buf();
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("fake-cdp.log"))
            .unwrap();
        let mode = std::fs::read_to_string(dir.join("fake-cdp.mode")).unwrap_or_default();
        let mut input = File::open("/dev/fd/3").unwrap();
        let out = OpenOptions::new().write(true).open("/dev/fd/4").unwrap();
        let mut fake = Fake {
            out,
            log,
            mode: mode.trim().to_owned(),
            metrics: (0, 0),
            max: (u64::MAX, u64::MAX),
            url: String::new(),
            navigates: 0,
            held: None,
            marked: false,
            enabling: None,
        };
        fake.note(&json!({
            "argv": args,
            "pid": std::process::id(),
            "profile_is_dir": profile.is_dir(),
        }));
        if fake.mode == "die" {
            std::process::exit(3);
        }
        if fake.mode == "helper" {
            use std::os::unix::process::CommandExt as _;
            // a group of its own, so ending the browser's group leaves it
            // holding the pipe; it outlives this fake, and the case reaps it
            #[allow(clippy::zombie_processes)]
            let helper = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--fake-helper")
                .process_group(0)
                .spawn()
                .unwrap();
            fake.note(&json!({ "helper": helper.id() }));
        }
        // read on a thread of its own, so a held `Page.enable` is answered
        // once nothing else has come for a while. The pipe's end reaches the
        // loop after every chunk read before it, which the loop answers
        let (chunks, read) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = vec![0_u8; 64 * 1024];
            while let Ok(n @ 1..) = input.read(&mut buf) {
                let _ = chunks.send(buf[..n].to_vec());
            }
        });
        let mut held = Vec::new();
        loop {
            let chunk = if fake.enabling.is_some() {
                match read.recv_timeout(std::time::Duration::from_millis(200)) {
                    Ok(chunk) => chunk,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        fake.enabled();
                        continue;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::process::exit(0),
                }
            } else {
                match read.recv() {
                    Ok(chunk) => chunk,
                    Err(_) => std::process::exit(0),
                }
            };
            held.extend_from_slice(&chunk);
            while let Some(end) = held.iter().position(|&b| b == 0) {
                let message: Value = serde_json::from_slice(&held[..end]).unwrap();
                held.drain(..=end);
                fake.note(&message);
                fake.answer(&message);
            }
        }
    }
}

#[cfg(unix)]
mod cases {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    use serde_json::Value;
    use view_core::msg::{BrowserCall, BrowserScroll, Msg};
    use view_core::native::browser_view::{HintTarget, PageRect, MAX_HINTS};
    use view_test_support::{host_deadline, ScratchDir};

    use crate::run::{self, Geometry, Launch, Run};

    /// How long one change the test asks for may take to arrive.
    pub(crate) const BUDGET: Duration = Duration::from_secs(10);

    /// How long the `slow-save` fake takes to save a kept profile once it
    /// is asked to close.
    pub(crate) const SLOW_SAVE: Duration = Duration::from_millis(1000);

    const GENERATION: u64 = 4;
    pub(crate) const START: &str = "https://start.example/";
    const PX: (u32, u32) = (800, 600);
    const FRAME: (u32, u32) = (80, 60);
    const CELLS: (u16, u16) = (80, 30);
    const GEOMETRY: Geometry = Geometry {
        page: PX,
        frame: FRAME,
        cells: CELLS,
    };

    /// What a run is started as: its generation, its page, frame and cells,
    /// and the look pages are asked for.
    #[derive(Clone, Copy)]
    struct RunAs {
        generation: u64,
        geometry: Geometry,
        dark: Option<bool>,
        fps: Option<u32>,
    }

    impl Default for RunAs {
        fn default() -> Self {
            Self {
                generation: GENERATION,
                geometry: GEOMETRY,
                dark: None,
                fps: None,
            }
        }
    }

    /// A run against the fake, in a scratch folder of its own.
    struct Harness {
        generation: u64,
        dir: ScratchDir,
        /// The browser folder the run makes its profile in, where the fake
        /// writes its log.
        root: PathBuf,
        run: Run,
        rx: mpsc::Receiver<Msg>,
        accept: Arc<AtomicBool>,
        refused: mpsc::Receiver<()>,
        /// When the sink took each frame.
        taken: Arc<std::sync::Mutex<Vec<Instant>>>,
    }

    fn start(label: &str, mode: &str, persistent: bool) -> Harness {
        start_in(
            ScratchDir::new(&format!("browser-pipe-{label}")).unwrap(),
            mode,
            persistent,
        )
    }

    fn start_in(dir: ScratchDir, mode: &str, persistent: bool) -> Harness {
        let root = dir.path().to_path_buf();
        start_at(dir, root, mode, persistent, RunAs::default())
    }

    /// A run started as `run`, in a scratch folder of its own.
    fn start_as(label: &str, mode: &str, run: RunAs) -> Harness {
        let dir = ScratchDir::new(&format!("browser-pipe-{label}")).unwrap();
        let root = dir.path().to_path_buf();
        start_at(dir, root, mode, false, run)
    }

    /// A run whose browser folder is `root`, made if it is missing.
    fn start_at(
        dir: ScratchDir,
        root: PathBuf,
        mode: &str,
        persistent: bool,
        run_as: RunAs,
    ) -> Harness {
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("fake-cdp.mode"), mode).unwrap();
        let binary = dir.join("chromium");
        // a link to this test binary, which serves the protocol when started
        // with the browser's arguments
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &binary).unwrap();
        let launch = Launch {
            binary,
            confinement: None,
            root: root.clone(),
            persistent,
        };
        let (tx, rx) = mpsc::channel();
        let accept = Arc::new(AtomicBool::new(true));
        let (refusal, refused) = mpsc::channel();
        let open = Arc::clone(&accept);
        let taken = Arc::new(std::sync::Mutex::new(Vec::new()));
        let took = Arc::clone(&taken);
        let (tx, refusal) = (std::sync::Mutex::new(tx), std::sync::Mutex::new(refusal));
        let sink: run::Sink = Box::new(move |msg| {
            if !open.load(Ordering::SeqCst) {
                let _ = refusal.lock().unwrap().send(());
                return false;
            }
            if matches!(msg, Msg::BrowserFrame { .. }) {
                took.lock().unwrap().push(Instant::now());
            }
            let _ = tx.lock().unwrap().send(msg);
            true
        });
        let run = run::start(
            run_as.generation,
            START.to_owned(),
            run_as.geometry,
            run_as.dark,
            run_as.fps,
            Box::new(move || Ok(launch)),
            sink,
        )
        .unwrap();
        Harness {
            generation: run_as.generation,
            dir,
            root,
            run,
            rx,
            accept,
            refused,
            taken,
        }
    }

    impl Harness {
        /// The next message `pick` answers for, failing with `what` when
        /// none arrives within [`BUDGET`].
        fn next<T>(&self, what: &str, mut pick: impl FnMut(&Msg) -> Option<T>) -> T {
            let deadline = Instant::now() + host_deadline(BUDGET);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.rx.recv_timeout(left) {
                    Ok(msg) => {
                        if let Some(found) = pick(&msg) {
                            return found;
                        }
                    }
                    Err(err) => panic!("{what}: {err:?}; log: {:?}", self.log()),
                }
            }
        }

        /// Waits for the page to show `url` under `title`. The address and
        /// the title arrive in two events, and the page the loop is offered
        /// may carry either one alone first.
        fn page_titled(&self, url: &str, title: &str) {
            self.next(
                &format!("the page at {url} titled {title:?}"),
                |msg| match msg {
                    Msg::BrowserPage {
                        generation,
                        url: u,
                        title: t,
                    } if *generation == self.generation && u == url && t == title => Some(()),
                    _ => None,
                },
            );
        }

        /// Waits for the page to show `url`.
        fn page(&self, url: &str) -> String {
            self.next(&format!("the page at {url}"), |msg| match msg {
                Msg::BrowserPage {
                    generation,
                    url: u,
                    title,
                } if *generation == self.generation && u == url => Some(title.clone()),
                _ => None,
            })
        }

        /// Waits for the run's end.
        fn ended(&self) -> String {
            self.next("the run's end", |msg| match msg {
                Msg::BrowserEnded { generation, reason } if *generation == self.generation => {
                    Some(reason.clone())
                }
                _ => None,
            })
        }

        /// Everything the fake received before the barrier page `n`, which
        /// it shows only after reading every command queued ahead of it.
        fn barrier(&self, n: u32) -> Vec<Value> {
            let url = format!("https://barrier.example/{n}");
            self.call(BrowserCall::Navigate {
                generation: self.generation,
                url: url.clone(),
            });
            self.page(&url);
            self.log()
        }

        /// Waits for the answer to hint request `request`.
        fn hints(&self, request: u64) -> Option<Vec<HintTarget>> {
            self.next(
                &format!("the answer to hint request {request}"),
                |msg| match msg {
                    Msg::BrowserHints {
                        generation,
                        request: r,
                        hints,
                    } if *generation == self.generation && *r == request => Some(hints.clone()),
                    _ => None,
                },
            )
        }

        /// Waits for the run to say a chosen hint's element was gone.
        fn gone(&self) {
            self.next("the element gone", |msg| match msg {
                Msg::BrowserHintGone { generation } if *generation == self.generation => Some(()),
                _ => None,
            });
        }

        fn call(&self, call: BrowserCall) {
            self.run.call(call);
        }

        fn log(&self) -> Vec<Value> {
            std::fs::read_to_string(self.root.join("fake-cdp.log"))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        fn argv(&self) -> Vec<String> {
            serde_json::from_value(self.log()[0]["argv"].clone()).unwrap()
        }

        fn pid(&self) -> u32 {
            u32::try_from(self.log()[0]["pid"].as_u64().unwrap()).unwrap()
        }

        /// The profile folder the browser was started with.
        fn profile(&self) -> PathBuf {
            self.argv()
                .iter()
                .find_map(|arg| arg.strip_prefix("--user-data-dir="))
                .map(PathBuf::from)
                .unwrap()
        }

        /// Whether the fake ended itself on `Browser.close`.
        fn closed_itself(&self) -> bool {
            self.log()
                .iter()
                .any(|line| line["ended"] == "Browser.close")
        }

        /// Stops the run and waits for it to be over.
        fn close(&self) {
            self.run.stop();
            assert!(
                self.run.wait_done(host_deadline(BUDGET)),
                "the run did not end"
            );
        }
    }

    /// The commands named `method` among `log`.
    fn sent<'a>(log: &'a [Value], method: &str) -> Vec<&'a Value> {
        log.iter().filter(|line| line["method"] == method).collect()
    }

    /// Whether the process `pid` is gone, reaped included.
    fn gone(pid: u32) -> bool {
        view_test_support::process_state(pid).is_none()
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn the_browser_starts_with_a_private_profile_and_no_port() {
        let h = start("argv", "", false);
        h.page(START);
        let argv = h.argv();
        let profile = h.profile();
        for flag in [
            "--headless=new",
            "--remote-debugging-pipe",
            "--no-first-run",
            "--no-default-browser-check",
            "--deny-permission-prompts",
            "--window-size=800,600",
            "about:blank",
        ] {
            assert!(argv.iter().any(|arg| arg == flag), "{flag} in {argv:?}");
        }
        assert!(
            argv.contains(&format!("--user-data-dir={}", profile.display())),
            "{argv:?}"
        );
        assert!(
            !argv
                .iter()
                .any(|arg| arg.starts_with("--remote-debugging-port") || arg == "--no-sandbox"),
            "{argv:?}"
        );
        assert!(profile.is_dir());
        assert_eq!(profile.parent(), Some(h.root.as_path()));
        assert_eq!(mode_of(&profile), 0o700);
        assert!(profile.join("view.lock").is_file(), "the run holds no lock");
        h.close();
    }

    fn frames_are_acked_only_after_delivery() {
        let h = start("acks", "acked", false);
        h.accept.store(false, Ordering::SeqCst);
        // the first frame is offered and refused, and offered again
        for _ in 0..3 {
            assert!(
                h.refused.recv_timeout(host_deadline(BUDGET)).is_ok(),
                "no frame was offered: {:?}",
                h.log()
            );
        }
        let log = h.log();
        assert!(!sent(&log, "Page.startScreencast").is_empty(), "{log:?}");
        assert!(
            sent(&log, "Page.screencastFrameAck").is_empty(),
            "a frame the loop refused was acked: {log:?}"
        );
        h.accept.store(true, Ordering::SeqCst);
        let mut frames = Vec::new();
        while frames.len() < 2 {
            frames.push(h.next("a frame", |msg| match msg {
                Msg::BrowserFrame { generation, frame } if *generation == GENERATION => {
                    Some(frame.clone())
                }
                _ => None,
            }));
        }
        assert_eq!(frames[0].stream, frames[1].stream, "one stream per run");
        assert!(frames[1].seq > frames[0].seq);
        assert_eq!(frames[0].image.id, frames[0].stream);
        assert!(frames[0].image.width > 0 && frames[0].image.height > 0);
        // the fake moves the page once it reads the second ack
        h.page(&format!("{START}#acked"));
        let log = h.log();
        let acks: Vec<_> = sent(&log, "Page.screencastFrameAck")
            .iter()
            .map(|line| {
                (
                    line["params"]["sessionId"].clone(),
                    line["sessionId"].clone(),
                )
            })
            .collect();
        assert_eq!(
            acks,
            [(1.into(), "S1".into()), (2.into(), "S1".into())],
            "{log:?}"
        );
        h.close();
    }

    fn closing_the_tile_ends_the_child_and_removes_an_ephemeral_profile() {
        let h = start("close", "", false);
        h.page(START);
        let pid = h.pid();
        assert!(h.profile().is_dir());
        h.call(BrowserCall::Stop {
            generation: GENERATION,
        });
        assert!(
            h.run.wait_done(host_deadline(BUDGET)),
            "the run did not end"
        );
        assert!(
            gone(pid),
            "the browser was left as {:?}",
            view_test_support::process_state(pid)
        );
        assert!(!h.profile().exists(), "the ephemeral profile was kept");
        let log = h.log();
        assert!(
            sent(&log, "Browser.close").is_empty() && !h.closed_itself(),
            "a profile that is removed anyway was waited on to close: {log:?}"
        );
        let late =
            h.rx.try_iter()
                .find(|msg| matches!(msg, Msg::BrowserEnded { .. }));
        assert!(
            late.is_none(),
            "a closed tile was told its browser ended: {late:?}"
        );
    }

    fn a_persistent_profile_is_kept() {
        let h = start("persistent", "", true);
        h.page(START);
        let profile = h.dir.join("profile");
        assert!(h
            .argv()
            .contains(&format!("--user-data-dir={}", profile.display())));
        assert_eq!(mode_of(&profile), 0o700);
        let pid = h.pid();
        h.close();
        assert!(gone(pid));
        assert!(profile.is_dir(), "the persistent profile was removed");
        assert!(
            h.closed_itself(),
            "the kept profile's browser was ended before it closed itself: {:?}",
            h.log()
        );
    }

    fn a_browser_that_ignores_the_close_is_ended_within_the_bound() {
        let h = start("ignore-close", "ignore-close", true);
        h.page(START);
        let pid = h.pid();
        h.close();
        assert!(
            gone(pid),
            "the browser was left as {:?}",
            view_test_support::process_state(pid)
        );
        let log = h.log();
        assert_eq!(sent(&log, "Browser.close").len(), 1, "{log:?}");
        assert!(!h.closed_itself());
        assert!(h.profile().is_dir(), "the persistent profile was removed");
    }

    fn a_kept_profile_that_is_a_link_ends_the_tile() {
        let dir = ScratchDir::new("browser-pipe-link").unwrap();
        let elsewhere = ScratchDir::new("browser-pipe-link-target").unwrap();
        let link = dir.join("profile");
        std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();
        let h = start_in(dir, "", true);
        let reason = h.ended();
        assert!(
            reason.contains(&link.display().to_string()),
            "the reason names no path: {reason}"
        );
        assert!(h.log().is_empty(), "the browser was started: {:?}", h.log());
        assert!(h.run.wait_done(host_deadline(BUDGET)));
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    }

    fn a_dead_browser_reports_ended() {
        let h = start("dead", "exit-after-frames", false);
        let reason = h.ended();
        assert!(reason.starts_with("The browser stopped"), "{reason}");
        assert!(h.run.wait_done(host_deadline(BUDGET)));
        assert!(gone(h.pid()));
        assert!(!h.profile().exists());
    }

    fn a_browser_that_ends_before_answering_says_so() {
        let h = start("early", "die", false);
        let reason = h.ended();
        assert!(
            reason.contains("closed its debugging pipe before answering"),
            "{reason}"
        );
        assert!(h.run.wait_done(host_deadline(BUDGET)));
        assert!(!h.profile().exists());
    }

    fn a_confined_browser_that_ends_before_answering_names_its_confinement() {
        let dir = ScratchDir::new("browser-pipe-snap").unwrap();
        std::fs::write(dir.join("fake-cdp.mode"), "die").unwrap();
        let binary = dir.join("chromium");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &binary).unwrap();
        let launch = Launch {
            binary,
            confinement: Some(view_native::browser::detect::Confinement::Snap),
            root: dir.path().to_path_buf(),
            persistent: false,
        };
        let (tx, rx) = mpsc::sync_channel(8);
        let run = run::start(
            1,
            START.to_owned(),
            GEOMETRY,
            None,
            None,
            Box::new(move || Ok(launch)),
            Box::new(move |msg| tx.try_send(msg).is_ok()),
        )
        .unwrap();
        match rx.recv_timeout(host_deadline(BUDGET)) {
            Ok(Msg::BrowserEnded { reason, .. }) => {
                assert!(reason.contains("snap package"), "{reason}");
                assert!(reason.contains("[browser] binary"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        assert!(run.wait_done(host_deadline(BUDGET)));
    }

    fn a_left_profile_no_view_holds_is_swept_at_start() {
        let dir = ScratchDir::new("browser-pipe-sweep").unwrap();
        let held = dir.join("run-held");
        let free = dir.join("run-free");
        let other = dir.join("notes");
        for folder in [&held, &free, &other] {
            std::fs::create_dir_all(folder.join("Default")).unwrap();
            std::fs::write(folder.join("view.lock"), b"").unwrap();
        }
        let lock = std::fs::File::open(held.join("view.lock")).unwrap();
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
        let h = start_in(dir, "", false);
        h.page(START);
        assert!(!free.exists(), "a profile no view holds was kept");
        assert!(held.exists(), "a running view's profile was swept");
        assert!(other.exists(), "a folder that is no profile was swept");
        h.close();
        drop(lock);
    }

    fn an_ephemeral_profile_is_never_one_already_there() {
        let dir = ScratchDir::new("browser-pipe-fresh").unwrap();
        let old = dir.join(format!("run-{}-{GENERATION}", std::process::id()));
        std::fs::create_dir_all(old.join("Default")).unwrap();
        std::fs::write(old.join("Default").join("Cookies"), b"someone's").unwrap();
        let h = start_in(dir, "", false);
        h.page(START);
        let profile = h.profile();
        assert_ne!(
            profile, old,
            "a folder already there was handed to the browser"
        );
        assert!(!profile.join("Default").exists());
        h.close();
        assert!(old.join("Default").join("Cookies").is_file());
    }

    fn a_profile_path_that_is_not_utf8_reaches_the_browser_whole() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = ScratchDir::new("browser-pipe-bytes").unwrap();
        let root = dir.join(std::ffi::OsStr::from_bytes(b"view-\xff-state"));
        match std::fs::create_dir(&root) {
            Ok(()) => {}
            // APFS refuses such a name, which another file system on a Mac
            // may allow
            Err(err) if err.raw_os_error() == Some(rustix::io::Errno::ILSEQ.raw_os_error()) => {
                if cfg!(target_os = "linux") {
                    panic!(
                        "the hosted Linux leg is the one that runs this, and {} refuses the name: {err}",
                        dir.display()
                    );
                }
                println!(
                    "skipped: the file system under {} refuses a name that is not UTF-8: {err}",
                    dir.display()
                );
                return;
            }
            Err(err) => panic!("the name that is not UTF-8 could not be made: {err}"),
        }
        let h = start_at(dir, root, "", false, RunAs::default());
        h.page(START);
        assert_eq!(
            h.log()[0]["profile_is_dir"],
            true,
            "the browser was handed another path: {:?}",
            h.log()
        );
        h.close();
    }

    fn a_frame_replaced_before_delivery_is_acked_and_the_stream_goes_on() {
        let h = start("burst", "burst", false);
        h.accept.store(false, Ordering::SeqCst);
        let acked = |n: i64| {
            sent(&h.log(), "Page.screencastFrameAck")
                .iter()
                .filter(|line| line["params"]["sessionId"] == n)
                .count()
        };
        // the loop refuses everything while the second frame replaces the
        // first, which is acked without being delivered
        let deadline = Instant::now() + host_deadline(BUDGET);
        while acked(1) == 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                h.refused.recv_timeout(left).is_ok(),
                "the replaced frame was never acked: {:?}",
                h.log()
            );
        }
        assert_eq!(acked(2), 0, "a frame the loop refused was acked");
        assert!(
            !h.rx
                .try_iter()
                .any(|msg| matches!(msg, Msg::BrowserFrame { .. })),
            "a frame was delivered while the loop refused"
        );
        h.accept.store(true, Ordering::SeqCst);
        let mut frames = 0;
        let burst = format!("{START}#burst");
        h.next("the third frame's page", |msg| match msg {
            Msg::BrowserFrame { .. } => {
                frames += 1;
                None
            }
            Msg::BrowserPage { url, .. } if *url == burst => Some(()),
            _ => None,
        });
        assert_eq!(frames, 2, "the replaced frame was delivered");
        for n in 1..=3 {
            assert_eq!(acked(n), 1, "frame {n}: {:?}", h.log());
        }
        h.close();
    }

    fn a_page_opened_from_the_tile_moves_the_tile_and_is_closed() {
        let h = start("popup", "popup", false);
        h.page("https://later.example/");
        let log = h.barrier(1);
        let mut closed: Vec<&Value> = sent(&log, "Target.closeTarget")
            .iter()
            .map(|line| &line["params"]["targetId"])
            .collect();
        closed.sort_by_key(|id| id.as_str().map(str::to_owned));
        assert_eq!(closed, ["T2", "T3", "T4", "T5"], "{log:?}");
        assert!(sent(&log, "Target.closeTarget")
            .iter()
            .all(|line| line.get("sessionId").is_none()));
        let urls: Vec<&Value> = sent(&log, "Page.navigate")
            .iter()
            .map(|line| &line["params"]["url"])
            .collect();
        assert_eq!(
            urls,
            [
                START,
                "https://opened.example/",
                "https://elsewhere.example/",
                "https://later.example/",
                "https://barrier.example/1"
            ],
            "a refused page moved the tile, or an opened one did not: {log:?}"
        );
        h.close();
    }

    fn a_page_opened_with_no_opener_moves_the_tile_and_is_closed() {
        let h = start("noopener", "noopener", false);
        h.page("https://noopener.example/");
        let log = h.barrier(1);
        let closed: Vec<&Value> = sent(&log, "Target.closeTarget")
            .iter()
            .map(|line| &line["params"]["targetId"])
            .collect();
        assert_eq!(closed, ["T9"], "{log:?}");
        h.close();
    }

    fn quitting_waits_for_a_kept_profile_to_be_saved() {
        let h = start("slow-save", "slow-save", true);
        h.page(START);
        let pid = h.pid();
        let asked = Instant::now();
        h.run.stop();
        assert!(
            h.run.wait_done(run::quit_bound(true)),
            "quitting gave up on a browser saving its kept profile: {:?}",
            h.log()
        );
        assert!(asked.elapsed() >= SLOW_SAVE, "the save was not waited on");
        assert!(h.closed_itself(), "{:?}", h.log());
        assert!(gone(pid));
        assert!(h.dir.join("profile").is_dir());
    }

    fn frames_are_offered_no_faster_than_the_tile_shows_them() {
        const FPS: u32 = 4;
        let interval = Duration::from_secs(1) / FPS;
        let dir = ScratchDir::new("browser-pipe-paced").unwrap();
        let root = dir.path().to_path_buf();
        let run_as = RunAs {
            fps: Some(FPS),
            ..RunAs::default()
        };
        let h = start_at(dir, root, "", false, run_as);
        for _ in 0..2 {
            h.next("a frame", |msg| match msg {
                Msg::BrowserFrame { generation, .. } if *generation == GENERATION => Some(()),
                _ => None,
            });
        }
        let taken = h.taken.lock().unwrap().clone();
        assert!(
            taken[1].duration_since(taken[0]) >= interval,
            "a frame was offered {:?} after the last, under {interval:?}",
            taken[1].duration_since(taken[0])
        );
        // a new rate alone lays nothing out again
        let before = sent(&h.log(), "Emulation.setDeviceMetricsOverride").len();
        h.call(BrowserCall::Resize {
            generation: GENERATION,
            page: PX,
            frame: FRAME,
            cells: CELLS,
            fps: None,
        });
        let log = h.barrier(1);
        assert_eq!(
            sent(&log, "Emulation.setDeviceMetricsOverride").len(),
            before,
            "{log:?}"
        );
        h.close();
    }

    #[cfg(target_os = "linux")]
    fn a_helper_holding_the_pipe_does_not_hold_up_the_close() {
        use rustix::process::{Pid, Signal};
        /// Ends and reaps the helper on every way out of the case.
        struct Reaped(Option<Pid>);
        impl Drop for Reaped {
            fn drop(&mut self) {
                if let Some(pid) = self.0 {
                    let _ = rustix::process::kill_process(pid, Signal::KILL);
                    let _ =
                        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::empty());
                }
            }
        }
        // the helper outlives the fake, and comes to this process to be
        // reaped when the fake is gone
        rustix::process::set_child_subreaper(Some(rustix::process::getpid())).unwrap();
        let mut reaped = Reaped(None);
        let h = start("helper", "helper", false);
        h.page(START);
        let helper = h
            .log()
            .iter()
            .find_map(|line| line["helper"].as_u64())
            .unwrap();
        let helper = u32::try_from(helper).unwrap();
        reaped.0 = Pid::from_raw(i32::try_from(helper).unwrap());
        let pid = h.pid();
        h.close();
        assert!(gone(pid), "the browser was left");
        assert!(!h.profile().exists(), "the ephemeral profile was kept");
        assert!(
            view_test_support::process_state(helper).is_some(),
            "the helper ended before the run did, so nothing held the pipe"
        );
        drop(reaped);
        assert!(gone(helper), "the helper was left");
    }

    #[cfg(not(target_os = "linux"))]
    fn a_helper_holding_the_pipe_does_not_hold_up_the_close() {
        // only Linux lets this process adopt the helper to reap it
    }

    fn every_call_reaches_the_page_as_its_command() {
        let h = start("calls", "", false);
        h.page(START);
        let g = GENERATION;
        h.call(BrowserCall::Key {
            generation: g,
            notation: "<C-a>".to_owned(),
        });
        h.call(BrowserCall::Text {
            generation: g,
            text: "pasted text".to_owned(),
        });
        h.call(BrowserCall::Mouse {
            generation: g,
            cell: (2, 1),
            button: "left".to_owned(),
            action: "press".to_owned(),
        });
        h.call(BrowserCall::Scroll {
            generation: g,
            by: BrowserScroll::Lines(3),
            cell: None,
        });
        h.call(BrowserCall::Scroll {
            generation: g,
            by: BrowserScroll::HalfPages(-1),
            cell: Some((0, 0)),
        });
        h.call(BrowserCall::Reload { generation: g });
        h.page("https://reloaded.example/");
        h.call(BrowserCall::History {
            generation: g,
            delta: -1,
        });
        h.page("https://history.example/10");
        h.call(BrowserCall::Resize {
            generation: g,
            page: (400, 300),
            frame: (40, 30),
            cells: (40, 15),
            fps: None,
        });
        // a call for another generation names a browser this run is not
        h.call(BrowserCall::Key {
            generation: g + 1,
            notation: "x".to_owned(),
        });
        let log = h.barrier(1);
        assert!(log[1..].iter().all(|line| line["method"].is_string()));
        let on_page = |line: &&Value| line["sessionId"] == "S1";

        let keys = sent(&log, "Input.dispatchKeyEvent");
        assert!(keys.iter().all(on_page), "{keys:?}");
        assert_eq!(keys.len(), 2, "one down and one up: {keys:?}");
        assert_eq!(keys[0]["params"]["key"], "a");
        assert_eq!(keys[0]["params"]["modifiers"], 2);
        assert_eq!(keys[1]["params"]["type"], "keyUp");

        let text = sent(&log, "Input.insertText");
        assert_eq!(text.len(), 1);
        assert!(on_page(&text[0]));
        assert_eq!(text[0]["params"]["text"], "pasted text");

        let mouse = sent(&log, "Input.dispatchMouseEvent");
        assert!(mouse.iter().all(on_page), "{mouse:?}");
        let press = &mouse[0]["params"];
        assert_eq!(press["type"], "mousePressed");
        assert_eq!(press["button"], "left");
        // 800 by 600 pixels over 80 by 30 cells: 10 by 20 pixels a cell
        assert_eq!(
            (press["x"].as_f64(), press["y"].as_f64()),
            (Some(25.0), Some(30.0))
        );
        let wheel = &mouse[1]["params"];
        assert_eq!(wheel["type"], "mouseWheel");
        assert_eq!(
            (wheel["x"].as_f64(), wheel["y"].as_f64()),
            (Some(405.0), Some(310.0))
        );
        assert!(wheel["deltaY"].as_f64().unwrap() > 0.0, "{wheel}");
        let half = &mouse[2]["params"];
        assert_eq!(half["deltaY"].as_f64(), Some(-300.0));

        assert_eq!(sent(&log, "Page.reload").len(), 1);
        let history = sent(&log, "Page.navigateToHistoryEntry");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["params"]["entryId"], 10);
        assert!(on_page(&history[0]));

        let metrics = sent(&log, "Emulation.setDeviceMetricsOverride");
        assert_eq!(metrics.len(), 2, "{metrics:?}");
        assert_eq!(
            (
                &metrics[0]["params"]["width"],
                &metrics[0]["params"]["height"]
            ),
            (&800.into(), &600.into())
        );
        assert_eq!(
            (
                &metrics[1]["params"]["width"],
                &metrics[1]["params"]["height"]
            ),
            (&400.into(), &300.into())
        );
        let screencasts = sent(&log, "Page.startScreencast");
        assert_eq!(screencasts[0]["params"]["format"], "jpeg");
        assert_eq!(screencasts[0]["params"]["quality"], 70);
        assert_eq!(screencasts[0]["params"]["maxWidth"], 80);
        assert_eq!(screencasts[1]["params"]["maxWidth"], 40);
        assert_eq!(screencasts[1]["params"]["maxHeight"], 30);
        assert!(
            !log.iter()
                .any(|line| line["params"]["key"] == "x" || line["params"]["text"] == "x"),
            "a call for another generation reached the page"
        );
        h.close();
    }

    fn attach_turns_on_the_page_and_denies_downloads() {
        let h = start("attach", "", false);
        h.page(START);
        let log = h.log();
        let methods: Vec<&str> = log[1..]
            .iter()
            .filter_map(|line| line["method"].as_str())
            .collect();
        let at = |method: &str| methods.iter().position(|m| *m == method).unwrap();
        assert!(at("Target.setDiscoverTargets") < at("Target.attachToTarget"));
        assert_eq!(
            sent(&log, "Target.attachToTarget")[0]["params"]["flatten"],
            true
        );
        for later in [
            "Emulation.setDeviceMetricsOverride",
            "Page.enable",
            "Page.startScreencast",
            "Page.navigate",
        ] {
            assert!(
                at("Target.attachToTarget") < at(later),
                "{later}: {methods:?}"
            );
        }
        assert!(at("Page.startScreencast") < at("Page.navigate"));
        let downloads = sent(&log, "Browser.setDownloadBehavior");
        assert_eq!(downloads.len(), 1);
        assert_eq!(downloads[0]["params"]["behavior"], "deny");
        assert!(downloads[0].get("sessionId").is_none());
        assert_eq!(
            sent(&log, "Page.navigate")[0]["params"]["url"],
            START,
            "{log:?}"
        );
        h.close();
    }

    fn a_navigate_carries_only_an_admitted_address() {
        let h = start("admit", "", false);
        h.page(START);
        for refused in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "chrome://settings",
        ] {
            h.call(BrowserCall::Navigate {
                generation: GENERATION,
                url: refused.to_owned(),
            });
        }
        let log = h.barrier(1);
        let urls: Vec<&Value> = sent(&log, "Page.navigate")
            .iter()
            .map(|line| &line["params"]["url"])
            .collect();
        assert_eq!(
            urls,
            [
                &Value::from(START),
                &Value::from("https://barrier.example/1")
            ]
        );
        h.close();
    }

    fn the_page_follows_navigations_and_titles() {
        let h = start("page", "", false);
        h.page_titled(START, &format!("title of {START}"));
        h.call(BrowserCall::Navigate {
            generation: GENERATION,
            url: "https://start.example/#part".to_owned(),
        });
        let title = h.page("https://start.example/#part");
        assert_eq!(title, format!("title of {START}"), "the title stays");
        h.call(BrowserCall::Navigate {
            generation: GENERATION,
            url: "https://bell.example/".to_owned(),
        });
        // the bell is dropped from the title
        h.page_titled("https://bell.example/", "ringhttps://bell.example/");
        // a fragment on a page loaded anew stays in the address, and the
        // title is that page's own
        h.call(BrowserCall::Navigate {
            generation: GENERATION,
            url: "https://start.example/#x".to_owned(),
        });
        h.page_titled("https://start.example/#x", &format!("title of {START}"));
        h.close();
    }

    fn a_message_over_the_cap_ends_the_run() {
        let h = start("huge", "huge", false);
        let reason = h.ended();
        assert!(reason.contains("cap"), "{reason}");
        assert!(h.run.wait_done(host_deadline(BUDGET)));
        assert!(gone(h.pid()));
        assert!(!h.profile().exists());
    }

    fn the_hint_script_runs_in_an_isolated_world() {
        let h = start("hints", "", false);
        h.page(START);
        h.call(BrowserCall::Hints {
            generation: GENERATION,
            request: 3,
        });
        assert_eq!(
            h.hints(3),
            Some(vec![
                HintTarget::new(0, PageRect::new(2, 3, 4, 4)),
                HintTarget::new(1, PageRect::new(20, 3, 6, 2)),
                HintTarget::new(2, PageRect::new(2, 16, 4, 2)),
            ])
        );
        let log = h.log();
        let worlds = sent(&log, "Page.createIsolatedWorld");
        assert_eq!(worlds.len(), 1, "{log:?}");
        assert_eq!(worlds[0]["sessionId"], "S1");
        assert_eq!(
            worlds[0]["params"]["frameId"], "F1",
            "the page's main frame"
        );
        assert_eq!(worlds[0]["params"]["worldName"], "view-hints");
        let evaluations = sent(&log, "Runtime.evaluate");
        assert_eq!(evaluations.len(), 1, "{log:?}");
        let params = &evaluations[0]["params"];
        assert_eq!(evaluations[0]["sessionId"], "S1");
        assert_eq!(params["contextId"], 77, "never the page's own world");
        assert_eq!(params["returnByValue"], true);
        assert_eq!(params["userGesture"], false);
        assert_eq!(
            params["timeout"], 1000,
            "a page that hangs answers an error"
        );
        assert!(params.get("awaitPromise").is_none(), "{params}");
        assert_eq!(params["expression"], crate::cdp::HINT_SCRIPT);
        let at = |method: &str| log.iter().position(|line| line["method"] == method);
        assert!(at("Page.createIsolatedWorld") < at("Runtime.evaluate"));
        h.close();
    }

    fn typing_a_label_clicks_its_centre() {
        use view_core::model::Model;
        use view_core::msg::{Effect, Key};
        use view_core::update::update;

        let mut m = Model::new();
        let _ = update(
            &mut m,
            Msg::Resized {
                width: 80,
                height: 24,
            },
        );
        let browser_calls = |effects: Vec<Effect>| -> Vec<BrowserCall> {
            effects
                .into_iter()
                .filter_map(|effect| match effect {
                    Effect::Browser(call) => Some(call),
                    _ => None,
                })
                .collect()
        };
        let press = |m: &mut Model, notation: &str| {
            browser_calls(update(
                m,
                Msg::Key(Key {
                    notation: notation.to_owned(),
                }),
            ))
        };
        let opened = browser_calls(update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "browser".to_owned(),
                verb: format!("open {START}"),
            },
        ));
        let Some(&BrowserCall::Start {
            generation,
            page,
            frame,
            cells,
            dark,
            fps,
            ..
        }) = opened.first()
        else {
            panic!("{opened:?}");
        };
        let h = start_as(
            "click",
            "",
            RunAs {
                generation,
                geometry: Geometry { page, frame, cells },
                dark,
                fps,
            },
        );
        h.page(START);
        let asked = press(&mut m, "f");
        let [BrowserCall::Hints { request, .. }] = asked[..] else {
            panic!("{asked:?}");
        };
        h.call(asked[0].clone());
        let hints = h.hints(request);
        let _ = update(
            &mut m,
            Msg::BrowserHints {
                generation,
                request,
                hints,
            },
        );
        // reading order: the one at (20, 3) is the second, `s`
        let clicked = press(&mut m, "s");
        assert_eq!(
            clicked[0],
            BrowserCall::Click {
                generation,
                request,
                element: 1,
            }
        );
        for call in clicked {
            h.call(call);
        }
        // the click is sent once the look-up is answered, behind the first
        // barrier and ahead of the second
        let _ = h.barrier(1);
        let log = h.barrier(2);
        let located = sent(&log, "Runtime.evaluate");
        assert_eq!(located.len(), 2, "{log:?}");
        assert_eq!(
            located[1]["params"]["contextId"], 77,
            "the world that holds it"
        );
        assert_eq!(located[1]["params"]["timeout"], 1000);
        assert_eq!(located[1]["params"]["expression"], crate::cdp::locate(1));
        assert_eq!(
            mouse_events(&log),
            [
                (
                    "mouseMoved".to_owned(),
                    10.0,
                    11.0,
                    "none".to_owned(),
                    0,
                    None
                ),
                (
                    "mousePressed".to_owned(),
                    10.0,
                    11.0,
                    "left".to_owned(),
                    1,
                    Some(1)
                ),
                (
                    "mouseReleased".to_owned(),
                    10.0,
                    11.0,
                    "left".to_owned(),
                    0,
                    Some(1)
                ),
            ],
            "moved, pressed and released at the centre of where it stands now"
        );
        let at = |method: &str| log.iter().rposition(|line| line["method"] == method);
        assert!(at("Runtime.evaluate") < at("Input.dispatchMouseEvent"));
        assert!(sent(&log, "Input.dispatchMouseEvent")
            .iter()
            .all(|line| line["sessionId"] == "S1"));
        h.close();
    }

    /// Each mouse event the fake received: its type, point, button,
    /// buttons held and click count.
    fn mouse_events(log: &[Value]) -> Vec<(String, f64, f64, String, u64, Option<u64>)> {
        sent(log, "Input.dispatchMouseEvent")
            .iter()
            .map(|line| {
                let p = &line["params"];
                (
                    p["type"].as_str().unwrap().to_owned(),
                    p["x"].as_f64().unwrap(),
                    p["y"].as_f64().unwrap(),
                    p["button"].as_str().unwrap().to_owned(),
                    p["buttons"].as_u64().unwrap(),
                    p["clickCount"].as_u64(),
                )
            })
            .collect()
    }

    /// A run in `mode` with hint request 1 answered.
    fn hinted(label: &str, mode: &str) -> Harness {
        let h = start(label, mode, false);
        h.page(START);
        h.call(BrowserCall::Hints {
            generation: GENERATION,
            request: 1,
        });
        assert!(h.hints(1).is_some());
        h
    }

    fn a_label_whose_element_is_gone_clicks_nothing_and_says_so() {
        let h = hinted("gone", "gone");
        h.call(BrowserCall::Click {
            generation: GENERATION,
            request: 1,
            element: 0,
        });
        h.gone();
        let log = h.barrier(1);
        assert_eq!(sent(&log, "Runtime.evaluate").len(), 2, "{log:?}");
        assert!(mouse_events(&log).is_empty(), "{log:?}");
        h.close();
    }

    fn a_click_after_hint_mode_ended_or_the_page_moved_on_clicks_nothing() {
        // hint mode ended
        let h = hinted("ended", "");
        h.call(BrowserCall::HintsEnded {
            generation: GENERATION,
        });
        h.call(BrowserCall::Click {
            generation: GENERATION,
            request: 1,
            element: 0,
        });
        h.gone();
        // a click for a request that is not the one held
        h.call(BrowserCall::Hints {
            generation: GENERATION,
            request: 2,
        });
        assert!(h.hints(2).is_some());
        h.call(BrowserCall::Click {
            generation: GENERATION,
            request: 1,
            element: 0,
        });
        h.gone();
        // the frame navigated
        h.call(BrowserCall::Hints {
            generation: GENERATION,
            request: 3,
        });
        assert!(h.hints(3).is_some());
        let _ = h.barrier(1);
        h.call(BrowserCall::Click {
            generation: GENERATION,
            request: 3,
            element: 0,
        });
        h.gone();
        let log = h.barrier(2);
        assert_eq!(
            sent(&log, "Runtime.evaluate").len(),
            3,
            "no look-up: {log:?}"
        );
        assert!(mouse_events(&log).is_empty(), "{log:?}");
        h.close();
    }

    fn presses_the_page_never_answers_leave_one_request_waiting() {
        let h = start("silent", "silent-eval", false);
        h.page(START);
        for request in 1..=40 {
            h.call(BrowserCall::Hints {
                generation: GENERATION,
                request,
            });
        }
        // every world reply has been read once the barrier page shows
        let log = h.barrier(1);
        assert_eq!(sent(&log, "Page.createIsolatedWorld").len(), 40);
        assert!(h.run.hint_waits() <= 1, "{}", h.run.hint_waits());
        h.call(BrowserCall::HintsEnded {
            generation: GENERATION,
        });
        let _ = h.barrier(2);
        assert_eq!(h.run.hint_waits(), 0);
        h.close();
    }

    fn hints_asked_before_the_page_has_a_frame_could_not_look() {
        // a page that never navigates has no main frame
        let h = start("early", "no-nav", false);
        h.call(BrowserCall::Hints {
            generation: GENERATION,
            request: 1,
        });
        assert_eq!(h.hints(1), None);
        h.close();
    }

    fn a_hostile_hint_answer_is_bounded_and_ends_nothing() {
        for (mode, want) in [
            ("hostile-many", Some(MAX_HINTS)),
            ("hostile-shapes", Some(2)),
            ("hostile-nonarray", None),
            ("hostile-string", None),
            ("hostile-range", None),
            ("eval-error", None),
            ("no-world", None),
            ("exception", None),
        ] {
            let h = start(mode, mode, false);
            h.page(START);
            h.call(BrowserCall::Hints {
                generation: GENERATION,
                request: 1,
            });
            let hints = h.hints(1);
            assert_eq!(hints.as_ref().map(Vec::len), want, "{mode}: {hints:?}");
            for HintTarget { rect, .. } in hints.iter().flatten() {
                assert!(
                    rect.width >= 1
                        && rect.height >= 1
                        && rect.x + rect.width <= PX.0
                        && rect.y + rect.height <= PX.1,
                    "{mode}: {rect:?} is off the page"
                );
            }
            // the run reads on: the page still answers
            let _ = h.barrier(1);
            h.close();
        }
    }

    /// The `prefers-color-scheme` values the fake was asked for, in order.
    fn schemes(log: &[Value]) -> Vec<String> {
        sent(log, "Emulation.setEmulatedMedia")
            .iter()
            .map(|line| {
                assert_eq!(line["sessionId"], "S1");
                let feature = &line["params"]["features"][0];
                assert_eq!(feature["name"], "prefers-color-scheme");
                feature["value"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    fn a_theme_asks_for_its_own_color_scheme_before_the_first_page(dark: bool, word: &str) {
        let run = RunAs {
            dark: Some(dark),
            ..RunAs::default()
        };
        let h = start_as(word, "", run);
        h.page(START);
        let log = h.log();
        assert_eq!(schemes(&log), [word], "{log:?}");
        let at = |method: &str| log.iter().position(|line| line["method"] == method);
        assert!(at("Target.attachToTarget") < at("Emulation.setEmulatedMedia"));
        assert!(at("Emulation.setEmulatedMedia") < at("Page.navigate"));
        h.close();
    }

    fn a_light_theme_asks_for_prefers_color_scheme_light() {
        a_theme_asks_for_its_own_color_scheme_before_the_first_page(false, "light");
    }

    fn a_dark_theme_asks_for_prefers_color_scheme_dark() {
        a_theme_asks_for_its_own_color_scheme_before_the_first_page(true, "dark");
    }

    fn a_theme_change_reaches_the_open_page_without_a_restart() {
        let h = start("scheme", "", false);
        h.page(START);
        assert!(
            schemes(&h.log()).is_empty(),
            "an unknown theme asks nothing"
        );
        h.call(BrowserCall::Scheme {
            generation: GENERATION,
            dark: true,
        });
        assert_eq!(schemes(&h.barrier(1)), ["dark"]);
        h.call(BrowserCall::Scheme {
            generation: GENERATION,
            dark: false,
        });
        let log = h.barrier(2);
        assert_eq!(schemes(&log), ["dark", "light"]);
        let started = log.iter().filter(|line| line.get("argv").is_some()).count();
        assert_eq!(started, 1, "the browser was started again");
        h.close();
    }

    /// The `Start` the tile sends for a page opened in a `width` by
    /// `height` terminal with no picture protocol and no reported cell.
    fn opened_on_a_plain_terminal(width: u16, height: u16) -> BrowserCall {
        use view_core::model::Model;
        use view_core::msg::Effect;
        use view_core::update::update;

        let mut m = Model::new();
        let _ = update(&mut m, Msg::Resized { width, height });
        update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "browser".to_owned(),
                verb: format!("open {START}"),
            },
        )
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Browser(call @ BrowserCall::Start { .. }) => Some(call),
            _ => None,
        })
        .unwrap()
    }

    /// Waits for the run to say the browser draws the page and for a frame
    /// of it, answering the frame's width and height.
    fn drawn(h: &Harness) -> (u32, u32) {
        let mut visible = false;
        let mut size = None;
        h.next("the page drawn", |msg| {
            match msg {
                Msg::BrowserVisible {
                    generation,
                    visible: v,
                } if *generation == h.generation => visible = *v,
                Msg::BrowserFrame { generation, frame } if *generation == h.generation => {
                    size = Some((frame.image.width, frame.image.height));
                }
                _ => {}
            }
            size.filter(|_| visible)
        })
    }

    /// Navigates to a barrier page and answers how many frames arrived
    /// before it showed.
    fn frames_before_barrier(h: &Harness, n: u32) -> usize {
        let barrier = format!("https://barrier.example/{n}");
        h.call(BrowserCall::Navigate {
            generation: h.generation,
            url: barrier.clone(),
        });
        let mut frames = 0;
        h.next("the barrier page", |msg| match msg {
            Msg::BrowserFrame { .. } => {
                frames += 1;
                None
            }
            Msg::BrowserPage { url, .. } if *url == barrier => Some(()),
            _ => None,
        });
        frames
    }

    fn a_terminal_without_pictures_shows_a_page_laid_out_at_a_real_size() {
        // the tile a 120 by 40 terminal opens draws two half-block pixels
        // a cell
        let BrowserCall::Start {
            generation,
            page,
            frame,
            cells,
            dark,
            fps,
            ..
        } = opened_on_a_plain_terminal(120, 40)
        else {
            unreachable!()
        };
        let (columns, rows) = (u32::from(cells.0), u32::from(cells.1));
        assert_eq!(frame, (columns, rows * 2), "half blocks");
        assert_eq!(page, (columns * 10, rows * 20), "ten by twenty a cell");
        let h = start_as(
            "plain",
            "",
            RunAs {
                generation,
                geometry: Geometry { page, frame, cells },
                dark,
                fps,
            },
        );
        let (width, height) = drawn(&h);
        assert!(width <= frame.0 && height <= frame.1, "{width} by {height}");
        let log = h.barrier(1);
        let window = format!("--window-size={},{}", page.0, page.1);
        assert!(h.argv().contains(&window), "{:?}", h.argv());
        let metrics = sent(&log, "Emulation.setDeviceMetricsOverride");
        assert_eq!(
            (
                &metrics[0]["params"]["width"],
                &metrics[0]["params"]["height"]
            ),
            (&page.0.into(), &page.1.into())
        );
        let screencast = sent(&log, "Page.startScreencast");
        assert_eq!(
            (
                &screencast[0]["params"]["maxWidth"],
                &screencast[0]["params"]["maxHeight"]
            ),
            (&frame.0.into(), &frame.1.into())
        );
        h.close();
    }

    fn a_page_the_browser_holds_hidden_is_reported_and_drawn_once_large_enough() {
        // a page laid out at the tile's half-block drawing pixels, which
        // is under the fake's visible side
        let small = Geometry {
            page: (80, 48),
            frame: (80, 48),
            cells: (80, 24),
        };
        let h = start_as(
            "hidden",
            "",
            RunAs {
                geometry: small,
                ..RunAs::default()
            },
        );
        h.next("the page reported hidden", |msg| match msg {
            Msg::BrowserVisible {
                visible: false,
                generation,
            } if *generation == GENERATION => Some(()),
            Msg::BrowserVisible { visible: true, .. } => panic!("a page under the floor was drawn"),
            _ => None,
        });
        assert_eq!(
            frames_before_barrier(&h, 1),
            0,
            "a hidden page sent a frame"
        );
        h.call(BrowserCall::Resize {
            generation: GENERATION,
            page: (800, 480),
            frame: (80, 48),
            cells: (80, 24),
            fps: None,
        });
        let _ = drawn(&h);
        h.close();
    }

    fn a_browser_slow_to_turn_on_page_events_still_reports_the_address_and_title() {
        let h = start("late-enable", "late-enable", false);
        h.page_titled(START, &format!("title of {START}"));
        h.close();
    }

    fn a_browser_that_reports_only_the_load_of_an_early_navigation_still_reports_the_address_and_title(
    ) {
        let h = start("late-enable-loads", "late-enable-loads", false);
        h.page_titled(START, &format!("title of {START}"));
        h.close();
    }

    fn an_address_asked_for_while_the_browser_turns_on_page_events_is_the_one_the_page_opens() {
        let h = start("late-enable-asked", "late-enable", false);
        let asked = "https://asked.example/page";
        h.call(BrowserCall::Navigate {
            generation: h.generation,
            url: asked.to_owned(),
        });
        h.page_titled(asked, &format!("title of {asked}"));
        let log = h.log();
        assert_eq!(navigates_to(&log, START), 0, "{log:?}");
        h.close();
    }

    fn the_title_becomes_the_pages_own_once_it_has_loaded() {
        let h = start("title", "late-host", false);
        let own = format!("title of {START}");
        h.page_titled(START, &own);
        let log = h.log();
        let at = |method: &str| log.iter().position(|line| line["method"] == method);
        assert!(
            at("Page.navigate") < at("Page.getNavigationHistory"),
            "{log:?}"
        );
        assert!(
            sent(&log, "Runtime.evaluate").is_empty(),
            "the title was read by running the page's script"
        );
        // the browser says the host again after the title arrived: the
        // tile keeps the page's own title
        let barrier = "https://barrier.example/1";
        h.call(BrowserCall::Navigate {
            generation: GENERATION,
            url: barrier.to_owned(),
        });
        let barrier_title = format!("title of {barrier}");
        let mut titles = Vec::new();
        h.next("the barrier page under its own title", |msg| match msg {
            Msg::BrowserPage { url, title, .. } if url == START => {
                titles.push(title.clone());
                None
            }
            Msg::BrowserPage { url, title, .. } if url == barrier && *title == barrier_title => {
                Some(())
            }
            _ => None,
        });
        assert!(
            titles.iter().all(|title| *title == own),
            "the host replaced the page's own title: {titles:?}"
        );
        h.close();
    }

    /// Waits for the title the fake says once it has sent everything a
    /// case needs read first.
    fn marked(h: &Harness) {
        h.next("the fake's mark", |msg| match msg {
            Msg::BrowserPage {
                generation, title, ..
            } if *generation == h.generation && title == "marked" => Some(()),
            _ => None,
        });
    }

    /// The `Page.navigate` commands among `log` that asked for `url`.
    fn navigates_to(log: &[Value], url: &str) -> usize {
        sent(log, "Page.navigate")
            .iter()
            .filter(|line| line["params"]["url"] == url)
            .count()
    }

    fn a_start_page_aborted_before_the_start_tab_loads_is_asked_again_once_it_has() {
        let h = start("abort-then-load", "abort-then-load", false);
        h.page(START);
        let log = h.log();
        assert_eq!(navigates_to(&log, START), 2, "{log:?}");
        let trace = h.run.trace();
        assert!(
            trace.iter().any(|line| line.ends_with(" net::ERR_ABORTED")),
            "the abort is missing from what a failed case prints: {trace:?}"
        );
        h.close();
    }

    fn a_start_page_aborted_after_the_start_tab_loaded_is_asked_again_at_once() {
        let h = start("load-then-abort", "load-then-abort", false);
        h.page(START);
        let log = h.log();
        assert_eq!(navigates_to(&log, START), 2, "{log:?}");
        h.close();
    }

    fn a_start_page_the_browser_keeps_aborting_is_asked_three_times_and_the_tile_stays() {
        let h = start("abort-start-nav", "abort-start-nav", false);
        marked(&h);
        let log = h.barrier(1);
        assert_eq!(navigates_to(&log, START), 3, "{log:?}");
        h.close();
    }

    fn a_start_page_that_loads_nothing_fails_otherwise_or_is_refused_is_not_asked_again() {
        for mode in ["download-start", "unresolved-start", "refuse-nav"] {
            let h = start(mode, mode, false);
            marked(&h);
            let log = h.barrier(1);
            assert_eq!(navigates_to(&log, START), 1, "{mode}: {log:?}");
            h.close();
        }
    }

    fn a_start_page_aborted_after_it_was_shown_is_not_asked_again() {
        let h = start("abort-after-commit", "abort-after-commit", false);
        h.page(START);
        let log = h.barrier(1);
        assert_eq!(navigates_to(&log, START), 1, "{log:?}");
        h.close();
    }

    fn a_start_page_the_persons_own_navigation_aborts_is_not_asked_again() {
        let h = start("person-first", "person-first", false);
        let _ = drawn(&h);
        let person = "https://person.example/";
        h.call(BrowserCall::Navigate {
            generation: GENERATION,
            url: person.to_owned(),
        });
        h.page(person);
        let log = h.barrier(1);
        assert_eq!(navigates_to(&log, START), 1, "{log:?}");
        let urls: Vec<_> = sent(&log, "Page.navigate")
            .iter()
            .map(|line| line["params"]["url"].clone())
            .collect();
        assert_eq!(
            urls,
            [START, person, "https://barrier.example/1"],
            "{log:?}"
        );
        h.close();
    }

    fn only_the_page_the_browser_opened_at_start_is_shown() {
        let h = start("targets", "", false);
        h.page(START);
        let log = h.barrier(1);
        assert!(
            sent(&log, "Target.createTarget").is_empty(),
            "a second page was opened: {log:?}"
        );
        let attached: Vec<&Value> = sent(&log, "Target.attachToTarget")
            .iter()
            .map(|line| &line["params"]["targetId"])
            .collect();
        assert_eq!(attached, ["T1"], "{log:?}");
        assert!(
            sent(&log, "Target.closeTarget").is_empty(),
            "a page no page of the tile's opened was closed: {log:?}"
        );
        h.close();
        // a tab the browser restored is reported first, and is not the
        // page it opened for the tile
        let h = start("restored", "restored", false);
        h.page(START);
        let log = h.barrier(1);
        let attached: Vec<&Value> = sent(&log, "Target.attachToTarget")
            .iter()
            .map(|line| &line["params"]["targetId"])
            .collect();
        assert_eq!(attached, ["T1"], "{log:?}");
        h.close();
        // a browser that opened no page at start is asked for one
        let h = start("no-start-page", "no-start-page", false);
        h.page(START);
        let log = h.log();
        assert_eq!(sent(&log, "Target.createTarget").len(), 1, "{log:?}");
        assert_eq!(sent(&log, "Target.attachToTarget").len(), 1, "{log:?}");
        h.close();
    }

    /// Set in CI to the runner's Chrome; else the first browser on `PATH`.
    #[cfg(target_os = "linux")]
    const CHROME: &str = "VIEW_BROWSER_TEST_CHROME";

    /// Set on a host that runs the real-browser case, where a skip would
    /// hide it never running.
    #[cfg(target_os = "linux")]
    const REQUIRE_CHROME: &str = "VIEW_BROWSER_TEST_REQUIRE_CHROME";

    /// The real browser this host runs, printing why there is none. Chrome
    /// refuses to sandbox itself as root and the tile never passes
    /// `--no-sandbox`, so root has none to run.
    #[cfg(target_os = "linux")]
    fn real_chrome() -> Option<PathBuf> {
        let found = std::env::var_os(CHROME).map(PathBuf::from).or_else(|| {
            let path = std::env::var_os("PATH")?;
            ["google-chrome", "chromium", "chromium-browser"]
                .iter()
                .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
                .find(|candidate| candidate.is_file())
        });
        let missing = if found.is_none() {
            format!(
                "no Chrome on this host ({CHROME} unset, none of google-chrome, \
                 chromium, chromium-browser on PATH)"
            )
        } else if rustix::process::geteuid().is_root() {
            "this test runs as root, where Chrome refuses to start its sandbox".to_owned()
        } else {
            return found;
        };
        assert!(
            std::env::var_os(REQUIRE_CHROME).is_none(),
            "{missing}, and {REQUIRE_CHROME} says this host runs it"
        );
        println!("skipped: {missing}");
        None
    }

    /// A run that is stopped and waited on when it goes out of scope, so a
    /// failed assertion leaves no real browser running behind the test.
    #[cfg(target_os = "linux")]
    struct Reaped(run::Run);

    #[cfg(target_os = "linux")]
    impl Drop for Reaped {
        fn drop(&mut self) {
            self.0.stop();
            let _ = self.0.wait_done(host_deadline(BUDGET));
        }
    }

    #[cfg(target_os = "linux")]
    fn a_real_chrome_draws_a_page_and_reports_its_title() {
        const TITLE: &str = "view-real-chrome";
        let Some(chrome) = real_chrome() else {
            return;
        };
        let dir = ScratchDir::new("browser-pipe-real").unwrap();
        let launch = Launch {
            binary: chrome,
            confinement: None,
            root: dir.path().to_path_buf(),
            persistent: false,
        };
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let sink: run::Sink = Box::new(move |msg| {
            let _ = tx.lock().unwrap().send(msg);
            true
        });
        let url = format!("data:text/html,<title>{TITLE}</title><h1>view</h1>");
        let run = Reaped(
            run::start(
                GENERATION,
                url,
                GEOMETRY,
                None,
                None,
                Box::new(move || Ok(launch)),
                sink,
            )
            .unwrap(),
        );
        let deadline = Instant::now() + host_deadline(Duration::from_secs(30));
        let (mut frame, mut titled) = (None, false);
        // what the browser said of the page, for the failure to name
        let mut pages = Vec::new();
        while frame.is_none() || !titled {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::BrowserFrame { frame: f, .. }) => frame = Some(f),
                Ok(Msg::BrowserPage { url, title, .. }) => {
                    titled |= title == TITLE;
                    pages.push((url, title));
                }
                Ok(Msg::BrowserEnded { reason, .. }) => panic!("the browser ended: {reason}"),
                Ok(_) => {}
                Err(err) => panic!(
                    "frame {:?}, titled {titled}, pages {pages:?}: {err:?}\nmessages: {:?}",
                    frame.is_some(),
                    run.0.trace()
                ),
            }
        }
        let frame = frame.unwrap();
        assert!(frame.image.width > 0 && frame.image.height > 0);
        run.0.stop();
        assert!(
            run.0.wait_done(host_deadline(BUDGET)),
            "the run did not end"
        );
    }

    /// Runs every case named on the command line, or every case, one at a
    /// time, the way libtest prints them.
    pub(crate) fn run_all() {
        let cases: &[(&str, fn())] = &[
            (
                "the_browser_starts_with_a_private_profile_and_no_port",
                the_browser_starts_with_a_private_profile_and_no_port,
            ),
            (
                "frames_are_acked_only_after_delivery",
                frames_are_acked_only_after_delivery,
            ),
            (
                "closing_the_tile_ends_the_child_and_removes_an_ephemeral_profile",
                closing_the_tile_ends_the_child_and_removes_an_ephemeral_profile,
            ),
            ("a_persistent_profile_is_kept", a_persistent_profile_is_kept),
            (
                "a_browser_that_ignores_the_close_is_ended_within_the_bound",
                a_browser_that_ignores_the_close_is_ended_within_the_bound,
            ),
            (
                "a_kept_profile_that_is_a_link_ends_the_tile",
                a_kept_profile_that_is_a_link_ends_the_tile,
            ),
            ("a_dead_browser_reports_ended", a_dead_browser_reports_ended),
            (
                "a_browser_that_ends_before_answering_says_so",
                a_browser_that_ends_before_answering_says_so,
            ),
            (
                "a_confined_browser_that_ends_before_answering_names_its_confinement",
                a_confined_browser_that_ends_before_answering_names_its_confinement,
            ),
            (
                "a_left_profile_no_view_holds_is_swept_at_start",
                a_left_profile_no_view_holds_is_swept_at_start,
            ),
            (
                "an_ephemeral_profile_is_never_one_already_there",
                an_ephemeral_profile_is_never_one_already_there,
            ),
            (
                "a_profile_path_that_is_not_utf8_reaches_the_browser_whole",
                a_profile_path_that_is_not_utf8_reaches_the_browser_whole,
            ),
            (
                "a_frame_replaced_before_delivery_is_acked_and_the_stream_goes_on",
                a_frame_replaced_before_delivery_is_acked_and_the_stream_goes_on,
            ),
            (
                "a_page_opened_from_the_tile_moves_the_tile_and_is_closed",
                a_page_opened_from_the_tile_moves_the_tile_and_is_closed,
            ),
            (
                "a_page_opened_with_no_opener_moves_the_tile_and_is_closed",
                a_page_opened_with_no_opener_moves_the_tile_and_is_closed,
            ),
            (
                "quitting_waits_for_a_kept_profile_to_be_saved",
                quitting_waits_for_a_kept_profile_to_be_saved,
            ),
            (
                "frames_are_offered_no_faster_than_the_tile_shows_them",
                frames_are_offered_no_faster_than_the_tile_shows_them,
            ),
            (
                "a_helper_holding_the_pipe_does_not_hold_up_the_close",
                a_helper_holding_the_pipe_does_not_hold_up_the_close,
            ),
            (
                "every_call_reaches_the_page_as_its_command",
                every_call_reaches_the_page_as_its_command,
            ),
            (
                "attach_turns_on_the_page_and_denies_downloads",
                attach_turns_on_the_page_and_denies_downloads,
            ),
            (
                "a_navigate_carries_only_an_admitted_address",
                a_navigate_carries_only_an_admitted_address,
            ),
            (
                "the_page_follows_navigations_and_titles",
                the_page_follows_navigations_and_titles,
            ),
            (
                "a_message_over_the_cap_ends_the_run",
                a_message_over_the_cap_ends_the_run,
            ),
            (
                "the_hint_script_runs_in_an_isolated_world",
                the_hint_script_runs_in_an_isolated_world,
            ),
            (
                "typing_a_label_clicks_its_centre",
                typing_a_label_clicks_its_centre,
            ),
            (
                "a_label_whose_element_is_gone_clicks_nothing_and_says_so",
                a_label_whose_element_is_gone_clicks_nothing_and_says_so,
            ),
            (
                "a_click_after_hint_mode_ended_or_the_page_moved_on_clicks_nothing",
                a_click_after_hint_mode_ended_or_the_page_moved_on_clicks_nothing,
            ),
            (
                "presses_the_page_never_answers_leave_one_request_waiting",
                presses_the_page_never_answers_leave_one_request_waiting,
            ),
            (
                "hints_asked_before_the_page_has_a_frame_could_not_look",
                hints_asked_before_the_page_has_a_frame_could_not_look,
            ),
            (
                "a_hostile_hint_answer_is_bounded_and_ends_nothing",
                a_hostile_hint_answer_is_bounded_and_ends_nothing,
            ),
            (
                "a_light_theme_asks_for_prefers_color_scheme_light",
                a_light_theme_asks_for_prefers_color_scheme_light,
            ),
            (
                "a_dark_theme_asks_for_prefers_color_scheme_dark",
                a_dark_theme_asks_for_prefers_color_scheme_dark,
            ),
            (
                "a_theme_change_reaches_the_open_page_without_a_restart",
                a_theme_change_reaches_the_open_page_without_a_restart,
            ),
            (
                "a_terminal_without_pictures_shows_a_page_laid_out_at_a_real_size",
                a_terminal_without_pictures_shows_a_page_laid_out_at_a_real_size,
            ),
            (
                "a_page_the_browser_holds_hidden_is_reported_and_drawn_once_large_enough",
                a_page_the_browser_holds_hidden_is_reported_and_drawn_once_large_enough,
            ),
            (
                "the_title_becomes_the_pages_own_once_it_has_loaded",
                the_title_becomes_the_pages_own_once_it_has_loaded,
            ),
            (
                "only_the_page_the_browser_opened_at_start_is_shown",
                only_the_page_the_browser_opened_at_start_is_shown,
            ),
            (
                "a_start_page_aborted_before_the_start_tab_loads_is_asked_again_once_it_has",
                a_start_page_aborted_before_the_start_tab_loads_is_asked_again_once_it_has,
            ),
            (
                "a_start_page_aborted_after_the_start_tab_loaded_is_asked_again_at_once",
                a_start_page_aborted_after_the_start_tab_loaded_is_asked_again_at_once,
            ),
            (
                "a_start_page_the_browser_keeps_aborting_is_asked_three_times_and_the_tile_stays",
                a_start_page_the_browser_keeps_aborting_is_asked_three_times_and_the_tile_stays,
            ),
            (
                "a_start_page_that_loads_nothing_fails_otherwise_or_is_refused_is_not_asked_again",
                a_start_page_that_loads_nothing_fails_otherwise_or_is_refused_is_not_asked_again,
            ),
            (
                "a_start_page_aborted_after_it_was_shown_is_not_asked_again",
                a_start_page_aborted_after_it_was_shown_is_not_asked_again,
            ),
            (
                "a_start_page_the_persons_own_navigation_aborts_is_not_asked_again",
                a_start_page_the_persons_own_navigation_aborts_is_not_asked_again,
            ),
            (
                "a_browser_slow_to_turn_on_page_events_still_reports_the_address_and_title",
                a_browser_slow_to_turn_on_page_events_still_reports_the_address_and_title,
            ),
            (
                "a_browser_that_reports_only_the_load_of_an_early_navigation_still_reports_the_address_and_title",
                a_browser_that_reports_only_the_load_of_an_early_navigation_still_reports_the_address_and_title,
            ),
            (
                "an_address_asked_for_while_the_browser_turns_on_page_events_is_the_one_the_page_opens",
                an_address_asked_for_while_the_browser_turns_on_page_events_is_the_one_the_page_opens,
            ),
            #[cfg(target_os = "linux")]
            (
                "a_real_chrome_draws_a_page_and_reports_its_title",
                a_real_chrome_draws_a_page_and_reports_its_title,
            ),
        ];
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|arg| arg == "--list") {
            for (name, _) in cases {
                println!("{name}: test");
            }
            return;
        }
        let exact = args.iter().any(|arg| arg == "--exact");
        let filters: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
        let chosen: Vec<_> = cases
            .iter()
            .filter(|(name, _)| {
                filters.is_empty()
                    || filters.iter().any(|f| {
                        if exact {
                            name == f
                        } else {
                            name.contains(f.as_str())
                        }
                    })
            })
            .collect();
        println!("\nrunning {} tests", chosen.len());
        let mut failed = Vec::new();
        for (name, case) in &chosen {
            let passed = std::panic::catch_unwind(case).is_ok();
            println!("test {name} ... {}", if passed { "ok" } else { "FAILED" });
            if !passed {
                failed.push(*name);
            }
        }
        let verdict = if failed.is_empty() { "ok" } else { "FAILED" };
        println!(
            "\ntest result: {verdict}. {} passed; {} failed; {} filtered out\n",
            chosen.len() - failed.len(),
            failed.len(),
            cases.len() - chosen.len()
        );
        if !failed.is_empty() {
            println!("failures: {failed:?}");
            std::process::exit(101);
        }
    }
}
