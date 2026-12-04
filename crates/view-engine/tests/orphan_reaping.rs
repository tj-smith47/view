//! What happens to an engine child when the process that owns it dies
//! without running a destructor.
//!
//! `Engine`'s `Drop` covers every exit view chooses and none of the ones it
//! does not: a `SIGKILL`, a harness timeout or a restarted session leaves
//! the child an orphan. A healthy `nvim --embed` still notices its RPC pipe
//! close and exits on its own, so the only child that can prove anything
//! here is one wedged past noticing -- which is exactly the shape found
//! reparented to init at 100% CPU for days.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

/// Set on the re-executed copy of this binary that plays the parent being
/// killed. Absent in an ordinary suite run, where
/// [`the_intermediate_parent`] is a no-op.
const INTERMEDIATE: &str = "VIEW_ENGINE_ORPHAN_INTERMEDIATE";

/// The line the intermediate writes to stderr once its engine is wedged.
const PID_MARKER: &str = "orphan-reaping engine pid ";

/// The line the intermediate writes for the child it spawns *without* a
/// tie, which must outlive it exactly as an untied child always has.
const UNTIED_MARKER: &str = "orphan-reaping untied pid ";

/// How long the wedged engine keeps spinning if nothing kills it.
///
/// A bound rather than a wait: the assertions below are decided inside
/// [`REAPED`], and this only puts a ceiling on what a failing run can leave
/// behind. It is the discriminator too -- an engine that outlives its parent
/// on stdin EOF alone would not go until this expires, an order of magnitude
/// past the window the reap is asserted in.
const BUSY_NANOS: u64 = 30_000_000_000;

/// How long the orphan is given to leave the process table once its parent
/// is gone.
const REAPED: std::time::Duration = std::time::Duration::from_secs(3);

/// The parent half of the pin, run in a re-executed copy of this binary so
/// there is a process to kill that is not the test harness itself.
///
/// Wedges its engine in a synchronous Lua loop -- one that pumps no event
/// loop, so the child reads no RPC, notices no closed pipe and ignores
/// `SIGTERM` -- reports the child's pid, and parks on a read of its own
/// standard input that only its parent can end.
#[test]
fn the_intermediate_parent() {
    use std::io::{Read, Write};

    if std::env::var_os(INTERMEDIATE).is_none() {
        return;
    }
    let engine =
        view_engine::process::Engine::spawn(view_engine::process::EngineConfig::isolated())
            .unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    // an ordinary spawn, deliberately not view-proc's: an editor runs a
    // clipboard helper and a language server this way, and neither is the
    // child the tie was given
    #[allow(clippy::zombie_processes)]
    let untied = long_running().spawn().unwrap();
    // nothing waits on this child by design -- it has to outlive the process
    // that spawned it -- so a panic anywhere below would leave it running out
    // its own full length on a host other suites share. The two endings this
    // file measures run no destructor at all, so the guard reaches only the
    // paths where the case itself gave up
    let untied = EndedOnDrop::new(untied.id());
    // typed rather than requested: a blocking request for work that never
    // returns could not be waited on and then reported
    engine
        .handle
        .input(&format!(
            ":lua local t=vim.uv.hrtime() while {BUSY_NANOS} - (vim.uv.hrtime()-t) > 0 do end<CR>"
        ))
        .unwrap();
    // the engine's own silence is the readiness condition: one still reading
    // the command line answers this promptly, and one inside the loop
    // answers it not at all
    let deadline = common::rpc_poll_deadline_for(30);
    while engine.handle.get_mode().is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "the engine kept answering after being told to spin, so it never wedged"
        );
    }
    let mut stderr = std::io::stderr();
    writeln!(stderr, "{PID_MARKER}{}", engine.pid()).unwrap();
    writeln!(stderr, "{UNTIED_MARKER}{}", untied.pid()).unwrap();
    stderr.flush().unwrap();
    let mut byte = [0_u8; 1];
    let _ = std::io::stdin().read(&mut byte);
}

