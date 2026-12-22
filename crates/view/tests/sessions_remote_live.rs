//! Detachable sessions on a remote host, driven through the view binary in
//! a pty: detach, a lost terminal, a quit, a reattach, a dropped forward,
//! and the listing and stopping of the far host's sessions.
//!
//! No sshd is needed: `ssh` on view's `PATH` is `fake-ssh-forward`, which
//! runs the remote command locally under a far runtime directory and state
//! home of its own and serves `-L` forwards as a local relay. Every runtime
//! directory and state home is made before anything is spawned, and every test
//! holds a guard, made before the launch, that kills the far server the far
//! pid file names.
//!
//! Unix only, as detachable sessions are.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

use common::sessions::{
    assert_attached_anew, assert_refused, attached, beside, eventually, init_lua, launch_in,
    run_view_in, running_process, sessions_dir, state_home, Launch, Ran, ServerGuard, BUDGET,
    MARKER,
};
use common::try_remote_expr;
use view_test_support::{host_deadline, ScratchDir};

/// The far host's half of a test: the directory `ssh` resolves to the
/// fixture in, the far user's runtime directory, the file each forward
/// appends its pid to, the file holding how many forwards the link refuses,
/// and a line the far login shell prints first.
struct Far {
    bin: ScratchDir,
    runtime: ScratchDir,
    forwards: PathBuf,
    refusals: PathBuf,
    banner: Option<&'static str>,
}

impl Far {
    fn new(label: &str) -> Self {
        let bin = ScratchDir::new(&format!("{label}-bin")).unwrap();
        std::os::unix::fs::symlink(forward_fixture(), bin.join("ssh")).unwrap();
        let runtime = ScratchDir::for_sockets(&format!("{label}-far")).unwrap();
        let forwards = bin.join("forwards");
        let refusals = bin.join("refusals");
        Self {
            bin,
            runtime,
            forwards,
            refusals,
            banner: None,
        }
    }

    /// Makes the link refuse the next `count` forwards, as a link too slow
    /// for a forward to open in time does.
    fn refuse_forwards(&self, count: u32) {
        std::fs::write(&self.refusals, format!("{count}\n")).unwrap();
    }

    /// The variables view runs under: the fixture first on `PATH`, the far
    /// runtime directory, the forward pid file.
    fn env(&self) -> Vec<(&'static str, OsString)> {
        let mut path = OsString::from(self.bin.path());
        if let Some(rest) = std::env::var_os("PATH") {
            path.push(":");
            path.push(rest);
        }
        let mut env = vec![
            ("PATH", path),
            ("FAKE_SSH_FAR_RUNTIME", self.runtime.path().into()),
            ("FAKE_SSH_FAR_STATE", state_home(self.runtime.path()).into()),
            ("FAKE_SSH_FORWARD_PIDS", self.forwards.clone().into()),
            ("FAKE_SSH_FORWARD_REFUSALS", self.refusals.clone().into()),
        ];
        if let Some(banner) = self.banner {
            env.push(("FAKE_SSH_BANNER", banner.into()));
        }
        env
    }

    /// The far server's pid file guard for the session `name`.
    fn guard(&self, name: &str) -> ServerGuard {
        ServerGuard::new(self.runtime.path(), name)
    }

    fn socket(&self, name: &str) -> PathBuf {
        sessions_dir(self.runtime.path()).join(format!("{name}.sock"))
    }

    fn address(&self, name: &str) -> String {
        self.socket(name).display().to_string()
    }

