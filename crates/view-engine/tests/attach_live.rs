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
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use view_core::msg::{EngineLeave, EngineRequest, Msg, ReplyValue};
use view_engine::nvim_api::{ORPHAN_FUSE_CHUNK, ORPHAN_FUSE_MS};
use view_engine::process::{AttachTarget, Engine, EngineAddr, EngineConfig, JOB_KILL_GRACE};
use view_engine::EngineError;
use view_test_support::ScratchDir;

/// The ceiling on any one wait here.
const WAIT: Duration = Duration::from_secs(10);

/// Set on the re-executed copy to the case it runs.
const CASE: &str = "VIEW_ENGINE_ATTACH_CASE";

fn wait() -> Duration {
    view_test_support::host_deadline(WAIT)
}

/// A headless server this file started, killed and reaped on drop.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A server that is no child of this process, killed on drop by its pid
/// while its command line still shows an nvim.
struct Stray(u32);

impl Drop for Stray {
    fn drop(&mut self) {
        if command_line(self.0).is_some_and(|line| line.contains("nvim")) {
            let _ = Command::new("kill")
                .args(["-KILL", &self.0.to_string()])
                .status();
        }
    }
}

/// The server `:restart` started on `sock` in place of `old`, guarded as
/// soon as it answers there.
fn restarted(sock: &Path, old: u32) -> Stray {
    let mut found = None;
    until("no restarted server answered", || {
        found = served_by(sock).filter(|&pid| pid != old);
        found.is_some()
    });
    Stray(found.unwrap())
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

fn command_line(pid: u32) -> Option<String> {
    if let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        return Some(String::from_utf8_lossy(&raw).replace('\0', " "));
    }
    let out = Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !line.is_empty()).then_some(line)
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
    let server = Server(child);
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
        status = server.0.try_wait().unwrap();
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
    assert_eq!(engine.pid(), server.0.id());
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

/// The re-executed half. A no-op in an ordinary run.
#[test]
fn the_reattached_view() {
    let Some(case) = std::env::var_os(CASE) else {
        return;
    };
    match case.to_str() {
        Some("socket-dir") => the_socket_dir_moves_with_a_reattach(),
        Some("failed") => a_failed_reattach_leaves_the_engine_whole(),
        other => panic!("no case {other:?}"),
    }
}

fn the_socket_dir_moves_with_a_reattach() {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let cfg = || EngineConfig::isolated().with_default_address_link(true);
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
    let cfg = || EngineConfig::isolated().with_default_address_link(true);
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

/// Runs the re-executed `case` with a private runtime directory.
fn reexec(case: &str) {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::for_sockets(&format!("attach-{case}")).unwrap();
    let runtime = scratch.path().join("rt");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let log = scratch.path().join("out.log");
    let mut child = Server(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_reattached_view", "--nocapture"])
            .env(CASE, case)
            .env("XDG_RUNTIME_DIR", &runtime)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(std::fs::File::create(scratch.path().join("err.log")).unwrap())
            .spawn()
            .unwrap(),
    );
    let mut status = None;
    until("the re-executed case never finished", || {
        status = child.0.try_wait().unwrap();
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
fn a_restarted_server_is_adopted_at_the_old_address() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let old = engine.pid();
    let (target, sock) = own_target(&engine);
    engine.hold_socket();
    let _ = engine.handle.command("restart");
    let stray = restarted(&sock, old);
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
    assert_eq!(new, stray.0, "the restarted server is the one adopted");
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
    let stray = restarted(&sock, old);
    assert!(
        engine.handle.wait_until_settled(wait()),
        "restart closed no channel"
    );
    let _ = engine.leave_report();
    let engine = engine
        .reattach(&target, &EngineConfig::isolated(), Some(old))
        .unwrap();
    let new = engine.pid();
    assert_eq!(new, stray.0, "the restarted server is the one adopted");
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
    let count = "return #vim.api.nvim_get_autocmds({ group = 'view_bridge' })";
    let channel = engine.api_info.channel_id;
    engine.handle.reattach(channel).unwrap();
    answer_vim_enter(&engine, &rx);
    let once = lua(&engine, count);
    engine.handle.reattach(channel).unwrap();
    answer_vim_enter(&engine, &rx);
    assert!(once.as_u64().unwrap() > 0, "the bridge registered nothing");
    assert_eq!(
        lua(&engine, count),
        once,
        "a second reattach doubled the bridge"
    );
    assert_eq!(eval(&engine, "g:view"), Value::from(1));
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
    if let Some(status) = server.0.try_wait().unwrap() {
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
    assert!(server.0.try_wait().unwrap().is_none());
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
        server.0.try_wait().unwrap().is_none(),
        "the first leave's fuse fired after a later UI left"
    );
    let _third = ui_on(&sock);
    std::thread::sleep(view_test_support::host_deadline(fuse * 2));
    assert!(
        server.0.try_wait().unwrap().is_none(),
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
        server.0.try_wait().unwrap().is_none(),
        "the fuse fired with a UI on"
    );
    drop(second);
}
