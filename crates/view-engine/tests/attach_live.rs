//! [`Engine::attach`] and [`Engine::reattach`] against live engines: a
//! headless server this file starts, and an engine's own child after
//! `:detach` and `:restart`.
//!
//! Every server listens in a scratch directory. A server this file started
//! is killed and reaped on drop, and the one `:restart` starts, which is no
//! child of this process, is killed by the pid it reported, once its command
//! line shows it is still an nvim.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rmpv::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use view_core::msg::{EngineLeave, EngineRequest, Msg, ReplyValue};
use view_engine::nvim_api::{ORPHAN_FUSE_CHUNK, ORPHAN_FUSE_MS};
use view_engine::process::{
    AttachTarget, Engine, EngineAddr, EngineConfig, ADOPTED_QUIT_BOUND, JOB_KILL_GRACE,
};
use view_engine::EngineError;
use view_test_support::reap::{ChildGuard, Stray, StrayLedger};
use view_test_support::ScratchDir;

/// The ceiling on any one wait here.
const WAIT: Duration = Duration::from_secs(10);

/// Set on the re-executed copy to the case it runs.
const CASE: &str = "VIEW_ENGINE_ATTACH_CASE";

fn wait() -> Duration {
    view_test_support::host_deadline(WAIT)
}

/// A headless server this file started, killed and reaped on drop.
type Server = ChildGuard;

/// The pid of the server `:restart` started on `sock` in place of `old`,
/// and a guard on every server listening there, made before the wait so a
/// server that never answers is ended too.
fn restarted(sock: &Path, old: u32) -> (u32, Stray) {
    let guard = Stray::holding(sock.to_string_lossy());
    let mut found = None;
    until("no restarted server answered", || {
        found = served_by(sock).filter(|&pid| pid != old);
        found.is_some()
    });
    guard.assert_held();
    (found.unwrap(), guard)
}

/// The pid `getpid()` answers with on a fresh connection to `sock`, each
/// step bounded.
fn served_by(sock: &Path) -> Option<u32> {
    use rustix::net::{sockopt, AddressFamily, SocketAddrUnix, SocketType};
    let step = Duration::from_millis(200);
    let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None).ok()?;
    sockopt::set_socket_timeout(&fd, sockopt::Timeout::Send, Some(step)).ok()?;
    sockopt::set_socket_timeout(&fd, sockopt::Timeout::Recv, Some(step)).ok()?;
    rustix::net::connect(&fd, &SocketAddrUnix::new(sock).ok()?).ok()?;
    let mut stream = std::os::unix::net::UnixStream::from(fd);
    let request = Value::Array(vec![
        Value::from(0),
        Value::from(1),
        Value::from("nvim_call_function"),
        Value::Array(vec![Value::from("getpid"), Value::Array(vec![])]),
    ]);
    rmpv::encode::write_value(&mut stream, &request).ok()?;
    match rmpv::decode::read_value(&mut stream).ok()? {
        Value::Array(reply) if reply.len() == 4 && reply[1] == Value::from(1) => {
            reply[3].as_u64().and_then(|pid| u32::try_from(pid).ok())
        }
        _ => None,
    }
}

/// A headless server listening on `sock`, with `args` after the isolated
/// config's own, once it accepts.
fn server(sock: &Path, args: &[&str]) -> Server {
    let cfg = EngineConfig::isolated();
    view_engine::env::prepare_empty_search_path().unwrap();
    view_engine::env::prepare_hermetic_home().unwrap();
    let mut command = Command::new(&cfg.nvim_bin);
    for (name, value) in cfg.env_plan() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let child = command
        .arg("--listen")
        .arg(sock)
        .args(["--headless", "--clean"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the pinned nvim must be on PATH");
    let server = ChildGuard::new(child, sock.to_string_lossy());
    let deadline = Instant::now() + wait();
    while std::os::unix::net::UnixStream::connect(sock).is_err() {
        assert!(Instant::now() < deadline, "the server never accepted");
        std::thread::sleep(Duration::from_millis(20));
    }
    server
}

fn target(sock: &Path, detachable: bool) -> AttachTarget {
    AttachTarget::new(EngineAddr::Socket(sock.to_path_buf()), detachable)
}

fn eval(engine: &Engine, expr: &str) -> Value {
    engine
        .handle
        .request_timeout("nvim_eval", vec![Value::from(expr)], wait())
        .unwrap()
}

/// The orphan fuse's autocommands on the engine.
fn fuses(engine: &Engine) -> Value {
    lua(
        engine,
        "local ok, found = pcall(vim.api.nvim_get_autocmds, { group = 'view_orphan_fuse' }) return ok and #found or 0",
    )
}

fn lua(engine: &Engine, chunk: &str) -> Value {
    engine
        .handle
        .request_timeout(
            "nvim_exec_lua",
            vec![Value::from(chunk), Value::Array(vec![])],
            wait(),
        )
        .unwrap()
}

/// Waits for `done` within [`WAIT`].
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + wait();
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn server_exit(server: &mut Server) -> std::process::ExitStatus {
    let mut status = None;
    until("the server never exited", || {
        status = server.child().try_wait().unwrap();
        status.is_some()
    });
    status.unwrap()
}

/// An engine with a UI attached, a modified unnamed buffer, and then
/// detached, so its child keeps running with no channel to view.
fn detached(cfg: EngineConfig) -> Engine {
    let engine = Engine::spawn(cfg).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    lua(
        &engine,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'changed'})",
    );
    let _ = engine.handle.command("detach");
    assert!(
        engine.handle.wait_until_settled(wait()),
        "detach closed no channel"
    );
    engine
}

/// A spawned engine with a UI and the bridge view registers, whose
/// `VimLeavePre` hook says a quit is a restart's.
fn bridged_spawn() -> Engine {
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    engine
        .handle
        .register_bridge(engine.api_info.channel_id)
        .unwrap();
    engine
}

fn own_target(engine: &Engine) -> (AttachTarget, PathBuf) {
    let Some(EngineAddr::Socket(sock)) = engine.addr() else {
        panic!("a local engine has a socket");
    };
    (target(sock, false), sock.clone())
}

#[test]
fn attach_to_a_listen_server_completes_the_handshake() {
    let scratch = ScratchDir::for_sockets("attach-handshake").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let mut server = server(&sock, &["-n"]);
    let engine = Engine::attach(&target(&sock, false), &EngineConfig::isolated()).unwrap();
    assert!(engine.api_info.channel_id > 0);
    assert_eq!(engine.pid(), server.id());
    assert_eq!(engine.addr(), Some(&EngineAddr::Socket(sock.clone())));
    assert_eq!(eval(&engine, "1 + 1"), Value::from(2));
    assert_eq!(fuses(&engine), Value::from(0), "an attach installs nothing");
    let err = engine.shutdown().unwrap_err();
    assert!(err.to_string().contains("no child of view"), "{err}");
    assert!(
        server_exit(&mut server).success(),
        "an adopted server quits with its engine"
    );
}

#[test]
fn servername_is_known_after_vim_enter() {
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    until("VimEnter never fired", || {
        eval(&engine, "v:vim_did_enter") == Value::from(1)
    });
    let servername = eval(&engine, "v:servername");
    let servername = PathBuf::from(servername.as_str().unwrap());
    assert_eq!(engine.addr(), Some(&EngineAddr::Socket(servername)));
}

#[test]
fn reattach_keeps_an_owned_child_and_its_buffers() {
    let engine = detached(EngineConfig::isolated());
    let pid = engine.pid();
    let (target, _) = own_target(&engine);
    let engine = engine
        .reattach(&target, &EngineConfig::isolated(), None)
        .unwrap();
    assert_eq!(
        engine.pid(),
        pid,
        "the child view spawned is still the engine"
    );
    assert_eq!(
        lua(
            &engine,
            "return vim.api.nvim_buf_get_lines(0, 0, -1, false)"
        ),
        Value::Array(vec![Value::from("changed")])
    );
    assert_eq!(eval(&engine, "&modified"), Value::from(1));
    assert_eq!(
        fuses(&engine),
        Value::from(0),
        "view's own child carries no fuse"
    );
    let exit = engine.shutdown().unwrap();
    assert!(
        exit.status.code().is_some(),
        "the child is still view's to reap"
    );
}