    /// The pids every forward so far recorded.
    fn forward_pids(&self) -> Vec<u32> {
        std::fs::read_to_string(&self.forwards)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// Starts view with `args` in a fresh home and local runtime directory.
    fn launch(&self, label: &str, args: &[&str]) -> Launch {
        let home = ScratchDir::for_sockets(label).unwrap();
        let runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
        let env = self.env();
        let env: Vec<(&str, &std::ffi::OsStr)> = env
            .iter()
            .map(|(name, value)| (*name, value.as_os_str()))
            .collect();
        launch_in(home, runtime, args, ".", &init_lua(), &env)
    }

    /// `view args` with no terminal, beside `view`'s home and local runtime
    /// directory.
    fn run_cli(&self, view: &Launch, args: &[&str]) -> Ran {
        let env = self.env();
        let env: Vec<(&str, &std::ffi::OsStr)> = env
            .iter()
            .map(|(name, value)| (*name, value.as_os_str()))
            .collect();
        run_view_in(view.runtime.path(), view.home.path(), args, &env)
    }
}

/// Starts the far session `work` with `extra` flags, types unsaved text and
/// detaches, and returns the far server's pid.
fn detached_far_session(
    far: &Far,
    guard: &mut ServerGuard,
    label: &str,
    extra: &[&str],
) -> (Launch, u32) {
    let mut args = vec!["--remote", "devbox", "--session", "work"];
    args.extend_from_slice(extra);
    let mut view = far.launch(label, &args);
    view.edit_unsaved();
    let pid = guard.pid().expect("the far session wrote its server's pid");
    view.type_keys(":View session detach\r");
    assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
    (view, pid)
}

/// Asserts the far server at `address` holds the unsaved text.
fn assert_unsaved_kept(address: &str) {
    assert_eq!(
        try_remote_expr(address, "getline(1)").as_deref(),
        Some("unsaved SESSION MARKER"),
        "the far server lost its buffer"
    );
    assert_eq!(
        try_remote_expr(address, "&modified").as_deref(),
        Some("1"),
        "the text is no longer unsaved"
    );
}

/// Asserts every forward view started has ended and its local socket
/// directory is gone.
fn assert_forwards_ended(far: &Far, view: &Launch) {
    let forwards = far.forward_pids();
    assert!(!forwards.is_empty(), "no forward was started");
    assert!(
        eventually(|| forwards.iter().all(|pid| !running_process(*pid))),
        "a forward outlived view"
    );
    let left: Vec<_> = std::fs::read_dir(view.runtime.path().join("view"))
        .map(|dir| dir.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    assert!(
        left.is_empty(),
        "a forward's socket directory was left: {left:?}"
    );
}

/// The ssh stand-in that serves `-L` forwards.
fn forward_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-fixtures/fake-ssh-forward")
}

/// What the far end sent before it closed reaches the client whole, though
/// the client wrote to it after it closed, as view writes while a far
/// `:detach` sends `error_exit` and closes. The far end sends until the
/// client's buffer is full, so the forward still holds some of it when the
/// write fails.
#[test]
fn a_forward_delivers_what_the_far_end_sent_before_it_closed() {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;
    let dir = ScratchDir::for_sockets("forward-tail").unwrap();
    let (far_path, near_path) = (dir.join("far.sock"), dir.join("near.sock"));
    let listener = UnixListener::bind(&far_path).unwrap();
    let (held_mark, refused_mark) = (dir.join("held"), dir.join("refused"));
    let spec = format!("{}:{}", near_path.display(), far_path.display());
    let forward = Reaped(
        Command::new(forward_fixture())
            .args(["-N", "-L", &spec, "devbox"])
            .env("FAKE_SSH_FORWARD_HELD", &held_mark)
            .env("FAKE_SSH_FORWARD_REFUSED", &refused_mark)
            .spawn()
            .unwrap(),
    );
    let mut near = None;
    assert!(
        eventually(|| {
            near = UnixStream::connect(&near_path).ok();
            near.is_some()
        }),
        "the forward never listened"
    );
    let mut near = near.unwrap();
    near.set_read_timeout(Some(host_deadline(BUDGET))).unwrap();
    near.set_write_timeout(Some(host_deadline(BUDGET))).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut far = None;
    assert!(
        eventually(|| {
            far = listener.accept().ok();
            far.is_some()
        }),
        "the forward never reached the far end"
    );
    let (mut far, _) = far.unwrap();
    far.set_nonblocking(true).unwrap();
    // the client reads nothing yet, so a forward that met a full buffer once
    // stays blocked with bytes in hand
    let mut sent = 0;
    let deadline = std::time::Instant::now() + host_deadline(BUDGET);
    while !held_mark.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the forward kept taking bytes the client never read"
        );
        match far.write(&[b'x'; 65536]) {
            Ok(written) => sent += written,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("the far end could not write: {err}"),
        }
    }
    drop(far);
    // a child another test is starting holds a copy of `far` until it execs,
    // and a write the forward makes before then succeeds, so one key is not
    // enough; a key fails here once the forward has shut that direction
    assert!(
        eventually(|| {
            let _ = near.write(b"k");
            refused_mark.exists()
        }),
        "the forward never met a failed write toward the far end"
    );
    // macOS takes writes to a unix socket whose peer shut its read side
    #[cfg(target_os = "linux")]
    refuses_writes(&near);
    let mut got = Vec::new();
    // a connection reset after the last byte is an end too, so only a read
    // that ran out of time fails here
    if let Err(err) = near.read_to_end(&mut got) {
        assert!(
            !matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
            "the client read {} of {sent} bytes and no end of file",
            got.len()
        );
    }
    drop(forward);
    assert_eq!(got.len(), sent, "the forward lost what the far end sent");
}

