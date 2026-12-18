//! `:restart`, `:detach` and `:connect` typed in a running view on Windows,
//! and the terminal's focus reports reaching the engine there.
//!
//! View cannot attach to a running editor there, so each of these restarts
//! the engine. Each test drives the view binary on a ConPTY with a config
//! that records its engine at `VimEnter`, types the command, and asks the
//! editors what they are at their named pipes.
//!
//! A process belongs to a test by pid only: the view it spawned and that
//! view's children, the editors whose command line names the test's own
//! scratch home, and the server it started. Other tests on the same host
//! run `nvim.exe` at the same time.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{pid_at, try_remote_expr, view_command, wait_until};
use view_core::native::supervision::{
    CONNECT_UNAVAILABLE_NOTICE, DETACH_UNAVAILABLE_NOTICE, RESTARTED_SERVER_LEFT_NOTICE,
};
use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

const COLS: u16 = 120;
const ROWS: u16 = 30;

/// The line the fixture writes at `VimEnter`, after it has recorded the
/// engine.
const MARKER: &str = "LIFECYCLE MARKER";

/// The line the other server shows.
const OTHER: &str = "OTHER SERVER MARKER";

/// How long a launch or a restart may take.
const BUDGET: Duration = Duration::from_secs(20);

/// How long after the restarted engine has recorded itself the editors
/// it replaced may take to be gone: the restart waits for the stop, so
/// this is the exit of processes already told to end.
const SETTLE: Duration = view_engine::process::DEFAULT_SHUTDOWN_TIMEOUT.saturating_mul(4);

/// How long a notice is watched for a second copy of itself.
const NOTICE_WAIT: Duration = view_engine::process::DEFAULT_SHUTDOWN_TIMEOUT.saturating_mul(4);

/// How much of view's output a launch keeps.
const RAW_LIMIT: usize = 8 * 1024 * 1024;

/// Words an `nvim --server ... --remote-expr` client shows on a console it
/// shares with view when the server it asked to quit goes away. Words and
/// no phrases: ConPTY writes a run of spaces as a cursor move.
const STOP_CLIENT_TEXT: [&str; 2] = ["Lua:", "traceback"];

/// The notices a restart can raise.
const NOTICES: [&str; 3] = [
    DETACH_UNAVAILABLE_NOTICE,
    CONNECT_UNAVAILABLE_NOTICE,
    RESTARTED_SERVER_LEFT_NOTICE,
];

/// One process in a Toolhelp snapshot.
struct Process {
    pid: u32,
    parent: u32,
    name: String,
}

/// Every process running, through a Toolhelp snapshot.
fn processes() -> Vec<Process> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut found = Vec::new();
    // SAFETY: the snapshot handle is checked before use and closed once;
    // `entry` is a plain struct with its size set, as the walk requires, and
    // outlives every call that writes it.
    #[allow(unsafe_code)]
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        assert!(
            snapshot != INVALID_HANDLE_VALUE,
            "no process snapshot could be taken"
        );
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).unwrap();
        let mut more = Process32FirstW(snapshot, &raw mut entry) != 0;
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            found.push(Process {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                name: String::from_utf16_lossy(&entry.szExeFile[..len]),
            });
            more = Process32NextW(snapshot, &raw mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    found
}

/// The pids of the `nvim.exe` processes `parent` started.
fn editor_children(parent: u32) -> Vec<u32> {
    let mut editors: Vec<u32> = processes()
        .into_iter()
        .filter(|p| p.parent == parent && p.name.eq_ignore_ascii_case("nvim.exe"))
        .map(|p| p.pid)
        .collect();
    editors.sort_unstable();
    editors
}

/// The pids of the running `nvim.exe` processes whose command line names a
/// path under `home`. Every editor a launch's view starts reads its config from there,
/// and so does the server a `:restart` makes the old one start, whose
/// parent has exited by then and which listens on a pipe of its own.
fn editors_reading(home: &std::path::Path) -> Vec<u32> {
    // the trailing separator keeps a sibling whose name extends `home`'s out
    let mut home = home.display().to_string().replace('\'', "''");
    if !home.ends_with(std::path::MAIN_SEPARATOR) {
        home.push(std::path::MAIN_SEPARATOR);
    }
    let query = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='nvim.exe'\" | \
         Where-Object {{ $_.CommandLine -and $_.CommandLine.Contains('{home}') }} | \
         ForEach-Object {{ $_.ProcessId }}"
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &query])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "the process query failed: {out:?}");
    let mut editors: Vec<u32> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect();
    editors.sort_unstable();
    editors
}