#[test]
fn an_engine_attached_beside_its_own_child_takes_it_over() {
    let mut old = detached(EngineConfig::isolated());
    let pid = old.pid();
    let (target, sock) = own_target(&old);
    let mut fresh = Engine::attach_replacing(&target, &EngineConfig::isolated(), None).unwrap();
    old.hand_over(&mut fresh);
    drop(old);
    assert_eq!(
        fresh.pid(),
        pid,
        "the child view spawned is still the engine"
    );
    assert!(sock.exists(), "the socket directory moved with the child");
    assert_eq!(eval(&fresh, "&modified"), Value::from(1));
    let exit = fresh.shutdown().unwrap();
    assert!(
        exit.status.code().is_some(),
        "the child is still view's to reap"
    );
}

#[test]
fn an_engine_attached_elsewhere_leaves_the_old_child_to_its_engine() {
    let scratch = ScratchDir::for_sockets("attach-hand-over").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let _server = server(&sock, &["-n"]);
    let mut old = detached(EngineConfig::isolated());
    let pid = old.pid();
    let (_, own) = own_target(&old);
    let mut fresh =
        Engine::attach_replacing(&target(&sock, true), &EngineConfig::isolated(), None).unwrap();
    old.hand_over(&mut fresh);
    assert!(
        own.exists(),
        "the socket directory moved to the fresh engine"
    );
    drop(old);
    until("the old child outlived its engine", || {
        !view_proc::pid_running(pid)
    });
    assert!(own.exists(), "the fresh engine still holds the directory");
    drop(fresh);
    assert!(
        !own.exists(),
        "the directory goes with the engine it moved to"
    );
}

/// The re-executed half. A no-op in an ordinary run.
#[test]
fn the_reattached_view() {
    let Some(case) = std::env::var_os(CASE) else {
        return;
    };
    match case.to_str() {
        Some("socket-dir") => the_socket_dir_moves_with_a_reattach(),
        Some("failed") => a_failed_reattach_leaves_the_engine_whole(),
        Some("forwarded") => an_engine_attached_through_a_forward_reaches_the_far_server(),
        Some("forward-dropped") => a_dropped_forward_ends_the_engine_and_spares_the_far_server(),
        Some("far-launch") => a_launched_far_session_is_attached_and_outlives_its_engine(),
        Some("forward-refused") => a_refused_forward_names_what_the_client_said(),
        other => panic!("no case {other:?}"),
    }
}

fn the_socket_dir_moves_with_a_reattach() {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let cfg = || {
        EngineConfig::isolated()
            .with_default_address_link(true)
            .with_isolated_sockets(false)
    };
    let engine = detached(cfg());
    let link = runtime.join(format!("nvim.{}.0", engine.pid()));
    let (target, sock) = own_target(&engine);
    let engine = engine.reattach(&target, &cfg(), None).unwrap();
    assert!(sock.exists(), "the socket outlived the old connection");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        sock,
        "the link still names it"
    );
    drop(engine);
    assert!(!sock.exists(), "{sock:?} outlived the reattached engine");
    assert!(link.symlink_metadata().is_err(), "{link:?} outlived it");
}

fn a_failed_reattach_leaves_the_engine_whole() {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let cfg = || {
        EngineConfig::isolated()
            .with_default_address_link(true)
            .with_isolated_sockets(false)
    };
    let engine = detached(cfg());
    let pid = engine.pid();
    let link = runtime.join(format!("nvim.{pid}.0"));
    let (_, sock) = own_target(&engine);
    let nowhere = runtime.join("nowhere.sock");
    let short = cfg().with_handshake_timeout(Duration::from_millis(200));
    let Err(err) = engine.reattach(&target(&nowhere, false), &short, None) else {
        panic!("nothing listens at {nowhere:?}");
    };
    assert!(
        view_test_support::pid_running(pid),
        "{err}: the child was ended"
    );
    assert!(sock.exists(), "{err}: the socket was removed");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        sock,
        "the link was removed"
    );
    let (engine, err) = err.into_parts();
    assert!(
        matches!(&err, EngineError::Io(io) if io.kind() == std::io::ErrorKind::TimedOut),
        "{err}"
    );
    assert_eq!(engine.pid(), pid, "the engine handed back is the same one");
    assert_eq!(engine.addr(), Some(&EngineAddr::Socket(sock.clone())));
    drop(engine);
    assert!(
        !sock.exists(),
        "the engine handed back still owns its socket"
    );
    assert!(link.symlink_metadata().is_err(), "and its link");
}

/// The ssh stand-in that serves `-L` forwards.
fn forwarding_ssh() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-fixtures/fake-ssh-forward")
}

fn a_refused_forward_names_what_the_client_said() {
    let refusing =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-fixtures/fake-ssh-reject");
    let remote = view_engine::process::RemoteSpec::new("devbox").with_ssh_bin(refusing);
    let far = PathBuf::from("/view/far.sock");
    let target = AttachTarget::new(EngineAddr::forwarded(remote, far), true);
    let err = Engine::attach(&target, &EngineConfig::isolated())
        .err()
        .expect("a refused forward attached");
    assert!(
        err.to_string().contains("Permission denied (publickey)"),
        "{err}"
    );
}

/// The pids `FAKE_SSH_FORWARD_PIDS` collected.
fn forward_pids() -> Vec<u32> {
    let file = std::env::var_os("FAKE_SSH_FORWARD_PIDS").unwrap();
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(|pid| pid.parse().unwrap())
        .collect()
}

fn an_engine_attached_through_a_forward_reaches_the_far_server() {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let scratch = ScratchDir::for_sockets("attach-far").unwrap();
    let far = scratch.path().join("far.sock");
    let mut server = server(&far, &["-n"]);
    let remote = view_engine::process::RemoteSpec::new("devbox").with_ssh_bin(forwarding_ssh());
    let target = AttachTarget::new(EngineAddr::forwarded(remote, far.clone()), true);
    let engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
    assert_eq!(engine.pid(), server.id(), "getpid crossed the forward");
    let forwards = forward_pids();
    assert_eq!(forwards.len(), 1, "one forward per attach: {forwards:?}");
    let views = runtime.join("view");
    let own = |views: &Path| {
        std::fs::read_dir(views)
            .map(|dirs| dirs.count())
            .unwrap_or_default()
    };
    assert_eq!(
        own(&views),
        1,
        "the forward's socket sits in a directory of view's"
    );
    drop(engine);
    until("the forward outlived its engine", || {
        !view_proc::pid_running(forwards[0])
    });
    assert_eq!(own(&views), 0, "the forward's socket directory outlived it");
    assert!(
        server.child().try_wait().unwrap().is_none(),
        "the far server of a detachable session keeps running"
    );
}

fn a_dropped_forward_ends_the_engine_and_spares_the_far_server() {
    let scratch = ScratchDir::for_sockets("attach-far-drop").unwrap();
    let far = scratch.path().join("far.sock");
    let mut server = server(&far, &["-n"]);
    let remote = view_engine::process::RemoteSpec::new("devbox").with_ssh_bin(forwarding_ssh());
    let target = AttachTarget::new(EngineAddr::forwarded(remote, far), false);
    let cfg = EngineConfig::isolated().with_shutdown_timeout(Duration::from_millis(300));
    let mut engine = Engine::attach(&target, &cfg).unwrap();
    let err = engine.kill_exit().unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");
    assert!(
        server.child().try_wait().unwrap().is_none(),
        "a far server was signalled"
    );
    let forward = forward_pids()[0];
    view_proc::kill_pid(forward, || true).unwrap();
    let mut report = None;
    until("the engine never saw its forward end", || {
        report = engine.leave_report_if_exited();
        report.is_some()
    });
    assert_eq!(report.unwrap().1, EngineLeave::Unannounced);
    assert!(
        server.child().try_wait().unwrap().is_none(),
        "the far server ended with the forward"
    );
}

fn a_launched_far_session_is_attached_and_outlives_its_engine() {
    // the isolated config unsets `XDG_STATE_HOME` on the far side, so the
    // far sessions are kept under the home the re-executed case runs in
    let far_state = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".local/state");
    let nvim = EngineConfig::default().nvim_bin;
    let remote = view_engine::process::RemoteSpec::new("devbox")
        .with_ssh_bin(forwarding_ssh())
        .with_remote_nvim_bin(nvim.to_str().unwrap());
    let cfg = || {
        EngineConfig::isolated()
            .with_remote(remote.clone())
            .with_late_attach(80, 24)
    };
    let far = view_engine::sessions::launch_remote(&cfg(), "work", "").unwrap();
    let sessions = far_state.join("view").join("sessions");
    let _far_server = Stray::new(far.pid(), sessions.join("work.sock").to_string_lossy());
    assert_eq!(far.name(), "work");
    let engine = Engine::spawn(cfg().with_connect(far.started())).unwrap();
    assert_eq!(
        engine.pid(),
        far.pid(),
        "the server attached to is the one started"
    );
    assert!(
        sessions.join("work.pid").exists(),
        "the far pid file is missing"
    );
    drop(engine);
    assert!(
        view_proc::pid_running(far.pid()),
        "the far server ended with the engine attached to it"
    );
    view_proc::kill_pid(far.pid(), || true).unwrap();
}