/// Asserts the forward takes no more of what `near` writes: a write ends
/// on an error other than a full buffer, or a full buffer stands through
/// ten tries in a row.
#[cfg(target_os = "linux")]
fn refuses_writes(mut near: &std::os::unix::net::UnixStream) {
    use std::io::{ErrorKind, Write};
    near.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + host_deadline(BUDGET);
    let mut full = 0;
    while full < 10 {
        match near.write(b"k") {
            Ok(_) => full = 0,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                full += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => break,
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the forward kept taking writes for a far end that closed"
        );
    }
    near.set_nonblocking(false).unwrap();
}

/// A child this test started, killed and reaped once the test is done
/// with it, a failing one included.
struct Reaped(std::process::Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts the far session `work`, edits unsaved text, leaves it with `how`,
/// and asserts the far editor kept running with the text.
fn leaves_the_far_editor_running(label: &str, how: impl FnOnce(&mut Launch)) {
    let far = Far::new(label);
    let mut guard = far.guard("work");
    let mut view = far.launch(label, &["--remote", "devbox", "--session", "work"]);
    view.edit_unsaved();
    let pid = guard.pid().expect("the far session wrote its server's pid");
    how(&mut view);
    assert!(running_process(pid), "the far server stopped with view");
    assert_unsaved_kept(&far.address("work"));
    assert_forwards_ended(&far, &view);
}

fn detaches_with(command: &str) -> impl FnOnce(&mut Launch) + '_ {
    move |view: &mut Launch| {
        view.type_keys(command);
        assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
        view.assert_shows(
            "view: detached from session 'devbox:work'; reattach with view --connect devbox:work",
        );
    }
}

#[test]
fn view_session_detach_leaves_the_far_editor_running() {
    leaves_the_far_editor_running("far-detach", detaches_with(":View session detach\r"));
}

#[test]
fn typed_detach_leaves_the_far_editor_running() {
    leaves_the_far_editor_running("far-typed-detach", detaches_with(":detach\r"));
}

#[test]
fn a_closed_terminal_leaves_the_far_editor_running() {
    leaves_the_far_editor_running("far-hangup", |view| {
        let view_pid = view.session.pid().unwrap();
        let _ = Command::new("kill")
            .args(["-HUP", &view_pid.to_string()])
            .status();
        let _ = view.exit_code();
    });
}

#[test]
fn quitting_a_far_session_removes_its_socket_and_pid_file() {
    let far = Far::new("far-quit");
    let mut guard = far.guard("work");
    let mut view = far.launch("far-quit", &["--remote", "devbox", "--session", "work"]);
    view.edit_unsaved();
    let pid = guard.pid().expect("the far session wrote its server's pid");
    view.type_keys(":qa!\r");
    assert_eq!(view.exit_code(), 0, "a quit is a clean exit");
    assert!(
        eventually(|| !running_process(pid)),
        "the far server outlived a quit"
    );
    assert!(!far.socket("work").exists(), "the far socket was left");
    assert!(
        eventually(|| !guard.pid_file.exists()),
        "the far pid file was left"
    );
    assert_forwards_ended(&far, &view);
}

