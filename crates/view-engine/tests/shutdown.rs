//! Engine lifecycle/shutdown tests: `Drop` must never deadlock even with a
//! request in flight, and the graceful-shutdown mechanism must actually
//! take the graceful path with a responsive child and fall back to
//! `SIGKILL` with an unresponsive one, read off the `ShutdownPath` the code
//! records at the branch it takes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;
use view_core::msg::Msg;
use view_engine::process::{Engine, EngineConfig, ShutdownPath};

mod common;

/// Kills `pid` unconditionally, in each platform's own spelling.
///
/// Windows is covered rather than left a no-op: this is what a failing test
/// uses to avoid orphaning a wedged editor, and a shared Windows host
/// collects those just as readily as a unix one.
fn kill_pid(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .status();
    }
    #[cfg(not(any(unix, windows)))]
    let _ = pid;
}

/// Kills the child it holds unless [`disarm`](Self::disarm)ed first, so a
/// test that fails while its child is wedged does not leave that child
/// running: the failure arrives precisely because nothing in the test can
/// reach a shutdown that never returned, and a shared machine collects one
/// orphaned editor per such failure.
///
/// Disarmed on every path that has already reaped the child, never left to
/// fire on a pid the test is done with: a reaped pid can be reused, and
/// signalling one is signalling whichever unrelated process now holds it.
struct KillOnDrop(Option<u32>);

impl KillOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            kill_pid(pid);
        }
    }
}

#[test]
fn drop_with_request_in_flight_does_not_deadlock_and_reaps_child() {
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let pid = engine.pid();
    // the drop under test happens on another thread, so the child outlives
    // a deadlock there: nothing left holds the Engine whose own Drop would
    // reap it
    let mut orphan_guard = KillOnDrop(Some(pid));
    let handle = engine.handle.clone();

    // nvim's event loop is single-threaded: a synchronous sleep keeps this
    // request genuinely in flight (nvim has not yet replied) across the
    // window in which the Engine is dropped underneath it
    let in_flight = std::thread::spawn(move || {
        let _ = handle.request("nvim_command", vec![rmpv::Value::from("sleep 200m")]);
    });
    std::thread::sleep(Duration::from_millis(20));

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(engine);
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(3)))
            .is_ok(),
        "Engine::drop deadlocked with a request in flight"
    );
    // the drop returned, so the child is already reaped and its pid is no
    // longer this test's to signal
    orphan_guard.disarm();
    let _ = in_flight.join();

    assert!(
        !common::pid_in_process_table(pid),
        "child pid {pid} still in the process table after Engine dropped: \
         not reaped"
    );
}

/// How long a test here waits for nvim to act on `qa!` before calling it
/// wedged. Sized as a liveness bound rather than a performance one: a child
/// that has not run at all in a minute is not a descheduled child, whatever
/// the host's load.
const GRACEFUL_EXIT_LIVENESS_BOUND: Duration = Duration::from_secs(60);

/// The engine deadline the tests of responsive shutdown configure,
/// deliberately far past [`GRACEFUL_EXIT_LIVENESS_BOUND`] so it cannot
/// expire while any of them is still watching.
///
/// Which branch a responsive child drives the code down is what those tests
/// assert, so a deadline able to fire mid-test would make the answer a
/// function of host load. No budget value avoids that: one tight enough to
/// mean anything on a quiet host force-kills a genuinely responsive child on
/// a loaded one. Large but finite because `graceful_kill` turns it into an
/// `Instant` deadline, and an effectively infinite duration overflows that
/// addition rather than meaning "never".
const GRACEFUL_DEADLINE_PAST_THE_TEST: Duration = Duration::from_secs(300);