/// Runs the re-executed `case` with a private runtime directory and home.
fn reexec(case: &str) {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::for_sockets(&format!("attach-{case}")).unwrap();
    let runtime = scratch.path().join("rt");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let far_runtime = scratch.path().join("far-rt");
    std::fs::create_dir_all(&far_runtime).unwrap();
    std::fs::set_permissions(&far_runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let log = scratch.path().join("out.log");
    let strays = StrayLedger::new(scratch.path());
    let (strays_var, strays_file) = strays.env();
    let mut child = ChildGuard::new(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_reattached_view", "--nocapture"])
            .env(CASE, case)
            .env(strays_var, strays_file)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("FAKE_SSH_FORWARD_PIDS", scratch.path().join("forwards"))
            .env("FAKE_SSH_FAR_RUNTIME", &far_runtime)
            .env("HOME", scratch.path().join("home"))
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(std::fs::File::create(scratch.path().join("err.log")).unwrap())
            .spawn()
            .unwrap(),
        "the_reattached_view",
    );
    let mut status = None;
    until("the re-executed case never finished", || {
        status = child.child().try_wait().unwrap();
        status.is_some()
    });
    assert!(
        status.unwrap().success(),
        "{}{}",
        std::fs::read_to_string(&log).unwrap(),
        std::fs::read_to_string(scratch.path().join("err.log")).unwrap()
    );
}

#[test]
fn a_reattach_to_the_same_path_keeps_the_socket_and_its_link() {
    reexec("socket-dir");
}

#[test]
fn a_failed_reattach_hands_back_the_engine() {
    reexec("failed");
}

#[test]
fn an_engine_attaches_through_an_ssh_forward_and_ends_it_on_drop() {
    reexec("forwarded");
}

#[test]
fn a_dropped_forward_is_an_unannounced_leave_of_a_far_server_left_running() {
    reexec("forward-dropped");
}

#[test]
fn a_far_session_is_started_through_ssh_and_attached_through_a_forward() {
    reexec("far-launch");
}

#[test]
fn a_forward_the_client_refuses_reports_the_clients_last_line() {
    reexec("forward-refused");
}

#[test]
fn a_restarted_server_is_adopted_at_the_old_address() {
    let mut engine = bridged_spawn();
    let old = engine.pid();
    let (target, sock) = own_target(&engine);
    engine.hold_socket();
    let _ = engine.handle.command("restart");
    let (restarted_pid, _stray) = restarted(&sock, old);
    assert!(
        engine.handle.wait_until_settled(wait()),
        "restart closed no channel"
    );
    // exited and unreaped, so the report's reap is the one that would
    // remove the directory
    until("the old server never exited", || {
        view_test_support::process_state(old).as_deref() == Some("Z")
    });
    let (_, leave) = engine.leave_report();
    assert_eq!(
        leave,
        EngineLeave::Restarting {
            listen: sock.to_string_lossy().into_owned()
        }
    );
    assert!(
        sock.exists(),
        "the old server's reap removed the new one's socket"
    );
    let engine = engine
        .reattach(&target, &EngineConfig::isolated(), Some(old))
        .unwrap();
    let new = engine.pid();
    assert_eq!(
        new, restarted_pid,
        "the restarted server is the one adopted"
    );
    assert!(
        !view_test_support::pid_running(old),
        "the old server is reaped"
    );
    drop(engine);
    until("the adopted server outlived its engine", || {
        !view_test_support::pid_running(new)
    });
    assert!(!sock.exists(), "the socket outlived the reattached engine");
}

/// A stop read through a failed write, before anything holds the socket,
/// reaps the old server with the restarted one listening in its directory.
#[test]
fn a_stop_read_before_the_reattach_keeps_the_restarted_servers_socket() {
    let mut engine = bridged_spawn();
    let old = engine.pid();
    let (target, sock) = own_target(&engine);
    let _ = engine.handle.command("restart");
    let _stray = restarted(&sock, old);
    assert!(
        engine.handle.wait_until_settled(wait()),
        "restart closed no channel"
    );
    until("the old server never exited", || {
        view_test_support::process_state(old).as_deref() == Some("Z")
    });
    assert!(engine.leave_report_if_exited().is_some(), "no stop to read");
    assert!(
        sock.exists(),
        "the old server's reap removed the new one's socket"
    );
    drop(
        engine
            .reattach(&target, &EngineConfig::isolated(), Some(old))
            .unwrap(),
    );
}

#[test]
fn a_reattach_in_place_of_an_adopted_server_keeps_it() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let old = engine.pid();
    let (target, sock) = own_target(&engine);
    engine.hold_socket();
    let _ = engine.handle.command("restart");
    let (restarted_pid, _stray) = restarted(&sock, old);
    assert!(
        engine.handle.wait_until_settled(wait()),
        "restart closed no channel"
    );
    let _ = engine.leave_report();
    let engine = engine
        .reattach(&target, &EngineConfig::isolated(), Some(old))
        .unwrap();
    let new = engine.pid();
    assert_eq!(
        new, restarted_pid,
        "the restarted server is the one adopted"
    );
    // in place, with the old channel still open
    let engine = engine
        .reattach(&target, &EngineConfig::isolated(), None)
        .unwrap();
    assert_eq!(eval(&engine, "1 + 1"), Value::from(2));
    assert!(
        view_test_support::pid_running(new),
        "a reattach in place quit the server"
    );
    let channel = engine.api_info.channel_id;
    let _ = engine.handle.command(&format!("call chanclose({channel})"));
    assert!(
        engine.handle.wait_until_settled(wait()),
        "the channel stayed open"
    );
    let started = Instant::now();
    let engine = engine
        .reattach(&target, &EngineConfig::isolated(), None)
        .unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert!(
        started.elapsed() < view_test_support::host_deadline(Duration::from_secs(1)),
        "the reattach waited on the server it attached to"
    );
    assert_eq!(engine.pid(), new, "the same server answers");
    std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(
        ORPHAN_FUSE_MS * 2,
    )));
    assert!(
        view_test_support::pid_running(new),
        "the server a reattach kept was ended"
    );
}

#[test]
fn a_restart_releases_the_socket_directory_unless_it_is_held() {
    for hold in [false, true] {
        let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .unwrap();
        let old = engine.pid();
        let (_, sock) = own_target(&engine);
        if hold {
            engine.hold_socket();
        }
        let _ = engine.handle.command("restart");
        let _stray = restarted(&sock, old);
        assert!(
            engine.handle.wait_until_settled(wait()),
            "restart closed no channel"
        );
        let _ = engine.finish_exit();
        assert_eq!(
            sock.parent().unwrap().exists(),
            hold,
            "hold {hold}: the directory after the old server's reap"
        );
    }
}

/// The view_vim_enter requests `reattach` sends, each answered.
fn answer_vim_enter(engine: &Engine, rx: &mpsc::Receiver<Msg>) {
    let deadline = Instant::now() + wait();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Msg::EngineRequest(EngineRequest::VimEnter { token, .. })) => {
                engine.handle.reply(token, ReplyValue::Nil).unwrap();
                return;
            }
            Ok(_) => {}
            Err(err) => panic!("no view_vim_enter: {err}"),
        }
    }
}