/// `:View doctor` in a remote session shows the report for that session:
/// the editor on the far host, and the agent off.
#[test]
fn view_doctor_in_a_far_session_names_the_host_and_the_agent_off() {
    let far = Far::new("far-doctor");
    let mut guard = far.guard("work");
    let mut view = far.launch("far-doctor", &["--remote", "devbox", "--session", "work"]);
    view.assert_shows(MARKER);
    let _ = guard.pid().expect("the far session wrote its server's pid");
    view.type_keys(":View doctor\r");
    view.assert_shows("nvim on devbox");
    view.type_keys("/remote session\r");
    view.assert_shows("off in a remote session: the files are on devbox");
    view.type_keys(":qa!\r");
    assert_eq!(view.exit_code(), 0, "a quit is a clean exit");
}

#[test]
fn the_far_list_shows_a_detached_session_and_its_unsaved_text() {
    let far = Far::new("far-list");
    let mut guard = far.guard("work");
    let (view, pid) = detached_far_session(&far, &mut guard, "far-list", &[]);
    let ran = far.run_cli(&view, &["--list", "devbox"]);
    assert_eq!(ran.code, Some(0), "stderr: {}", ran.err);
    assert_eq!(
        ran.out,
        format!("  work   pid {pid}  ~   1 unsaved   detached\n")
    );
}

/// A far login shell that prints a line before every command, as a chatty
/// `.bashrc` does, leaves the launch, the list and the kill working.
#[test]
fn a_far_login_banner_is_read_past() {
    let mut far = Far::new("far-banner");
    far.banner = Some("welcome to devbox");
    let mut guard = far.guard("work");
    let (view, pid) = detached_far_session(&far, &mut guard, "far-banner", &[]);
    let ran = far.run_cli(&view, &["--list", "devbox"]);
    assert_eq!(ran.code, Some(0), "stderr: {}", ran.err);
    assert_eq!(
        ran.out,
        format!("  work   pid {pid}  ~   1 unsaved   detached\n")
    );
    let ran = far.run_cli(&view, &["--kill", "devbox:work", "--force"]);
    assert_eq!(ran.code, Some(0), "stderr: {}", ran.err);
    assert!(
        eventually(|| !running_process(pid)),
        "the far server still runs"
    );
}

#[test]
fn a_far_host_with_no_editor_is_named_in_one_line() {
    let far = Far::new("far-no-nvim");
    let view = far.launch("far-no-nvim", &["--version"]);
    let no_nvim = ["--nvim-bin", "view-no-such-nvim"];
    for flags in [
        &["--list", "devbox"][..],
        &["--connect", "devbox:work"],
        &["--kill", "devbox:work"],
    ] {
        let mut args = flags.to_vec();
        args.extend_from_slice(&no_nvim);
        let ran = far.run_cli(&view, &args);
        assert_refused(&ran, "devbox has no view-no-such-nvim to run");
    }
    let mut launched = far.launch(
        "far-no-nvim-launch",
        &[
            "--remote",
            "devbox",
            "--session",
            "work",
            "--nvim-bin",
            "view-no-such-nvim",
        ],
    );
    assert_eq!(
        launched.exit_code(),
        1,
        "a far host with no editor is a failure"
    );
    launched.assert_shows("view: devbox has no view-no-such-nvim to run");
}

#[test]
fn connect_restores_a_far_screen_with_unsaved_text() {
    let far = Far::new("far-connect");
    let mut guard = far.guard("work");
    let (view, pid) =
        detached_far_session(&far, &mut guard, "far-connect", &["--ssh-port", "2222"]);
    let mut view = view;
    view.assert_shows(
        "view: detached from session 'devbox:work'; reattach with view --connect devbox:work --ssh-port 2222",
    );
    view.assert_shows("view: starting session on devbox");
    let mut again = far.launch(
        "far-connect-again",
        &["--connect", "devbox:work", "--ssh-port", "2222"],
    );
    again.assert_shows("unsaved SESSION MARKER");
    again.type_keys(":View session detach\r");
    assert_eq!(again.exit_code(), 0, "a detach is a clean exit");
    again.assert_shows(
        "view: detached from session 'devbox:work'; reattach with view --connect devbox:work --ssh-port 2222",
    );
    again.assert_shows("view: reaching devbox");
    assert_eq!(guard.pid(), Some(pid), "the far server was started again");
    assert!(running_process(pid), "the far server stopped with view");
    assert_unsaved_kept(&far.address("work"));
    assert_forwards_ended(&far, &again);
}

