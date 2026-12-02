//! Detachable sessions driven through the view binary in a pty: detach,
//! a lost terminal, a quit, a death and a default session's refusal.
//!
//! Every launch runs under a scratch `XDG_RUNTIME_DIR`, so the sessions it
//! starts live in a directory of its own. The server a session starts
//! outlives view by design, so each test holds a guard, made before the
//! launch, that kills the pid the session's pid file names once its command
//! line shows an nvim.
//!
//! Unix only: a session's server answers on a Unix socket, and a process's
//! command line and state are read through `ps`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;
use view_core::msg::{EngineRequest, Msg, ReplyValue};
use view_engine::process::{AttachTarget, EngineAddr, EngineConfig};
use view_engine::Engine;
use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

const COLS: u16 = 120;
const ROWS: u16 = 30;

/// The line the fixture writes at `VimEnter`.
const MARKER: &str = "SESSION MARKER";

/// How long a launch, a respawn or an exit may take.
const BUDGET: Duration = Duration::from_secs(20);

/// How long view may take to exit on a lost terminal: under the engine's
/// `JOB_KILL_GRACE`, which only a quit waits out.
const EXIT_BOUND: Duration = Duration::from_millis(2000);

/// How long an outside `nvim --server` client may run before it is killed.
const CLIENT_BUDGET: Duration = Duration::from_secs(10);

/// One launch: its scratch home, the runtime directory its sessions live
/// under, and its pty session.
struct Launch {
    home: ScratchDir,
    runtime: ScratchDir,
    session: PtySession,
}

/// Kills the server a session's pid file names, once its command line
/// shows an nvim, when the test ends on any path. Made before the launch
/// and declared before it, so it runs after the session is dropped.
struct ServerGuard {
    pid_file: PathBuf,
    seen: Vec<u32>,
}

impl ServerGuard {
    fn new(runtime: &Path, name: &str) -> Self {
        Self {
            pid_file: sessions_dir(runtime).join(format!("{name}.pid")),
            seen: Vec::new(),
        }
    }

    /// The pid in the pid file, remembered for the drop.
    fn pid(&mut self) -> Option<u32> {
        let pid = std::fs::read_to_string(&self.pid_file)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        if !self.seen.contains(&pid) {
            self.seen.push(pid);
        }
        Some(pid)
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.pid();
        for pid in &self.seen {
            if running_process(*pid) && command_of(*pid).contains("nvim") {
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

fn sessions_dir(runtime: &Path) -> PathBuf {
    runtime.join("view").join("sessions")
}

/// A config that shows [`MARKER`] at `VimEnter`.
fn init_lua() -> String {
    format!(
        r#"vim.api.nvim_create_autocmd("VimEnter", {{ once = true, callback = function()
  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "{MARKER}" }})
  vim.bo.modified = false
end }})
"#
    )
}

/// The scratch home and runtime directory of a launch, made before the
/// guard so the guard can name the pid file.
fn dirs(label: &str) -> (ScratchDir, ScratchDir) {
    let home = ScratchDir::new(label).unwrap();
    let runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
    (home, runtime)
}

/// Starts the view binary with `args` ahead of its config, in `cwd` under
/// its home, every root it writes under scratch directories.
fn launch(home: ScratchDir, runtime: ScratchDir, args: &[&str], cwd: &str) -> Launch {
    launch_with(home, runtime, args, cwd, &init_lua())
}

/// [`launch`] with `config` as the config.
fn launch_with(
    home: ScratchDir,
    runtime: ScratchDir,
    args: &[&str],
    cwd: &str,
    config: &str,
) -> Launch {
    let init = home.join("init.lua");
    std::fs::write(&init, config).unwrap();
    let dir = home.join(cwd);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_view"));
    cmd.args(["--tier", "full"]);
    cmd.args(args);
    cmd.arg("-u");
    cmd.arg(&init);
    cmd.cwd(&dir);
    for (name, sub) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        let path = home.join(sub);
        std::fs::create_dir_all(&path).unwrap();
        cmd.env(name, path);
    }
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    let session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    Launch {
        home,
        runtime,
        session,
    }
}

