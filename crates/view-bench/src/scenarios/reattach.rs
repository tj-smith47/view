//! The reattach scenario: the launch of a client reattaching to a running
//! session until the screen that session holds is showing again, view's
//! `--connect` paired against nvim's `--remote-ui` on the same config.
//!
//! Each side keeps one server for the whole run: view's is the detachable
//! session `view --session` starts, nvim's a `--headless --listen` server
//! on the same fixture. Every sample launches a fresh client, times it to
//! `marker`, then detaches it and waits for it to exit, so the next sample
//! finds the server with no UI attached, the state a person reattaching
//! finds it in.
//!
//! The detachable-session spawn and the guard that ends the session are
//! shared with the input row measured over a detachable session.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::boundaries::screen_holds;
use crate::pairing::{paired_summary, NvimSamples, PairedSummary, ViewSamples};
use crate::remote_ui::RemoteUiServer;
use crate::sampling::Side;
use crate::scenarios::Protocol;
use crate::session::{BenchSession, NvimSpec, SpawnSpec, ViewSpec};
use crate::BenchError;

/// The name every bench-started detachable session runs under. Each side
/// has a state home of its own, so one name never meets another run's.
pub const SESSION_NAME: &str = "bench";

/// Bound on one launch-to-marker wait, matching the cold-start rows: a
/// plugin-heavy config's first attach legitimately takes hundreds of
/// milliseconds.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(30);

/// Bound on a client's exit after it was told to detach.
const DETACH_TIMEOUT: Duration = Duration::from_secs(10);

/// What view is typed to leave its session running.
const VIEW_DETACH: &[u8] = b"\x1b:View session detach\r";

/// What nvim's remote UI is typed to leave its server running.
const NVIM_DETACH: &[u8] = b"\x1b:silent detach\r";

/// `view` with `--session NAME` placed ahead of the file operand, which
/// is the spec's last argument: every token after the first one view does
/// not recognise is forwarded to nvim.
#[must_use]
pub fn session_spec(view: &SpawnSpec, name: &str) -> SpawnSpec {
    let mut spec = view.clone();
    let at = spec.args.len().saturating_sub(1);
    spec.args.insert(at, OsString::from("--session"));
    spec.args.insert(at + 1, OsString::from(name));
    spec
}

/// The client that reattaches to the session `name`, in `view`'s
/// environment and directory.
#[must_use]
pub fn connect_spec(view: &SpawnSpec, name: &str) -> SpawnSpec {
    SpawnSpec {
        args: vec![OsString::from("--connect"), OsString::from(name)],
        ..view.clone()
    }
}

/// The arguments that end the session `name` whatever it holds.
fn kill_args(name: &str) -> [OsString; 3] {
    [
        OsString::from("--kill"),
        OsString::from(name),
        OsString::from("--force"),
    ]
}

/// The file `<name>.<extension>` view keeps for the session `name` under
/// the state home `env` names.
fn session_file(env: &[(OsString, OsString)], name: &str, extension: &str) -> Option<PathBuf> {
    env.iter()
        .find(|(key, _)| key == STATE_HOME)
        .map(|(_, home)| {
            PathBuf::from(home)
                .join("view")
                .join("sessions")
                .join(format!("{name}.{extension}"))
        })
}

/// The pid file view writes for the session `name` under the state home
/// `env` names.
fn pid_file(env: &[(OsString, OsString)], name: &str) -> Option<PathBuf> {
    session_file(env, name, "pid")
}

/// The variable naming the state home view keeps its sessions under.
const STATE_HOME: &str = "XDG_STATE_HOME";

/// Where the state homes of bench-started sessions are made.
///
/// view keeps a session's socket under the state home and refuses one
/// whose path reaches the 104 bytes macOS allows a socket address. A side's
/// own state home sits deep in the workspace's build tree, and under a CI
/// runner's workspace the socket below it passes that bound.
const SHORT_ROOT: &str = "/tmp";

/// Tells apart the state homes this process makes.
static NEXT_STATE_HOME: AtomicU32 = AtomicU32::new(0);

/// Makes a private, empty state home under [`SHORT_ROOT`].
fn short_state_home() -> Result<PathBuf, BenchError> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = Path::new(SHORT_ROOT).join(format!(
        "vbs-{}-{}",
        std::process::id(),
        NEXT_STATE_HOME.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|err| BenchError::Desync {
            context: format!("making the session's state home {}: {err}", dir.display()),
        })?;
    Ok(dir)
}