/// Runs `work` against the child `pid` on its own thread and hands back
/// what it produced, failing the test if nothing arrives within
/// [`GRACEFUL_EXIT_LIVENESS_BOUND`] and killing `pid` on the way out.
///
/// Keeps the wait under the test's own control rather than the engine's.
/// An engine deadline able to expire mid-test picks the graceful-vs-forced
/// branch by host load, and reports the result as the wrong branch; an
/// expiry here can only mean the child never exited at all, and says that.
///
/// `work` consumes or borrows the `Engine` on the worker thread, so on the
/// expiry path nothing left in the test owns the child: no `Drop` will run
/// for it, and the very condition being reported is that the shutdown it
/// was handed to never returned.
fn within_liveness_bound<T: Send + 'static>(
    subject: &str,
    pid: u32,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let mut orphan_guard = KillOnDrop(Some(pid));
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    let wedged = format!(
        "{subject} produced nothing within {GRACEFUL_EXIT_LIVENESS_BOUND:?}: \
         nvim never exited after qa!, so it is wedged rather than merely slow \
         to be scheduled. The child was killed on the way out of this failure, \
         since nothing here can reach a shutdown that never returned"
    );
    let received = rx.recv_timeout(GRACEFUL_EXIT_LIVENESS_BOUND);
    if !matches!(received, Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
        // work returned or unwound, and either way the engine it held was
        // dropped, which reaped the child: the pid is no longer this test's
        // to signal
        orphan_guard.disarm();
        if let Err(panic) = worker.join() {
            std::panic::resume_unwind(panic);
        }
    }
    received.expect(&wedged)
}

#[test]
fn shutdown_exits_gracefully_without_sigkill_when_responsive() {
    let cfg = EngineConfig::isolated().with_shutdown_timeout(GRACEFUL_DEADLINE_PAST_THE_TEST);
    let engine = Engine::spawn(cfg).unwrap();
    // named by pid so a failure below points at the process it concerns,
    // not just at the fact that one existed
    let pid = engine.pid();
    let subject = format!("shutdown of nvim pid {pid}");
    let outcome = within_liveness_bound(&subject, pid, move || engine.shutdown()).unwrap();

    assert_eq!(
        outcome.path,
        ShutdownPath::Graceful,
        "a responsive nvim was force-killed rather than left to exit on its \
         own; status {:?}",
        outcome.status
    );
    // which signal ended a process is a unix-only fact; the path assertion
    // above is the cross-platform half and stays ungated
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert!(
            outcome.status.signal().is_none(),
            "the graceful path ran but the child died by signal {:?}: it went \
             down of something other than the qa! it was asked to perform",
            outcome.status.signal()
        );
    }
}

#[test]
fn shutdown_force_kills_when_unresponsive_within_timeout() {
    let cfg = EngineConfig::isolated().with_shutdown_timeout(Duration::from_millis(50));
    let engine = Engine::spawn(cfg).unwrap();

    // `:sleep` alone does not work here: Neovim's sleep implementation
    // still pumps its event loop (and processes the qa! notification)
    // while waiting. `system()` runs the shell command synchronously via a
    // blocking wait on the main thread, which genuinely stalls nvim's event
    // loop, so qa! cannot be processed until it returns; the forced-kill
    // fallback must fire well before this ~3s shell command finishes.
    // request_timeout itself returns quickly regardless, bounded by its own
    // timeout on the write phase, since the response can never arrive while
    // nvim is blocked.
    //
    // The command is spelled per platform because nvim runs it through
    // `&shell`: `sleep` is not a thing cmd.exe can run, and a stall command
    // that silently fails to stall would leave a responsive child taking the
    // graceful path and failing this test for the wrong reason.
    let stall = if cfg!(windows) {
        "system('ping -n 4 127.0.0.1')"
    } else {
        "system('sleep 3')"
    };
    let _ = engine.handle.request_timeout(
        "nvim_eval",
        vec![rmpv::Value::from(stall)],
        Duration::from_millis(10),
    );

    let outcome = engine.shutdown().unwrap();
    assert_eq!(
        outcome.path,
        ShutdownPath::Forced,
        "a stalled nvim was reported as exiting on its own; status {:?}",
        outcome.status
    );
    // as above: SIGKILL is the unix spelling of the forced path, while the
    // path assertion itself holds on every platform
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(
            outcome.status.signal(),
            Some(9),
            "the forced path ran but the child did not die of SIGKILL; status {:?}",
            outcome.status
        );
    }
}