#[test]
fn bridge_reregisters_without_duplicate_autocmds() {
    let scratch = ScratchDir::for_sockets("attach-bridge").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let _server = server(&sock, &["-n"]);
    let mut engine = Engine::attach(&target(&sock, false), &EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(1024);
    let (_pump, _cutover) = engine.start_pump(tx);
    let channel = engine.api_info.channel_id;
    let count = format!("return #vim.api.nvim_get_autocmds({{ group = 'view_bridge_{channel}' }})");
    engine.handle.reattach(channel).unwrap();
    answer_vim_enter(&engine, &rx);
    let once = lua(&engine, &count);
    engine.handle.reattach(channel).unwrap();
    answer_vim_enter(&engine, &rx);
    assert!(once.as_u64().unwrap() > 0, "the bridge registered nothing");
    assert_eq!(
        lua(&engine, &count),
        once,
        "a second reattach doubled the bridge"
    );
    assert_eq!(eval(&engine, "g:view"), Value::from(1));
    assert_eq!(
        eval(&engine, "g:view_channels"),
        Value::Array(vec![Value::from(channel)]),
        "a second reattach listed the channel twice"
    );
}

/// The rows of window grid 2 a multigrid UI attaching to `sock` at `size`
/// is sent whole, from the first column, and whether it is sent the
/// window's place, after pinning the grid to `pin` when given, as a UI
/// that frames its windows does.
fn window_sent(sock: &Path, size: (u16, u16), pin: Option<(u16, u16)>) -> (usize, bool) {
    let stream = std::os::unix::net::UnixStream::connect(sock).unwrap();
    let (handle, rx) = view_engine::EngineHandle::start(stream.try_clone().unwrap(), stream);
    handle
        .ui_attach(size.0, size.1, view_engine::UI_EXT_OPTIONS_MULTIGRID)
        .unwrap();
    if let Some((width, height)) = pin {
        handle.try_resize_grid(2, width, height).unwrap();
    }
    let mut rows = std::collections::BTreeSet::new();
    let mut placed = false;
    // the redraws of one attach arrive together, so a pause ends them
    let quiet = view_test_support::host_deadline(Duration::from_millis(300));
    while let Ok(notification) = rx.recv_timeout(quiet) {
        for batch in notification.params.iter().filter_map(Value::as_array) {
            let name = batch.first().and_then(Value::as_str);
            placed |= name == Some("win_pos");
            if name != Some("grid_line") {
                continue;
            }
            for call in batch.iter().skip(1).filter_map(Value::as_array) {
                if call.first().and_then(Value::as_u64) == Some(2)
                    && call.get(2).and_then(Value::as_u64) == Some(0)
                {
                    rows.insert(call.get(1).and_then(Value::as_u64));
                }
            }
        }
    }
    let _ = handle.request("nvim_ui_detach", Vec::new());
    (rows.len(), placed)
}

/// A server sends a multigrid UI only the window cells that changed since
/// the last one saw them, and no window place at the size the last one had,
/// so a UI it has never sent the window gets neither, and
/// `drop_window_grids` makes it send both.
#[test]
fn dropping_the_window_grids_sends_the_next_ui_every_window_whole() {
    let scratch = ScratchDir::for_sockets("attach-grids").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let _server = server(
        &sock,
        &["-n", "-c", "call setline(1, repeat(['TEXT'], 40))"],
    );
    let engine = Engine::attach(&target(&sock, false), &EngineConfig::isolated()).unwrap();
    let size = (80, 24);
    assert!(
        window_sent(&sock, size, Some((78, 20))).0 > 0,
        "the first UI"
    );
    assert_eq!(window_sent(&sock, size, None), (0, false), "the next");
    engine.drop_window_grids(size.1, wait()).unwrap();
    assert_eq!(
        window_sent(&sock, size, None),
        (20, true),
        "every row of the pinned window, and its place"
    );
}

/// A server another UI is attached to keeps its grids: a single-grid UI
/// passing through at another height would resize that UI.
#[test]
fn a_server_with_a_ui_attached_keeps_its_window_grids() {
    let scratch = ScratchDir::for_sockets("attach-grids-ui").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let _server = server(&sock, &["-n"]);
    let engine = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    let stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    let (handle, rx) = view_engine::EngineHandle::start(stream.try_clone().unwrap(), stream);
    handle
        .ui_attach(80, 40, view_engine::UI_EXT_OPTIONS_MULTIGRID)
        .unwrap();
    let quiet = view_test_support::host_deadline(Duration::from_millis(300));
    while rx.recv_timeout(quiet).is_ok() {}
    engine.drop_window_grids(20, wait()).unwrap();
    let mut resized = false;
    while let Ok(notification) = rx.recv_timeout(quiet) {
        resized |= notification
            .params
            .iter()
            .filter_map(Value::as_array)
            .any(|batch| batch.first().and_then(Value::as_str) == Some("grid_resize"));
    }
    let _ = handle.request("nvim_ui_detach", Vec::new());
    assert!(!resized, "the attached UI was resized");
}

/// A server whose buffer holds unsaved text in a swap file under `swaps`.
fn server_with_unsaved(scratch: &Path) -> (Server, PathBuf, PathBuf) {
    let sock = scratch.join("nvim.sock");
    let swaps = scratch.join("swap");
    std::fs::create_dir_all(&swaps).unwrap();
    let file = scratch.join("notes.txt");
    std::fs::write(&file, "kept\n").unwrap();
    let directory = format!("set directory={}// updatecount=1", swaps.display());
    let server = server(&sock, &["--cmd", &directory, file.to_str().unwrap()]);
    (server, sock, swaps)
}

fn swap_files(swaps: &Path) -> usize {
    std::fs::read_dir(swaps).unwrap().count()
}

/// Closes `engine`'s channel from the server's side, as view's own death
/// would, with no `qa!`.
fn lose(engine: Engine) {
    let channel = engine.api_info.channel_id;
    let _ = engine.handle.command(&format!("call chanclose({channel})"));
    assert!(
        engine.handle.wait_until_settled(wait()),
        "the channel stayed open"
    );
    drop(engine);
}

#[test]
fn dropping_an_adopted_server_keeps_its_unsaved_text() {
    let scratch = ScratchDir::for_sockets("attach-unsaved").unwrap();
    let (mut server, sock, swaps) = server_with_unsaved(scratch.path());
    let engine = Engine::attach(&target(&sock, false), &EngineConfig::isolated()).unwrap();
    lua(
        &engine,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'changed'})",
    );
    until("no swap file was written", || swap_files(&swaps) == 1);
    let started = Instant::now();
    drop(engine);
    assert!(
        started.elapsed() < JOB_KILL_GRACE,
        "the drop waited out a quit the server refused"
    );
    if let Some(status) = server.child().try_wait().unwrap() {
        assert_eq!(
            swap_files(&swaps),
            1,
            "{status}: the swap file went with it"
        );
        return;
    }
    let other = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    assert_eq!(
        lua(&other, "return vim.api.nvim_buf_get_lines(0, 0, -1, false)"),
        Value::Array(vec![Value::from("changed")]),
        "the running server lost its text"
    );
}

#[test]
fn dropping_an_adopted_server_that_cannot_answer_waits_only_the_quit_bound() {
    let scratch = ScratchDir::for_sockets("attach-mute").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let mut server = server(&sock, &["-n"]);
    let engine = Engine::attach(&target(&sock, false), &EngineConfig::isolated()).unwrap();
    // serving only fast events, so the `qa` is never read
    engine
        .handle
        .notify(
            "nvim_exec_lua",
            vec![
                Value::from("vim.wait(60000, function() return false end, 50, true)"),
                Value::Array(vec![]),
            ],
        )
        .unwrap();
    let started = Instant::now();
    drop(engine);
    let took = started.elapsed();
    assert!(
        took < ADOPTED_QUIT_BOUND * 2,
        "the drop waited {took:?} on a server that could not answer"
    );
    assert!(server.child().try_wait().unwrap().is_none());
}

#[test]
fn dropping_an_adopted_engine_whose_channel_closed_does_not_wait() {
    let scratch = ScratchDir::for_sockets("attach-closed").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let mut server = server(&sock, &["-n"]);
    let engine = Engine::attach(&target(&sock, false), &EngineConfig::isolated()).unwrap();
    let channel = engine.api_info.channel_id;
    let _ = engine.handle.command(&format!("call chanclose({channel})"));
    assert!(
        engine.handle.wait_until_settled(wait()),
        "the channel stayed open"
    );
    let started = Instant::now();
    drop(engine);
    assert!(
        started.elapsed() < JOB_KILL_GRACE,
        "the drop waited on a server it could no longer ask to quit"
    );
    assert!(server.child().try_wait().unwrap().is_none());
}

#[test]
fn orphan_fuse_stops_an_adopted_server_with_no_ui() {
    let scratch = ScratchDir::for_sockets("attach-fuse").unwrap();
    let (mut server, sock, swaps) = server_with_unsaved(scratch.path());
    let engine = Engine::attach(&target(&sock, false), &EngineConfig::isolated()).unwrap();
    engine.handle.arm_orphan_fuse().unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    lua(
        &engine,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'changed'})",
    );
    until("no swap file was written", || swap_files(&swaps) == 1);
    lose(engine);
    let status = server_exit(&mut server);
    assert!(!status.success(), "the fuse killed the server: {status}");
    assert_eq!(
        swap_files(&swaps),
        1,
        "the swap file remains for a recovery"
    );
}

