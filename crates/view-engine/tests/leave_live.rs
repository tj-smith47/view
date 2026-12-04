//! What [`EngineHandle::leave`] reads after a live engine's own `:restart`
//! and `:detach`, over a bare [`EngineHandle::start`] connection to a child
//! this file spawns.
//!
//! Every socket and runtime directory is a scratch one. Every child is killed
//! and reaped on drop, and the server `:restart` starts, which is no child of
//! this process, is killed by the pid its parent listed, once its command
//! line shows it is still an nvim.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use view_core::msg::EngineLeave;
use view_engine::process::{Engine, EngineConfig};
use view_engine::{EngineHandle, EngineNotification};
use view_test_support::ScratchDir;

/// The ceiling on the channel closing after the command.
const WAIT: Duration = Duration::from_secs(10);

/// The variable [`LEAVE_HOOK`] reads its children file from.
const CHILDREN_VAR: &str = "VIEW_LEAVE_CHILDREN";

/// The variable [`LEAVE_HOOK`] reads the file it creates when it runs from.
const MARKER_VAR: &str = "VIEW_LEAVE_MARKER";

/// Marks that it ran, lists the server's own children, the server
/// `:restart` starts among them, and announces the quit the way view's
/// bridge does: a request on the stdio channel.
const LEAVE_HOOK: &str = "lua vim.api.nvim_create_autocmd('VimLeavePre', \
    {callback = function() \
    vim.fn.writefile({}, vim.env.VIEW_LEAVE_MARKER) \
    for _, p in ipairs(vim.api.nvim_get_proc_children(vim.fn.getpid())) do \
    vim.fn.writefile({tostring(p)}, vim.env.VIEW_LEAVE_CHILDREN, 'a') end \
    for _, c in ipairs(vim.api.nvim_list_chans()) do if c.stream == 'stdio' then \
    pcall(vim.rpcrequest, c.id, 'view_leaving', vim.v.exiting, \
    vim.fn.eval([[get(v:, 'exitreason', '')]])) end end end})";

/// A child nvim this file spawned, killed and reaped on drop.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The servers [`LEAVE_HOOK`] listed in `file`, each killed on drop while
/// its command line still shows an nvim.
struct Strays<'a>(&'a Path);

impl Drop for Strays<'_> {
    fn drop(&mut self) {
        for pid in listed(self.0) {
            // a listed pid may have been reused by another process since
            if command_line(pid).is_some_and(|line| line.contains("nvim")) {
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        }
    }
}

fn listed(file: &Path) -> Vec<u32> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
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

/// `nvim` with the isolated config's environment, `scratch` as its runtime
/// directory, and listening on `sock`.
fn isolated_nvim(scratch: &Path, sock: &Path) -> Command {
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
    command
        .env("XDG_RUNTIME_DIR", scratch)
        .arg("--listen")
        .arg(sock);
    command
}