/// Drains `msgs` until the reader thread's terminal `Msg::EngineStopped`
/// arrives, returning whether it did inside
/// [`GRACEFUL_EXIT_LIVENESS_BOUND`].
///
/// Draining rather than reading one message: the same sink carries redraw
/// and request traffic, and a `qa!` produces some of it on the way out, so
/// the terminal signal is not necessarily the first thing to arrive.
fn wait_for_engine_stopped(msgs: &std::sync::mpsc::Receiver<Msg>) -> bool {
    let deadline = std::time::Instant::now() + GRACEFUL_EXIT_LIVENESS_BOUND;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match msgs.recv_timeout(left) {
            Ok(Msg::EngineStopped { .. }) => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

/// `wait_exit` is what the runtime loop calls in response to
/// `Msg::EngineStopped` (the reader thread already saw the connection end);
/// it must still resolve a real exit status via the same graceful-kill
/// machinery `shutdown`/`Drop` use, not hang or fabricate one.
#[test]
fn wait_exit_resolves_a_normally_exiting_child() {
    let cfg = EngineConfig::isolated().with_shutdown_timeout(GRACEFUL_DEADLINE_PAST_THE_TEST);
    let mut engine = Engine::spawn(cfg).unwrap();
    let (sink, msgs) = std::sync::mpsc::sync_channel(64);
    let (_pump, _cutover) = engine.start_pump(sink);

    // ask nvim to exit on its own, independent of wait_exit's own qa!, so
    // this proves wait_exit correctly observes a child that is already
    // exiting rather than being the sole cause of the exit
    engine
        .handle
        .notify("nvim_command", vec![rmpv::Value::from("qa!")])
        .unwrap();

    // that the exit happened is then read off the connection rather than
    // assumed after a sleep: EngineStopped is what the reader thread routes
    // the instant nvim's stream ends, and is the very signal the runtime
    // loop calls wait_exit in response to. A request cannot stand in for it,
    // because an RPC-issued qa! only sets nvim exiting and lets the messages
    // already queued behind it be answered on the way out
    assert!(
        wait_for_engine_stopped(&msgs),
        "nvim's channel never ended after the qa! it was sent, so the child \
         was not already exiting when wait_exit ran"
    );

    let pid = engine.pid();
    let subject = format!("wait_exit on nvim pid {pid}");
    let info = within_liveness_bound(&subject, pid, move || engine.wait_exit());
    assert_eq!(
        info.code,
        Some(0),
        "expected a clean exit code, got {info:?}"
    );
    assert!(!info.by_signal);
}

/// The seam a failed write asks through: it must report on the child, never
/// end it.
///
/// The bug this pins had the runtime resolve every failed write by calling
/// `leave_report`, whose `wait_exit` opens with `qa!`. Against a live nvim
/// that is not a diagnosis, it is a cause of death: nvim runs `VimLeavePre`,
/// the exit comes back announced and clean, and the caller reads a transient
/// write error as the user's own `:q` and leaves 0 with nothing on screen to
/// say why.
#[test]
fn a_live_child_reports_no_stop_and_is_not_asked_to_quit() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let pid = engine.pid();
    let mut orphan_guard = KillOnDrop(Some(pid));
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    let report = engine.leave_report_if_exited();
    // a report means the child was reaped, and its pid is free for reuse
    if report.is_some() {
        orphan_guard.disarm();
    }
    assert!(
        report.is_none(),
        "a running child has no stop to report, and saying otherwise is what \
         turns a write error into an exit"
    );

    // the connection still answers, so nothing was sent that would make it
    // stop answering: an engine handed `qa!` is inside VimLeavePre or gone
    assert_eq!(
        engine.handle.eval_str("1 + 1").unwrap(),
        "2",
        "the engine stopped answering, so the observation ended the session \
         it was supposed to be observing"
    );
    let report = engine.leave_report_if_exited();
    if report.is_some() {
        orphan_guard.disarm();
    }
    assert!(
        report.is_none(),
        "asking twice must not be what kills it either"
    );

    drop(engine);
    orphan_guard.disarm();
}

/// The other half of the same seam: a child that is on its way out must be
/// reported as a stop even though `try_wait` has not caught it yet.
///
/// The window is real -- nvim closes the embed channel, then writes shada
/// and runs `VimLeave` before the process actually goes -- and a write
/// losing its pipe inside it is the user's own `:q` arriving a hair ahead of
/// the reader's `Msg::EngineStopped`. Calling that "still running" hands it
/// to supervision, which on the shipped default respawns the editor the user
/// just closed.
#[test]
fn a_child_whose_connection_closed_is_reported_as_a_stop_not_a_broken_write() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let pid = engine.pid();
    let mut orphan_guard = KillOnDrop(Some(pid));
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    // nvim's own exit, not a teardown of view's: `command` never answers
    // because the process leaves mid-request, so its Err is the barrier that
    // says the exit has genuinely started
    assert!(engine.handle.command("qa!").is_err());

    let (exit, _) = engine
        .leave_report_if_exited()
        .expect("a connection that has closed is a stop, whatever try_wait has caught up with");
    orphan_guard.disarm();
    assert_eq!(exit.code, Some(0), "nvim's own status, got {exit:?}");
}