#[test]
fn connect_to_a_far_session_that_is_not_running_names_the_host_and_session() {
    let far = Far::new("far-connect-none");
    let view = far.launch("far-connect-none", &["--version"]);
    let ran = far.run_cli(&view, &["--connect", "devbox:gone"]);
    assert_refused(&ran, "no session 'devbox:gone' is running");
}

#[test]
fn kill_refuses_unsaved_far_text_until_forced() {
    let far = Far::new("far-kill");
    let mut guard = far.guard("work");
    let (view, pid) = detached_far_session(&far, &mut guard, "far-kill", &[]);
    let ran = far.run_cli(&view, &["--kill", "devbox:work"]);
    assert_refused(
        &ran,
        "session 'devbox:work' has unsaved changes: [No Name]. Use --force to discard them",
    );
    assert!(running_process(pid), "an unforced kill stopped the server");
    let ran = far.run_cli(&view, &["--kill", "devbox:work", "--force"]);
    assert_eq!(
        (ran.code, ran.out.as_str()),
        (Some(0), ""),
        "stderr: {}",
        ran.err
    );
    assert!(
        eventually(|| !running_process(pid)),
        "the far server still runs"
    );
    assert!(!far.socket("work").exists(), "the far socket was left");
    let ran = far.run_cli(&view, &["--kill", "devbox:work"]);
    assert_refused(&ran, "no session 'devbox:work' is running");
}

/// A `:restart` in a far session comes back to the restarted far editor
/// through a new forward, never to a session of the same name on this
/// host, and the far session can still be listed and stopped.
#[test]
fn a_restart_in_a_far_session_reattaches_to_the_far_editor() {
    let far = Far::new("far-restart");
    let mut guard = far.guard("work");
    let mut view = far.launch("far-restart", &["--remote", "devbox", "--session", "work"]);
    view.assert_shows(MARKER);
    let old = guard.pid().expect("the far session wrote its server's pid");
    let mut local_guard = ServerGuard::new(view.runtime.path(), "work");
    let (_local_home, mut local) = beside(
        view.runtime.path(),
        "far-restart-local",
        &["--session", "work"],
    );
    let local_address = view.address("work");
    assert!(
        eventually(|| try_remote_expr(&local_address, "1").is_some()),
        "the local session never answered:\n{}",
        local.screen()
    );
    let local_pid = local_guard.pid().expect("the local session wrote its pid");
    local.send(b":View session detach\r").unwrap();
    assert!(local
        .wait_for_exit(view_test_support::host_deadline(BUDGET))
        .is_some());
    let forwards = far.forward_pids().len();
    let before = attached(&far.address("work"));
    view.type_keys(":restart\r");
    assert!(
        eventually(|| guard
            .pid()
            .is_some_and(|pid| pid != old && running_process(pid))),
        "the restarted far server wrote no pid file:\n{}",
        view.session.screen()
    );
    let new = guard.pid().unwrap();
    assert!(
        eventually(|| far.forward_pids().len() > forwards),
        "no forward was opened to the restarted server"
    );
    let _ = assert_attached_anew(&far.address("work"), before, &mut view.session);
    view.assert_shows(MARKER);
    view.type_keys("ggIfar \x1b");
    view.assert_shows("far SESSION MARKER");
    assert!(
        eventually(
            || try_remote_expr(&far.address("work"), "getline(1)").as_deref()
                == Some("far SESSION MARKER")
        ),
        "the keys did not reach the restarted far server"
    );
    assert_eq!(
        try_remote_expr(&local_address, "getpid()"),
        Some(local_pid.to_string())
    );
    assert_eq!(
        try_remote_expr(&local_address, "len(nvim_list_uis())").as_deref(),
        Some("0"),
        "view attached to the local session of the same name"
    );
    let ran = far.run_cli(&view, &["--kill", "devbox:work", "--force"]);
    assert_eq!(ran.code, Some(0), "stderr: {}", ran.err);
    assert!(
        eventually(|| !running_process(new)),
        "the far server still runs"
    );
}