/// A headless server listening on `sock`, as a `:connect` target.
fn target(scratch: &Path, sock: &Path) -> Reaped {
    let child = isolated_nvim(scratch, sock)
        .args(["--headless", "--clean", "-n"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the pinned nvim must be on PATH");
    let child = Reaped(child);
    let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
    while UnixStream::connect(sock).is_err() {
        assert!(
            Instant::now() < deadline,
            "the connect target never accepted"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

/// An attached `nvim --embed --clean` listening on `sock`, with the isolated
/// config's environment and `scratch` as its runtime directory.
fn spawn_ui(scratch: &Path, sock: &Path) -> (Reaped, EngineHandle, Receiver<EngineNotification>) {
    let mut command = isolated_nvim(scratch, sock);
    command
        .env(CHILDREN_VAR, scratch.join("children"))
        .env(MARKER_VAR, scratch.join("left"))
        .arg(sock)
        .args(["--embed", "--clean", "-n", "--cmd", "set updatecount=0"])
        .arg("--cmd")
        .arg(LEAVE_HOOK)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = Reaped(command.spawn().expect("the pinned nvim must be on PATH"));
    let stdout = child.0.stdout.take().unwrap();
    let stdin = child.0.stdin.take().unwrap();
    let (handle, notifications) = EngineHandle::start(stdout, stdin);
    handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    (child, handle, notifications)
}

/// Drains `notifications` until the reader ends, within [`WAIT`].
fn until_eof(notifications: &Receiver<EngineNotification>) {
    let wait = view_test_support::host_deadline(WAIT);
    loop {
        match notifications.recv_timeout(wait) {
            Ok(_) => {}
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => panic!("the channel did not close"),
        }
    }
}

#[test]
fn restart_is_recorded_as_restarting_with_its_address() {
    let scratch = ScratchDir::for_sockets("leave-restart").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let children = scratch.path().join("children");
    let _strays = Strays(&children);
    let (_child, handle, notifications) = spawn_ui(scratch.path(), &sock);

    let _ = handle.command("restart");
    until_eof(&notifications);
    assert!(handle.wait_until_settled(view_test_support::host_deadline(WAIT)));

    assert_eq!(
        handle.leave(),
        EngineLeave::Restarting {
            listen: sock.to_string_lossy().into_owned()
        },
        "the restart event outranks the quit VimLeavePre announced after it"
    );
    assert!(
        !listed(&children).is_empty(),
        "the restarted server was not listed, so nothing reaps it"
    );
}

#[test]
fn detach_is_recorded_as_detached() {
    let scratch = ScratchDir::for_sockets("leave-detach").unwrap();
    let sock = scratch.path().join("nvim.sock");
    let (mut child, handle, notifications) = spawn_ui(scratch.path(), &sock);

    let _ = handle.command("detach");
    until_eof(&notifications);
    assert!(handle.wait_until_settled(view_test_support::host_deadline(WAIT)));

    assert_eq!(handle.leave(), EngineLeave::Detached);
    assert!(
        matches!(child.0.try_wait(), Ok(None)),
        "a detached server keeps running"
    );
}

/// `:connect` (`:connect!` with `bang`) from a UI to a second server,
/// answering what the UI's connection recorded, the address it was given,
/// and whether the old server exited and ran its `VimLeavePre`.
fn connect_from_a_ui(label: &str, bang: bool) -> (EngineLeave, String, bool, bool) {
    let scratch = ScratchDir::for_sockets(label).unwrap();
    let far = scratch.path().join("t.sock");
    let _target = target(scratch.path(), &far);
    let (mut child, handle, notifications) =
        spawn_ui(scratch.path(), &scratch.path().join("nvim.sock"));

    let bang = if bang { "!" } else { "" };
    let _ = handle.command(&format!("connect{bang} {}", far.display()));
    until_eof(&notifications);
    assert!(handle.wait_until_settled(view_test_support::host_deadline(WAIT)));

    let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(2));
    let exited = loop {
        if matches!(child.0.try_wait(), Ok(Some(_))) {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let left = scratch.path().join("left").exists();
    (
        handle.leave(),
        far.to_string_lossy().into_owned(),
        exited,
        left,
    )
}

#[test]
fn connect_is_recorded_with_its_address_and_no_quit() {
    let (leave, far, exited, left) = connect_from_a_ui("leave-connect", false);
    assert_eq!(
        leave,
        EngineLeave::Connecting {
            addr: far,
            quit_announced: false
        }
    );
    assert!(!exited && !left, "the old server keeps running");
}

/// `:connect!` ends the old server, but its `VimLeavePre` runs once the
/// channel has closed, so the quit it announces never reaches view.
#[test]
fn connect_bang_is_recorded_with_no_quit_though_the_server_exits() {
    let (leave, far, exited, left) = connect_from_a_ui("leave-connect-bang", true);
    assert!(exited && left, "the old server ran VimLeavePre and exited");
    assert_eq!(
        leave,
        EngineLeave::Connecting {
            addr: far,
            quit_announced: false
        }
    );
}

fn running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Runs `command` on a spawned engine, which leaves its server running, and
/// answers whether the server still runs once `wait_exit` resolved the stop.
fn still_running_after_the_wait(command: &str) -> bool {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let pid = engine.pid();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let _ = engine.handle.command(command);
    assert!(engine
        .handle
        .wait_until_settled(view_test_support::host_deadline(WAIT)));
    assert!(running(pid), "{command} left its server running");
    let _ = engine.wait_exit();
    running(pid)
}

#[test]
fn a_detached_server_is_ended_by_the_wait_that_resolves_the_stop() {
    assert!(!still_running_after_the_wait("detach"));
}

#[test]
fn a_server_left_by_connect_is_ended_by_the_wait_that_resolves_the_stop() {
    let scratch = ScratchDir::for_sockets("leave-wait-connect").unwrap();
    let far = scratch.path().join("t.sock");
    let _target = target(scratch.path(), &far);
    assert!(!still_running_after_the_wait(&format!(
        "connect {}",
        far.display()
    )));
}