/// Arms the fuse on a server with unsaved text and a UI, runs `then` on
/// that UI's engine, closes it, and asserts the fuse killed the server
/// within the wait and kept the swap file.
fn fuse_fires_after(label: &str, then: impl FnOnce(&Engine)) {
    let scratch = ScratchDir::for_sockets(label).unwrap();
    let (mut server, sock, swaps) = server_with_unsaved(scratch.path());
    let engine = ui_on(&sock);
    engine.handle.arm_orphan_fuse().unwrap();
    lua(
        &engine,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'changed'})",
    );
    until("no swap file was written", || swap_files(&swaps) == 1);
    then(&engine);
    drop(engine);
    let status = server_exit(&mut server);
    assert!(!status.success(), "the fuse killed the server: {status}");
    assert_eq!(
        swap_files(&swaps),
        1,
        "the swap file remains for a recovery"
    );
}

#[test]
fn orphan_fuse_counts_the_uis_under_view_s_startup_shim() {
    fuse_fires_after("attach-shim", |engine| {
        // what view's startup argument leaves behind on every server it
        // spawned, a restarted one included
        lua(
            engine,
            "vim.api.nvim_list_uis = function() return { {} } end",
        );
    });
}

/// A detachable engine on `sock` with a UI attached.
fn ui_on(sock: &Path) -> Engine {
    let engine = Engine::attach(&target(sock, true), &EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    engine
}

#[test]
fn orphan_fuse_waits_from_the_last_ui_that_left() {
    let scratch = ScratchDir::for_sockets("attach-refuse").unwrap();
    let (mut server, sock, _swaps) = server_with_unsaved(scratch.path());
    let fuse = Duration::from_millis(ORPHAN_FUSE_MS);
    let first = ui_on(&sock);
    first.handle.arm_orphan_fuse().unwrap();
    lose(first);
    let first_left = Instant::now();
    let second = ui_on(&sock);
    let sleep_until =
        |at: Instant| std::thread::sleep(at.saturating_duration_since(Instant::now()));
    sleep_until(first_left + fuse * 3 / 4);
    lose(second);
    // past the first leave's fuse, inside the second's
    sleep_until(first_left + fuse * 5 / 4);
    assert!(
        server.child().try_wait().unwrap().is_none(),
        "the first leave's fuse fired after a later UI left"
    );
    let _third = ui_on(&sock);
    std::thread::sleep(view_test_support::host_deadline(fuse * 2));
    assert!(
        server.child().try_wait().unwrap().is_none(),
        "the fuse fired with a UI on"
    );
}

#[test]
fn orphan_fuse_timer_stops_when_a_ui_arrives_or_it_is_rearmed() {
    let scratch = ScratchDir::for_sockets("attach-timer").unwrap();
    let (_server, sock, _swaps) = server_with_unsaved(scratch.path());
    let watch = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    let ticking = || lua(&watch, "return _G.view_orphan_fuse:is_active()");
    // a fuse longer than any wait here, so only a stop ends the timer
    let arm = || {
        watch
            .handle
            .request_timeout(
                "nvim_exec_lua",
                vec![
                    Value::from(ORPHAN_FUSE_CHUNK),
                    Value::Array(vec![Value::from(3_600_000)]),
                ],
                wait(),
            )
            .unwrap()
    };
    arm();
    lose(ui_on(&sock));
    assert_eq!(ticking(), Value::from(true), "a leave started no timer");
    let second = ui_on(&sock);
    until("a UI arrived and the timer ran on", || {
        ticking() == Value::from(false)
    });
    lose(second);
    assert_eq!(ticking(), Value::from(true));
    arm();
    assert_eq!(ticking(), Value::from(false), "a re-arm left the timer on");
}

#[test]
fn orphan_fuse_spares_a_server_a_ui_is_still_on() {
    let scratch = ScratchDir::for_sockets("attach-spare").unwrap();
    let (mut server, sock, _swaps) = server_with_unsaved(scratch.path());
    let cfg = EngineConfig::isolated();
    let first = Engine::attach(&target(&sock, false), &cfg).unwrap();
    first.handle.arm_orphan_fuse().unwrap();
    let second = Engine::attach(&target(&sock, true), &cfg).unwrap();
    for engine in [&first, &second] {
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .unwrap();
    }
    lose(first);
    std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(
        ORPHAN_FUSE_MS * 2,
    )));
    assert!(
        server.child().try_wait().unwrap().is_none(),
        "the fuse fired with a UI on"
    );
    drop(second);
}

/// A join repaint whose window fails still puts `'redrawdebug'` back, and
/// neither of its two writes of the option reaches an `OptionSet` handler.
#[test]
fn the_join_repaint_puts_redrawdebug_back_when_a_window_fails() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, _rx) = mpsc::sync_channel(1024);
    let (_pump, _cutover) = engine.start_pump(tx);
    // an embedded server finishes its startup, and runs `OptionSet`
    // handlers, only once a UI is attached
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    until("the startup to finish", || {
        eval(&engine, "v:vim_did_enter") == Value::from(1)
    });
    lua(
        &engine,
        "vim.o.redrawdebug = 'compositor'
         vim.g.seen = 0
         vim.api.nvim_create_autocmd('OptionSet', { pattern = 'redrawdebug',
           callback = function() vim.g.seen = vim.g.seen + 1 end })
         vim.fn.winrestview = function() error('the window failed') end",
    );
    let failed = engine.handle.request_timeout(
        "nvim_exec_lua",
        vec![
            Value::from(view_engine::nvim_api::JOIN_REPAINT_CHUNK),
            Value::Array(vec![]),
        ],
        wait(),
    );
    assert!(failed.is_err(), "the window's failure was swallowed");
    assert_eq!(
        eval(&engine, "&redrawdebug"),
        Value::from("compositor"),
        "a failed repaint left 'redrawdebug' at nodelta"
    );
    assert_eq!(
        eval(&engine, "g:seen"),
        Value::from(0),
        "the repaint's writes of 'redrawdebug' reached an OptionSet handler"
    );
    lua(&engine, "vim.o.redrawdebug = 'nodelta'");
    assert_eq!(
        eval(&engine, "g:seen"),
        Value::from(1),
        "no OptionSet handler runs on this server at all"
    );
}

/// Whether a `channel_held` report naming `option` reaches `rx` within a
/// short quiet window.
fn held_reported(rx: &mpsc::Receiver<view_engine::EngineNotification>, option: &str) -> bool {
    let quiet = view_test_support::host_deadline(Duration::from_millis(500));
    while let Ok(notification) = rx.recv_timeout(quiet) {
        let params = &notification.params;
        if notification.method == "view_bridge"
            && params.first().and_then(Value::as_str) == Some("channel_held")
            && params.get(1).and_then(Value::as_str) == Some(option)
        {
            return true;
        }
    }
    false
}

/// On a server two views share, an option hold reports what it displaced
/// to the view that set it while that view is attached, and to the views
/// still attached once it has left.
#[test]
fn a_hold_reports_to_its_own_view_and_to_the_rest_once_it_left() {
    let scratch = ScratchDir::for_sockets("attach-hold-own").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let _server = server(&sock, &["-n"]);
    let open = || {
        let stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        let kept = stream.try_clone().unwrap();
        let (handle, rx) = view_engine::EngineHandle::start(stream.try_clone().unwrap(), stream);
        let info = handle.request("nvim_get_api_info", Vec::new()).unwrap();
        let channel = info.as_array().unwrap()[0].as_u64().unwrap();
        (handle, rx, channel, kept)
    };
    let (own, own_rx, own_channel, own_stream) = open();
    let (other, other_rx, other_channel, _other_stream) = open();
    other
        .request(
            "nvim_command",
            vec![Value::from(format!(
                "let g:view_channels = [{own_channel}, {other_channel}]"
            ))],
        )
        .unwrap();
    own.request(
        "nvim_exec_lua",
        vec![
            Value::from(view_engine::nvim_api::OPTION_HOLD_CHUNK),
            Value::Array(vec![
                Value::from("rulerformat"),
                Value::from("%l"),
                Value::from(own_channel),
                Value::Array(vec![]),
            ]),
        ],
    )
    .unwrap();
    let set = |value: &str| {
        other
            .request(
                "nvim_command",
                vec![Value::from(format!("set rulerformat={value}"))],
            )
            .unwrap();
    };
    set("first");
    assert!(
        held_reported(&own_rx, "rulerformat"),
        "the view that set the hold was not told"
    );
    assert!(
        !held_reported(&other_rx, "rulerformat"),
        "the other view was told of a hold it did not set"
    );
    own_stream.shutdown(std::net::Shutdown::Both).unwrap();
    drop(own);
    until("the first view never left", || {
        other
            .request("nvim_get_chan_info", vec![Value::from(own_channel)])
            .unwrap()
            .as_map()
            .is_some_and(Vec::is_empty)
    });
    set("second");
    assert!(
        held_reported(&other_rx, "rulerformat"),
        "the view still attached was not told once the hold's view left"
    );
}

