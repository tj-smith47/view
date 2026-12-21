//! Detachable sessions driven through the view binary in a pty: detach,
//! a lost terminal, a quit, a death and a default session's refusal.
//!
//! Every launch runs under a scratch `XDG_RUNTIME_DIR` and `XDG_STATE_HOME`,
//! so the sessions it starts live in a directory of its own. The server a session starts
//! outlives view by design, so each test holds a guard, made before the
//! launch, that kills the pid the session's pid file names once its command
//! line shows an nvim.
//!
//! Unix only: a session's server answers on a Unix socket, and a process's
//! command line and state are read through `ps`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod common;

use common::sessions::{
    assert_attached_anew, assert_refused, attached, beside, command_of, dirs, eventually, init_lua,
    launch, launch_with, run_view, run_view_in, running_process, sessions_dir, Launch, ServerGuard,
    BUDGET, EXIT_BOUND, MARKER, PICKER,
};
use common::{channel_group_autocmds, pid_at, try_remote_expr, wait_until};
use view_core::msg::{EngineRequest, Msg, ReplyValue};
use view_engine::process::{AttachTarget, EngineAddr, EngineConfig};
use view_engine::Engine;
use view_test_support::reap::Stray;
use view_test_support::{host_deadline, ScratchDir};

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
        channel_group_autocmds(address, "view_bridge_").as_deref(),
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
        try_remote_expr(
            &address,
            &format!("exists('#view_bridge_{}')", engine.api_info.channel_id)
        )
        .as_deref(),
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
    view.assert_shows("view: detached from session 'notes'; reattach with view --connect notes");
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
    view.assert_shows("view: detached from session 'work'; reattach with view --connect work");
    assert!(running_process(pid), "the server stopped with view");
    assert_left_clean_with_unsaved_text(&view.address("work"));
}