/// A restart's teardown never asks a live child to quit.
///
/// `:qa!` unloads nvim's buffers normally, which deletes their swap files --
/// the very files the restart exists to bring the user's unsaved work back
/// from. Killing the child leaves them on disk, and the exit status is the
/// evidence of which of the two happened: a graceful `qa!` leaves 0, a
/// signal leaves no code at all.
#[cfg(unix)]
#[test]
fn a_restart_teardown_kills_the_child_rather_than_asking_it_to_quit() {
    use std::os::unix::process::ExitStatusExt;

    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let mut orphan_guard = KillOnDrop(Some(engine.pid()));
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    let status = engine.kill_exit().unwrap();
    orphan_guard.disarm();
    assert_eq!(
        status.signal(),
        Some(9),
        "the child left on its own terms, so the teardown asked it to quit and \
         took the user's swap files with it: {status:?}"
    );
}

#[cfg(unix)]
#[test]
fn wait_exit_maps_external_signal_kill_to_128_plus_signal() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let pid = engine.pid();
    std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let info = engine.wait_exit();
    assert_eq!(info.code, Some(137), "expected 128+SIGKILL, got {info:?}");
    assert!(info.by_signal);
}

/// Dropping an engine gives its editor the time to end a job slow to end,
/// so the job is gone when the drop returns.
///
/// A panic reaches the engine only through this `Drop`, and an editor
/// killed before its jobs have ended leaves them running with nothing left
/// to end them.
#[cfg(unix)]
#[test]
fn a_dropped_engine_ends_a_job_slow_to_end() {
    let scratch = view_test_support::ScratchDir::new("drop-job").unwrap();
    let [ready, shell] = ["ready", "shell"].map(|f| scratch.path().join(f));
    let script = scratch.path().join("job.sh");
    std::fs::write(
        &script,
        format!(
            "trap 'sleep 1; exit 0' TERM\necho $$ > '{}'\n: > '{}'\n\
             while :; do sleep 0.05; done\n",
            shell.display(),
            ready.display()
        ),
    )
    .unwrap();
    let cfg = EngineConfig::isolated()
        .with_arg("-c")
        .with_arg(format!("call jobstart(['sh', '{}'])", script.display()));
    let engine = Engine::spawn(cfg).unwrap();
    let mut editor_guard = KillOnDrop(Some(engine.pid()));
    // `--embed` holds the `-c` command until a UI attaches
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let deadline =
        std::time::Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
    while !ready.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the job never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let pid: u32 = std::fs::read_to_string(&shell)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut job_guard = KillOnDrop(Some(pid));

    drop(engine);
    editor_guard.disarm();
    let ended = !common::pid_running(pid);
    if ended {
        job_guard.disarm();
    }
    assert!(
        ended,
        "the editor was ended before its job, which is left running"
    );
}

/// The engine's `v:servername`, the address its terminals hand on as `$NVIM`.
#[cfg(unix)]
fn servername(engine: &Engine) -> std::path::PathBuf {
    let name = engine
        .handle
        .request_timeout(
            "nvim_get_vvar",
            vec![rmpv::Value::from("servername")],
            common::rpc_deadline(),
        )
        .unwrap();
    std::path::PathBuf::from(name.as_str().expect("v:servername is a string"))
}

/// The directory holding a local engine's socket, asserted to be the one
/// view owns: `view/<this pid>.<n>/nvim.sock`, live while the engine runs.
#[cfg(unix)]
fn socket_dir(engine: &Engine) -> std::path::PathBuf {
    let socket = servername(engine);
    let dir = socket.parent().unwrap().to_path_buf();
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        socket.ends_with("nvim.sock")
            && name.starts_with(&format!("{}.", std::process::id()))
            && dir.parent().unwrap().ends_with("view"),
        "v:servername {socket:?} is not in a directory view owns"
    );
    assert!(
        std::os::unix::net::UnixStream::connect(&socket).is_ok(),
        "v:servername {socket:?} names no live socket"
    );
    dir
}