impl Launch {
    fn socket(&self, name: &str) -> PathBuf {
        sessions_dir(self.runtime.path()).join(format!("{name}.sock"))
    }

    fn address(&self, name: &str) -> String {
        self.socket(name).display().to_string()
    }

    fn type_keys(&mut self, keys: &str) {
        self.session.send(keys.as_bytes()).unwrap();
    }

    fn shows(&mut self, text: &str) -> bool {
        let text = text.to_owned();
        wait_until(&mut self.session, BUDGET, |session| {
            session.screen().contains(&text)
        })
    }

    fn assert_shows(&mut self, text: &str) {
        assert!(
            self.shows(text),
            "the screen never showed {text:?}:\n{}",
            self.session.screen()
        );
    }

    /// Waits for view to exit and returns its exit code.
    fn exit_code(&mut self) -> u32 {
        let status = self.session.wait_for_exit(host_deadline(BUDGET));
        let screen = self.session.screen();
        status
            .unwrap_or_else(|| panic!("view did not exit; screen:\n{screen}"))
            .exit_code()
    }

    /// Types unsaved text into the session and waits for it on screen.
    fn edit_unsaved(&mut self) {
        self.assert_shows(MARKER);
        self.type_keys("ggIunsaved \x1b");
        self.assert_shows("unsaved SESSION");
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

/// The command line of `pid`, through `ps`.
fn command_of(pid: u32) -> String {
    Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// Waits until `ready` holds, re-checking every 20 ms.
fn eventually(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + host_deadline(BUDGET);
    while !ready() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// What `nvim --server address --remote-expr expr` printed, or `None` when
/// the server did not answer. Killed and reaped at [`CLIENT_BUDGET`].
fn try_remote_expr(address: &str, expr: &str) -> Option<String> {
    let mut child = Command::new("nvim")
        .args(["--server", address, "--remote-expr", expr])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        let _ = tx.send(out);
    });
    let answer = rx.recv_timeout(host_deadline(CLIENT_BUDGET));
    if answer.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    let out = answer.ok()?;
    status.success().then(|| out.trim().to_owned())
}

/// Blocks on `session`'s output until `ready` holds, re-checking at each
/// chunk view writes and at least every 50 ms.
fn wait_until(
    session: &mut PtySession,
    budget: Duration,
    mut ready: impl FnMut(&mut PtySession) -> bool,
) -> bool {
    let deadline = Instant::now() + host_deadline(budget);
    loop {
        if ready(session) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let mut first = true;
        let _ = session.wait_for_screen(remaining.min(Duration::from_millis(50)), |_| {
            !std::mem::take(&mut first)
        });
    }
}

/// Asserts the server at `address` still runs with the unsaved text and
/// nothing of view's: no `g:view`, no bridge autocmds.
fn assert_left_clean_with_unsaved_text(address: &str) {
    assert_eq!(
        try_remote_expr(address, "getline(1)").as_deref(),
        Some("unsaved SESSION MARKER"),
        "the server lost its buffer"
    );
    assert_eq!(
        try_remote_expr(address, "&modified").as_deref(),
        Some("1"),
        "the text is no longer unsaved"
    );
    assert!(
        eventually(|| try_remote_expr(address, "exists('g:view')").as_deref() == Some("0")),
        "g:view outlived view's channel"
    );
    assert_eq!(
        try_remote_expr(address, "exists('#view_bridge')").as_deref(),
        Some("0"),
        "the bridge group outlived view's channel"
    );
}

/// Attaches to the server at `sock` as view does and registers the bridge,
/// answering its `view_vim_enter`: the bridge works again.
fn assert_a_second_attach_gets_a_working_bridge(sock: &Path) {
    let target = AttachTarget::new(EngineAddr::Socket(sock.to_path_buf()), true);
    let mut engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(1024);
    let (_pump, _cutover) = engine.start_pump(tx);
    engine.handle.reattach(engine.api_info.channel_id).unwrap();
    let deadline = Instant::now() + host_deadline(BUDGET);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Msg::EngineRequest(EngineRequest::VimEnter { token, .. })) => {
                engine.handle.reply(token, ReplyValue::Nil).unwrap();
                break;
            }
            Ok(_) => {}
            Err(err) => panic!("the second attach got no view_vim_enter: {err}"),
        }
    }
    let address = sock.display().to_string();
    assert_eq!(
        try_remote_expr(&address, "exists('#view_bridge')").as_deref(),
        Some("1"),
        "the second attach registered no bridge"
    );
    assert_eq!(try_remote_expr(&address, "g:view").as_deref(), Some("1"));
}