/// Each `channel_held` report on `rx` within a short quiet window, as
/// `option = value`, in arrival order.
fn held_names(rx: &mpsc::Receiver<view_engine::EngineNotification>) -> Vec<String> {
    let quiet = view_test_support::host_deadline(Duration::from_millis(500));
    let mut names = Vec::new();
    while let Ok(notification) = rx.recv_timeout(quiet) {
        let params = &notification.params;
        if notification.method == "view_bridge"
            && params.first().and_then(Value::as_str) == Some("channel_held")
        {
            let text = |n: usize| params.get(n).and_then(Value::as_str).unwrap_or("");
            names.push(format!("{} = {}", text(1), text(2)));
        }
    }
    names
}

/// A view that holds an option another view on the same server already
/// holds is told once what the first hold displaced, for a global option
/// and for a window-local one, and a hold run again on the same channel
/// tells it nothing more.
#[test]
fn a_second_view_holding_a_held_option_is_told_what_it_displaced_once() {
    use view_engine::nvim_api::{OPTION_HOLD_CHUNK, WINDOW_OPTION_HOLD_CHUNK};
    let scratch = ScratchDir::for_sockets("attach-hold-second").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let _server = server(
        &sock,
        &[
            "-n",
            "--cmd",
            "set showtabline=2 laststatus=3 statusline=mine winbar=mine",
        ],
    );
    let open = || {
        let stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        let kept = stream.try_clone().unwrap();
        let (handle, rx) = view_engine::EngineHandle::start(stream.try_clone().unwrap(), stream);
        let info = handle.request("nvim_get_api_info", Vec::new()).unwrap();
        let channel = info.as_array().unwrap()[0].as_u64().unwrap();
        (handle, rx, channel, kept)
    };
    let (first, first_rx, first_channel, _first_stream) = open();
    let (second, second_rx, second_channel, _second_stream) = open();
    second
        .request(
            "nvim_command",
            vec![Value::from(format!(
                "let g:view_channels = [{first_channel}, {second_channel}]"
            ))],
        )
        .unwrap();
    let hold = |handle: &view_engine::EngineHandle, channel: u64| {
        for (chunk, name, value) in [
            (OPTION_HOLD_CHUNK, "laststatus", Value::from(0)),
            (WINDOW_OPTION_HOLD_CHUNK, "winbar", Value::from("")),
        ] {
            let covered = view_core::native::channels::covered_beside(name);
            let covered = covered.into_iter().map(Value::from).collect();
            let args = vec![
                Value::from(name),
                value,
                Value::from(channel),
                Value::Array(covered),
            ];
            handle
                .request(
                    "nvim_exec_lua",
                    vec![Value::from(chunk), Value::Array(args)],
                )
                .unwrap();
        }
    };
    hold(&first, first_channel);
    let mut first_told = held_names(&first_rx);
    first_told.sort();
    first_told.dedup();
    assert_eq!(
        first_told,
        [
            "laststatus = 3",
            "showtabline = 2",
            "statusline = mine",
            "winbar = mine"
        ],
        "the first view"
    );
    hold(&second, second_channel);
    let mut told = held_names(&second_rx);
    told.sort();
    told.dedup();
    assert_eq!(
        told, first_told,
        "the second view was not told what the first view's holds displaced"
    );
    hold(&second, second_channel);
    assert_eq!(
        held_names(&second_rx),
        Vec::<String>::new(),
        "a hold run again told the same view twice"
    );
    assert_eq!(
        held_names(&first_rx),
        Vec::<String>::new(),
        "the first view was told again"
    );
}

/// Runs, from `engine`'s notification, a `User` autocommand that waits in
/// `vim.wait` until no more than `uis` UIs are attached, marking
/// `g:view_busy` 1 on entry and 2 on return. nvim runs no `UILeave` for a
/// UI whose channel closes while it waits.
fn busy_until_uis(engine: &Engine, uis: usize) {
    let chunk = format!(
        "vim.api.nvim_create_autocmd('User', {{ pattern = 'ViewBusy',\n\
           once = true,\n\
           callback = function()\n\
             vim.g.view_busy = 1\n\
             vim.wait({}, function()\n\
               local attached =\n\
                 vim.api.nvim_call_function('nvim_list_uis', {{}})\n\
               return #attached <= {uis}\n\
             end, 10)\n\
             vim.g.view_busy = 2\n\
           end }})\n\
         vim.api.nvim_exec_autocmds('User', {{ pattern = 'ViewBusy' }})",
        wait().as_millis()
    );
    engine
        .handle
        .notify(
            "nvim_exec_lua",
            vec![Value::from(chunk), Value::Array(vec![])],
        )
        .unwrap();
    until("the autocommand never started", || {
        eval(engine, "get(g:, 'view_busy', 0)") == Value::from(1)
    });
}

/// The next message on `rx` that `wanted` picks, within the wait.
fn next_msg(rx: &mpsc::Receiver<Msg>, what: &str, mut wanted: impl FnMut(&Msg) -> bool) {
    let deadline = Instant::now() + wait();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(msg) if wanted(&msg) => return,
            Ok(_) => {}
            Err(err) => panic!("{what}: {err}"),
        }
    }
}

/// A view that dies while an autocommand waits leaves the server with no
/// `UILeave`. Once the autocommand returns, everything the dead view
/// installed for itself is gone: its groups and its key watcher, so a
/// `<C-w>=` that ends a zoom is reported to the view left, which is told it
/// is alone.
#[test]
fn a_view_that_dies_inside_an_autocommand_leaves_nothing_of_its_own() {
    let mut live = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(1024);
    let (_pump, _cutover) = live.start_pump(tx);
    live.handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    until("the startup to finish", || {
        eval(&live, "v:vim_did_enter") == Value::from(1)
    });
    let (_, sock) = own_target(&live);
    let dead = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    dead.handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let (kept, gone) = (live.api_info.channel_id, dead.api_info.channel_id);
    // registered in this order, nvim runs the dead view's key watcher ahead
    // of the live view's
    live.handle.register_bridge(kept).unwrap();
    dead.handle.register_bridge(gone).unwrap();
    lua(
        &live,
        &format!("vim.g.view_channels = {{ {kept}, {gone} }}"),
    );
    // the dead view registers over its own connection, which nvim reads in
    // no fixed order with this one
    until("both key watchers to be registered", || {
        lua(&live, "return vim.on_key()").as_u64() == Some(2)
    });
    let watchers = 2;
    busy_until_uis(&live, 1);
    drop(dead);
    until("the autocommand never returned", || {
        eval(&live, "g:view_busy") == Value::from(2)
    });
    let groups = format!(
        "exists('#view_bridge_{gone}') + exists('#view_window_status_{gone}') \
         + exists('#view_buffers_{gone}') \
         + exists('#view_channel_leave_{gone}')"
    );
    until("the dead view's groups outlived it", || {
        eval(&live, &groups) == Value::from(0)
    });
    assert_eq!(
        eval(&live, "g:view_channels"),
        Value::Array(vec![Value::from(kept)])
    );
    assert_eq!(
        lua(&live, "return vim.on_key()").as_u64(),
        Some(watchers - 1),
        "the dead view's key watcher outlived it"
    );
    next_msg(&rx, "the view left was not told it is alone", |msg| {
        matches!(msg, Msg::ViewsAttached { count: 1 })
    });
    lua(
        &live,
        "vim.t.view_zoom = { win = vim.api.nvim_get_current_win() }\n\
         vim.g.view_layout_generation = 77",
    );
    live.handle.input("<C-w>=").unwrap();
    next_msg(
        &rx,
        "the zoom's end was not reported",
        |msg| matches!(msg, Msg::LayoutReported(report) if report.generation == 77 && report.zoom == 0),
    );
}

/// Arms view's keys, clipboard and record on `sock` for a view with a UI,
/// over a key of the person's own, then runs a busy autocommand from
/// `watch` and drops the view inside it. With `fuse`, the view arms the
/// orphan fuse first.
fn last_view_dies_busy(sock: &Path, watch: &Engine, fuse: bool) {
    let view = ui_on(sock);
    let channel = view.api_info.channel_id;
    if fuse {
        view.handle.arm_orphan_fuse().unwrap();
    }
    lua(watch, "vim.keymap.set('n', '<C-h>', 'mine')");
    view.handle.register_bridge(channel).unwrap();
    view.handle
        .register_mappings(
            &[view_core::native::mappings::MappingSpec {
                feature: "window",
                lhs: std::borrow::Cow::Borrowed("<C-h>"),
                verb: "focus_left",
                rhs: view_core::native::mappings::Rhs::Keys("<C-w>h"),
            }],
            channel,
        )
        .unwrap();
    view.handle.register_clipboard(channel).unwrap();
    lua(
        watch,
        &format!("vim.g.view = 1 vim.g.view_channels = {{ {channel} }}"),
    );
    until("view's key never replaced the person's", || {
        eval(watch, "maparg('<C-h>', 'n')") != Value::from("mine")
            && eval(watch, "get(g:, 'clipboard', {})->get('name', '')") == Value::from("view")
    });
    busy_until_uis(watch, 0);
    drop(view);
    until("the autocommand never returned", || {
        eval(watch, "g:view_busy") == Value::from(2)
    });
}