#[cfg(unix)]
#[test]
fn a_killed_engines_socket_directory_is_gone_once_it_is_dropped() {
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let dir = socket_dir(&engine);
    kill_pid(engine.pid());
    drop(engine);
    assert!(
        !dir.exists(),
        "a killed engine left {dir:?} behind once dropped"
    );
}

/// A quit leaves through `std::process::exit`, which drops nothing, so the
/// reap itself has to remove the directory.
#[cfg(unix)]
#[test]
fn a_reaped_engines_socket_directory_is_gone_before_any_drop() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let dir = socket_dir(&engine);
    let _ = engine.finish_exit();
    let gone = !dir.exists();
    drop(engine);
    assert!(gone, "a reaped engine left {dir:?} behind until its drop");
}

/// A committed stand-in under `scripts/test-fixtures/`.
#[cfg(unix)]
fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures")
        .join(name)
}

/// The starts a stand-in logged, `listen` or `default` each.
#[cfg(unix)]
fn starts(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// `view --clean`'s own config (no `-n`, so no swap-off request follows the
/// handshake) with an `nvim_bin` that cannot bind the socket view hands it,
/// the way one running the editor as another user or inside a sandbox
/// cannot: `scripts/test-fixtures/nvim-unbindable` starts the editor with
/// `--listen` pointed under `/dev/null`, after `noise` bytes of standard
/// error, so the editor exits saying it cannot listen.
#[cfg(unix)]
fn assert_an_unbindable_editor_starts_on_its_own_address(noise: usize) {
    let scratch = view_test_support::ScratchDir::new("unbindable").unwrap();
    let log = scratch.path().join("starts");
    let cfg = EngineConfig::default()
        .with_arg("--clean")
        .with_nvim_bin(fixture("nvim-unbindable"))
        .with_env("VIEW_UNBINDABLE_NVIM", EngineConfig::default().nvim_bin)
        .with_env("VIEW_UNBINDABLE_LOG", &log)
        .with_env("VIEW_UNBINDABLE_NOISE", noise.to_string());
    let engine = Engine::spawn(cfg).expect("an editor refused its socket never started");
    assert_eq!(
        starts(&log),
        ["listen", "default"],
        "the editor was not started once more on its own address"
    );
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("the editor started on its own address refused a UI");
    let socket = servername(&engine);
    assert!(
        !socket.starts_with("/dev/null"),
        "the editor reports the address it could not bind: {socket:?}"
    );
    assert!(
        std::os::unix::net::UnixStream::connect(&socket).is_ok(),
        "v:servername {socket:?} names no live socket"
    );
}

#[cfg(unix)]
#[test]
fn an_editor_that_cannot_bind_its_socket_starts_on_its_own_address() {
    assert_an_unbindable_editor_starts_on_its_own_address(0);
}

/// The request that finds the refusal races the editor's bind, so one spawn
/// passing says little: fifty in a row take about a second.
#[cfg(unix)]
#[test]
fn an_editor_that_cannot_bind_its_socket_starts_on_its_own_address_every_time() {
    for _ in 0..50 {
        assert_an_unbindable_editor_starts_on_its_own_address(0);
    }
}

/// An editor run as another user can bind neither view's socket nor its own
/// default address in this user's runtime directory. nvim starts without a
/// server when the default cannot be bound, and that editor is still one a
/// UI can attach to.
#[cfg(unix)]
#[test]
fn an_editor_that_can_bind_no_address_at_all_starts_without_one() {
    let scratch = view_test_support::ScratchDir::new("unbindable-everywhere").unwrap();
    let log = scratch.path().join("starts");
    let cfg = EngineConfig::default()
        .with_arg("--clean")
        .with_nvim_bin(fixture("nvim-unbindable"))
        .with_env("VIEW_UNBINDABLE_NVIM", EngineConfig::default().nvim_bin)
        .with_env("VIEW_UNBINDABLE_LOG", &log)
        .with_env("VIEW_UNBINDABLE_EVERYWHERE", "1");
    let engine = Engine::spawn(cfg).expect("an editor with no address never started");
    assert_eq!(starts(&log), ["listen", "default"]);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("an editor with no address refused a UI");
    assert_eq!(servername(&engine), std::path::PathBuf::new());
}

/// An address the caller names is the caller's choice, so it is not
/// replaced; an editor that cannot bind it fails the spawn in nvim's words.
#[cfg(unix)]
#[test]
fn an_address_the_caller_names_and_the_editor_cannot_bind_fails_the_spawn() {
    let refused = Engine::spawn(
        EngineConfig::default()
            .with_isolated_sockets(true)
            .with_arg("--clean")
            .with_arg("--listen")
            .with_arg("/dev/null/view-caller.sock"),
    );
    let err = refused
        .err()
        .expect("an editor that could not bind its address was reported started");
    assert!(
        err.to_string().contains("Failed to --listen"),
        "the spawn's error does not carry the refusal: {err}"
    );

    let scratch = view_test_support::ScratchDir::for_sockets("refusing-caller").unwrap();
    let log = scratch.path().join("starts");
    let err = Engine::spawn(
        EngineConfig::isolated()
            .with_nvim_bin(fixture("nvim-refusing"))
            .with_env("VIEW_REFUSING", "refused")
            .with_env("VIEW_REFUSING_LOG", &log)
            .with_arg("--listen")
            .with_arg(scratch.path().join("caller.sock")),
    )
    .err()
    .expect("an editor that could not bind its address was reported started");
    assert_eq!(
        starts(&log),
        ["listen"],
        "the caller's address was replaced"
    );
    assert!(
        err.to_string()
            .ends_with("start: Failed to --listen: permission denied"),
        "the spawn's error does not carry the refusal: {err}"
    );
}

/// The Windows form of the test above: a pipe name the caller passes is
/// not replaced, and an editor that cannot create it because this test
/// already holds it fails the spawn in nvim's words, after one start.
///
/// nvim writes one "Failed to start server" line to `NVIM_LOG_FILE` per
/// start that cannot take its address, so the log counts the starts.
#[cfg(windows)]
#[test]
fn a_pipe_the_caller_names_and_the_editor_cannot_create_fails_the_spawn() {
    let scratch = view_test_support::ScratchDir::for_sockets("caller-pipe").unwrap();
    let log = scratch.path().join("nvim.log");
    let name = format!(r"\\.\pipe\view-caller-{}", std::process::id());
    let _held = hold_pipe(&name);
    let err = Engine::spawn(
        EngineConfig::default()
            .with_isolated_sockets(true)
            .with_arg("--clean")
            .with_env("NVIM_LOG_FILE", &log)
            .with_arg("--listen")
            .with_arg(&name),
    )
    .err()
    .expect("an editor that could not create its pipe was reported started");
    assert!(
        err.to_string().contains("Failed to --listen"),
        "the spawn's error does not carry the refusal: {err}"
    );
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        logged.matches("Failed to start server").count(),
        1,
        "the caller's pipe was not tried exactly once:\n{logged}"
    );
}

