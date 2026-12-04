//! Runs the two detachable-session rows against a real view and nvim, at
//! the smallest sample count the drivers take: `reattach`, which times
//! `view --connect` against nvim's `--remote-ui`, and `detach_input`, the
//! input row typed into a view started with `--session`.
//!
//! What each case holds is the driver's own bookkeeping: every sample on
//! both arms completed, so every launch painted its marker and every client
//! exited once detached, and once the driver has returned no process it
//! started is alive and the session's state home is gone. One more case
//! fails the driver after the session is up and holds the same of the
//! guard alone.
//!
//! Linux only: the census of what a driver started reads each process's
//! environment out of `/proc`, the one place a process the session's
//! server spawned can be told apart from the host's other editors.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use view_bench::boundaries::screen_holds;
use view_bench::scenarios::{reattach, taps, Protocol};
use view_bench::session::{BenchSession, NvimSpec, SpawnSpec, ViewSpec};
use view_test_support::ScratchDir;

/// Text only the config's own `VimEnter` window puts on the screen.
const MARKER: &str = "VIEWLIVEREATTACHMARKER";

/// More marker lines than the grid has rows, so no float hides them all.
const MARKER_LINES: usize = 60;

/// The census's step between two reads of the process table.
const CENSUS_STEP: Duration = Duration::from_millis(25);

/// Every case starts sessions under this process's pid, and the census
/// tells one case's processes from another's only by its scratch root, so
/// the cases run one at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The smallest protocol the drivers take: one measured sample, no warmup,
/// one trial.
fn one_sample() -> Protocol {
    Protocol {
        samples: 1,
        warmup: 0,
        trials: 1,
        ..Protocol::default()
    }
}

/// The pinned engine on `PATH`, as an absolute path for `--nvim-bin`.
fn nvim_bin() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("nvim"))
        .find(|path| path.is_file())
}

/// `view` built from this tree with `features`, into `target_dir` when the
/// build would otherwise replace the binary other tests run.
fn built_view(features: &str, target_dir: Option<&Path>) -> PathBuf {
    let release = !cfg!(debug_assertions);
    let mut command =
        std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.args(["build", "-p", "view", "--bin", "view"]);
    if release {
        command.arg("--release");
    }
    if !features.is_empty() {
        command.args(["--features", features]);
    }
    let root = target_dir.map_or_else(view_oracle::target_root, Path::to_path_buf);
    if target_dir.is_some() {
        command.arg("--target-dir").arg(&root);
    }
    let status = command.status().expect("cargo runs");
    assert!(status.success(), "{command:?} failed");
    root.join(if release { "release" } else { "debug" })
        .join("view")
}

fn plain_view() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| built_view("", None)).clone()
}

/// The tapped build lives in a target directory of its own, the way the
/// bench's own builds do, so the plain `view` other tests run is never
/// replaced by it.
fn tapped_view() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| built_view("bench-taps", Some(&view_oracle::target_root().join("taps"))))
        .clone()
}

/// One side's scratch homes under `root`, with the marker's `VimEnter`
/// window planted in its config.
fn side(root: &Path, tag: &str) -> (Vec<(OsString, OsString)>, PathBuf) {
    use std::os::unix::fs::DirBuilderExt;
    let dir = root.join(tag);
    let plugin = dir.join("config").join("nvim").join("plugin");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(dir.join("config").join("nvim").join("init.lua"), "").unwrap();
    std::fs::write(
        plugin.join("marker.lua"),
        format!(
            "vim.api.nvim_create_autocmd('VimEnter', {{ once = true, callback = function()\n\
               vim.cmd('vsplit')\n\
               local scratch = vim.api.nvim_create_buf(false, true)\n\
               vim.api.nvim_buf_set_lines(scratch, 0, -1, false,\n\
                 vim.split(string.rep('{MARKER}\\n', {MARKER_LINES}), '\\n'))\n\
               vim.api.nvim_win_set_buf(0, scratch)\n\
             end }})\n"
        ),
    )
    .unwrap();
    let runtime = dir.join("runtime");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&runtime)
        .unwrap();
    let env = [
        ("XDG_CONFIG_HOME", dir.join("config")),
        ("XDG_DATA_HOME", dir.join("data")),
        ("XDG_STATE_HOME", dir.join("state")),
        ("XDG_CACHE_HOME", dir.join("cache")),
        ("XDG_RUNTIME_DIR", runtime),
    ]
    .into_iter()
    .map(|(key, value)| (OsString::from(key), value.into_os_string()))
    .chain([
        (OsString::from("TERM"), OsString::from("xterm-256color")),
        (OsString::from("COLORTERM"), OsString::from("truecolor")),
    ])
    .collect();
    std::fs::write(dir.join("scratch.txt"), "scratch\n").unwrap();
    (env, dir)
}