/// `view` started as the detachable session [`SESSION_NAME`] under a state
/// home of its own below `/tmp`, with the guard that ends that
/// session and removes the state home. Every later spawn of the side
/// derives from the returned spec, so it finds the session the guard ends.
///
/// # Errors
///
/// [`BenchError::Desync`] when the state home cannot be made.
pub fn over_session(view: &SpawnSpec) -> Result<(SpawnSpec, SessionGuard), BenchError> {
    let home = short_state_home()?;
    let mut spec = session_spec(view, SESSION_NAME);
    spec.env.retain(|(key, _)| key != STATE_HOME);
    spec.env
        .push((OsString::from(STATE_HOME), home.clone().into_os_string()));
    let mut guard = SessionGuard::new(&spec, SESSION_NAME);
    guard.state_home = Some(home);
    Ok((spec, guard))
}

/// A pid read from a session's pid file that may be signalled as a group:
/// 0 and 1 name the caller's own group and init.
fn signallable_pid(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|pid| *pid > 1)
}

/// Ends a detachable session when dropped, on every path out of the run
/// that started it.
///
/// The session's server leads a process group of its own and is no child
/// of the pty its client ran in, so neither the client's kill nor its reap
/// reaches it. The drop runs `view --kill NAME --force`, and where the pid
/// file is still there afterwards, kills the group the pid names.
#[derive(Debug)]
pub struct SessionGuard {
    program: PathBuf,
    env: Vec<(OsString, OsString)>,
    cwd: Option<PathBuf>,
    name: String,
    /// A state home made for this session alone, removed once it has ended.
    state_home: Option<PathBuf>,
}

impl SessionGuard {
    /// A guard over the session `name` that `view` would start. The
    /// program is the measured view binary, so a spec wrapped by the tap
    /// shim still ends its session through view.
    #[must_use]
    pub fn new(view: &SpawnSpec, name: &str) -> Self {
        Self {
            program: view
                .measured_program
                .clone()
                .unwrap_or_else(|| view.program.clone()),
            env: view.env.clone(),
            cwd: view.cwd.clone(),
            name: name.to_string(),
            state_home: None,
        }
    }

    /// `view --kill NAME --force` in the side's environment, `None` where
    /// that environment cannot be made hermetic.
    fn kill_command(&self) -> Option<Command> {
        let mut command = Command::new(&self.program);
        command.args(kill_args(&self.name));
        for (key, value) in &self.env {
            command.env(key, value);
        }
        view_oracle::make_hermetic(&mut command).ok()?;
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Some(command)
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        // `--force` bounds its own wait on the server and kills one that
        // does not answer, so the wait here ends with it
        if let Some(Ok(mut child)) = self
            .kill_command()
            .map(view_proc::spawn_tied_to_this_process)
        {
            let _ = view_proc::wait(&mut child);
        }
        if let Some(file) = pid_file(&self.env, &self.name) {
            let named = std::fs::read_to_string(&file)
                .ok()
                .as_deref()
                .and_then(signallable_pid);
            if let Some(pid) = named {
                view_oracle::kill_process_group(pid);
                let _ = std::fs::remove_file(&file);
            }
        }
        if let Some(home) = &self.state_home {
            let _ = std::fs::remove_dir_all(home);
        }
    }
}

/// One reattach run: the paired summary over every interleaved pair of
/// launches, plus the figures the row reports.
#[derive(Debug)]
pub struct ReattachOutcome {
    pub summary: PairedSummary,
    /// view's p99 launch-to-marker time, in milliseconds.
    pub gated_settled_ms: f64,
    /// view p50 over nvim p50 at the marker.
    pub gated_settled_ratio_p50: f64,
    /// view p99 over nvim p99 at the marker.
    pub gated_settled_ratio_p99: f64,
}

/// Starts the session `session` spawns, waits for `marker`, and detaches.
fn start_session(session: &SpawnSpec, marker: &str) -> Result<(), BenchError> {
    let mut session = BenchSession::spawn(session)?;
    await_marker(&mut session, Instant::now(), marker)?;
    leave(&mut session, VIEW_DETACH)
}

/// Waits for `marker` until [`ATTACH_TIMEOUT`] after `start`.
fn await_marker(
    session: &mut BenchSession,
    start: Instant,
    marker: &str,
) -> Result<(), BenchError> {
    let painted = session.wait_screen(ATTACH_TIMEOUT.saturating_sub(start.elapsed()), |screen| {
        screen_holds(screen, marker)
    });
    if painted {
        return Ok(());
    }
    Err(BenchError::Desync {
        context: format!(
            "{marker:?} never painted within {ATTACH_TIMEOUT:?} of launch; screen:\n{}",
            session.screen_text()
        ),
    })
}

