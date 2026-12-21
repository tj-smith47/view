//! `:detach`, `:restart` and `:connect` typed in a running view.
//!
//! Each test drives the view binary in a pty on a config that records its
//! engine at `VimEnter`, types the command, and reads the screen and the
//! servers' own answers over their sockets. Every process a server reports
//! is ended by pid when the test ends, while its command line still names
//! the socket it reported.
//!
//! Unix only: the engines answer on Unix sockets, and a process's command
//! line and state are read through `ps`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{channel_group_autocmds, pid_at, try_remote_expr, view_command, wait_until};
use view_oracle::PtySession;
use view_test_support::reap::Stray;
use view_test_support::{host_deadline, ScratchDir};

const COLS: u16 = 120;
const ROWS: u16 = 30;

/// The line the fixture writes at `VimEnter`, after it has recorded the
/// engine, so a screen showing it is a session whose record is complete.
const MARKER: &str = "LIFECYCLE MARKER";

/// The line the other server shows.
const OTHER: &str = "OTHER SERVER MARKER";

/// How long a launch, a reattach or an exit may take.
const BUDGET: Duration = Duration::from_secs(20);

/// How long view may take to exit once signalled: twice the engine's
/// `ADOPTED_QUIT_BOUND`, for the answer to `qa` and the exit after it, and
/// the terminal's restore.
const EXIT_BOUND: Duration = Duration::from_millis(1500);

/// The notice a `:connect` raises about view's own engine it left running.
const STOPS: &str = "The previous editor stops when this session exits.";

/// How long after a `:connect` its notice may still arrive: the wait on the
/// engine it left, with room to paint.
const NOTICE_WAIT: Duration = view_engine::process::DEFAULT_SHUTDOWN_TIMEOUT.saturating_mul(4);

/// One launch: its pty session, a guard on every server listening in its
/// runtime directory (a `:restart` starts one that is no child of the test),
/// its scratch home and its runtime directory.
struct Launch {
    session: PtySession,
    _servers: Stray,
    home: ScratchDir,
    _runtime: ScratchDir,
}

/// Ends every engine a test learned of, by pid, while its command line
/// still names the socket it reported.
#[derive(Default)]
struct Strays(Vec<Stray>);

impl Strays {
    fn watch(&mut self, pid: u32, address: &str) {
        self.0.push(Stray::new(pid, address));
    }
}

/// A server the test started, ended and reaped on drop.
struct Server {
    child: Child,
    sock: PathBuf,
    _dir: ScratchDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts a headless server listening at a scratch socket, showing
/// [`OTHER`], and waits until it answers there.
fn other_server(label: &str) -> Server {
    let dir = ScratchDir::for_sockets(label).unwrap();
    let sock = dir.path().join("other.sock");
    let child = Command::new("nvim")
        .args(["--headless", "--clean", "-n", "--listen"])
        .arg(&sock)
        .args(["-c", &format!("call setline(1, '{OTHER}')")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Server {
        child,
        sock,
        _dir: dir,
    };
    let address = server.sock.display().to_string();
    let deadline = Instant::now() + host_deadline(BUDGET);
    while try_remote_expr(&address, "getline(1)").as_deref() != Some(OTHER) {
        assert!(Instant::now() < deadline, "the other server never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    server
}

/// A config that records the engine at `VimEnter` and shows [`MARKER`].
/// The record appears whole through a rename, since the test reads it as
/// soon as the file exists.
fn init_lua(out: &Path) -> String {
    format!(
        r#"vim.api.nvim_create_autocmd("VimEnter", {{ once = true, callback = function()
  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "{MARKER}" }})
  vim.bo.modified = false
  vim.fn.writefile({{ vim.v.servername, tostring(vim.fn.getpid()) }}, "{out}.part")
  vim.fn.rename("{out}.part", "{out}")
end }})
"#,
        out = out.display()
    )
}

/// Starts the view binary with every root it writes under scratch
/// directories of its own, editing `files` under its home.
fn launch(label: &str, files: &[&str]) -> Launch {
    let home = ScratchDir::new(label).unwrap();
    let runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
    let init = home.join("init.lua");
    std::fs::write(&init, init_lua(&home.join("vimenter.txt"))).unwrap();
    let mut cmd = view_command(&home, &init);
    for file in files {
        cmd.arg(home.join(file));
    }
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    let servers = Stray::holding_dir(runtime.path());
    let session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    Launch {
        session,
        _servers: servers,
        home,
        _runtime: runtime,
    }
}