fn view_side(root: &Path, view: &Path, nvim: &Path) -> SpawnSpec {
    let (env, dir) = side(root, "view");
    SpawnSpec {
        program: view.to_path_buf(),
        args: vec![
            OsString::from("--nvim-bin"),
            nvim.as_os_str().to_os_string(),
            dir.join("scratch.txt").into_os_string(),
        ],
        env,
        cwd: Some(dir),
        measured_program: None,
    }
}

fn nvim_side(root: &Path, nvim: &Path) -> SpawnSpec {
    let (env, dir) = side(root, "nvim");
    SpawnSpec {
        program: nvim.to_path_buf(),
        args: vec![dir.join("scratch.txt").into_os_string()],
        env,
        cwd: Some(dir),
        measured_program: None,
    }
}

/// The state homes [`reattach::over_session`] makes for this process.
fn session_homes() -> Vec<PathBuf> {
    let prefix = format!("vbs-{}-", std::process::id());
    std::fs::read_dir("/tmp")
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

/// The live pids whose environment names `tag`.
fn tagged_pids(tag: &[u8]) -> BTreeSet<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return BTreeSet::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|environ| environ.windows(tag.len()).any(|window| window == tag))
        })
        .collect()
}

/// What the census saw while a driver ran.
#[derive(Default)]
struct Seen {
    /// Every pid whose environment named the case's scratch root.
    tagged: BTreeSet<u32>,
    /// Every pid a session's pid file named.
    servers: BTreeSet<u32>,
}

/// Reads the process table and the session pid files until stopped, so the
/// case can name what the driver started after the driver has returned.
struct Census {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    thread: std::thread::JoinHandle<()>,
}

impl Census {
    fn start(tag: &Path) -> Self {
        let tag = tag.as_os_str().as_encoded_bytes().to_vec();
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let thread = {
            let (stop, seen) = (Arc::clone(&stop), Arc::clone(&seen));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let tagged = tagged_pids(&tag);
                    let servers: Vec<u32> = session_homes()
                        .iter()
                        .filter_map(|home| {
                            std::fs::read_to_string(
                                home.join("view").join("sessions").join("bench.pid"),
                            )
                            .ok()?
                            .trim()
                            .parse()
                            .ok()
                            .filter(|pid: &u32| *pid > 1)
                        })
                        .collect();
                    let mut seen = seen.lock().unwrap();
                    seen.tagged.extend(tagged);
                    seen.servers.extend(servers);
                    drop(seen);
                    std::thread::sleep(CENSUS_STEP);
                }
            })
        };
        Self { stop, seen, thread }
    }

    fn finish(self) -> Seen {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().unwrap();
        Arc::try_unwrap(self.seen)
            .ok()
            .unwrap()
            .into_inner()
            .unwrap()
    }
}

/// Holds that the census saw a session server, that the server carried
/// the side's environment, and that nothing the driver started outlived
/// it. Whatever did outlive it is ended and removed first, so a failing
/// case leaves nothing for the next one to find.
fn assert_all_ended(seen: &Seen, tag: &Path) {
    let alive: Vec<(u32, Option<String>)> = tagged_pids(tag.as_os_str().as_encoded_bytes())
        .into_iter()
        .map(|pid| (pid, view_test_support::process_state(pid)))
        .collect();
    for (pid, _) in &alive {
        view_oracle::kill_process_group(*pid);
    }
    let homes = session_homes();
    for home in &homes {
        let _ = std::fs::remove_dir_all(home);
    }
    assert!(
        !seen.servers.is_empty(),
        "no session pid file was ever seen, so nothing below is evidence about the guard"
    );
    assert!(
        seen.tagged.is_superset(&seen.servers),
        "the session server {:?} did not carry the side's environment, so the census \
         cannot see it",
        seen.servers
    );
    assert!(
        alive.is_empty(),
        "processes the driver started are still alive (pid, state): {alive:?}"
    );
    assert!(
        homes.is_empty(),
        "a session's state home, with its socket, pid file and lock, outlived the driver: \
         {homes:?}"
    );
}

/// The engine, or `None` after announcing the skip.
fn engine(case: &str) -> Option<PathBuf> {
    let nvim = nvim_bin();
    if nvim.is_none() {
        view_test_support::announce_skip(case, "no nvim on PATH");
    }
    nvim
}