/// The last view dying inside an autocommand still puts the person's key
/// back, removes view's clipboard and unsets `g:view`, and a server with no
/// orphan fuse armed, a detachable session's, keeps running.
#[test]
fn the_last_view_dying_inside_an_autocommand_undoes_what_view_installed() {
    let scratch = ScratchDir::for_sockets("attach-busy-last").unwrap();
    let (mut server, sock, _swaps) = server_with_unsaved(scratch.path());
    let watch = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    last_view_dies_busy(&sock, &watch, false);
    until("the person's key was not put back", || {
        eval(&watch, "maparg('<C-h>', 'n')") == Value::from("mine")
    });
    assert_eq!(eval(&watch, "exists('g:clipboard')"), Value::from(0));
    assert_eq!(eval(&watch, "exists('g:view')"), Value::from(0));
    assert_eq!(eval(&watch, "exists('g:view_channels')"), Value::from(0));
    std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(
        ORPHAN_FUSE_MS * 2,
    )));
    assert!(
        server.child().try_wait().unwrap().is_none(),
        "a server with no fuse armed was ended"
    );
}

/// The orphan fuse ends a server whose last view died inside an
/// autocommand, as it ends one whose last view left, and the swap file
/// stays for a recovery.
#[test]
fn orphan_fuse_stops_a_server_whose_last_view_died_inside_an_autocommand() {
    let scratch = ScratchDir::for_sockets("attach-busy-fuse").unwrap();
    let (mut server, sock, swaps) = server_with_unsaved(scratch.path());
    let watch = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    lua(
        &watch,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'changed'})",
    );
    until("no swap file was written", || swap_files(&swaps) == 1);
    last_view_dies_busy(&sock, &watch, true);
    let status = server_exit(&mut server);
    assert!(!status.success(), "the fuse killed the server: {status}");
    assert_eq!(
        swap_files(&swaps),
        1,
        "the swap file remains for a recovery"
    );
}

/// A view on `sock` with a UI and its bridge, which installs the hook a
/// leave runs, the receiver its engine answers on and the pump feeding it.
fn bridged_view(sock: &Path) -> (Engine, mpsc::Receiver<Msg>, view_engine::DamagePump) {
    let mut view = ui_on(sock);
    view.handle
        .register_bridge(view.api_info.channel_id)
        .unwrap();
    let (tx, rx) = mpsc::sync_channel(1024);
    let (pump, _cutover) = view.start_pump(tx);
    (view, rx, pump)
}

fn review_keys() -> Vec<String> {
    view_core::native::mappings::default_review_lhs()
}

/// Binds a review of `path` on `view` and draws it the way the review's
/// first show does when `focus`, returning its buffer.
fn shown_review(view: &Engine, rx: &mpsc::Receiver<Msg>, path: &Path, focus: bool) -> u64 {
    use view_core::native::ai_panel::DiffReviewState;
    use view_core::native::diff::hunk;
    let name = path.to_string_lossy().into_owned();
    let mut review = DiffReviewState::new(
        1,
        path.to_path_buf(),
        1,
        hunk::diff(Some("a\nb\nc\n"), "a\nB\nc\n"),
    );
    let spans = match review.bind_effect() {
        view_core::msg::Effect::Rpc(view_core::msg::RpcCall::LoadHidden { rows, .. }) => rows,
        other => panic!("a bind loads the path: {other:?}"),
    };
    view.handle.load_hidden_reading(&name, 1, &spans).unwrap();
    let mut loaded = None;
    next_msg(rx, "the load was never answered", |msg| match msg {
        Msg::HiddenBufferLoaded {
            buf: Some(buf),
            changedtick,
            rows,
            ..
        } => {
            loaded = Some((*buf, *changedtick, rows.clone()));
            true
        }
        _ => false,
    });
    let (buf, tick, rows) = loaded.unwrap();
    let _ = review.bind(1, Some(buf), tick, &rows);
    view.handle.buf_attach(buf, 1).unwrap();
    view.handle
        .review_show(
            buf,
            &review.marks(),
            0,
            focus,
            view_core::msg::ReviewOpenTarget::Current,
            &review_keys(),
        )
        .unwrap();
    buf.0
}

/// What `watch` sees of a review on `buf`: its marks, and the keys it
/// installs there.
fn review_left_on(watch: &Engine, buf: u64) -> (u64, u64) {
    let found = lua(
        watch,
        &format!(
            "local b = {buf}\n\
             if not vim.api.nvim_buf_is_valid(b) then return {{ 0, 0 }} end\n\
             local ns = vim.api.nvim_create_namespace('view_review')\n\
             local keys = 0\n\
             for _, m in ipairs(vim.api.nvim_buf_get_keymap(b, 'n')) do\n\
             if (m.desc or ''):find('view: review ', 1, true) == 1 then\n\
             keys = keys + 1 end end\n\
             local marks = vim.api.nvim_buf_get_extmarks(b, ns, 0, -1, {{}})\n\
             return {{ #marks, keys }}"
        ),
    );
    let pair: Vec<u64> = found
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    (pair[0], pair[1])
}

/// The normal-mode mapping `buf` holds under `lhs`, as
/// `desc rhs silent nowait`, or `none`.
fn mapping(watch: &Engine, buf: u64, lhs: &str) -> Value {
    lua(
        watch,
        &format!(
            "for _, m in ipairs(vim.api.nvim_buf_get_keymap({buf}, 'n')) do\n\
             if m.lhs == '{lhs}' then\n\
             return string.format('%s %s %d %d',\n\
             m.desc or '', m.rhs or '', m.silent, m.nowait)\n\
             end end\n\
             return 'none'"
        ),
    )
}

/// Maps `]c` and `[c` on `watch`'s current buffer as the person's own keys.
fn own_keys(watch: &Engine) {
    lua(
        watch,
        "vim.keymap.set('n', ']c', '<Cmd>let g:own = 1<CR>', \
         { buffer = 0, desc = 'own', silent = true, nowait = true })\n\
         vim.keymap.set('n', '[c', '<Cmd>let g:back = 1<CR>',\n\
         { buffer = 0, desc = 'back' })",
    );
}

fn drawn(watch: &Engine, buf: u64) {
    until("the review was never drawn", || {
        let (marks, keys) = review_left_on(watch, buf);
        marks > 0 && keys > 0
    });
}

/// A view that detaches with a review open on a file a window shows takes
/// the review's marks and keys off the server, hands back the keys the
/// review displaced with their right-hand side and options, keeps a key the
/// person mapped again during the review, and leaves no channel for the
/// buffer to report to.
#[test]
fn a_view_that_detaches_takes_its_review_off_the_file_it_showed() {
    let scratch = ScratchDir::for_sockets("attach-review-shown").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let file = scratch.path().join("shown.txt");
    std::fs::write(&file, "a\nb\nc\n").unwrap();
    let _server = server(&sock, &[file.to_str().unwrap()]);
    let watch = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    own_keys(&watch);
    let (view, rx, _pump) = bridged_view(&sock);
    let channel = view.api_info.channel_id;
    let buf = shown_review(&view, &rx, &file, true);
    drawn(&watch, buf);
    lua(
        &watch,
        &format!(
            "vim.keymap.set('n', '[c', '<Cmd>let g:mine = 1<CR>', \
             {{ buffer = {buf}, desc = 'mine' }})"
        ),
    );

    view.handle.detach().unwrap();
    until("the review outlived the view that left", || {
        review_left_on(&watch, buf) == (0, 0)
    });
    assert_eq!(
        mapping(&watch, buf, "]c"),
        Value::from("own <Cmd>let g:own = 1<CR> 1 1"),
        "the key the review displaced is handed back as it was"
    );
    assert_eq!(
        mapping(&watch, buf, "[c"),
        Value::from("mine <Cmd>let g:mine = 1<CR> 0 0"),
        "a key the person mapped again during the review stays theirs"
    );
    assert_eq!(
        lua(
            &watch,
            &format!("return next(vim.api.nvim_get_chan_info({channel})) == nil")
        ),
        Value::from(true),
        "the buffer has no channel left to report its edits to"
    );
    assert_eq!(eval(&watch, &format!("bufexists({buf})")), Value::from(1));
}