/// Ends `pid` with `taskkill`.
fn end_pid(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Waits until `pid` has exited.
fn gone(pid: u32, budget: Duration) -> bool {
    let deadline = Instant::now() + host_deadline(budget);
    while view_proc::pid_running(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Waits until `expr` evaluates to `want` in the editor at `address`.
fn evaluates(address: &str, expr: &str, want: i64) -> bool {
    let deadline = Instant::now() + host_deadline(BUDGET);
    loop {
        if try_remote_expr(address, expr).and_then(|v| v.parse().ok()) == Some(want) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Ends every editor a test learned of, by pid, while its command line
/// still names the scratch home of the launch it was learned from.
#[derive(Default)]
struct Strays(Vec<(u32, std::path::PathBuf)>);

impl Strays {
    fn watch(&mut self, pid: u32, home: &std::path::Path) {
        if !self.0.iter().any(|(seen, _)| *seen == pid) {
            self.0.push((pid, home.to_path_buf()));
        }
    }
}

impl Drop for Strays {
    fn drop(&mut self) {
        for (pid, home) in &self.0 {
            if editors_reading(home).contains(pid) {
                end_pid(*pid);
            }
        }
    }
}

/// A server the test started, ended and reaped on drop.
struct Server {
    child: Child,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts a headless server on a pipe of its own, showing [`OTHER`], and
/// waits until it answers there.
fn other_server(label: &str) -> Server {
    let address = format!(r"\\.\pipe\view-test-{label}-{}", std::process::id());
    let child = Command::new("nvim")
        .args(["--headless", "--clean", "-n", "--listen", &address])
        .args(["-c", &format!("call setline(1, '{OTHER}')")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Server { child, address };
    let deadline = Instant::now() + host_deadline(BUDGET);
    while try_remote_expr(&server.address, "getline(1)").as_deref() != Some(OTHER) {
        assert!(Instant::now() < deadline, "the other server never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    server
}

/// An engine as its `VimEnter` record names it.
#[derive(Clone, Debug)]
struct Engine {
    address: String,
    pid: u32,
}

/// One launch: its scratch home and its pty session.
struct Launch {
    home: ScratchDir,
    session: PtySession,
    pid: u32,
}

impl Drop for Launch {
    /// Ends the editors reading this launch's config before the session
    /// ends view itself.
    fn drop(&mut self) {
        for pid in editors_reading(self.home.path()) {
            end_pid(pid);
        }
    }
}

/// A config that records the engine at `VimEnter` and shows [`MARKER`].
/// The record appears whole through a rename, since the test reads it as
/// soon as the file exists.
fn init_lua(out: &std::path::Path) -> String {
    format!(
        r#"vim.api.nvim_create_autocmd("VimEnter", {{ once = true, callback = function()
  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "{MARKER}" }})
  vim.bo.modified = false
  vim.fn.writefile({{ vim.v.servername, tostring(vim.fn.getpid()) }}, [[{out}.part]])
  vim.fn.rename([[{out}.part]], [[{out}]])
end }})
"#,
        out = out.display()
    )
}

/// Starts the view binary with every root it writes under a scratch home.
fn launch(label: &str) -> Launch {
    launch_with(label, |_| String::new())
}

/// [`launch`] with the Lua `more` writes for the scratch home appended to
/// the config.
fn launch_with(label: &str, more: impl FnOnce(&std::path::Path) -> String) -> Launch {
    let home = ScratchDir::new(label).unwrap();
    let init = home.join("init.lua");
    let lua = init_lua(&home.join("vimenter.txt")) + &more(home.path());
    std::fs::write(&init, lua).unwrap();
    let mut session = PtySession::spawn_configured(view_command(&home, &init), COLS, ROWS).unwrap();
    session.record_raw_output_up_to(RAW_LIMIT);
    let pid = session.pid().unwrap();
    Launch { home, session, pid }
}

impl Launch {
    /// Waits for the first engine's `VimEnter` record and its screen.
    fn launched(&mut self, strays: &mut Strays) -> Engine {
        let engine = self.engine(strays);
        self.assert_shows(MARKER);
        engine
    }

    /// Waits for the fixture's `VimEnter` record, watched by `strays`.
    fn engine(&mut self, strays: &mut Strays) -> Engine {
        let record = self.home.join("vimenter.txt");
        assert!(
            wait_until(&mut self.session, BUDGET, |_| record.exists()),
            "the session never recorded its engine; screen:\n{}",
            self.session.screen()
        );
        let text = std::fs::read_to_string(&record).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let [address, pid] = lines[..] else {
            panic!("the fixture's VimEnter record is malformed: {text:?}");
        };
        let engine = Engine {
            address: address.to_owned(),
            pid: pid.parse().unwrap(),
        };
        strays.watch(engine.pid, self.home.path());
        engine
    }

    fn type_keys(&mut self, keys: &str) {
        self.session.send(keys.as_bytes()).unwrap();
    }

    fn assert_shows(&mut self, text: &str) {
        let text_owned = text.to_owned();
        assert!(
            wait_until(&mut self.session, BUDGET, |session| {
                session.screen().contains(&text_owned)
            }),
            "the screen never showed {text:?}:\n{}",
            self.session.screen()
        );
    }

    /// Types `typed` on `before` and returns the engine view restarted on,
    /// after asserting that it is a fresh one, that view stayed up and
    /// painted it, and that the only notice raised is `notice`, once.
    fn leave(
        &mut self,
        strays: &mut Strays,
        before: &Engine,
        typed: &str,
        notice: Option<&str>,
    ) -> Engine {
        self.type_keys(":let g:view_before = 1\r");
        assert!(
            evaluates(&before.address, "get(g:, 'view_before', 0)", 1),
            "the marker never reached the engine before {typed:?}"
        );
        std::fs::remove_file(self.home.join("vimenter.txt")).unwrap();
        let since = self.session.raw_output().len();
        self.type_keys(&format!(":{typed}\r"));
        let after = self.engine(strays);
        self.assert_no_stop_client_output(since);
        self.assert_shows(MARKER);
        self.assert_notices(notice);
        assert_ne!(after.pid, before.pid, "{typed:?} left the same engine");
        assert!(
            view_proc::pid_running(self.pid),
            "view exited after {typed:?}"
        );
        assert_eq!(
            try_remote_expr(&after.address, "exists('g:view_before')").as_deref(),
            Some("0"),
            "the engine after {typed:?} still carries the marker set before it"
        );
        after
    }

    /// Asserts that `after` is the one editor left of this launch, that it
    /// is the only one view runs, and that a typed command and typed text
    /// reach it. Any other editor found is handed to `strays`.
    fn assert_alone_on(&mut self, strays: &mut Strays, after: &Engine, before: &Engine) {
        assert!(
            gone(before.pid, SETTLE),
            "the engine before the restart is still running"
        );
        let deadline = Instant::now() + host_deadline(SETTLE);
        let mut editors = editors_reading(self.home.path());
        while editors != [after.pid] && Instant::now() < deadline {
            editors = editors_reading(self.home.path());
        }
        for &pid in &editors {
            strays.watch(pid, self.home.path());
        }
        assert_eq!(
            editors,
            [after.pid],
            "the editors reading this launch's config are not the restarted engine alone"
        );
        assert_eq!(
            editor_children(self.pid),
            [after.pid],
            "view runs an editor beside its engine"
        );
        self.type_keys(":let g:view_after = 7\r");
        assert!(
            evaluates(&after.address, "get(g:, 'view_after', 0)", 7),
            "a command typed after the restart never reached the engine"
        );
        self.type_keys("ggIafter \x1b");
        self.assert_shows("after LIFECYCLE");
        // `:restart` refuses a modified buffer, as `:qall` does
        self.type_keys(":set nomodified\r");
    }

    /// Asserts that `expected` shows and that, over [`NOTICE_WAIT`], no
    /// second copy of it and no other notice a restart raises shows. A
    /// notice is matched by its first words, which fit a toast's first line.
    fn assert_notices(&mut self, expected: Option<&str>) {
        let opening = |notice: &str| notice.split(' ').take(4).collect::<Vec<_>>().join(" ");
        if let Some(expected) = expected {
            self.assert_shows(&opening(expected));
        }
        let deadline = Instant::now() + host_deadline(NOTICE_WAIT);
        while Instant::now() < deadline {
            let screen = self.session.screen();
            for notice in NOTICES {
                let copies = screen.matches(&opening(notice)).count();
                let allowed = usize::from(expected == Some(notice));
                assert!(
                    copies <= allowed,
                    "{notice:?} showed {copies} times:\n{screen}"
                );
            }
            let mut first = true;
            let _ = self
                .session
                .wait_for_screen(Duration::from_millis(50), |_| !std::mem::take(&mut first));
        }
    }

    /// Asserts that nothing a stop client shows reached view's terminal
    /// after the first `since` bytes.
    fn assert_no_stop_client_output(&mut self, since: usize) {
        let raw = String::from_utf8_lossy(&self.session.raw_output()[since..]).into_owned();
        for word in STOP_CLIENT_TEXT {
            assert!(
                !raw.contains(word),
                "view's terminal carries {word:?}, which a remote client showed:\n{raw}"
            );
        }
    }

    /// Types `:restart` on `before` and asserts the restart left one
    /// editor: the server the old engine started is gone with it.
    fn restart(&mut self, strays: &mut Strays, before: &Engine) -> Engine {
        let after = self.leave(strays, before, "restart", None);
        self.assert_alone_on(strays, &after, before);
        after
    }
}

#[test]
fn typed_restart_leaves_one_editor_and_stops_the_server_it_started() {
    let mut strays = Strays::default();
    let mut view = launch("lifecycle-win-restart");
    let first = view.launched(&mut strays);
    view.restart(&mut strays, &first);
}

#[test]
fn typed_restart_twice_still_leaves_one_editor() {
    let mut strays = Strays::default();
    let mut view = launch("lifecycle-win-restart-twice");
    let first = view.launched(&mut strays);
    let second = view.restart(&mut strays, &first);
    view.restart(&mut strays, &second);
}

#[test]
fn typed_detach_restarts_the_engine_with_one_notice() {
    let mut strays = Strays::default();
    let mut view = launch("lifecycle-win-detach");
    let first = view.launched(&mut strays);
    let after = view.leave(
        &mut strays,
        &first,
        "detach",
        Some(DETACH_UNAVAILABLE_NOTICE),
    );
    view.assert_alone_on(&mut strays, &after, &first);
}

#[test]
fn typed_connect_restarts_the_engine_with_one_notice_and_leaves_the_server() {
    let mut strays = Strays::default();
    let other = other_server("lifecycle-win-connect-other");
    let other_pid = other.child.id();
    let mut view = launch("lifecycle-win-connect");
    let first = view.launched(&mut strays);
    let typed = format!("connect {}", other.address);
    let after = view.leave(
        &mut strays,
        &first,
        &typed,
        Some(CONNECT_UNAVAILABLE_NOTICE),
    );
    view.assert_alone_on(&mut strays, &after, &first);
    assert_eq!(
        try_remote_expr(&other.address, "getline(1)").as_deref(),
        Some(OTHER),
        "the server named by :connect stopped answering"
    );
    assert_eq!(pid_at(&other.address), Some(other_pid));
    drop(other);
    assert!(
        !view_proc::pid_running(other_pid),
        "the guard left the other server running"
    );
}

/// The terminal's focus reports, written to the ConPTY the way a terminal
/// writes them, fire nvim's focus autocommands once each and reach nvim as
/// no keys.
#[test]
fn a_focus_report_fires_its_autocommand_once() {
    let mut strays = Strays::default();
    let mut view = launch_with("lifecycle-win-focus", |home| {
        format!(
            r#"local function logged(letter)
  return function()
    vim.fn.writefile({{ letter .. vim.api.nvim_get_mode().mode }}, [[{log}]], "a")
  end
end
vim.api.nvim_create_autocmd("FocusGained", {{ callback = logged("G") }})
vim.api.nvim_create_autocmd("FocusLost", {{ callback = logged("L") }})
"#,
            log = home.join("focus.log").display()
        )
    });
    let _ = view.launched(&mut strays);
    let log = view.home.join("focus.log");
    let logged = || -> Vec<String> {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    for (report, want) in [("\x1b[I", &["Gn"][..]), ("\x1b[O", &["Gn", "Ln"][..])] {
        view.type_keys(report);
        assert!(
            wait_until(&mut view.session, BUDGET, |_| logged() == want),
            "the focus log is {:?}, not {want:?}; screen:\n{}",
            logged(),
            view.session.screen()
        );
    }
    // a key typed behind the reports is answered after them, so nothing
    // more is on its way to the log once it shows
    view.type_keys("ggIafter \x1b");
    view.assert_shows("after LIFECYCLE");
    assert_eq!(logged(), ["Gn", "Ln"]);
}