/// Creates the named pipe `name` as its first instance and holds it until
/// the handle drops, so no other process can create it.
#[cfg(windows)]
fn hold_pipe(name: &str) -> std::os::windows::io::OwnedHandle {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE};
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call, and a null
    // security descriptor takes the default.
    #[allow(unsafe_code)]
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE,
            1,
            0,
            0,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(
        handle,
        INVALID_HANDLE_VALUE,
        "{name}: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: a valid handle the call above created and nothing else owns.
    #[allow(unsafe_code)]
    unsafe {
        std::os::windows::io::OwnedHandle::from_raw_handle(handle)
    }
}

#[cfg(unix)]
#[test]
fn an_editor_that_floods_its_standard_error_before_it_cannot_bind_still_starts() {
    assert_an_unbindable_editor_starts_on_its_own_address(300_000);
}

/// A spawn of `scripts/test-fixtures/nvim-refusing` in `mode`, the starts
/// it logged, and how long the spawn took against its handshake timeout.
#[cfg(unix)]
fn spawn_refusing(mode: &str) -> (Option<String>, Vec<String>, Duration, Duration) {
    let scratch = view_test_support::ScratchDir::new("refusing").unwrap();
    let log = scratch.path().join("starts");
    let handshake = view_test_support::host_deadline(Duration::from_secs(1));
    let cfg = EngineConfig::isolated()
        .with_nvim_bin(fixture("nvim-refusing"))
        .with_env("VIEW_REFUSING", mode)
        .with_env("VIEW_REFUSING_LOG", &log)
        .with_handshake_timeout(handshake);
    let started = std::time::Instant::now();
    let failed = Engine::spawn(cfg).err().map(|err| err.to_string());
    (failed, starts(&log), started.elapsed(), handshake)
}

