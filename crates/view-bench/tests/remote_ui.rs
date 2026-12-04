//! Proves the control arm's mechanism before any row depends on it: an
//! nvim `--remote-ui` client, hosted in the same pty the measured arms
//! use, draws a headless server's buffer and echoes typed input into it.
//!
//! Unix only. The arm exists to attribute a latency residual measured on
//! the two unix classes, and the socket handshake it relies on is a unix
//! socket path rather than a named pipe.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use view_bench::boundaries::screen_holds;
use view_bench::remote_ui::RemoteUiServer;
use view_bench::session::{BenchSession, SettleBound, SpawnSpec};
use view_test_support::ScratchDir;

/// How long the client is given to go quiet after spawning, and the quiet
/// window it has to hold, before the host's own contention is accounted
/// for. The quiet window is the code's own constant and does not move; the
/// rest of the bound is a pty spawning nvim twice and is the host's.
const SETTLE_BOUND: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_millis(500);

/// The environment entry that turns a run of this binary into the
/// intermediate harness the reaping case kills.
const INTERMEDIATE: &str = "VIEW_BENCH_REMOTE_UI_INTERMEDIATE";

/// How long the server is given to leave once its harness has been killed.
///
/// The discriminator, not slack: an unreaped server does not leave at all.
const REAPED: Duration = Duration::from_secs(3);

/// The step between two looks at the process table.
const POLL: Duration = Duration::from_millis(10);

/// How long a keystroke is given to come back on the client's screen,
/// likewise before scaling: all of it is a round trip through two live
/// processes.
const TYPED_BOUND: Duration = Duration::from_secs(10);

/// Resolves the engine the rest of the harness measures, skipping rather
/// than failing when it is absent: this is a mechanism proof, not a
/// dependency check, and `task ci` already verifies the pin separately.
fn nvim_bin() -> Option<PathBuf> {
    let bin =
        std::env::var_os("VIEW_NVIM_BIN").map_or_else(|| PathBuf::from("nvim"), PathBuf::from);
    std::process::Command::new(&bin)
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|_| bin)
}

/// A scratch root for one case, removed by the guard it is returned as on
/// every exit path -- a failing assertion included.
fn scratch(tag: &str) -> ScratchDir {
    ScratchDir::new(&format!("remote-ui-{tag}")).unwrap()
}

/// The bare-nvim spec both cases below start a server from, over a fixture
/// file written into `dir`.
fn bare_spec(nvim: PathBuf, dir: &std::path::Path) -> SpawnSpec {
    let file = dir.join("scratch.txt");
    std::fs::write(&file, "REMOTEUIFIXTURE\n").unwrap();
    SpawnSpec {
        program: nvim,
        args: vec![
            OsString::from("-u"),
            OsString::from("NONE"),
            OsString::from("-n"),
            file.into_os_string(),
        ],
        env: vec![(OsString::from("TERM"), OsString::from("xterm-256color"))],
        cwd: Some(dir.to_path_buf()),
        measured_program: None,
    }
}

