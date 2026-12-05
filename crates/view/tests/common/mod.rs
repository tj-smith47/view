//! Scaffolding shared by this crate's live-nvim integration test binaries
//! (`bridge_live.rs`, `mappings_live.rs`, `picker_preview_live.rs`,
//! `supersede_live.rs`, `supervision_live.rs`): a scratch config-fixture writer, an
//! engine-plus-pump spawn, and the predicate-drain wait loop each of those
//! files re-derived on its own before this existed, and the launch of the
//! view binary in a pty with the wait on its screen and the questions put
//! to an editor over its address that `lifecycle_live.rs`,
//! `lifecycle_live_windows.rs`, `sessions_live.rs` and
//! `sessions_shared_live.rs` share.
//!
//! Compiled separately into each test binary that declares `mod common;`,
//! so a helper only one of them needs reads as dead code in the others --
//! `dead_code` is allowed here for that reason alone, the same rationale
//! `view-oracle/tests/common/mod.rs` states for itself.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;
use view_core::msg::Msg;
use view_engine::process::{Engine, EngineConfig};
use view_engine::DamagePump;
use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

#[cfg(unix)]
pub mod sessions;

/// A scratch config directory holding `init.lua` with `contents` -- the
/// fixture shape `bridge_live`, `mappings_live`, and `supersede_live` each
/// wrote out by hand (their own `env::temp_dir()`-plus-pid-nonce, or their
/// own copy of this exact `ScratchDir` write) before this existed.
pub fn fixture(label: &str, contents: &str) -> ScratchDir {
    let dir = ScratchDir::new(label).unwrap();
    std::fs::write(dir.join("init.lua"), contents).unwrap();
    dir
}

/// Spawns `cfg`'s engine with its pump wired into a freshly created
/// `channel_capacity`-deep channel, returning the engine, the pump handle
/// (a caller that folds redraw traffic through `update()`, like
/// `bridge_live`, needs `DamagePump::take_damage`; one that does not can
/// discard it with `_`), and the receiving end.
pub fn spawn_with_pump(
    cfg: EngineConfig,
    channel_capacity: usize,
) -> (Engine, DamagePump, Receiver<Msg>) {
    let (engine, pump, _tx, rx) = spawn_with_wired_pump(cfg, channel_capacity);
    (engine, pump, rx)
}

/// [`spawn_with_pump`] with the sending half handed back as well, for a
/// caller that needs to put its own message into the loop's queue --
/// `supervision_live`'s watchdog, whose whole job is to end a wait that a
/// wedged engine would otherwise leave running forever. Every clone of that
/// sender is a clone of the one the engine's own pump writes through, so a
/// watchdog message arrives on the same channel and in the same order as
/// engine traffic rather than through a second wakeup path the runtime loop
/// does not have.
pub fn spawn_with_wired_pump(
    cfg: EngineConfig,
    channel_capacity: usize,
) -> (Engine, DamagePump, SyncSender<Msg>, Receiver<Msg>) {
    let mut engine = Engine::spawn(cfg).unwrap();
    let (tx, rx): (SyncSender<Msg>, Receiver<Msg>) =
        std::sync::mpsc::sync_channel(channel_capacity);
    let (pump, _cutover) = engine.start_pump(tx.clone());
    (engine, pump, tx, rx)
}

/// Spawns `cfg`'s engine with its pump drained on a background thread for
/// the engine's lifetime, for a caller that has no need to inspect what the
/// pump delivers, only that it never backs up -- `Engine::start_pump`'s own
/// contract requires the sink stay drained, and an undropped, undrained
/// receiver stalls the reader thread. This is the shape that keeps a future
/// live test from reintroducing that stall.
pub fn spawn_with_drained_pump(cfg: EngineConfig) -> Engine {
    let mut engine = Engine::spawn(cfg).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(64);
    let (_pump, _cutover) = engine.start_pump(tx);
    std::thread::spawn(move || while rx.recv().is_ok() {});
    engine
}