impl Launch {
    /// Waits for the fixture's `VimEnter` record and returns the engine's
    /// address and pid, watched by `strays`.
    fn engine(&mut self, strays: &mut Strays) -> (String, u32) {
        let record = self.home.join("vimenter.txt");
        assert!(
            wait_until(&mut self.session, BUDGET, |_| record.exists()),
            "the session never recorded its engine; screen:\n{}",
            self.session.screen()
        );
        let text = std::fs::read_to_string(&record).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let [servername, pid] = lines[..] else {
            panic!("the fixture's VimEnter record is malformed: {text:?}");
        };
        let pid = pid.parse().unwrap();
        strays.watch(pid, servername);
        let _ = self._servers.held();
        (servername.to_owned(), pid)
    }

    fn type_keys(&mut self, keys: &str) {
        self.session.send(keys.as_bytes()).unwrap();
    }

    fn shows(&mut self, text: &str) -> bool {
        self.shows_within(text, BUDGET)
    }

    fn shows_within(&mut self, text: &str, budget: Duration) -> bool {
        let text = text.to_owned();
        let shown = wait_until(&mut self.session, budget, |session| {
            session.screen().contains(&text)
        });
        // a screen view drew comes from an engine under the runtime
        // directory, so the guard's marker has a holder to match
        if shown {
            let _ = self._servers.held();
        }
        shown
    }

    /// Whether `text` leaves the screen and stays off it for
    /// [`NOTICE_WAIT`]: a toast stack being laid out again drops a line
    /// for a frame.
    fn hides(&mut self, text: &str) -> bool {
        let deadline = Instant::now() + host_deadline(BUDGET);
        while Instant::now() < deadline {
            let gone = wait_until(&mut self.session, BUDGET, |session| {
                !session.screen().contains(text)
            });
            if gone && !self.shows_within(text, NOTICE_WAIT) {
                return true;
            }
        }
        false
    }

    fn assert_shows(&mut self, text: &str) {
        assert!(
            self.shows(text),
            "the screen never showed {text:?}:\n{}",
            self.session.screen()
        );
    }

    /// Fails when an error message reaches the screen within a second.
    fn assert_no_error(&mut self) {
        let shown = wait_until(&mut self.session, Duration::from_secs(1), |session| {
            let screen = session.screen();
            screen.contains("Error") || screen.contains("E5108")
        });
        assert!(
            !shown,
            "an error reached the screen:\n{}",
            self.session.screen()
        );
    }

    /// Quits view with `:qa!` and waits for it to exit.
    fn quit(&mut self) {
        self.type_keys("\x1b:qa!\r");
        self.assert_exited();
    }

    /// Ends view with SIGTERM, which it answers by quitting as `:qa`
    /// would without asking the engine, and waits for it to exit.
    fn terminate(&mut self) {
        let pid = self.session.pid().unwrap();
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
        self.assert_exited();
    }

    fn assert_exited(&mut self) {
        assert!(
            self.session.wait_for_exit(host_deadline(BUDGET)).is_some(),
            "view did not exit; screen:\n{}",
            self.session.screen()
        );
    }
}

/// Whether `pid` is a process that has not exited: a zombie has exited.
fn running_process(pid: u32) -> bool {
    Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| {
            let stat = String::from_utf8_lossy(&out.stdout);
            !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
        })
}