/// A view alone on its server acts on its own keys, in a detachable session
/// and in a default one.
#[test]
fn a_view_key_acts_in_a_view_alone_on_its_server() {
    for (label, args) in [
        ("sessions-key-detachable", &["--detachable"][..]),
        ("sessions-key-default", &[][..]),
    ] {
        let (home, runtime) = dirs(label);
        let mut guard = ServerGuard::new(runtime.path(), "notes");
        let mut view = launch(home, runtime, args, "notes");
        view.assert_shows(MARKER);
        let _ = guard.pid();
        view.type_keys("\\ff");
        view.assert_shows(PICKER);
    }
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
    let before = attached(&view.address("work"));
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
    let _ = assert_attached_anew(&address, before, &mut view.session);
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
    let session = attached(&view.address("notes"));
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    let _ = assert_attached_anew(&sock.display().to_string(), None, &mut view.session);
    view.type_keys(":detach\r");
    view.assert_shows("unsaved SESSION MARKER");
    let _ = assert_attached_anew(&view.address("notes"), session, &mut view.session);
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

/// Keys typed in one go behind a `:connect` reach the guest it reaches,
/// and keys typed in one go behind the `:detach` that leaves the guest
/// reach the session's own server.
#[test]
fn keys_typed_behind_connect_and_detach_reach_the_editor_that_comes_up() {
    let (home, runtime) = dirs("sessions-typed-behind");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let far = ScratchDir::for_sockets("sessions-behind").unwrap();
    let sock = far.join("g.sock");
    let _other = guest(&sock);
    let mut view = launch(home, runtime, &["--session", "notes"], ".");
    view.edit_unsaved();
    let _ = guard.pid().expect("the session wrote its server's pid");
    let guest_address = sock.display().to_string();
    view.type_keys(&format!(":connect {guest_address}\rggIfast \x1b"));
    view.assert_shows("fast GUEST LINE");
    assert!(
        eventually(
            || try_remote_expr(&guest_address, "getline(1)").as_deref() == Some("fast GUEST LINE")
        ),
        "the keys behind :connect missed the guest"
    );
    view.type_keys(":detach\rggIback \x1b");
    view.assert_shows("back unsaved SESSION MARKER");
    assert_eq!(
        try_remote_expr(&view.address("notes"), "getline(1)").as_deref(),
        Some("back unsaved SESSION MARKER"),
        "the keys behind :detach missed the session's server"
    );
    assert_eq!(
        try_remote_expr(&guest_address, "getline(1)").as_deref(),
        Some("fast GUEST LINE"),
        "keys behind :detach reached the guest it left"
    );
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
}

/// Asserts the server at `address` answers and holds no group, global or
/// key of view's.
fn assert_nothing_of_views_left(address: &str) {
    assert!(
        eventually(|| try_remote_expr(address, "exists('g:view')").as_deref() == Some("0")),
        "g:view outlived the last view"
    );
    assert_eq!(
        try_remote_expr(address, "exists('g:view_channels')").as_deref(),
        Some("0"),
        "the record outlived the last view"
    );
    assert_eq!(
        channel_group_autocmds(address, "view_\\w\\+_").as_deref(),
        Some("0"),
        "a group of view's outlived the last view"
    );
    assert_eq!(
        try_remote_expr(address, "maparg('\\ff', 'n')").as_deref(),
        Some(""),
        "view's keys outlived the last view"
    );
    assert_eq!(
        try_remote_expr(address, "exists('g:clipboard')").as_deref(),
        Some("0"),
        "view's clipboard provider outlived the last view"
    );
}

/// A view whose only engine is a server reached with `--connect` by path
/// leaves it on `:detach` and on `:View session detach`, exits 0 and says
/// where the server is; the server keeps running with its buffer and
/// nothing of view's.
#[test]
fn detach_from_a_server_reached_by_path_ends_view() {
    let far = ScratchDir::for_sockets("sessions-path-detach").unwrap();
    let sock = far.join("g.sock");
    let mut other = guest(&sock);
    let address = sock.display().to_string();
    let runtime = ScratchDir::for_sockets("sessions-path-detach-run").unwrap();
    for (label, typed) in [
        ("sessions-path-detach-1", ":detach\r"),
        ("sessions-path-detach-2", ":View session detach\r"),
    ] {
        let (_home, mut view) = beside(runtime.path(), label, &["--connect", &address]);
        assert!(
            wait_until(&mut view, BUDGET, |s| s.screen().contains("GUEST LINE")),
            "the view never showed the server's buffer:\n{}",
            view.screen()
        );
        view.send(typed.as_bytes()).unwrap();
        let status = view.wait_for_exit(host_deadline(BUDGET));
        let screen = view.screen();
        let status = status.unwrap_or_else(|| panic!("{typed:?} never ended view:\n{screen}"));
        assert_eq!(status.exit_code(), 0, "{typed:?} is no clean exit");
        assert!(
            screen.contains(&format!(
                "view: detached from {address}; reattach with view --connect {address}"
            )),
            "{typed:?} printed no line saying where the server is:\n{screen}"
        );
        assert!(
            other.0.try_wait().unwrap().is_none(),
            "the server stopped with {typed:?}"
        );
        assert_eq!(
            try_remote_expr(&address, "getline(1)").as_deref(),
            Some("GUEST LINE")
        );
        assert_nothing_of_views_left(&address);
    }
}

/// A view whose only engine is a session reached with `--connect NAME`
/// leaves it on a typed `:detach`, exits 0 and says how to reattach; the
/// server keeps running with its unsaved text and nothing of view's.
#[test]
fn typed_detach_from_a_session_reached_by_name_ends_view() {
    let (home, runtime) = dirs("sessions-name-detach");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--detachable"], "notes");
    view.detach_unsaved();
    let pid = guard.pid().unwrap();
    let (_home, mut again) = beside(
        view.runtime.path(),
        "sessions-name-detach-2",
        &["--connect", "notes"],
    );
    assert!(
        wait_until(&mut again, BUDGET, |s| s.screen().contains(MARKER)),
        "the view never showed the session's buffer:\n{}",
        again.screen()
    );
    again.send(b":detach\r").unwrap();
    let status = again.wait_for_exit(host_deadline(BUDGET));
    let screen = again.screen();
    let status = status.unwrap_or_else(|| panic!("a typed :detach never ended view:\n{screen}"));
    assert_eq!(status.exit_code(), 0, "a detach is a clean exit");
    assert!(
        screen.contains("view: detached from session 'notes'; reattach with view --connect notes"),
        "the detach printed no reattach line:\n{screen}"
    );
    assert!(running_process(pid), "the server stopped with view");
    let address = view.address("notes");
    assert_left_clean_with_unsaved_text(&address);
    assert_nothing_of_views_left(&address);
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
    let session = attached(&view.address("notes"));
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    let _ = assert_attached_anew(&sock.display().to_string(), None, &mut view.session);
    view.type_keys(":detach\r");
    view.assert_shows("unsaved SESSION MARKER");
    let _ = assert_attached_anew(&view.address("notes"), session, &mut view.session);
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
    let _ = assert_attached_anew(&sock.display().to_string(), None, &mut view.session);
    view.type_keys(":View session detach\r");
    assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
    view.assert_shows("view: detached from session 'notes'; reattach with view --connect notes");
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

/// How the guest a `:connect` reached ends.
enum GuestEnd {
    /// Typed in view while it is on the guest.
    Typed(&'static str),
    /// Killed from outside, so it announces nothing.
    Killed,
}

/// A guest a `:connect` reached from the session `notes` ends as `end`
/// says: view goes back to the session's server, which still holds its
/// unsaved text, is listed, and is reached by `view --connect notes`.
fn a_guest_that_ends_returns_to_the_session(label: &str, end: GuestEnd) {
    let (home, runtime) = dirs(label);
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let far = ScratchDir::for_sockets(&format!("{label}-g")).unwrap();
    let sock = far.join("g.sock");
    let mut other = guest(&sock);
    let mut view = launch(home, runtime, &["--session", "notes"], ".");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    let session = attached(&view.address("notes"));
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    view.assert_shows("Session 'notes' keeps running");
    let _ = assert_attached_anew(&sock.display().to_string(), None, &mut view.session);
    match end {
        GuestEnd::Typed(quit) => {
            view.type_keys(&format!(":set nomodified\r{quit}\r"));
        }
        GuestEnd::Killed => other.0.kill().unwrap(),
    }
    assert!(
        eventually(|| other.0.try_wait().unwrap().is_some()),
        "the guest never ended"
    );
    view.assert_shows("unsaved SESSION MARKER");
    let address = view.address("notes");
    let _ = assert_attached_anew(&address, session, &mut view.session);
    assert!(running_process(pid), "the session's server stopped");
    assert_eq!(
        try_remote_expr(&address, "getline(1)").as_deref(),
        Some("unsaved SESSION MARKER"),
        "the session's server lost its text"
    );
    let listed = view.run_cli(&["--list"]);
    assert!(
        listed.out.contains("notes "),
        "--list no longer shows the session: {:?}",
        listed.out
    );
    view.detach();
    let (_home, mut again) = beside(
        view.runtime.path(),
        &format!("{label}-2"),
        &["--connect", "notes"],
    );
    assert!(
        wait_until(&mut again, BUDGET, |s| s
            .screen()
            .contains("unsaved SESSION MARKER")),
        "view --connect notes never showed the session:\n{}",
        again.screen()
    );
    again.send(b":detach\r").unwrap();
    assert!(again.wait_for_exit(host_deadline(BUDGET)).is_some());
    assert!(running_process(pid), "the session's server stopped");
}

#[test]
fn a_quit_on_a_guest_returns_to_the_session() {
    a_guest_that_ends_returns_to_the_session("sessions-guest-q", GuestEnd::Typed(":q"));
}

#[test]
fn a_quit_all_on_a_guest_returns_to_the_session() {
    a_guest_that_ends_returns_to_the_session("sessions-guest-qa", GuestEnd::Typed(":qa!"));
}

#[test]
fn a_guest_killed_from_outside_returns_to_the_session() {
    a_guest_that_ends_returns_to_the_session("sessions-guest-kill", GuestEnd::Killed);
}

/// A session `notes` with nothing unsaved, on the guest at `sock` a
/// `:connect` reached, and the pid of the session's server.
fn on_a_guest_with_nothing_unsaved(label: &str, sock: &Path) -> (Launch, ServerGuard, u32) {
    let (home, runtime) = dirs(label);
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--session", "notes"], ".");
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(&format!(":connect {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    view.assert_shows("Session 'notes' keeps running");
    let _ = assert_attached_anew(&sock.display().to_string(), None, &mut view.session);
    (view, guard, pid)
}

/// Asserts the session `notes`, holding nothing unsaved, outlived a view
/// that left it from a guest: its server `pid` runs and answers, `--list`
/// names it, and view said nothing about stopping it.
fn assert_the_session_outlived_view(view: &mut Launch, pid: u32) {
    assert!(
        running_process(pid),
        "the session's server stopped with view"
    );
    assert_eq!(
        try_remote_expr(&view.address("notes"), "getline(1)").as_deref(),
        Some(MARKER)
    );
    let listed = view.run_cli(&["--list"]);
    assert!(
        listed.out.contains("notes "),
        "--list no longer shows the session: {:?}",
        listed.out
    );
    let screen = view.session.screen();
    assert!(
        !screen.contains("view: the editor this session left at"),
        "view said it stopped the session:\n{screen}"
    );
}

/// A lost terminal on a guest leaves the session's server running when it
/// holds nothing unsaved, which a quit would have ended.
#[test]
fn losing_the_terminal_on_a_guest_keeps_a_session_with_nothing_unsaved() {
    let far = ScratchDir::for_sockets("sessions-guest-hup-saved-g").unwrap();
    let sock = far.join("g.sock");
    let _other = guest(&sock);
    let (mut view, _guard, pid) =
        on_a_guest_with_nothing_unsaved("sessions-guest-hup-saved", &sock);
    let view_pid = view.session.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-HUP", &view_pid.to_string()])
        .status();
    let _ = view.exit_code();
    assert_the_session_outlived_view(&mut view, pid);
}

/// `:View session detach` on a guest detaches the session when it holds
/// nothing unsaved, and names it once.
#[test]
fn session_detach_on_a_guest_detaches_a_session_with_nothing_unsaved() {
    let far = ScratchDir::for_sockets("sessions-guest-sd-saved-g").unwrap();
    let sock = far.join("g.sock");
    let mut other = guest(&sock);
    let (mut view, _guard, pid) = on_a_guest_with_nothing_unsaved("sessions-guest-sd-saved", &sock);
    view.type_keys(":View session detach\r");
    assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
    let note = "view: detached from session 'notes'; reattach with view --connect notes";
    view.assert_shows(note);
    assert_eq!(view.session.screen().matches(note).count(), 1);
    assert!(other.0.try_wait().unwrap().is_none(), "the guest stopped");
    assert_the_session_outlived_view(&mut view, pid);
}

/// `:cq 3` on a guest exits view with status 3, ends the guest, and leaves
/// the session running with the line that says how to reattach.
#[test]
fn cquit_on_a_guest_exits_with_its_status_and_keeps_the_session() {
    let far = ScratchDir::for_sockets("sessions-guest-cq-g").unwrap();
    let sock = far.join("g.sock");
    let mut other = guest(&sock);
    let (mut view, _guard, pid) = on_a_guest_with_nothing_unsaved("sessions-guest-cq", &sock);
    view.type_keys(":cq 3\r");
    assert_eq!(view.exit_code(), 3, "the status :cq named was lost");
    assert!(
        eventually(|| other.0.try_wait().unwrap().is_some()),
        "the guest outlived :cq"
    );
    view.assert_shows("view: detached from session 'notes'; reattach with view --connect notes");
    assert_the_session_outlived_view(&mut view, pid);
}

/// A config that shows [`MARKER`] and writes each editor's address to the
/// file `served` at `VimEnter`.
fn serving_init_lua(served: &Path) -> String {
    format!(
        "{}vim.api.nvim_create_autocmd('VimEnter', {{ once = true, callback = function()\n  \
         vim.fn.writefile({{ vim.v.servername }}, '{}')\nend }})\n",
        init_lua(),
        served.display()
    )
}

/// A session `notes` that `:connect!` ended for the guest at `sock`, and
/// the guard on its server's pid file. Every editor it starts writes its
/// address to `served` under its home, so the one that replaces the guest
/// can be read.
fn ended_by_connect_bang(label: &str, sock: &Path) -> (Launch, ServerGuard) {
    let (home, runtime) = dirs(label);
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let config = serving_init_lua(&home.join("served"));
    let mut view = launch_with(home, runtime, &["--session", "notes"], ".", &config);
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(&format!(":connect! {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    view.assert_shows("The previous editor quit.");
    let _ = assert_attached_anew(&sock.display().to_string(), None, &mut view.session);
    assert!(
        eventually(|| !running_process(pid)),
        "the session's server outlived :connect!"
    );
    (view, guard)
}

/// Asserts nothing of the session `notes` is back: no socket, no pid file,
/// nothing in `--list`, and no attach to it was tried.
fn assert_the_session_stays_ended(view: &mut Launch, guard: &ServerGuard) {
    let screen = view.session.screen();
    for line in ["Reattaching", "view: the editor this session left at"] {
        assert!(!screen.contains(line), "{line:?} on screen:\n{screen}");
    }
    assert!(!view.socket("notes").exists(), "the session came back");
    assert!(!guard.pid_file.exists(), "the session came back");
    assert_eq!(view.run_cli(&["--list"]).out, "", "--list shows it");
}

/// After `:connect!` ended the session, a quit on the guest ends view at
/// once with status 0 and brings nothing of the session back.
#[test]
fn a_quit_on_a_guest_after_connect_bang_ends_view() {
    let far = ScratchDir::for_sockets("sessions-bang-q-g").unwrap();
    let sock = far.join("g.sock");
    let _other = guest(&sock);
    let (mut view, guard) = ended_by_connect_bang("sessions-bang-q", &sock);
    let quit = Instant::now();
    view.type_keys(":set nomodified\r:q\r");
    assert_eq!(view.exit_code(), 0, "a quit is a clean exit");
    let took = quit.elapsed();
    assert!(
        took < host_deadline(EXIT_BOUND),
        "the quit took {took:?}, as long as an attach to nothing"
    );
    assert_the_session_stays_ended(&mut view, &guard);
}

/// After `:connect!` ended the session, the guest's death restarts view's
/// own editor and starts no session.
#[test]
fn a_guest_dying_after_connect_bang_restarts_no_session() {
    let far = ScratchDir::for_sockets("sessions-bang-kill-g").unwrap();
    let sock = far.join("g.sock");
    let mut other = guest(&sock);
    let (mut view, guard) = ended_by_connect_bang("sessions-bang-kill", &sock);
    let served = view.home.join("served");
    let session = std::fs::read_to_string(&served).unwrap_or_default();
    other.0.kill().unwrap();
    // the restarted editor runs the config, which writes its address over
    // the session's
    let mut restarted = String::new();
    assert!(
        eventually(|| {
            restarted = std::fs::read_to_string(&served).unwrap_or_default();
            restarted != session && !restarted.trim().is_empty()
        }),
        "the restarted editor never wrote its address:\n{}",
        view.session.screen()
    );
    let _ = assert_attached_anew(restarted.trim(), None, &mut view.session);
    view.assert_shows(MARKER);
    assert_the_session_stays_ended(&mut view, &guard);
    view.type_keys(":qa!\r");
    assert_eq!(view.exit_code(), 0);
}

/// Asserts a `:q` on the guest view is on takes it back to the session
/// `notes`, whose server `pid` runs, and detaches from it.
fn assert_a_quit_returns_to_the_session(view: &mut Launch, pid: u32) {
    let address = view.address("notes");
    let session = attached(&address);
    view.type_keys(":set nomodified\r:q\r");
    view.assert_shows(MARKER);
    let _ = assert_attached_anew(&address, session, &mut view.session);
    view.type_keys("ggIback \x1b");
    view.assert_shows("back SESSION");
    assert_eq!(
        try_remote_expr(&address, "getline(1)").as_deref(),
        Some("back SESSION MARKER"),
        "view is not on the session's server"
    );
    assert!(running_process(pid), "the session's server stopped");
    view.detach();
}

/// A `:restart` of the guest keeps the session to go back to.
#[test]
fn a_restart_of_a_guest_keeps_the_session() {
    let far = ScratchDir::for_sockets("sessions-guest-restart-g").unwrap();
    let sock = far.join("g.sock");
    // the restarted guest takes this socket outside the session's runtime
    // directory, so its own guard is on the socket, made before it exists
    let restarts = Stray::holding(sock.to_string_lossy());
    let other = guest(&sock);
    let (mut view, _guard, pid) = on_a_guest_with_nothing_unsaved("sessions-guest-restart", &sock);
    let address = sock.display().to_string();
    let before = attached(&address);
    view.type_keys(":set nomodified\r:restart\r");
    let first = other.0.id();
    let mut restarted = None;
    assert!(
        eventually(|| {
            restarted = pid_at(&address).filter(|new| *new != first);
            restarted.is_some()
        }),
        "the guest was not restarted:\n{}",
        view.session.screen()
    );
    // the old guest exits after the new one listens, so the two are briefly
    // both in the process table
    let restarted = [restarted.unwrap()];
    let mut held = restarts.assert_held();
    assert!(
        eventually(|| {
            held = restarts.held();
            held == restarted
        }),
        "the socket is held by {held:?}, and the restarted guest is {restarted:?}"
    );
    let _ = assert_attached_anew(&address, before, &mut view.session);
    view.assert_shows("GUEST LINE");
    assert_a_quit_returns_to_the_session(&mut view, pid);
}

/// A `:connect` from the guest to a third editor keeps the session to go
/// back to, and leaves the first guest running.
#[test]
fn a_connect_to_a_third_editor_keeps_the_session() {
    let far = ScratchDir::for_sockets("sessions-guest-third-g").unwrap();
    let sock = far.join("g.sock");
    let third = far.join("t.sock");
    let mut other = guest(&sock);
    let _third = guest(&third);
    let (mut view, _guard, pid) = on_a_guest_with_nothing_unsaved("sessions-guest-third", &sock);
    view.type_keys(&format!(":connect {}\r", third.display()));
    let _ = assert_attached_anew(&third.display().to_string(), None, &mut view.session);
    assert_a_quit_returns_to_the_session(&mut view, pid);
    assert!(
        other.0.try_wait().unwrap().is_none(),
        "the first guest stopped"
    );
}

/// A `:connect!` from the guest quits the guest and keeps the session to go
/// back to.
#[test]
fn a_connect_bang_from_a_guest_keeps_the_session() {
    let far = ScratchDir::for_sockets("sessions-guest-bang-g").unwrap();
    let sock = far.join("g.sock");
    let third = far.join("t.sock");
    let mut other = guest(&sock);
    let _third = guest(&third);
    let (mut view, _guard, pid) = on_a_guest_with_nothing_unsaved("sessions-guest-bang", &sock);
    view.type_keys(&format!(":connect! {}\r", third.display()));
    assert!(
        eventually(|| other.0.try_wait().unwrap().is_some()),
        "the guest outlived :connect!"
    );
    let _ = assert_attached_anew(&third.display().to_string(), None, &mut view.session);
    assert_a_quit_returns_to_the_session(&mut view, pid);
}

/// `:connect!` typed in a session quits the session's server: the notice
/// names the file whose unsaved text went with it, and nothing of the
/// session is left in its directory or in `--list`.
#[test]
fn connect_bang_in_a_session_ends_it_and_names_the_lost_file() {
    let (home, runtime) = dirs("sessions-connect-bang");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let far = ScratchDir::for_sockets("sessions-connect-bang-g").unwrap();
    let sock = far.join("g.sock");
    let _other = guest(&sock);
    let mut view = launch(home, runtime, &["--session", "notes"], ".");
    view.assert_shows(MARKER);
    view.type_keys(":file notes.txt\r");
    view.edit_unsaved();
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.type_keys(&format!(":connect! {}\r", sock.display()));
    view.assert_shows("GUEST LINE");
    view.assert_shows("The previous editor quit and discarded");
    view.assert_shows("notes.txt");
    assert!(
        eventually(|| !running_process(pid)),
        "the session's server outlived :connect!"
    );
    assert!(
        eventually(|| !view.socket("notes").exists() && !guard.pid_file.exists()),
        "the session's socket or pid file was left"
    );
    // the lock file outlives every session, since unlinking a flock file
    // lets two views lock two files under one name; nothing may hold it
    let lock = sessions_dir(view.runtime.path()).join("notes.lock");
    if let Ok(file) = std::fs::File::open(&lock) {
        assert!(file.try_lock().is_ok(), "the session's lock is still held");
    }
    assert_eq!(view.run_cli(&["--list"]).out, "", "--list still shows it");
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

#[test]
fn list_shows_a_detached_session_with_its_unsaved_count() {
    let (home, runtime) = dirs("sessions-list");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--detachable"], "notes");
    view.detach_unsaved();
    let pid = guard.pid().unwrap();
    let ran = view.run_cli(&["--list"]);
    assert_eq!(ran.code, Some(0), "stderr: {}", ran.err);
    assert_eq!(
        ran.out,
        format!("  notes   pid {pid}  ~/notes   1 unsaved   detached\n")
    );
}

#[test]
fn list_with_no_session_prints_nothing() {
    let (home, runtime) = dirs("sessions-list-none");
    let ran = run_view(runtime.path(), home.path(), &["--list"]);
    assert_eq!((ran.code, ran.out.as_str()), (Some(0), ""), "{}", ran.err);
}

/// A socket nothing listens on is a server that died: a list removes it
/// and its pid file, and does not show it.
#[test]
fn list_drops_a_stale_socket() {
    let (home, runtime) = dirs("sessions-list-stale");
    let _ = run_view(runtime.path(), home.path(), &["--list"]);
    let dir = sessions_dir(runtime.path());
    let sock = dir.join("gone.sock");
    drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
    std::fs::write(dir.join("gone.pid"), "1\n").unwrap();
    let ran = run_view(runtime.path(), home.path(), &["--list"]);
    assert_eq!((ran.code, ran.out.as_str()), (Some(0), ""), "{}", ran.err);
    assert!(!sock.exists(), "the stale socket was kept");
    assert!(
        !dir.join("gone.pid").exists(),
        "the stale pid file was kept"
    );
}

/// The screen a reattach shows holds the unsaved text on the first frame
/// that shows the buffer.
#[test]
fn connect_restores_the_screen_with_unsaved_text() {
    let (home, runtime) = dirs("sessions-connect");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--detachable"], "notes");
    view.detach_unsaved();
    let pid = guard.pid().unwrap();
    let (_home, mut again) = beside(
        view.runtime.path(),
        "sessions-connect-2",
        &["--connect", "notes"],
    );
    assert!(
        wait_until(&mut again, BUDGET, |s| s.screen().contains(MARKER)),
        "the reattach never showed the buffer:\n{}",
        again.screen()
    );
    assert!(
        again.screen().contains("unsaved SESSION MARKER"),
        "the first frame lost the unsaved text:\n{}",
        again.screen()
    );
    again.send(b"ggIagain \x1b").unwrap();
    let address = view.address("notes");
    assert!(
        eventually(|| try_remote_expr(&address, "getline(1)").as_deref()
            == Some("again unsaved SESSION MARKER")),
        "the reattached view does not edit the session's server"
    );
    again.send(b":View session detach\r").unwrap();
    let status = again.wait_for_exit(host_deadline(BUDGET));
    assert_eq!(status.map(|status| status.exit_code()), Some(0));
    assert!(
        again
            .screen()
            .contains("view: detached from session 'notes'"),
        "a reattached session is not detachable:\n{}",
        again.screen()
    );
    assert!(running_process(pid), "the server stopped");
}

/// `--connect` alone takes the only session, and attaches beside a view
/// already on it.
#[test]
fn connect_beside_an_attached_view_counts_both() {
    let (home, runtime) = dirs("sessions-beside");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let pid = guard.pid().unwrap();
    view.assert_shows("╰ 1:1 ");
    // a row can be read half drawn, and the startup notice leaves on a timer
    // of its own, so the screen compared is one that has stopped changing
    // with the notice gone
    let mut before = view.session.screen();
    let mut rests = 0;
    assert!(
        eventually(|| {
            let now = view.session.screen();
            let still = now == before && !now.contains("Terminal capabilities");
            rests = if still { rests + 1 } else { 0 };
            before = now;
            rests >= 50
        }),
        "the first view's screen never came to rest"
    );
    let (_home, mut second) = beside(view.runtime.path(), "sessions-beside-2", &["--connect"]);
    assert!(
        wait_until(&mut second, BUDGET, |s| s.screen().contains(MARKER)),
        "the second view never showed the buffer:\n{}",
        second.screen()
    );
    assert_eq!(
        view.session.screen(),
        before,
        "the second view moved the first one's screen"
    );
    let listed = |view: &Launch, uis: &str| {
        let wanted = format!("  work   pid {pid}  ~   0 unsaved   {uis}\n");
        eventually(|| view.run_cli(&["--list"]).out == wanted)
    };
    assert!(
        listed(&view, "attached (2)"),
        "{}",
        view.run_cli(&["--list"]).out
    );
    second.send(b":View session detach\r").unwrap();
    assert!(second.wait_for_exit(host_deadline(BUDGET)).is_some());
    assert!(
        listed(&view, "attached (1)"),
        "{}",
        view.run_cli(&["--list"]).out
    );
    view.type_keys("ggIfirst \x1b");
    view.assert_shows("first SESSION");
}

#[test]
fn connect_with_no_session_running_says_how_to_start_one() {
    let (home, runtime) = dirs("sessions-connect-none");
    let ran = run_view(runtime.path(), home.path(), &["--connect"]);
    assert_refused(
        &ran,
        "no sessions are running. Start one with view --detachable",
    );
}

/// A name nothing answers for is refused in one line, and a stale socket
/// and pid file at the name are removed.
#[test]
fn connect_to_a_session_that_is_not_running_names_it() {
    let (home, runtime) = dirs("sessions-connect-gone");
    let _ = run_view(runtime.path(), home.path(), &["--list"]);
    let dir = sessions_dir(runtime.path());
    drop(std::os::unix::net::UnixListener::bind(dir.join("gone.sock")).unwrap());
    std::fs::write(dir.join("gone.pid"), "1\n").unwrap();
    let ran = run_view(runtime.path(), home.path(), &["--connect", "gone"]);
    assert_refused(&ran, "no session 'gone' is running");
    assert!(!dir.join("gone.sock").exists() && !dir.join("gone.pid").exists());
    let ran = run_view(runtime.path(), home.path(), &["--connect", "nobody"]);
    assert_refused(&ran, "no session 'nobody' is running");
}

/// Every refusal a session flag meets ahead of the terminal is the one
/// line `view: <sentence>` and status 1: a bad name, a `HOST:` with no
/// name, and a state home the sessions directory cannot be kept in.
#[test]
fn session_refusals_are_one_view_line_with_status_1() {
    let (home, runtime) = dirs("sessions-refusals");
    let config = home.join("config");
    let cache = home.join("cache");
    let homes = |state: &Path| {
        vec![
            ("XDG_STATE_HOME", state.as_os_str().to_owned()),
            ("XDG_CONFIG_HOME", config.as_os_str().to_owned()),
            ("XDG_CACHE_HOME", cache.as_os_str().to_owned()),
        ]
    };
    // every refusal names a session under the runtime directory, so a
    // server one let through is ended here
    let _servers = Stray::holding_dir(runtime.path()).if_started();
    let refused = |args: &[&str], state: &Path, line: &str| {
        let env = homes(state);
        let env: Vec<(&str, &std::ffi::OsStr)> =
            env.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        let ran = run_view_in(runtime.path(), home.path(), args, &env);
        assert_refused(&ran, line);
    };
    let state = common::sessions::state_home(runtime.path());
    refused(
        &["--session", "a b"],
        &state,
        "\"a b\" is not a session name: use letters, digits, '.', '_' and '-', with no \
         '-' first",
    );
    refused(
        &["--connect", ":work"],
        &state,
        "\":work\" is no session: give a session name, a socket path, HOST:NAME, or \
         HOST: for the only session on HOST",
    );
    refused(
        &["--connect", "/view/no-such-dir/g.sock"],
        &state,
        "no editor listens on /view/no-such-dir/g.sock",
    );
    let colon = runtime.join("a:b");
    refused(
        &["--detachable"],
        &colon,
        &format!(
            "{} has a ':' in it, which the editor reads as a TCP address",
            colon.join("view/sessions").display()
        ),
    );
    let long = runtime.join("x".repeat(100));
    refused(
        &["--session", "notes"],
        &long,
        &format!(
            "{} is too long for a socket address",
            long.join("view/sessions/notes.sock").display()
        ),
    );
    let bare = runtime.join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    let mut env = homes(&state);
    env.push(("PATH", bare.as_os_str().to_owned()));
    let env: Vec<(&str, &std::ffi::OsStr)> = env.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
    let ran = run_view_in(
        runtime.path(),
        home.path(),
        &["--remote", "devbox", "--session", "work"],
        &env,
    );
    assert_eq!(ran.code, Some(1), "stderr: {}", ran.err);
    assert!(
        ran.err
            .starts_with("view: `--remote devbox` needs the system ssh client"),
        "{:?}",
        ran.err
    );
    let open = runtime.join("open");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o777)).unwrap();
    refused(
        &["--detachable"],
        &open,
        &format!(
            "{} is open to other users; view keeps sessions only in a directory of this \
             user's own that nobody else can read",
            open.display()
        ),
    );
}

#[test]
fn kill_refuses_with_unsaved_buffers() {
    let (home, runtime) = dirs("sessions-kill-unsaved");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--detachable"], "notes");
    view.edit_unsaved();
    view.type_keys(":file notes.md\r");
    view.detach();
    let pid = guard.pid().unwrap();
    let ran = view.run_cli(&["--kill", "notes"]);
    assert_refused(
        &ran,
        "session 'notes' has unsaved changes: notes.md. Use --force to discard them",
    );
    assert!(running_process(pid), "a refused kill stopped the server");
    assert_left_clean_with_unsaved_text(&view.address("notes"));
}

#[test]
fn kill_force_leaves_no_process_socket_or_pid_file() {
    let (home, runtime) = dirs("sessions-kill-force");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--detachable"], "notes");
    view.detach_unsaved();
    let pid = guard.pid().unwrap();
    let ran = view.run_cli(&["--kill", "notes", "--force"]);
    assert_eq!(
        (ran.code, ran.out.as_str(), ran.err.as_str()),
        (Some(0), "", "")
    );
    assert!(
        eventually(|| !running_process(pid)),
        "the server outlived --force"
    );
    assert!(!view.socket("notes").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

#[test]
fn kill_of_a_clean_session_stops_it_and_prints_nothing() {
    let (home, runtime) = dirs("sessions-kill-clean");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    view.detach();
    let pid = guard.pid().unwrap();
    let ran = view.run_cli(&["--kill", "work"]);
    assert_eq!(
        (ran.code, ran.out.as_str(), ran.err.as_str()),
        (Some(0), "", "")
    );
    assert!(
        eventually(|| !running_process(pid)),
        "the server outlived the kill"
    );
    assert!(!view.socket("work").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
    let ran = view.run_cli(&["--kill", "work"]);
    assert_refused(&ran, "no session 'work' is running");
}

/// A stopped server is listed as not answering and kept; `--kill` refuses
/// it, and `--kill --force` kills it by its recorded pid.
#[test]
fn kill_force_stops_a_wedged_server() {
    let (home, runtime) = dirs("sessions-kill-wedged");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let mut view = launch(home, runtime, &["--detachable"], "notes");
    view.detach_unsaved();
    let pid = guard.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-STOP", &pid.to_string()])
        .status();
    let ran = view.run_cli(&["--list"]);
    assert_eq!(ran.out, format!("  notes   pid {pid}  not answering\n"));
    assert!(
        view.socket("notes").exists(),
        "a list removed a wedged session"
    );
    assert_refused(
        &view.run_cli(&["--connect", "notes"]),
        "session 'notes' does not answer",
    );
    let ran = view.run_cli(&["--kill", "notes"]);
    assert_refused(
        &ran,
        "session 'notes' does not answer. Use --force to kill it",
    );
    assert!(
        running_process(pid),
        "an unforced kill signalled the server"
    );
    let ran = view.run_cli(&["--kill", "notes", "--force"]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""));
    assert!(
        eventually(|| !running_process(pid)),
        "the wedged server outlived --force"
    );
    assert!(!view.socket("notes").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

/// A `:restart` nvim refuses over unsaved text leaves the session where it
/// was, and the detach after it is a clean one.
#[test]
fn a_detach_after_a_refused_restart_is_clean() {
    let (home, runtime) = dirs("sessions-refused-restart");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.refused_restart(pid);
    let address = view.address("work");
    view.detach_after_a_refused_restart("work", pid, &address);
}

/// A `:restart` typed again once the text is written restarts the server.
#[test]
fn a_restart_after_a_refused_one_restarts() {
    let (home, runtime) = dirs("sessions-restart-again");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the session wrote its server's pid");
    view.refused_restart(pid);
    view.restart_after_a_refused_one(&mut guard, &view.address("work"), pid);
}

/// A `:restart +qall!` over unsaved text restarts the server, and view
/// shows the restarted one.
#[test]
fn a_restart_with_a_quit_bang_restarts_over_unsaved_text() {
    let (home, runtime) = dirs("sessions-restart-qall");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.edit_unsaved();
    let old = guard.pid().expect("the session wrote its server's pid");
    let address = view.address("work");
    let before = attached(&address);
    view.type_keys(":restart +qall!\r");
    let mut new = None;
    assert!(
        eventually(|| {
            new = common::pid_at(&address).filter(|new| *new != old);
            new.is_some()
        }),
        "the restart left the server:\n{}",
        view.session.screen()
    );
    guard.note(new.unwrap_or(old));
    assert!(
        wait_until(&mut view.session, BUDGET, |s| {
            let screen = s.screen();
            screen.contains(MARKER) && !screen.contains("unsaved SESSION")
        }),
        "view never showed the restarted server:\n{}",
        view.session.screen()
    );
    let _ = assert_attached_anew(&address, before, &mut view.session);
    view.type_keys("ggIagain \x1b");
    view.assert_shows("again SESSION MARKER");
}

/// The server a `:restart` started is the one `--list` shows and `--kill`
/// stops, and the stop leaves no pid file.
#[test]
fn kill_stops_the_server_a_restart_started() {
    let (home, runtime) = dirs("sessions-restart-kill");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let old = guard.pid().expect("the session wrote its server's pid");
    let new = view.restarted(&mut guard, &view.address("work"), old);
    view.detach();
    let ran = view.run_cli(&["--list"]);
    assert_eq!(ran.code, Some(0), "stderr: {}", ran.err);
    assert!(ran.out.contains(&format!("pid {new} ")), "{}", ran.out);
    let ran = view.run_cli(&["--kill", "work"]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""));
    assert!(
        eventually(|| !running_process(new)),
        "the restarted server outlived the kill"
    );
    assert!(!view.socket("work").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

/// A server a `:restart` started that stops answering is listed by its own
/// pid, and `--kill --force` kills it.
#[test]
fn kill_force_stops_a_wedged_server_a_restart_started() {
    let (home, runtime) = dirs("sessions-restart-wedged");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut view = launch(home, runtime, &["--session", "work"], ".");
    view.assert_shows(MARKER);
    let old = guard.pid().expect("the session wrote its server's pid");
    let new = view.restarted(&mut guard, &view.address("work"), old);
    view.detach();
    let _ = Command::new("kill")
        .args(["-STOP", &new.to_string()])
        .status();
    let ran = view.run_cli(&["--list"]);
    assert_eq!(ran.out, format!("  work   pid {new}  not answering\n"));
    let ran = view.run_cli(&["--kill", "work", "--force"]);
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""));
    assert!(
        eventually(|| !running_process(new)),
        "the wedged restarted server outlived --force"
    );
    assert!(!view.socket("work").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

/// A restarted session server that view could not attach to waits under
/// the session's name with no pid file beside its socket. A launch under
/// that name gives it its UI, and starts no second session beside it.
#[test]
fn a_launch_under_a_name_reaches_the_server_waiting_there() {
    use std::os::unix::fs::PermissionsExt;
    let (home, runtime) = dirs("sessions-waiting");
    let _guard = ServerGuard::new(runtime.path(), "work");
    let sessions = common::sessions::sessions_dir(runtime.path());
    std::fs::create_dir_all(&sessions).unwrap();
    let state = common::sessions::state_home(runtime.path());
    for dir in [&state, &state.join("view"), &sessions] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let _waiting = guest(&sessions.join("work.sock"));
    let mut view = launch(home, runtime, &["--session", "work"], "work");
    view.assert_shows("GUEST LINE");
    let listed = view.run_cli(&["--list"]);
    assert_eq!(
        listed.out.lines().count(),
        1,
        "a second session: {:?}",
        listed.out
    );
    assert!(!view.socket("work-2").exists(), "a second server started");
    view.detach();
}