/// `:connect PATH` in a far session is refused: the path would name a
/// socket on this host.
#[test]
fn connect_to_a_path_in_a_far_session_is_refused() {
    let far = Far::new("far-connect-path");
    let mut guard = far.guard("work");
    let mut view = far.launch(
        "far-connect-path",
        &["--remote", "devbox", "--session", "work"],
    );
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the far session wrote its server's pid");
    view.type_keys(":connect /view/no-such.sock\r");
    view.assert_shows(":connect reaches a socket on this host");
    view.type_keys("ggIstill \x1b");
    view.assert_shows("still SESSION MARKER");
    assert_eq!(guard.pid(), Some(pid));
}

#[test]
fn a_dropped_forward_reconnects_to_the_same_far_editor() {
    let far = Far::new("far-drop");
    let mut guard = far.guard("work");
    let mut view = far.launch("far-drop", &["--remote", "devbox", "--session", "work"]);
    view.edit_unsaved();
    let pid = guard.pid().expect("the far session wrote its server's pid");
    let first = far.forward_pids();
    let [forward] = first.as_slice() else {
        panic!("one forward expected: {first:?}");
    };
    let before = attached(&far.address("work"));
    let _ = Command::new("kill")
        .args(["-KILL", &forward.to_string()])
        .status();
    assert!(
        eventually(|| far.forward_pids().len() == 2),
        "no forward was opened again:\n{}",
        view.session.screen()
    );
    let _ = assert_attached_anew(&far.address("work"), before, &mut view.session);
    view.type_keys("AAGAIN\x1b");
    view.assert_shows("unsaved SESSION MARKERAGAIN");
    assert_eq!(guard.pid(), Some(pid), "the far server was started again");
    view.type_keys(":View session detach\r");
    assert_eq!(view.exit_code(), 0, "a detach is a clean exit");
    assert!(running_process(pid), "the far server stopped with view");
    assert_forwards_ended(&far, &view);
}

/// A `:restart` nvim refuses over unsaved text in a far session leaves the
/// session where it was, and the detach after it is a clean one.
#[test]
fn a_detach_after_a_refused_far_restart_is_clean() {
    let far = Far::new("far-refused-restart");
    let mut guard = far.guard("work");
    let mut view = far.launch(
        "far-refused-restart",
        &["--remote", "devbox", "--session", "work"],
    );
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the far session wrote its server's pid");
    view.refused_restart(pid);
    view.detach_after_a_refused_restart("devbox:work", pid, &far.address("work"));
}

/// A far `:restart` typed again once the text is written restarts the far
/// server.
#[test]
fn a_far_restart_after_a_refused_one_restarts() {
    let far = Far::new("far-restart-again");
    let mut guard = far.guard("work");
    let mut view = far.launch(
        "far-restart-again",
        &["--remote", "devbox", "--session", "work"],
    );
    view.assert_shows(MARKER);
    let pid = guard.pid().expect("the far session wrote its server's pid");
    view.refused_restart(pid);
    view.restart_after_a_refused_one(&mut guard, &far.address("work"), pid);
}

/// Restarts the far session `work` over a link that never lets a forward
/// open, and returns its guard and the pid of the restarted editor left
/// waiting at the session's socket, once view has exited naming the command
/// that reaches it, beside the view that exited, which holds every server
/// under the far runtime until it drops. The link lets forwards open again.
fn strand(far: &Far, label: &str) -> (ServerGuard, Launch, u32) {
    let mut guard = far.guard("work");
    let mut view = far.launch(label, &["--remote", "devbox", "--session", "work"]);
    view.assert_shows(MARKER);
    let old = guard.pid().expect("the far session wrote its server's pid");
    far.refuse_forwards(1000);
    view.type_keys(":restart\r");
    assert_eq!(
        view.exit_code(),
        1,
        "a restart no reattach reached is a failure"
    );
    view.assert_shows("view --connect devbox:work");
    let mut waiting = None;
    assert!(
        eventually(|| {
            waiting = common::pid_at(&far.address("work")).filter(|pid| *pid != old);
            waiting.is_some()
        }),
        "no restarted far editor answers at the session's socket"
    );
    let waiting = waiting.unwrap();
    guard.note(waiting);
    far.refuse_forwards(0);
    let ran = far.run_cli(&view, &["--list", "devbox"]);
    assert_eq!(ran.code, Some(0), "stderr: {}", ran.err);
    assert!(
        ran.out.starts_with(&format!("  work   pid {waiting}  ")),
        "the far list does not show the waiting editor: {}",
        ran.out
    );
    (guard, view, waiting)
}