/// Waits until `pid` has exited.
fn gone(pid: u32) -> bool {
    let deadline = Instant::now() + host_deadline(BUDGET);
    while running_process(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn typed_detach_reattaches_in_place_with_unsaved_text() {
    let mut strays = Strays::default();
    let mut view = launch("lifecycle-detach", &[]);
    let (address, pid) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    view.type_keys("ggIunsaved \x1b");
    view.assert_shows("unsaved LIFECYCLE");
    view.type_keys(":detach\r");
    view.assert_shows("This session is not detachable, so it stayed attached.");
    view.assert_shows("unsaved LIFECYCLE");
    assert_eq!(pid_at(&address), Some(pid), "the same engine runs");
    assert_eq!(
        try_remote_expr(&address, "&modified").as_deref(),
        Some("1"),
        "the text is still unsaved"
    );
    view.type_keys("ggIagain \x1b");
    view.assert_shows("again unsaved LIFECYCLE");
    view.quit();
    assert!(gone(pid), "the engine view started outlived it");
}

#[test]
fn typed_restart_leaves_one_engine_process() {
    let mut strays = Strays::default();
    let mut view = launch("lifecycle-restart", &[]);
    let (address, old) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    std::fs::remove_file(view.home.join("vimenter.txt")).unwrap();
    view.type_keys(":restart\r");
    // keys typed while the old engine's channel closes: one that reaches
    // it after its end of stream fails to write, and the restart goes on
    for _ in 0..60 {
        view.type_keys("ggIx\x1b");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (restarted, new) = view.engine(&mut strays);
    assert_eq!(
        restarted, address,
        "the restarted engine listens where the old one did"
    );
    assert_ne!(new, old);
    view.assert_shows(MARKER);
    assert!(gone(old), "the old engine is still running");
    assert_eq!(
        pid_at(&address),
        Some(new),
        "view is attached to the restarted engine"
    );
    view.type_keys("ggIrestarted \x1b");
    assert!(
        wait_until(&mut view.session, BUDGET, |session| {
            let screen = session.screen();
            screen
                .split("restarted ")
                .nth(1)
                .is_some_and(|after| after.trim_start_matches('x').starts_with("LIFECYCLE"))
        }),
        "the restarted engine never took the typed text:\n{}",
        view.session.screen()
    );
    view.assert_no_error();
    // a signal ends view with the engine still running, holding unsaved
    // text that refuses view's quit, which leaves the fuse to end it
    let signalled = Instant::now();
    view.terminate();
    let took = signalled.elapsed();
    assert!(
        took < host_deadline(EXIT_BOUND),
        "view took {took:?} to exit beside a server holding unsaved text"
    );
    assert!(gone(new), "the restarted engine outlived view");
}

/// Keys typed in the same write as `:restart` reach the restarted editor
/// whole, as typed: `hello` is inserted and nothing else changes.
#[test]
fn keys_typed_behind_a_restart_reach_the_restarted_editor_whole() {
    let mut strays = Strays::default();
    let mut view = launch("lifecycle-restart-typed", &[]);
    let (address, old) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    std::fs::remove_file(view.home.join("vimenter.txt")).unwrap();
    view.type_keys(":restart\rihello\x1b");
    let (restarted, new) = view.engine(&mut strays);
    assert_eq!(restarted, address);
    assert_ne!(new, old);
    let expected = format!("hello{MARKER}");
    let buffer = |address: &str| try_remote_expr(address, "join(getline(1, '$'), '|')");
    let reached = wait_until(&mut view.session, BUDGET, |_| {
        buffer(&address).as_deref() == Some(expected.as_str())
    });
    assert!(
        reached,
        "the restarted editor holds {:?}; screen:\n{}",
        buffer(&address),
        view.session.screen()
    );
    assert_eq!(
        try_remote_expr(&address, "mode()").as_deref(),
        Some("n"),
        "the <Esc> typed behind the text reached the restarted editor"
    );
    view.assert_no_error();
    view.terminate();
    assert!(gone(new), "the restarted engine outlived view");
}

/// `keys`, a restart that discards unsaved text, typed over unsaved text:
/// view shows the restarted engine, which runs where the old one did.
fn restart_discarding_unsaved_text(label: &str, keys: &str) {
    let mut strays = Strays::default();
    let mut view = launch(label, &[]);
    let (address, old) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    view.type_keys("ggIunsaved \x1b");
    view.assert_shows("unsaved LIFECYCLE");
    std::fs::remove_file(view.home.join("vimenter.txt")).unwrap();
    view.type_keys(keys);
    let (restarted, new) = view.engine(&mut strays);
    assert_eq!(
        restarted, address,
        "the restarted engine listens where the old one did"
    );
    assert_ne!(new, old);
    assert!(
        wait_until(&mut view.session, BUDGET, |session| {
            let screen = session.screen();
            screen.contains(MARKER) && !screen.contains("unsaved LIFECYCLE")
        }),
        "view never showed the restarted engine:\n{}",
        view.session.screen()
    );
    assert_eq!(
        pid_at(&address),
        Some(new),
        "view is attached to the restarted engine"
    );
    view.type_keys("ggIrestarted \x1b");
    view.assert_shows("restarted LIFECYCLE");
    view.quit();
    assert!(gone(new), "the restarted engine outlived view");
}

#[test]
fn a_restart_with_a_quit_bang_discards_unsaved_text_and_restarts() {
    restart_discarding_unsaved_text("lifecycle-restart-qall", ":restart +qall!\r");
}

#[test]
fn a_counted_zr_discards_unsaved_text_and_restarts() {
    restart_discarding_unsaved_text("lifecycle-restart-zr", "1ZR");
}

#[test]
fn typed_connect_switches_to_the_other_server() {
    let mut strays = Strays::default();
    let other = other_server("lifecycle-connect-other");
    let mut view = launch("lifecycle-connect", &[]);
    let (address, pid) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    view.type_keys("ggIkept \x1b");
    view.assert_shows("kept LIFECYCLE");
    view.type_keys(&format!(":connect {}\r", other.sock.display()));
    view.assert_shows(OTHER);
    view.assert_shows(STOPS);
    assert!(
        running_process(pid),
        "a :connect leaves the old engine running"
    );
    assert!(view.hides(STOPS), "the notice never expired");
    view.type_keys(&format!(":connect {address}\r"));
    view.assert_shows("kept LIFECYCLE");
    assert_eq!(pid_at(&address), Some(pid), "back on the first engine");
    assert!(
        !view.shows_within(STOPS, NOTICE_WAIT),
        "leaving a server view connected to raised a notice"
    );
    view.type_keys(&format!(":connect {}\r", other.sock.display()));
    view.assert_shows(OTHER);
    // the first engine is view's own again, so leaving it says so
    view.assert_shows(STOPS);
    view.terminate();
    view.assert_exited();
    assert!(gone(pid), "the engine view started outlived it");
    assert_eq!(
        try_remote_expr(&other.sock.display().to_string(), "getline(1)").as_deref(),
        Some(OTHER),
        "a server view connected to is still running"
    );
}

/// A quit typed on the server a `:connect` reached from a default session
/// ends view, and view ends the engine it started and left, which has no
/// session to return to: nothing of it is left running.
#[test]
fn a_quit_on_a_connected_server_ends_the_engine_view_left() {
    for (label, quit) in [
        ("lifecycle-guest-q", ":q\r"),
        ("lifecycle-guest-qa", ":qa!\r"),
    ] {
        let mut strays = Strays::default();
        let other = other_server(&format!("{label}-other"));
        let mut view = launch(label, &[]);
        let (_, pid) = view.engine(&mut strays);
        view.assert_shows(MARKER);
        view.type_keys("ggIleft \x1b");
        view.assert_shows("left LIFECYCLE");
        view.type_keys(&format!(":connect {}\r", other.sock.display()));
        view.assert_shows(OTHER);
        view.type_keys(&format!(":set nomodified\r{quit}"));
        view.assert_exited();
        assert!(gone(pid), "{quit:?} left the engine view started running");
    }
}

/// Whether the notice whose first line holds `opening` names `name` on
/// that line or the three under it, at or right of the column the notice
/// starts at.
fn notice_names(screen: &str, opening: &str, name: &str) -> bool {
    let rows: Vec<Vec<char>> = screen.lines().map(|row| row.chars().collect()).collect();
    let first: Vec<char> = opening.chars().collect();
    let at = |row: &[char], word: &[char]| row.windows(word.len()).position(|w| w == word);
    let Some((top, column)) = rows
        .iter()
        .enumerate()
        .find_map(|(i, row)| Some((i, at(row, &first)?)))
    else {
        return false;
    };
    let name: Vec<char> = name.chars().collect();
    rows.iter()
        .skip(top)
        .take(4)
        .any(|row| row.get(column..).and_then(|tail| at(tail, &name)).is_some())
}

#[test]
fn connect_bang_notice_names_the_unsaved_buffers() {
    let mut strays = Strays::default();
    let other = other_server("lifecycle-bang-other");
    let mut view = launch("lifecycle-bang", &["notes.txt"]);
    let (_, pid) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    view.type_keys("ggIlost \x1b");
    view.assert_shows("lost LIFECYCLE");
    view.type_keys(&format!(":connect! {}\r", other.sock.display()));
    view.assert_shows(OTHER);
    // the toast wraps the notice, so the file is looked for on the rows
    // under its first line, from the column that line starts at
    let opening = "The previous editor quit and discarded";
    view.assert_shows(opening);
    assert!(
        wait_until(&mut view.session, BUDGET, |session| {
            notice_names(&session.screen(), opening, "notes.txt")
        }),
        "the notice never named notes.txt:\n{}",
        view.session.screen()
    );
    assert!(gone(pid), "a :connect! ends the old engine");
    view.terminate();
}

#[test]
fn a_connect_nothing_answers_leaves_the_server_view_is_on_running() {
    let mut strays = Strays::default();
    let other = other_server("lifecycle-spare-other");
    let address = other.sock.display().to_string();
    let other_pid = pid_at(&address).unwrap();
    let mut view = launch("lifecycle-spare", &[]);
    view.engine(&mut strays);
    view.assert_shows(MARKER);
    view.type_keys(&format!(":connect {address}\r"));
    view.assert_shows(OTHER);
    view.type_keys(":connect /nonexistent.sock\r");
    view.assert_shows("/nonexistent.sock");
    assert!(
        view.hides("/nonexistent.sock"),
        "the notice about the failed connect never expired"
    );
    assert_eq!(
        pid_at(&address),
        Some(other_pid),
        "the server view was on still serves"
    );
    view.type_keys("ggIstill \x1b");
    view.assert_shows("still OTHER");
    view.terminate();
}

#[test]
fn a_connect_nothing_answers_returns_to_the_engine_with_its_text() {
    let mut strays = Strays::default();
    let mut view = launch("lifecycle-unanswered", &[]);
    let (address, pid) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    view.type_keys("ggIfresh \x1b");
    view.assert_shows("fresh LIFECYCLE");
    view.type_keys(":connect /nonexistent.sock\r");
    view.assert_shows("No editor answered at /nonexistent.sock");
    view.assert_shows("fresh LIFECYCLE");
    assert_eq!(pid_at(&address), Some(pid), "the same engine runs");
    assert_eq!(
        try_remote_expr(&address, "&modified").as_deref(),
        Some("1"),
        "the text is still unsaved"
    );
    view.type_keys("ggIagain \x1b");
    view.assert_shows("again fresh LIFECYCLE");
    view.quit();
    assert!(gone(pid), "the engine view started outlived it");
}

/// The swap files nvim keeps under `home`'s state directory for `name`.
fn swap_files(home: &ScratchDir, name: &str) -> Vec<String> {
    let dir = home.join("state").join("nvim").join("swap");
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .filter(|file| file.contains(name))
                .collect()
        })
        .unwrap_or_default()
}

/// Leaves view's own editor behind a `:connect`, with or without unsaved
/// text in `a.md`, which another client then `saved` or not, exits view,
/// and returns what the terminal shows after and the swap files left for
/// `a.md`.
fn exit_after_leaving_the_editor(label: &str, unsaved: bool, saved: bool) -> (String, Vec<String>) {
    let mut strays = Strays::default();
    let other = other_server(&format!("{label}-other"));
    let mut view = launch(label, &["a.md"]);
    let (address, pid) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    assert_eq!(
        swap_files(&view.home, "a.md").len(),
        1,
        "the editor keeps a swap file"
    );
    if unsaved {
        view.type_keys("ggIleft \x1b");
        view.assert_shows("left LIFECYCLE");
    }
    view.type_keys(&format!(":connect {}\r", other.sock.display()));
    view.assert_shows(OTHER);
    view.assert_shows(STOPS);
    if saved {
        // an expression may not write a file, so the write is scheduled
        let _ = try_remote_expr(
            &address,
            "luaeval('vim.schedule(function() vim.cmd.write() end)')",
        );
        let deadline = Instant::now() + host_deadline(BUDGET);
        while try_remote_expr(&address, "&modified").as_deref() != Some("0") {
            assert!(
                Instant::now() < deadline,
                "the left editor never wrote a.md"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    view.terminate();
    assert!(gone(pid), "the editor view left outlived it");
    let screen = view.session.screen();
    let swaps = swap_files(&view.home, "a.md");
    (screen, swaps)
}

#[test]
fn exit_stops_the_editor_a_connect_left_and_names_its_unsaved_text() {
    let (screen, swaps) = exit_after_leaving_the_editor("lifecycle-left-unsaved", true, false);
    assert!(
        screen.contains("view: the editor this session left at"),
        "nothing said the editor was stopped:\n{screen}"
    );
    assert!(
        screen.contains("unsaved text is in swap files:") && screen.contains("a.md"),
        "the line names no swap file:\n{screen}"
    );
    assert_eq!(swaps.len(), 1, "the unsaved text's swap file is kept");
}

#[test]
fn exit_reports_nothing_for_a_left_editor_saved_since() {
    let (screen, swaps) = exit_after_leaving_the_editor("lifecycle-left-saved", true, true);
    assert!(
        !screen.contains("view: the editor this session left at"),
        "an editor whose text was saved was reported stopped:\n{screen}"
    );
    assert_eq!(
        swaps,
        Vec::<String>::new(),
        "the saved editor's swap file is left behind"
    );
}

#[test]
fn exit_quits_a_clean_editor_a_connect_left() {
    let (screen, swaps) = exit_after_leaving_the_editor("lifecycle-left-clean", false, false);
    assert!(
        !screen.contains("view: the editor this session left at"),
        "a clean editor's quit was reported:\n{screen}"
    );
    assert_eq!(
        swaps,
        Vec::<String>::new(),
        "the clean editor's swap file is left behind"
    );
}

/// Attaches a UI to the server at `sock` and detaches it.
fn pass_another_ui(sock: &Path) {
    let stream = std::os::unix::net::UnixStream::connect(sock).unwrap();
    let (handle, _rx) = view_engine::EngineHandle::start(stream.try_clone().unwrap(), stream);
    handle
        .ui_attach(COLS, ROWS, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    handle.request("nvim_ui_detach", Vec::new()).unwrap();
}

#[test]
fn a_server_view_leaves_keeps_nothing_view_installed() {
    let mut strays = Strays::default();
    let other = other_server("lifecycle-clean-other");
    let address = other.sock.display().to_string();
    let mine = ":echo 'mine'<CR>";
    assert_eq!(
        try_remote_expr(&address, &format!("execute(\"nnoremap \\\\ff {mine}\")")).as_deref(),
        Some(""),
        "the other server took the mapping"
    );
    let mut view = launch("lifecycle-clean", &[]);
    view.engine(&mut strays);
    view.assert_shows(MARKER);
    view.type_keys(&format!(":connect {address}\r"));
    view.assert_shows(OTHER);
    let deadline = Instant::now() + host_deadline(BUDGET);
    while try_remote_expr(&address, "maparg('\\ff', 'n')").as_deref() == Some(mine) {
        assert!(
            Instant::now() < deadline,
            "view never took \\ff on the other server"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        try_remote_expr(&address, "exists('g:view')").as_deref(),
        Some("1")
    );
    pass_another_ui(&other.sock);
    assert_ne!(
        try_remote_expr(&address, "maparg('\\ff', 'n')").as_deref(),
        Some(mine),
        "another UI leaving undid what view installed"
    );
    view.terminate();
    assert_eq!(
        try_remote_expr(&address, "maparg('\\ff', 'n')").as_deref(),
        Some(mine),
        "the key view took maps to what it mapped to before"
    );
    assert_eq!(
        try_remote_expr(&address, "exists('g:view')").as_deref(),
        Some("0"),
        "g:view outlived view's channel"
    );
    for group in [
        "view_bridge_",
        "view_window_status_",
        "view_buffers_",
        "view_colon_map_",
        "view_channel_leave_",
    ] {
        assert_eq!(
            channel_group_autocmds(&address, group).as_deref(),
            Some("0"),
            "the {group} group outlived view's channel"
        );
    }
}

/// Waits until the server at `address` maps `\ff` to the single
/// notification a spawned default session's key sends, and returns it.
fn baked_key(address: &str) -> String {
    let deadline = Instant::now() + host_deadline(BUDGET);
    loop {
        let rhs = try_remote_expr(address, "maparg('\\ff', 'n')").unwrap_or_default();
        if rhs.starts_with("<Cmd>call rpcnotify(") {
            return rhs;
        }
        assert!(
            Instant::now() < deadline,
            "\\ff never mapped to the single notification: {rhs:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A view alone on its server maps its keys as a spawned default session
/// does, after a `:restart` and after a `:connect`.
#[test]
fn a_view_alone_keeps_the_single_notification_key_after_restart_and_connect() {
    let mut strays = Strays::default();
    let other = other_server("lifecycle-form-other");
    let mut view = launch("lifecycle-form", &[]);
    let (address, old) = view.engine(&mut strays);
    view.assert_shows(MARKER);
    let spawned = baked_key(&address);
    view.type_keys(":restart\r");
    let deadline = Instant::now() + host_deadline(BUDGET);
    while pid_at(&address).is_none_or(|pid| pid == old) {
        assert!(Instant::now() < deadline, "the restart never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    view.engine(&mut strays);
    view.assert_shows(MARKER);
    let restarted = baked_key(&address);
    assert!(restarted.ends_with("'view_invoke', 'picker', 'files')<CR>"));
    assert_eq!(
        spawned.split_once(", ").map(|(_, rest)| rest),
        restarted.split_once(", ").map(|(_, rest)| rest),
        "the restarted key sends a different notification"
    );
    let other_address = other.sock.display().to_string();
    view.type_keys(&format!(":connect {other_address}\r"));
    view.assert_shows(OTHER);
    let _ = baked_key(&other_address);
    view.terminate();
}