#[cfg(unix)]
#[test]
fn an_editor_that_never_listens_anywhere_is_started_twice_and_reported() {
    let (failed, starts, ..) = spawn_refusing("refused");
    let failed = failed.expect("an editor that never started was reported started");
    assert_eq!(starts, ["listen", "default"]);
    assert!(
        failed.ends_with("start: Failed to --listen: permission denied"),
        "the spawn's error does not carry the refusal: {failed}"
    );
}

#[cfg(unix)]
#[test]
fn an_editor_that_fails_for_another_reason_is_started_once() {
    let (failed, starts, ..) = spawn_refusing("other");
    assert!(
        failed.is_some(),
        "an editor that never started was reported started"
    );
    assert_eq!(starts, ["listen"]);
}

/// An editor that never answers costs the spawn its handshake timeout and
/// [`view_engine::process::REFUSAL_WAIT`] more for the exit a refusal is
/// read from, and no longer: the stand-in keeps running for ten seconds,
/// past the bound below at the most it scales to.
#[cfg(unix)]
#[test]
fn an_editor_that_says_it_cannot_listen_and_keeps_running_is_started_once() {
    let (failed, starts, took, handshake) = spawn_refusing("lingering");
    assert!(
        failed.is_some(),
        "an editor that never answered was reported started"
    );
    assert_eq!(starts, ["listen"]);
    assert!(
        took < handshake
            + view_test_support::HostBudget::new(
                view_engine::process::REFUSAL_WAIT,
                Duration::from_millis(1500)
            )
            .total(),
        "a spawn whose editor never answered took {took:?} against a {handshake:?} handshake"
    );
}

/// A spawn of `scripts/test-fixtures/nvim-unbindable` with `env` set on it,
/// and the file its starts are logged to.
#[cfg(unix)]
fn spawn_unbindable(
    scratch: &view_test_support::ScratchDir,
    env: &[(&str, &str)],
) -> (Engine, std::path::PathBuf) {
    let log = scratch.path().join("starts");
    let mut cfg = EngineConfig::default()
        .with_arg("--clean")
        .with_nvim_bin(fixture("nvim-unbindable"))
        .with_env("VIEW_UNBINDABLE_NVIM", EngineConfig::default().nvim_bin)
        .with_env("VIEW_UNBINDABLE_LOG", &log);
    for (name, value) in env {
        cfg = cfg.with_env(name, value);
    }
    (Engine::spawn(cfg).expect("the editor never started"), log)
}

/// Another sweep can remove view's directory for an editor between its
/// making and the editor binding in it, which reads as a refusal of the
/// address: the editor starts once more on its own.
#[cfg(unix)]
#[test]
fn an_editor_whose_directory_is_swept_before_it_binds_starts_on_its_own_address() {
    let scratch = view_test_support::ScratchDir::new("swept-before-bind").unwrap();
    let (engine, log) = spawn_unbindable(&scratch, &[("VIEW_UNBINDABLE_ADDRESS", "swept")]);
    assert_eq!(starts(&log), ["listen", "default"]);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("the editor started on its own address refused a UI");
    let socket = servername(&engine);
    assert!(
        !socket.ends_with("nvim.sock") && std::os::unix::net::UnixStream::connect(&socket).is_ok(),
        "v:servername {socket:?} is not a live socket on the editor's own address"
    );
}

/// Standard error is drained while the handshake runs, so an editor that
/// writes more than a pipe holds before it binds is started once.
#[cfg(unix)]
#[test]
fn an_editor_that_floods_its_standard_error_and_binds_is_started_once() {
    let scratch = view_test_support::ScratchDir::new("flood-binds").unwrap();
    let (engine, log) = spawn_unbindable(
        &scratch,
        &[
            ("VIEW_UNBINDABLE_ADDRESS", "kept"),
            ("VIEW_UNBINDABLE_NOISE", "300000"),
        ],
    );
    assert_eq!(starts(&log), ["listen"]);
    socket_dir(&engine);
}