/// Starts the intermediate, waits for the engine it wedges, ends it with
/// `end`, and asserts the orphan leaves the process table inside [`REAPED`].
///
/// One driver for both endings below: what differs between them is a single
/// call, and the half that decides whether the pin proves anything -- the
/// engine live before the ending, the deadline after it -- is the same
/// either way.
fn a_wedged_engine_is_ended_by(end: fn(&mut std::process::Child), ending: &str) {
    use std::io::BufRead;

    let mut parent = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["the_intermediate_parent", "--exact", "--nocapture"])
        .env(INTERMEDIATE, "1")
        // held open for the whole test: the intermediate parks on a read of
        // this pipe, so the only thing that ends it is the ending below
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // ended here on a failed case, before the ending below runs
    let mut parent_guard = EndedOnDrop::new(parent.id());
    let mut reported = std::io::BufReader::new(parent.stderr.take().unwrap())
        .lines()
        .map_while(Result::ok);
    let mut pid_after = |marker: &str| {
        reported
            .by_ref()
            .find_map(|line| {
                line.strip_prefix(marker)
                    .and_then(|pid| pid.trim().parse::<u32>().ok())
            })
            .unwrap_or_else(|| panic!("the intermediate must report {marker}"))
    };
    let engine_pid = pid_after(PID_MARKER);
    // the engine the case exists to see end, ended here when it does not
    let mut engine_guard = EndedOnDrop::new(engine_pid);
    let mut untied = EndedOnDrop::new(pid_after(UNTIED_MARKER));
    let engine_alive = common::pid_running(engine_pid);
    if !engine_alive {
        engine_guard.disarm();
    }
    assert!(
        engine_alive,
        "the engine was already gone before its parent was \
         ended, so nothing below is evidence about the ending"
    );

    end(&mut parent);
    parent.wait().unwrap();
    // reaped, so its pid is free for any process to take
    parent_guard.disarm();

    // asks whether the engine still runs: once killed it is reparented, and
    // its table entry stands until a reaper the host's load may starve
    // collects it
    let deadline = std::time::Instant::now() + view_test_support::host_deadline(REAPED);
    while common::pid_running(engine_pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "the engine outlived the parent that owned it ({ending}, process \
             state {:?}): a child wedged in synchronous Lua reads no closed \
             pipe and ignores SIGTERM, so without a tie it spins until \
             something kills it",
            view_test_support::process_state(engine_pid)
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // gone, so its pid may already name another process
    engine_guard.disarm();
    // read before the guard ends it, asserted after: the reading is the
    // evidence and the ending is the cleanup, and one of them has to run
    // whether the other passes or not
    let untied_alive = common::pid_running(untied.pid());
    if !untied_alive {
        untied.disarm();
    }
    assert!(
        untied_alive,
        "a child the parent spawned without a tie went with it ({ending}): \
         the tie reaches the one child it was given, and a mechanism that \
         takes the whole process instead takes every clipboard helper and \
         language server the editor ever ran"
    );
}

/// A child that runs long enough to be asked about after the case has ended
/// whatever spawned it.
fn long_running() -> std::process::Command {
    #[cfg(unix)]
    let mut command = std::process::Command::new("sleep");
    #[cfg(unix)]
    command.arg("300");
    #[cfg(windows)]
    let mut command = std::process::Command::new("ping");
    #[cfg(windows)]
    command.args(["-n", "300", "127.0.0.1"]);
    command.stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    command
}

/// Ends the process it names when the case leaves, however the case leaves,
/// unless the case saw that process end first.
///
/// By pid on both sides of the pin: in the intermediate a `Child` is in hand
/// but must not be waited on, and in the driver the process is one the case
/// never spawned itself.
struct EndedOnDrop(Option<u32>);

impl EndedOnDrop {
    fn new(pid: u32) -> Self {
        Self(Some(pid))
    }

    fn pid(&self) -> u32 {
        self.0.unwrap_or_default()
    }

    /// Signals nothing on drop: a pid whose process is gone can be reused.
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for EndedOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            end_pid(pid);
        }
    }
}