#[test]
fn reattach_times_every_connect_and_leaves_nothing_running() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(nvim) = engine("reattach_times_every_connect_and_leaves_nothing_running") else {
        return;
    };
    let view = plain_view();
    let root = ScratchDir::for_sockets("ra").unwrap();
    // a side as deep as a CI runner's workspace puts it, where a session
    // socket under the side's own state home would not fit an address
    let view_spec = view_side(&root.join("w".repeat(80)), &view, &nvim);
    let nvim_spec = nvim_side(&root, &nvim);
    let protocol = one_sample();

    let census = Census::start(&root);
    let outcome = reattach::run(
        ViewSpec(&view_spec),
        NvimSpec(&nvim_spec),
        root.join("nvim").join("ui.sock"),
        &protocol,
        MARKER,
    );
    let seen = census.finish();

    let outcome = outcome.expect("the reattach driver ran to the end");
    assert_eq!(outcome.summary.view.len(), protocol.samples);
    assert_eq!(outcome.summary.nvim.len(), protocol.samples);
    assert_all_ended(&seen, &root);
    assert!(!root.join("nvim").join("ui.sock").exists());
}

#[test]
fn detach_input_types_into_a_session_and_leaves_nothing_running() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(nvim) = engine("detach_input_types_into_a_session_and_leaves_nothing_running") else {
        return;
    };
    let view = tapped_view();
    let root = ScratchDir::for_sockets("di").unwrap();
    let plain = view_side(&root, &view, &nvim);
    let tap_path = root.join("view").join("tap.fifo");
    let pipe = taps::TapPipe::create(&tap_path).unwrap();
    let protocol = one_sample();

    let census = Census::start(&root);
    let outcome = reattach::over_session(&taps::shim_taps_spec(plain, &tap_path)).and_then(
        |(spec, guard)| {
            let outcome = taps::run_input_path(
                &spec,
                &pipe,
                &protocol,
                view_test_support::host_deadline(Duration::from_secs(30)),
            );
            drop(guard);
            outcome
        },
    );
    let seen = census.finish();

    let outcome = outcome.expect("the detach_input driver ran to the end");
    assert_eq!(outcome.trial_distributions.len(), protocol.trials);
    assert!(outcome
        .trial_distributions
        .iter()
        .all(|trial| trial.len() == protocol.samples));
    assert_all_ended(&seen, &root);
}

/// A driver that fails once the session is up leaves the guard to end it.
/// The failure is the nvim arm's server exiting before it binds a socket
/// in a directory that does not exist.
#[test]
fn a_reattach_run_failing_after_the_session_started_still_ends_it() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(nvim) = engine("a_reattach_run_failing_after_the_session_started_still_ends_it")
    else {
        return;
    };
    let view = plain_view();
    let root = ScratchDir::for_sockets("rf").unwrap();
    let view_spec = view_side(&root, &view, &nvim);
    let nvim_spec = nvim_side(&root, &nvim);

    let census = Census::start(&root);
    let outcome = reattach::run(
        ViewSpec(&view_spec),
        NvimSpec(&nvim_spec),
        root.join("no-such-dir").join("ui.sock"),
        &one_sample(),
        MARKER,
    );
    let seen = census.finish();

    let err = outcome
        .expect_err("an unbindable nvim socket fails the run")
        .to_string();
    assert!(
        err.contains("[nvim side]") && err.contains("before binding"),
        "the run failed somewhere other than the nvim server: {err}"
    );
    assert_all_ended(&seen, &root);
}

/// `view --kill` alone ends a real session: the pid file the guard's
/// fallback would signal names no process, so only the server's answer on
/// its socket can end it.
#[test]
fn the_guard_ends_a_session_through_view_alone() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(nvim) = engine("the_guard_ends_a_session_through_view_alone") else {
        return;
    };
    let view = plain_view();
    let root = ScratchDir::for_sockets("rk").unwrap();
    let plain = view_side(&root, &view, &nvim);

    let census = Census::start(&root);
    let (spec, guard) = reattach::over_session(&plain).unwrap();
    let mut session = BenchSession::spawn(&spec).unwrap();
    let painted = session.wait_screen(
        view_test_support::host_deadline(Duration::from_secs(30)),
        |screen| screen_holds(screen, MARKER),
    );
    let screen = session.screen_text();
    session.send(b"\x1b:View session detach\r").unwrap();
    let detached = session.wait_exit(view_test_support::host_deadline(Duration::from_secs(10)));
    let pid_file = session_homes()
        .first()
        .map(|home| home.join("view").join("sessions").join("bench.pid"));
    let server_ran = pid_file.as_ref().is_some_and(|file| file.exists());
    if let Some(file) = &pid_file {
        let _ = std::fs::write(file, "0");
    }
    drop(guard);
    let seen = census.finish();

    assert!(
        painted,
        "the session never painted its marker; screen:\n{screen}"
    );
    assert!(detached, "the client was still running once detached");
    assert!(server_ran, "the session wrote no pid file");
    assert_all_ended(&seen, &root);
}