#[test]
fn detach_leaves_the_server_and_its_buffers() {
    let (home, runtime) = dirs("sessions-detach");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--detachable"], "notes");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(":View session detach\r");
    assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
    view.assert_shows("Detached from session 'notes'. Reattach: view --connect notes");
    assert!(running_process(pid), "the server stopped with view");
    let address = view.address("notes");
    assert_left_clean_with_unsaved_text(&address);
    assert_a_second_attach_gets_a_working_bridge(&view.socket("notes"));
}

#[test]
fn typed_detach_in_a_detachable_session_leaves_the_server_running() {
    let (home, runtime) = dirs("sessions-typed-detach");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(":detach\r");
    assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
    view.assert_shows("Detached from session 'work'. Reattach: view --connect work");
    assert!(running_process(pid), "the server stopped with view");
    assert_left_clean_with_unsaved_text(&view.address("work"));
}

#[test]
fn a_default_session_refuses_view_session_detach() {
    let (home, runtime) = dirs("sessions-default");
    let mut view = launch(home, runtime, &[], ".");
    view.edit_unsaved();
    view.type_keys(":View session detach\r");
    view.assert_shows("This session is not detachable.");
    view.type_keys("ggIstill \x1b");
    view.assert_shows("still unsaved SESSION");
    assert!(
        !sessions_dir(view.runtime.path()).exists(),
        "a default session made a sessions directory"
    );
    view.type_keys(":qa!\r");
    assert_eq!(view.exit_code(), 0);
}

#[test]
fn losing_the_terminal_keeps_a_detachable_session() {
    let (home, runtime) = dirs("sessions-hangup");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    let view_pid = view.session.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-HUP", &view_pid.to_string()])
        .status();
    let _ = view.exit_code();
    assert!(running_process(pid), "the server stopped with view");
    assert!(view.socket("work").exists(), "the socket went");
    assert!(guard.pid_file.exists(), "the pid file went");
    assert_left_clean_with_unsaved_text(&view.address("work"));
}