/// The first `Msg` `rx` delivers that `want` answers, within `budget` -- the
/// raw predicate-drain shape `mappings_live` and `picker_preview_live` each
/// wrote out independently. A caller that must also fold every message
/// (matched or not) through `update()`, like `bridge_live`, needs a richer
/// variant and keeps its own.
pub fn drain_until<T>(
    rx: &Receiver<Msg>,
    budget: Duration,
    want: impl Fn(&Msg) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + budget;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(msg) => {
                if let Some(found) = want(&msg) {
                    return Some(found);
                }
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// A live nvim config directory's `init.lua` argument pair
/// (`EngineConfig::isolated().with_arg("-u").with_arg(...)` builds this
/// same shape at every call site that reads a fixture rather than running
/// `--clean`), factored out so the flag pairing itself cannot drift between
/// callers.
#[must_use]
pub fn isolated_reading(init_lua: &Path) -> EngineConfig {
    EngineConfig::isolated().with_arg("-u").with_arg(init_lua)
}

/// The view binary on the full tier reading `init`, run in `home` with
/// every XDG root under it.
pub fn view_command(home: &ScratchDir, init: &Path) -> CommandBuilder {
    view_command_with(home, init, &[])
}

/// [`view_command`] with `flags` of view's own ahead of `-u`, since every
/// token after the first one meant for nvim is forwarded to nvim.
pub fn view_command_with(home: &ScratchDir, init: &Path, flags: &[&str]) -> CommandBuilder {
    let mut cmd = view_binary(home, flags);
    cmd.arg("-u");
    cmd.arg(init);
    cmd
}

/// [`view_command`] on `tier` in place of the full one, as for a terminal
/// that shows no pictures.
pub fn view_command_on(home: &ScratchDir, init: &Path, tier: &str) -> CommandBuilder {
    let mut cmd = view_binary_on(home, tier, &[]);
    cmd.arg("-u");
    cmd.arg(init);
    cmd
}

/// The view binary on the full tier with `flags` and no argument for nvim,
/// run in `home` with every XDG root under it.
fn view_binary(home: &ScratchDir, flags: &[&str]) -> CommandBuilder {
    view_binary_on(home, "full", flags)
}

/// [`view_binary`] on `tier`.
fn view_binary_on(home: &ScratchDir, tier: &str, flags: &[&str]) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_view"));
    cmd.args(["--tier", tier]);
    cmd.args(flags);
    cmd.cwd(home.path());
    // on Windows the builder takes PATH from the registry, which names none
    // of the editors the test run was given
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    for (name, dir) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        let path = home.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        cmd.env(name, path);
    }
    cmd
}

/// Every environment variable the config registry generates. A run of view
/// outside a pty starts without them, so a `VIEW_*` the developer exported
/// never sits above the config a test writes; a pty session drops them
/// already, with every other variable the hermetic sweep does not pass.
pub fn view_variables() -> Vec<String> {
    view_native::config::keys()
        .iter()
        .map(view_native::config::env_name)
        .collect()
}

/// `view args` in `home`, every XDG root under it, no `VIEW_*` variable
/// set and no `TMUX` or `TMUX_PANE`, in a session of its own with no
/// terminal and stdin at the null device. `wrapper` runs in front of view
/// when given. A run past the host's deadline for `budget` is killed and
/// fails the test.
#[cfg(unix)]
pub fn run_view(
    home: &ScratchDir,
    wrapper: Option<&str>,
    args: &[&std::ffi::OsStr],
    budget: Duration,
) -> std::process::Output {
    run_view_with(home, wrapper, args, budget, &[])
}