/// The servername request follows every handshake, so a spawn that binds
/// has to read as one each time: fifty in a row.
#[cfg(unix)]
#[test]
fn an_editor_that_binds_its_socket_is_served_there_every_time() {
    for _ in 0..50 {
        let engine = Engine::spawn(
            EngineConfig::default()
                .with_isolated_sockets(true)
                .with_arg("--clean"),
        )
        .expect("an editor that binds never started");
        socket_dir(&engine);
    }
}

/// An address the caller names is served as given, view places none of its
/// own beside it, and the socket is gone once the engine is.
#[cfg(unix)]
#[test]
fn an_address_the_caller_names_and_the_editor_binds_is_served_there() {
    let scratch = view_test_support::ScratchDir::for_sockets("caller-binds").unwrap();
    let path = scratch.path().join("caller.sock");
    let engine = Engine::spawn(
        EngineConfig::default()
            .with_isolated_sockets(true)
            .with_arg("--clean")
            .with_arg("--listen")
            .with_arg(&path),
    )
    .expect("an editor on the caller's own address never started");
    assert_eq!(servername(&engine), path);
    let listens = engine
        .command_line()
        .iter()
        .filter(|arg| *arg == "--listen")
        .count();
    assert_eq!(listens, 1, "view placed an address beside the caller's");
    drop(engine);
    assert!(!path.exists(), "the caller's socket outlived the engine");
}

/// How long the slow config in
/// `an_editor_whose_config_is_slow_is_served_on_views_socket` spins before
/// the editor can answer.
#[cfg(unix)]
const SLOW_CONFIG_SPIN: Duration = Duration::from_secs(1);

/// view's own launch shape, attached late, with a user config that spends
/// [`SLOW_CONFIG_SPIN`] before the editor answers: the servername request is answered
/// with the handshake, on view's socket.
#[cfg(unix)]
#[test]
fn an_editor_whose_config_is_slow_is_served_on_views_socket() {
    let scratch = view_test_support::ScratchDir::new("slow-config").unwrap();
    let config = scratch.path().join("config");
    std::fs::create_dir_all(config.join("nvim")).unwrap();
    std::fs::write(
        config.join("nvim/init.lua"),
        format!(
            "local t = vim.uv.hrtime() while vim.uv.hrtime() - t < {} do end\n",
            SLOW_CONFIG_SPIN.as_nanos()
        ),
    )
    .unwrap();
    let started = std::time::Instant::now();
    let engine = Engine::spawn(
        EngineConfig::default()
            .with_isolated_sockets(true)
            .with_late_attach(80, 24)
            .with_env("XDG_CONFIG_HOME", &config)
            .with_env("XDG_DATA_HOME", scratch.path().join("data"))
            .with_env("XDG_STATE_HOME", scratch.path().join("state")),
    )
    .expect("an editor with a slow config never started");
    let took = started.elapsed();
    assert!(
        took >= SLOW_CONFIG_SPIN,
        "the config never ran: the spawn took {took:?}"
    );
    socket_dir(&engine);
}

/// An editor view spawned that announced a quit with status 0 and was then
/// killed exits with the kill's status, never the one it announced.
#[cfg(unix)]
#[test]
fn a_child_killed_after_announcing_its_quit_keeps_the_kills_status() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let pid = engine.pid();
    // a quit that announces with view's own call and then holds inside
    // `VimLeavePre`, so the kill lands after the announcement
    let announce = format!(
        "local channel for _, c in ipairs(vim.api.nvim_list_chans()) do \
         if c.stream == 'stdio' then channel = c.id end end \
         vim.api.nvim_create_autocmd('VimLeavePre', {{callback = function() \
         {} vim.uv.sleep(60000) end}}) \
         vim.schedule(function() vim.cmd('qa!') end)",
        view_engine::nvim_api::LEAVE_CALL
    );
    engine
        .handle
        .request_timeout(
            "nvim_exec_lua",
            vec![announce.into(), rmpv::Value::Array(vec![])],
            Duration::from_secs(5),
        )
        .unwrap();
    let deadline =
        std::time::Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
    while engine.handle.quit_code() != Some(0) {
        assert!(
            std::time::Instant::now() < deadline,
            "no quit was announced"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    kill_pid(pid);
    let deadline =
        std::time::Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
    let zombie = || {
        std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .trim_start()
                    .starts_with('Z')
            })
    };
    while !zombie() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let info = engine.wait_exit();
    assert_ne!(
        info.code,
        Some(0),
        "the announced status stood in for a kill: {info:?}"
    );
}