/// Ends a process this case started through one it started, by pid: nothing
/// in the case owns a handle to it, and it outlives the parent that did.
fn end_pid(pid: u32) {
    #[cfg(unix)]
    let mut ended = std::process::Command::new("kill");
    #[cfg(unix)]
    ended.args(["-KILL", &pid.to_string()]);
    #[cfg(windows)]
    let mut ended = std::process::Command::new("taskkill");
    #[cfg(windows)]
    ended.args(["/PID", &pid.to_string(), "/F"]);
    let _ = ended
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// A wedged engine dies with the parent that owns it, even when that parent
/// dies by `SIGKILL` and runs no destructor at all.
///
/// Three mechanisms, one claim: `PR_SET_PDEATHSIG` on Linux, the watcher
/// process off it, and the job object on Windows (see
/// `view_proc::spawn_tied_to_this_process`). The case is the same on all of
/// them because what it asserts is the claim and not the mechanism.
#[test]
fn a_wedged_engine_dies_with_a_parent_that_was_killed_outright() {
    a_wedged_engine_is_ended_by(
        |parent| {
            parent.kill().unwrap();
        },
        "killed outright",
    );
}

/// The same, for the ending a terminal or a service manager actually sends
/// -- to a process that installed no handler for it, which is what the
/// intermediate below is.
///
/// The two endings reach the tie by different kernel paths and this is the
/// one that can be caught: the parent-death signal is named against a
/// thread, and a `SIGTERM` nothing catches ends every thread the process
/// had, the one that armed it included. A pin on `SIGKILL` says nothing
/// about that, so both are asked.
///
/// What this is not is view's own fatal-signal teardown. A libtest binary
/// has no handler to install one from -- nothing in `std` registers a
/// signal, and view's own registration lives behind `view-tui`'s terminal
/// handle -- so what runs here is the default action, which is no code of
/// the process at all. Two other things hold the teardown path: the forced
/// arm of the shutdown sequence a teardown ends in (`tests/shutdown.rs`'s
/// `shutdown_force_kills_when_unresponsive_within_timeout`, on an engine
/// stalled past answering `qa!`), and a whole session ended that way from
/// outside (`scripts/qa-respawn-loop.sh --signal TERM`, whose signal
/// shapes take view's own fatal-signal path and then count what is left in
/// the process table).
#[cfg(unix)]
#[test]
fn a_wedged_engine_dies_with_a_parent_that_was_asked_to_stop() {
    a_wedged_engine_is_ended_by(
        |parent| {
            // the signal through `kill(1)`: `Child::kill` sends SIGKILL and
            // nothing in std sends any other signal
            let sent = std::process::Command::new("kill")
                .args(["-TERM", &parent.id().to_string()])
                .status()
                .expect("kill must run");
            assert!(sent.success(), "the intermediate must take the signal");
        },
        "asked to stop",
    );
}

/// An engine spawned from a thread that then exits keeps running.
///
/// The parent-death signal names the *thread* that forked the child, not the
/// process, so arming it on whichever thread happened to call `spawn` kills
/// the engine the moment that thread returns -- which is what view's own
/// background attach thread does. That regression surfaced as a live session
/// painting `E305` from the dead child's swap file, a failure whose name
/// says nothing about parent-death signals; this one says it.
#[test]
fn an_engine_spawned_from_a_thread_outlives_that_thread() {
    #[cfg(not(target_os = "linux"))]
    {
        view_test_support::announce_skip(
            "an_engine_spawned_from_a_thread_outlives_that_thread",
            "no parent-death signal is armed off Linux, so no thread owns one",
        );
    }
    #[cfg(target_os = "linux")]
    {
        let engine = std::thread::spawn(|| {
            view_engine::process::Engine::spawn(view_engine::process::EngineConfig::isolated())
        })
        .join()
        .expect("the spawning thread must not panic")
        .expect("the engine starts");

        assert!(
            engine.handle.get_mode().is_ok(),
            "the engine stopped answering once the thread that spawned it \
             exited, so its parent-death signal was armed against that \
             thread rather than the process"
        );
    }
}