#[test]
fn quitting_a_detachable_session_stops_its_server() {
    let (home, runtime) = dirs("sessions-quit");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(":qa!\r");
    assert_eq!(view.exit_code(), 0, "a quit is a clean exit");
    assert!(
        eventually(|| !running_process(pid)),
        "the server outlived a quit"
    );
    assert!(!view.socket("work").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

#[test]
fn a_dead_detachable_session_respawns_under_its_name() {
    let (home, runtime) = dirs("sessions-respawn");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let old = guard.pid().expect("the session wrote its server's pid");
    let _ = Command::new("kill")
        .args(["-KILL", &old.to_string()])
        .status();
    assert!(
        eventually(|| guard.pid().is_some_and(|pid| pid != old)),
        "no server was respawned for the session"
    );
    let new = guard.pid().unwrap();
    let address = view.address("work");
    assert!(
        eventually(|| try_remote_expr(&address, "getpid()") == Some(new.to_string())),
        "the respawned server does not answer at the session's socket"
    );
    view.assert_shows(MARKER);
    view.type_keys("ggIback \x1b");
    view.assert_shows("back SESSION");
    view.type_keys(":qa!\r");
    let _ = view.exit_code();
    assert!(
        eventually(|| !running_process(new)),
        "the server outlived a quit"
    );
}

/// The session directory, its socket and its pid file are view's alone.
#[test]
fn a_session_directory_is_private_and_holds_the_socket_and_pid() {
    use std::os::unix::fs::PermissionsExt;
    let (home, runtime) = dirs("sessions-dir");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    let dir = sessions_dir(view.runtime.path());
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "the sessions directory is open to others");
    assert_eq!(
        try_remote_expr(&view.address("work"), "getpid()"),
        Some(pid.to_string()),
        "the pid file names the server on the socket"
    );
    assert!(
        command_of(pid).contains("--headless"),
        "the server is no headless listener: {}",
        command_of(pid)
    );
    let _ = view.home.path();
    view.type_keys(":qa!\r");
    let _ = view.exit_code();
}

/// A server holding nothing unsaved would take a quit, so this is the case
/// that tells a session left running from a server that refused to stop.
#[test]
fn losing_the_terminal_keeps_a_detachable_session_with_nothing_unsaved() {
    let (home, runtime) = dirs("sessions-hangup-saved");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    let view_pid = view.session.pid().unwrap();
    let signalled = Instant::now();
    let _ = Command::new("kill")
        .args(["-HUP", &view_pid.to_string()])
        .status();
    let _ = view.exit_code();
    let took = signalled.elapsed();
    assert!(
        took < host_deadline(EXIT_BOUND),
        "view took {took:?} to leave a session it keeps running"
    );
    assert!(running_process(pid), "the server stopped with view");
    assert_eq!(
        try_remote_expr(&view.address("work"), "getline(1)").as_deref(),
        Some(MARKER)
    );
}

/// A server that announced its quit and then hangs is killed once the grace
/// for its exit is out.
#[test]
fn a_session_server_that_hangs_after_announcing_its_quit_is_killed() {
    let (home, runtime) = dirs("sessions-hang");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch_with(
        home,
        runtime,
        &["--session", "work"],
        ".",
        &hanging_init_lua(),
    );
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    let quit = Instant::now();
    view.type_keys(":qa!\r");
    let _ = view.exit_code();
    let bound = host_deadline(view_engine::process::JOB_KILL_GRACE + Duration::from_secs(3));
    while running_process(pid) {
        assert!(quit.elapsed() < bound, "the hung server outlived the quit");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!view.socket("work").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

/// A headless server this file started, killed and reaped on drop.
struct Guest(std::process::Child);

impl Drop for Guest {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A headless nvim listening on `sock` with `GUEST LINE` in its buffer,
/// once it answers there.
fn guest(sock: &Path) -> Guest {
    let server = Guest(
        Command::new("nvim")
            .args(["--clean", "--headless", "-n", "--listen"])
            .arg(sock)
            .args(["-c", "call setline(1, 'GUEST LINE')"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let address = sock.display().to_string();
    assert!(
        eventually(|| try_remote_expr(&address, "getline(1)").as_deref() == Some("GUEST LINE")),
        "the guest never answered"
    );
    server
}

/// A `:detach` typed on a server a `:connect` reached goes back to the
/// session's own server, and leaves the guest running.
#[test]
fn typed_detach_on_a_guest_returns_to_the_session() {
    let (home, runtime) = dirs("sessions-guest-detach");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let far = ScratchDir::for_sockets("sessions-guest").unwrap();
    let sock = far.join("g.sock");
    let mut other = guest(&sock);
    let mut view = launch(home, runtime, &["--session", "notes"], ".");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    view.type_keys(":detach\r");
    view.assert_shows("unsaved SESSION MARKER");
    assert!(
        other.0.try_wait().unwrap().is_none(),
        "the guest stopped with the detach"
    );
    assert!(running_process(pid), "the session's server stopped");
    view.type_keys("ggIback \x1b");
    view.assert_shows("back unsaved SESSION");
    assert_eq!(
        try_remote_expr(&view.address("notes"), "getline(1)").as_deref(),
        Some("back unsaved SESSION MARKER"),
        "view is not on the session's server"
    );
    // nothing unsaved, so a server view asked to quit would quit
    view.type_keys(":set nomodified\r");
    assert!(eventually(|| try_remote_expr(
        &view.address("notes"),
        "&modified"
    )
    .as_deref()
        == Some("0")));
    let view_pid = view.session.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-HUP", &view_pid.to_string()])
        .status();
    let _ = view.exit_code();
    assert!(
        running_process(pid),
        "the session's server stopped with view"
    );
}

/// A config that shows [`MARKER`] and then hangs in `VimLeave`.
fn hanging_init_lua() -> String {
    format!(
        "{}vim.api.nvim_create_autocmd('VimLeave', {{ callback = function() \
         while true do end end }})\n",
        init_lua()
    )
}

/// After a `:detach` on a guest took view back to the session's server, a
/// quit whose `VimLeave` hangs still ends view and the server.
#[test]
fn a_hung_quit_after_returning_from_a_guest_is_killed() {
    let (home, runtime) = dirs("sessions-guest-hang");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let far = ScratchDir::for_sockets("sessions-guest4").unwrap();
    let sock = far.join("g.sock");
    let _other = guest(&sock);
    let mut view = launch_with(
        home,
        runtime,
        &["--session", "notes"],
        ".",
        &hanging_init_lua(),
    );
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    view.type_keys(":detach\r");
    view.assert_shows("unsaved SESSION MARKER");
    let quit = Instant::now();
    view.type_keys(":qa!\r");
    let bound = host_deadline(view_engine::process::JOB_KILL_GRACE + Duration::from_secs(3));
    let status = view.session.wait_for_exit(bound);
    assert!(
        status.is_some(),
        "view did not exit; screen:\n{}",
        view.session.screen()
    );
    while running_process(pid) {
        assert!(quit.elapsed() < bound, "the hung server outlived the quit");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!view.socket("notes").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

/// `:View session detach` on a guest goes back to the session's server and
/// detaches it, leaving both servers running.
#[test]
fn session_detach_on_a_guest_detaches_the_session() {
    let (home, runtime) = dirs("sessions-guest-session-detach");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let far = ScratchDir::for_sockets("sessions-guest2").unwrap();
    let sock = far.join("g.sock");
    let mut other = guest(&sock);
    let mut view = launch(home, runtime, &["--session", "notes"], ".");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    view.type_keys(":View session detach\r");
    assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
    view.assert_shows("Detached from session 'notes'. Reattach: view --connect notes");
    assert!(other.0.try_wait().unwrap().is_none(), "the guest stopped");
    assert!(running_process(pid), "the session's server stopped");
    assert_left_clean_with_unsaved_text(&view.address("notes"));
}

/// A lost terminal on a guest keeps the session's own server running.
#[test]
fn losing_the_terminal_on_a_guest_keeps_the_session() {
    let (home, runtime) = dirs("sessions-guest-hangup");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let far = ScratchDir::for_sockets("sessions-guest3").unwrap();
    let sock = far.join("g.sock");
    let _other = guest(&sock);
    let mut view = launch(home, runtime, &["--session", "notes"], ".");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    let view_pid = view.session.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-HUP", &view_pid.to_string()])
        .status();
    let _ = view.exit_code();
    assert!(
        running_process(pid),
        "the session's server stopped with view"
    );
    assert_eq!(
        try_remote_expr(&view.address("notes"), "getline(1)").as_deref(),
        Some("unsaved SESSION MARKER")
    );
}

/// `:cq 3` in a detachable session exits view with status 3 and stops the
/// session's server.
#[test]
fn cquit_in_a_detachable_session_exits_with_its_status() {
    let (home, runtime) = dirs("sessions-cquit");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(":cq 3\r");
    assert_eq!(view.exit_code(), 3, "the status :cq named was lost");
    assert!(
        eventually(|| !running_process(pid)),
        "the server outlived :cq"
    );
}