#[test]
fn a_remote_ui_client_draws_the_headless_servers_buffer_and_echoes_typing() {
    let Some(nvim) = nvim_bin() else {
        view_test_support::announce_skip(
            "a_remote_ui_client_draws_the_headless_servers_buffer_and_echoes_typing",
            "no nvim on PATH or at $VIEW_NVIM_BIN",
        );
        return;
    };
    let dir = scratch("echo");
    let bare = bare_spec(nvim, &dir);

    let server = RemoteUiServer::start(&bare, dir.join("ui.sock")).expect("headless server");
    let mut client = BenchSession::spawn(&server.client_spec(&bare)).expect("remote ui client");
    assert!(
        client.settle(SettleBound {
            quiet: QUIET,
            deadline: view_test_support::HostBudget::new(QUIET, SETTLE_BOUND.saturating_sub(QUIET))
                .total(),
        }),
        "the client never went quiet; screen:\n{}",
        client.screen_text()
    );

    assert!(
        client.with_screen(|screen| screen_holds(screen, "REMOTEUIFIXTURE")),
        "the client drew no buffer the server holds, so the arm would be measuring an empty \
         frame rather than a round trip; screen:\n{}",
        client.screen_text()
    );

    client.send(b"ozREMOTEUITYPED").unwrap();
    let deadline = std::time::Instant::now() + view_test_support::host_deadline(TYPED_BOUND);
    let mut seen = false;
    while std::time::Instant::now() < deadline {
        if client.with_screen(|screen| screen_holds(screen, "REMOTEUITYPED")) {
            seen = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(
        seen,
        "typing into the client never reached the screen, so the arm cannot time a keypress; \
         screen:\n{}",
        client.screen_text()
    );

    client.shutdown();
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The line the intermediate writes to stderr once its server is listening,
/// followed by the server's pid and the socket it listens on.
const PID_MARKER: &str = "remote-ui control server pid ";

/// Turns this binary into a harness that owns a live control server and then
/// stops, so the case below has something to kill outright.
///
/// A test rather than a fixture binary: the server it starts is the one the
/// rows use, spawned through the same call, and a second crate built to hold
/// that call would be proving its own copy of it. Inert unless the case
/// below re-execs this binary with `INTERMEDIATE` set, which is what keeps
/// an ordinary `cargo test` run from parking here.
///
/// Reports the server's own pid rather than leaving the case to recognise it:
/// every capability probe this file runs is also called `nvim`, so a search
/// by name adopts whichever one the process table happens to hold.
#[test]
fn the_intermediate_parent() {
    use std::io::Write;

    // the case that kills this process owns the folder: a guard held here
    // would never run
    let Some(dir) = std::env::var_os(INTERMEDIATE).map(PathBuf::from) else {
        return;
    };
    let Some(nvim) = nvim_bin() else {
        return;
    };
    let bare = bare_spec(nvim, &dir);
    let socket = dir.join("ui.sock");
    let server = RemoteUiServer::start(&bare, socket.clone()).expect("headless server");
    let mut stderr = std::io::stderr();
    writeln!(stderr, "{PID_MARKER}{} {}", server.pid(), socket.display()).unwrap();
    stderr.flush().unwrap();
    // parks here holding the server: the case below kills this process
    // without ever writing a byte
    let mut byte = [0_u8; 1];
    let _ = std::io::Read::read(&mut std::io::stdin(), &mut byte);
}

/// A control server does not outlive the harness that started it, even when
/// that harness is killed outright and its `Drop` never runs.
///
/// The server has no pty to hang up and no controlling terminal, so nothing
/// about a dead harness reaches it on its own: a headless nvim left holding
/// its socket is a stray that lives until the host is rebooted.
///
/// Three mechanisms, one claim: `PR_SET_PDEATHSIG` on Linux, the watcher
/// process off it, and the job object on Windows (see
/// `view_proc::spawn_tied_to_this_process`).
#[test]
fn a_control_server_dies_with_a_harness_that_was_killed_outright() {
    use std::io::BufRead;

    if nvim_bin().is_none() {
        view_test_support::announce_skip(
            "a_control_server_dies_with_a_harness_that_was_killed_outright",
            "no nvim on PATH or at $VIEW_NVIM_BIN",
        );
        return;
    }
    let dir = scratch("orphan-intermediate");
    let harness = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["the_intermediate_parent", "--exact", "--nocapture"])
        .env(INTERMEDIATE, dir.path())
        // the park above reads this, so it stays open rather than
        // answering EOF the moment the case starts
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("re-exec this test binary as the intermediate harness");
    let mut harness = view_test_support::reap::ChildGuard::new(harness, "the_intermediate_parent");
    let reader = std::io::BufReader::new(harness.child().stderr.take().unwrap());
    let (server, socket) = reader
        .lines()
        .map_while(Result::ok)
        .find_map(|line| {
            let (pid, socket) = line.strip_prefix(PID_MARKER)?.split_once(' ')?;
            Some((pid.parse::<u32>().ok()?, socket.to_owned()))
        })
        .unwrap_or_else(|| {
            panic!(
                "the intermediate harness must report the pid and socket of the server it started"
            )
        });
    // the server is no child of this process, so a failed case ends it
    // here, matched by the socket only it listens on
    let mut server_guard = view_test_support::reap::Stray::new(server, socket);
    assert!(
        live(server),
        "the server was already gone before its harness was killed, so nothing below is \
         evidence about the kill"
    );

    harness
        .child()
        .kill()
        .expect("kill the intermediate harness outright");
    harness
        .child()
        .wait()
        .expect("reap the intermediate harness");

    let deadline = std::time::Instant::now() + view_test_support::host_deadline(REAPED);
    while live(server) {
        assert!(
            std::time::Instant::now() < deadline,
            "the control server {server} outlived the harness that started it, with no \
             terminal and no socket peer left to end it (process state {:?})",
            view_test_support::process_state(server)
        );
        std::thread::sleep(POLL);
    }
    // gone, so its pid may already name another process
    server_guard.disarm();
}

/// Whether `pid` still runs. A killed orphan keeps its table entry until a
/// reaper the host's load may starve collects it.
fn live(pid: u32) -> bool {
    view_test_support::pid_running(pid)
}