/// Types `detach` and waits for the client to exit, leaving its server.
fn leave(session: &mut BenchSession, detach: &[u8]) -> Result<(), BenchError> {
    session.send(detach)?;
    if session.wait_exit(DETACH_TIMEOUT) {
        return Ok(());
    }
    Err(BenchError::Desync {
        context: format!("the client was still running {DETACH_TIMEOUT:?} after it was detached"),
    })
}

/// One launch of `client`, timed from its spawn to `marker`, then detached
/// with `detach`. Returns milliseconds.
fn reattach_once(client: &SpawnSpec, detach: &[u8], marker: &str) -> Result<f64, BenchError> {
    let start = Instant::now();
    let mut session = BenchSession::spawn(client)?;
    await_marker(&mut session, start, marker)?;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    leave(&mut session, detach)?;
    Ok(ms)
}

/// Runs `protocol.warmup + protocol.samples` reattaches per side, strictly
/// alternating view and nvim, against servers started once on `view` and
/// `nvim`. `nvim_socket` is where nvim's server listens.
///
/// # Errors
///
/// [`BenchError::Desync`] if a server never comes up, a launch never
/// paints `marker`, or a client does not exit once detached; any
/// underlying session error.
pub fn run(
    view_spec: ViewSpec<'_>,
    nvim_spec: NvimSpec<'_>,
    nvim_socket: PathBuf,
    protocol: &Protocol,
    marker: &str,
) -> Result<ReattachOutcome, BenchError> {
    let ViewSpec(view) = view_spec;
    let NvimSpec(nvim) = nvim_spec;
    let (session, _guard) = over_session(view)?;
    start_session(&session, marker).map_err(|e| label("view", e))?;
    let server = RemoteUiServer::start(nvim, nvim_socket).map_err(|e| label("nvim", e))?;
    let view_client = connect_spec(&session, SESSION_NAME);
    let nvim_client = server.client_spec(nvim);
    // the server's own VimEnter window may still be opening when its
    // socket binds; view's first launch above waited for it, so nvim's
    // first attach is untimed for the same reason
    reattach_once(&nvim_client, NVIM_DETACH, marker).map_err(|e| label("nvim", e))?;

    let per_side = protocol.warmup + protocol.samples;
    let mut view_ms = Vec::with_capacity(per_side);
    let mut nvim_ms = Vec::with_capacity(per_side);
    for index in 0..per_side {
        let first = if index % 2 == 0 {
            Side::View
        } else {
            Side::Nvim
        };
        for side in [first, first.other()] {
            match side {
                Side::View => view_ms.push(
                    reattach_once(&view_client, VIEW_DETACH, marker)
                        .map_err(|e| label("view", e))?,
                ),
                Side::Nvim => nvim_ms.push(
                    reattach_once(&nvim_client, NVIM_DETACH, marker)
                        .map_err(|e| label("nvim", e))?,
                ),
            }
        }
        std::thread::sleep(protocol.inter_sample);
    }
    let summary = paired_summary(
        ViewSamples(&view_ms),
        NvimSamples(&nvim_ms),
        protocol.warmup,
    )?;
    Ok(ReattachOutcome {
        gated_settled_ms: summary.view.p99(),
        gated_settled_ratio_p50: summary.ratio_p50,
        gated_settled_ratio_p99: summary.ratio_p99,
        summary,
    })
}