/// Shows another buffer in every window `watch`'s server has on `buf`.
fn hide(watch: &Engine, buf: u64) {
    lua(
        watch,
        &format!(
            "for _, win in ipairs(vim.fn.win_findbuf({buf})) do\n\
             vim.api.nvim_win_set_buf(win,\n\
             vim.api.nvim_create_buf(true, false)) end"
        ),
    );
}

/// A view that detaches with a review open on a file it loaded, drawn the
/// way the first show draws it and then put out of every window, lets go
/// of that buffer. A buffer holding unsaved text, one the person listed and
/// one a window shows are kept.
#[test]
fn a_view_that_detaches_lets_go_of_the_buffer_its_review_loaded_and_only_that() {
    let cases: [(&str, &str, bool); 4] = [
        ("hidden", "", false),
        (
            "modified",
            "vim.api.nvim_buf_set_lines(BUF, 1, 2, false, { 'B' })",
            true,
        ),
        ("listed", "vim.bo[BUF].buflisted = true", true),
        ("shown", "vim.api.nvim_win_set_buf(0, BUF)", true),
    ];
    for (label, person, kept) in cases {
        let scratch = ScratchDir::for_sockets(&format!("attach-review-{label}")).unwrap();
        let sock = scratch.path().join("nvim.sock");
        let file = scratch.path().join("hidden.txt");
        std::fs::write(&file, "a\nb\nc\n").unwrap();
        let _server = server(&sock, &[]);
        let watch = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
        let (view, rx, _pump) = bridged_view(&sock);
        let buf = shown_review(&view, &rx, &file, true);
        drawn(&watch, buf);
        hide(&watch, buf);
        if !person.is_empty() {
            lua(&watch, &person.replace("BUF", &buf.to_string()));
        }

        view.handle.detach().unwrap();
        until("the review outlived the view that left", || {
            review_left_on(&watch, buf) == (0, 0)
        });
        if kept {
            assert_eq!(
                eval(&watch, &format!("bufexists({buf})")),
                Value::from(1),
                "{label}: the buffer is kept"
            );
        } else {
            until("the hidden buffer outlived the view that left", || {
                eval(&watch, &format!("bufexists({buf})")) == Value::from(0)
            });
        }
    }
}

/// Two views on one server, each with a review: the one that detaches
/// takes off only its own, and keeps the buffer it loaded while the other
/// view is open.
#[test]
fn a_view_that_detaches_leaves_another_views_review_alone() {
    let scratch = ScratchDir::for_sockets("attach-review-two").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let (left_file, stay_file) = (scratch.path().join("x.txt"), scratch.path().join("y.txt"));
    std::fs::write(&left_file, "a\nb\nc\n").unwrap();
    std::fs::write(&stay_file, "a\nb\nc\n").unwrap();
    let _server = server(&sock, &[]);
    let watch = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    let (leaving, leaving_rx, _leaving_pump) = bridged_view(&sock);
    let (staying, staying_rx, _staying_pump) = bridged_view(&sock);
    let left_buf = shown_review(&leaving, &leaving_rx, &left_file, false);
    let stay_buf = shown_review(&staying, &staying_rx, &stay_file, false);
    drawn(&watch, left_buf);
    drawn(&watch, stay_buf);
    let before = review_left_on(&watch, stay_buf);

    // `:detach` sent over a channel leaves the server's current UI, which
    // is the view attached last, so the leaving view drops its own UI
    leaving
        .handle
        .request_timeout("nvim_ui_detach", vec![], wait())
        .unwrap();
    until("the review outlived the view that left", || {
        review_left_on(&watch, left_buf) == (0, 0)
    });
    assert_eq!(review_left_on(&watch, stay_buf), before);
    assert_eq!(
        eval(&watch, &format!("bufexists({left_buf})")),
        Value::from(1),
        "a buffer is kept while another view is open on the server"
    );
}

/// The review's own clear keeps a key the person mapped again during the
/// review and hands back the others, and a clear sent by another view's
/// channel takes nothing off a review that view did not draw.
#[test]
fn a_review_clear_keeps_the_persons_new_key_and_another_views_review() {
    let scratch = ScratchDir::for_sockets("attach-review-clear").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let file = scratch.path().join("shown.txt");
    std::fs::write(&file, "a\nb\nc\n").unwrap();
    let _server = server(&sock, &[file.to_str().unwrap()]);
    let watch = Engine::attach(&target(&sock, true), &EngineConfig::isolated()).unwrap();
    own_keys(&watch);
    let (view, rx, _pump) = bridged_view(&sock);
    let (other, _other_rx, _other_pump) = bridged_view(&sock);
    let buf = shown_review(&view, &rx, &file, true);
    drawn(&watch, buf);

    other
        .handle
        .review_clear(view_core::msg::BufferHandle(buf))
        .unwrap();
    // nvim takes a channel's messages in order, so this answer comes after
    // the clear has run
    eval(&other, "1");
    lua(
        &watch,
        &format!(
            "vim.keymap.set('n', '[c', '<Cmd>let g:mine = 1<CR>', \
             {{ buffer = {buf}, desc = 'mine' }})"
        ),
    );
    let (marks, keys) = review_left_on(&watch, buf);
    assert!(
        marks > 0 && keys > 0,
        "another view's clear took the review"
    );

    view.handle
        .review_clear(view_core::msg::BufferHandle(buf))
        .unwrap();
    until("the clear never landed", || {
        review_left_on(&watch, buf) == (0, 0)
    });
    assert_eq!(
        mapping(&watch, buf, "]c"),
        Value::from("own <Cmd>let g:own = 1<CR> 1 1")
    );
    assert_eq!(
        mapping(&watch, buf, "[c"),
        Value::from("mine <Cmd>let g:mine = 1<CR> 0 0")
    );
}

/// The text of every `cmdline_show` in the redraws `rx` carries up to the
/// next `flush`, or `None` where none arrives by the host deadline.
fn cmdlines_to_flush(rx: &mpsc::Receiver<view_engine::EngineNotification>) -> Option<Vec<String>> {
    let deadline = Instant::now() + wait();
    let mut shown = Vec::new();
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let notification = rx.recv_timeout(left).ok()?;
        let mut flushed = false;
        for batch in notification.params.iter().filter_map(Value::as_array) {
            match batch.first().and_then(Value::as_str) {
                Some("flush") => flushed = true,
                Some("cmdline_show") => {
                    for call in batch.iter().skip(1).filter_map(Value::as_array) {
                        let chunks = call.first().and_then(Value::as_array).cloned();
                        let text: String = chunks
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|chunk| {
                                chunk.as_array()?.get(1)?.as_str().map(str::to_owned)
                            })
                            .collect();
                        shown.push(text);
                    }
                }
                _ => {}
            }
        }
        if flushed {
            return Some(shown);
        }
    }
}

/// A UI attaching to a server whose command line is open is shown that
/// line in the first redraws after its attach, so a session reattaching to
/// the editor it left running learns the line again from nvim. The line is
/// opened through one UI that then leaves, as a dropped forward leaves.
#[test]
fn a_ui_attaching_to_an_open_command_line_is_shown_it() {
    let scratch = ScratchDir::for_sockets("attach-cmdline").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let _server = server(&sock, &["-n"]);
    let open = || {
        let stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        view_engine::EngineHandle::start(stream.try_clone().unwrap(), stream)
    };
    let (first, first_rx) = open();
    first
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS_MULTIGRID)
        .unwrap();
    first.input(":abc").unwrap();
    let mut seen = false;
    while let Some(shown) = cmdlines_to_flush(&first_rx) {
        if shown.last().map(String::as_str) == Some("abc") {
            seen = true;
            break;
        }
    }
    assert!(seen, "the first UI never saw its own line");
    first.request("nvim_ui_detach", Vec::new()).unwrap();
    drop(first);

    let (second, second_rx) = open();
    second
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS_MULTIGRID)
        .unwrap();
    let shown = cmdlines_to_flush(&second_rx);
    let mode = second
        .request_timeout("nvim_get_mode", Vec::new(), wait())
        .unwrap();
    let _ = second.request("nvim_ui_detach", Vec::new());
    assert!(
        mode.as_map()
            .into_iter()
            .flatten()
            .any(|(k, v)| k.as_str() == Some("mode") && v.as_str() == Some("c")),
        "the line closed when its UI left: {mode:?}"
    );
    assert_eq!(shown, Some(vec!["abc".to_string()]), "the first flush");
}