/// Asserts `again` is on the far editor `waiting`, which then writes its
/// pid file, and that the host runs that one session alone.
fn assert_on_the_waiting_editor(
    far: &Far,
    again: &mut Launch,
    guard: &mut ServerGuard,
    waiting: u32,
) {
    again.assert_shows(MARKER);
    assert!(
        eventually(|| guard.pid() == Some(waiting)),
        "the waiting editor never wrote its pid file"
    );
    again.type_keys("ggIback \x1b");
    again.assert_shows("back SESSION MARKER");
    let ran = far.run_cli(again, &["--list", "devbox"]);
    assert_eq!(ran.out.lines().count(), 1, "a second session: {}", ran.out);
    again.type_keys(":qa!\r");
    assert_eq!(again.exit_code(), 0, "a quit is a clean exit");
}

/// A far `:restart` over a link that never lets a forward open leaves the
/// restarted far editor waiting for a view, and view exits naming the
/// command that reaches it. That command attaches to the waiting editor,
/// which then starts and writes its pid file, and the far list shows it.
#[test]
fn a_far_restart_that_cannot_reconnect_leaves_the_editor_reachable_by_name() {
    let far = Far::new("far-restart-stranded");
    let (mut guard, _left, waiting) = strand(&far, "far-restart-stranded");
    let mut again = far.launch("far-restart-stranded-again", &["--connect", "devbox:work"]);
    assert_on_the_waiting_editor(&far, &mut again, &mut guard, waiting);
}

/// A launch under the session's name on the far host reaches the restarted
/// editor a far `:restart` left waiting there, and starts no second session.
#[test]
fn a_far_launch_under_a_name_reaches_the_restarted_editor_waiting_there() {
    let far = Far::new("far-restart-relaunch");
    let (mut guard, _left, waiting) = strand(&far, "far-restart-relaunch");
    let mut again = far.launch(
        "far-restart-relaunch-again",
        &["--remote", "devbox", "--session", "work"],
    );
    assert_on_the_waiting_editor(&far, &mut again, &mut guard, waiting);
}

/// A far `:restart` over a link that fails its first forwards keeps trying,
/// says so, and reattaches to the restarted editor once a forward opens.
#[test]
fn a_far_restart_over_a_slow_link_reattaches_once_a_forward_opens() {
    let far = Far::new("far-restart-slow");
    let mut guard = far.guard("work");
    let mut view = far.launch(
        "far-restart-slow",
        &["--remote", "devbox", "--session", "work"],
    );
    view.assert_shows(MARKER);
    let old = guard.pid().expect("the far session wrote its server's pid");
    far.refuse_forwards(2);
    view.type_keys(":restart\r");
    // the notice wraps inside its box before the attempt count
    view.assert_shows("The restarted editor does not answer yet. Reconnecting");
    view.assert_shows("(2/5).");
    view.assert_shows(MARKER);
    assert!(
        eventually(|| guard.pid().is_some_and(|pid| pid != old)),
        "the restarted far editor never wrote its pid file"
    );
    if let Some(pid) = guard.pid() {
        guard.note(pid);
    }
    view.type_keys("ggIback \x1b");
    view.assert_shows("back SESSION MARKER");
    let ran = far.run_cli(&view, &["--list", "devbox"]);
    assert_eq!(ran.out.lines().count(), 1, "a second session: {}", ran.out);
    view.type_keys(":qa!\r");
    assert_eq!(view.exit_code(), 0, "a quit is a clean exit");
}