fn label(side: &str, err: BenchError) -> BenchError {
    match err {
        BenchError::Desync { context } => BenchError::Desync {
            context: format!("[{side} side] {context}"),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn view_spec(program: &str, state: &str) -> SpawnSpec {
        SpawnSpec {
            program: PathBuf::from(program),
            args: vec![
                OsString::from("--nvim-bin"),
                OsString::from("/view/bin/nvim"),
                OsString::from("/view/scratch.txt"),
            ],
            env: vec![(OsString::from("XDG_STATE_HOME"), OsString::from(state))],
            cwd: None,
            measured_program: None,
        }
    }

    #[test]
    fn the_session_flag_stands_ahead_of_the_file_operand() {
        let spec = session_spec(&view_spec("/view/bin/view", "/view/state"), SESSION_NAME);
        assert_eq!(
            spec.args,
            [
                "--nvim-bin",
                "/view/bin/nvim",
                "--session",
                SESSION_NAME,
                "/view/scratch.txt"
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn the_client_attaches_by_name_and_opens_no_file() {
        let spec = connect_spec(&view_spec("/view/bin/view", "/view/state"), SESSION_NAME);
        assert_eq!(spec.args, ["--connect", SESSION_NAME].map(OsString::from));
        assert_eq!(spec.env, view_spec("/view/bin/view", "/view/state").env);
        assert_eq!(spec.cwd, view_spec("/view/bin/view", "/view/state").cwd);
    }

    #[test]
    fn the_guard_ends_the_session_through_the_measured_binary() {
        let wrapped = SpawnSpec {
            measured_program: Some(PathBuf::from("/view/bin/view")),
            ..view_spec("sh", "/view/state")
        };
        assert_eq!(
            SessionGuard::new(&wrapped, SESSION_NAME).program,
            PathBuf::from("/view/bin/view")
        );
        assert_eq!(
            SessionGuard::new(&view_spec("/view/bin/view", "/view/state"), SESSION_NAME).program,
            PathBuf::from("/view/bin/view")
        );
    }

    /// A side whose state home is as deep as a CI runner's workspace puts
    /// the session's socket where it still fits the 104 bytes view allows,
    /// and the guard removes that state home with the session.
    #[test]
    fn the_session_socket_fits_a_socket_address_from_any_workspace() {
        let deep = format!("/{}", "w".repeat(200));
        let (spec, guard) = over_session(&view_spec("/view/no-such-view", &deep)).unwrap();
        let socket = session_file(&spec.env, SESSION_NAME, "sock").unwrap();
        assert!(
            socket.as_os_str().len() < 104,
            "{} does not fit a socket address",
            socket.display()
        );
        assert_eq!(
            spec.env.iter().filter(|(key, _)| key == STATE_HOME).count(),
            1
        );
        assert_eq!(guard.env, spec.env);
        let home = guard.state_home.clone().unwrap();
        assert!(home.is_dir());
        drop(guard);
        assert!(!home.exists(), "the guard left {}", home.display());
    }

    #[test]
    fn a_pid_naming_the_callers_group_or_init_is_never_signalled() {
        assert_eq!(signallable_pid("4242\n"), Some(4242));
        assert_eq!(signallable_pid("0"), None);
        assert_eq!(signallable_pid("1"), None);
        assert_eq!(signallable_pid("not a pid"), None);
    }

    #[test]
    fn the_pid_file_is_the_one_view_writes_under_the_sides_state_home() {
        assert_eq!(
            pid_file(
                &view_spec("/view/bin/view", "/view/state").env,
                SESSION_NAME
            ),
            Some(PathBuf::from("/view/state/view/sessions/bench.pid"))
        );
        assert_eq!(pid_file(&[], SESSION_NAME), None);
    }

    /// The drop runs view's own `--kill NAME --force`, in the side's
    /// environment, where the state home names the session's directory.
    #[test]
    fn the_guard_asks_view_to_kill_the_session_by_name() {
        let guard = SessionGuard::new(&view_spec("/view/bin/view", "/view/state"), SESSION_NAME);
        let command = guard.kill_command().unwrap();
        assert_eq!(command.get_program(), "/view/bin/view");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--kill", SESSION_NAME, "--force"]
        );
        assert!(command
            .get_envs()
            .any(|(key, value)| key == "XDG_STATE_HOME"
                && value == Some(std::ffi::OsStr::new("/view/state"))));
    }

    /// A server `--kill` left behind, its pid still in the file, is killed
    /// with its group.
    #[test]
    fn a_server_the_kill_left_running_is_killed_by_its_pid_file() {
        use std::os::unix::process::CommandExt;
        let dir = view_test_support::ScratchDir::new("reattach-guard-pid").unwrap();
        let mut server = Command::new("cat");
        server
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .process_group(0);
        let mut server = server.spawn().unwrap();
        let pid = server.id();
        // held open past the wait, which would otherwise close it and let
        // the stand-in exit on end of input
        let _stdin = server.stdin.take();
        let sessions = dir.join("state").join("view").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let pid_path = sessions.join("bench.pid");
        std::fs::write(&pid_path, pid.to_string()).unwrap();
        let spec = view_spec("/view/no-such-view", dir.join("state").to_str().unwrap());
        drop(SessionGuard::new(&spec, SESSION_NAME));
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || tx.send(server.wait().unwrap()).unwrap());
        let status = rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(10)));
        if status.is_err() {
            view_oracle::kill_process_group(pid);
        }
        waiter.join().unwrap();
        let status = status.expect("the guard left the server running");
        assert!(!status.success(), "the server exited on its own: {status}");
        assert!(!pid_path.exists());
    }
}