/// [`run_view`] with each of `vars` set for the run, after the variables
/// it clears.
#[cfg(unix)]
pub fn run_view_with(
    home: &ScratchDir,
    wrapper: Option<&str>,
    args: &[&std::ffi::OsStr],
    budget: Duration,
    vars: &[(&str, &std::ffi::OsStr)],
) -> std::process::Output {
    let view = env!("CARGO_BIN_EXE_view");
    let cmd = match wrapper {
        Some(wrapper) => {
            let mut cmd = Command::new(wrapper);
            cmd.arg(view);
            cmd
        }
        None => Command::new(view),
    };
    run_isolated(cmd, home, args, budget, vars)
}

/// [`run_view_with`] for the view binary at `program`, such as a copy a
/// release layout carries.
#[cfg(unix)]
pub fn run_program_with(
    program: &Path,
    home: &ScratchDir,
    args: &[&std::ffi::OsStr],
    budget: Duration,
    vars: &[(&str, &std::ffi::OsStr)],
) -> std::process::Output {
    run_isolated(Command::new(program), home, args, budget, vars)
}

/// `cmd` with `args`, run the way [`run_view_with`] describes.
#[cfg(unix)]
fn run_isolated(
    mut cmd: Command,
    home: &ScratchDir,
    args: &[&std::ffi::OsStr],
    budget: Duration,
    vars: &[(&str, &std::ffi::OsStr)],
) -> std::process::Output {
    cmd.args(args)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    for name in view_variables() {
        cmd.env_remove(name);
    }
    for (name, dir) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_RUNTIME_DIR", "runtime"),
    ] {
        let path = home.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        cmd.env(name, path);
    }
    for (name, value) in vars {
        cmd.env(name, value);
    }
    // a session of its own has no controlling terminal, so a run that looks
    // for one through `/dev/tty` finds none whatever terminal the test
    // runner has
    // SAFETY: setsid is async-signal-safe and touches no memory of the parent
    #[allow(unsafe_code)]
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            rustix::process::setsid()
                .map(drop)
                .map_err(std::io::Error::from)
        });
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let Ok(output) = rx.recv_timeout(host_deadline(budget)) else {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
        panic!("view {args:?} did not exit");
    };
    output.unwrap()
}

/// Blocks on `session`'s output until `ready` holds, re-checking at each
/// chunk view writes and at least every 50 ms.
pub fn wait_until(
    session: &mut PtySession,
    budget: Duration,
    mut ready: impl FnMut(&mut PtySession) -> bool,
) -> bool {
    let deadline = Instant::now() + host_deadline(budget);
    loop {
        if ready(session) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let mut first = true;
        let _ = session.wait_for_screen(remaining.min(Duration::from_millis(50)), |_| {
            !std::mem::take(&mut first)
        });
    }
}

/// How long an outside `nvim --server` client may run before it is killed.
const CLIENT_BUDGET: Duration = Duration::from_secs(10);

/// What `nvim --headless --server address --remote-expr expr` printed, or
/// `None` when the server did not answer. Killed and reaped at
/// [`CLIENT_BUDGET`].
pub fn try_remote_expr(address: &str, expr: &str) -> Option<String> {
    // headless, since on Windows a client with a UI prints its answer
    // through that UI and never to the pipe read here
    let mut child = Command::new("nvim")
        .args(["--headless", "--server", address, "--remote-expr", expr])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        let _ = tx.send(out);
    });
    let answer = rx.recv_timeout(host_deadline(CLIENT_BUDGET));
    if answer.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    let out = answer.ok()?;
    status.success().then(|| out.trim().to_owned())
}

/// How many autocommands the server at `address` holds in the groups view
/// names `prefix` and a channel id, or `None` when it did not answer.
pub fn channel_group_autocmds(address: &str, prefix: &str) -> Option<String> {
    try_remote_expr(
        address,
        &format!(
            "len(filter(nvim_get_autocmds({{}}), \
             {{_, a -> get(a, 'group_name', '') =~# '^{prefix}\\d\\+$'}}))"
        ),
    )
}

/// The pid the server at `address` reports.
pub fn pid_at(address: &str) -> Option<u32> {
    try_remote_expr(address, "getpid()")?.parse().ok()
}
