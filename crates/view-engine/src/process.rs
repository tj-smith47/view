//! Spawning `nvim --embed` and performing the API-info handshake.
//!
//! `Engine` owns the child process, its RPC handle, and the damage pump for
//! the process's lifetime. Its `Drop` impl attempts a graceful
//! shutdown (`qa!` sent over the writer thread, then a bounded wait) before
//! falling back to `SIGKILL`, so a normally-responsive nvim gets the chance
//! to flush shada and remove its swap file instead of leaving behind a
//! recovery prompt on the next open.

use crate::damage::{DamagePump, PumpShared, SinkCutover};
use crate::handle::{EngineError, EngineHandle};
use crate::heartbeat::{HeartbeatProber, HeartbeatWatch};
use rmpv::Value;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use view_core::msg::ExitInfo;
use view_core::sink::MsgSink;

mod operands;
mod remote;
mod socket;
pub use operands::{file_operands, first_file_modifiers, stdin_operands};
use remote::remote_command_line;
pub use socket::{SocketDir, REFUSAL_WAIT, REMOTE_SWEEP_BOUND, REMOTE_SWEEP_POLL};

/// A remote target an engine spawn is routed to over the system `ssh`
/// client, resolved from the CLI's remote flags into the arguments the
/// spawn path needs.
///
/// Kept as a small, explicit struct rather than a pre-built argument vector
/// so a caller can inspect what was resolved (auth-failure guidance, a
/// remote-session introspector) without re-parsing an argument vector.
///
/// Assumes a POSIX remote shell: the constructed command line is
/// POSIX-shell-shaped and is not designed for a `cmd.exe` or PowerShell
/// remote target.
///
/// `#[non_exhaustive]`: cross-crate callers build one from
/// [`new`](Self::new) and the `with_*` methods below, so a field added here
/// arrives with a default rather than breaking every construction site.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct RemoteSpec {
    /// The destination, in ssh's own `[user@]host` syntax verbatim: it is
    /// handed to the client unparsed, so an alias defined in the user's own
    /// `~/.ssh/config` resolves exactly as it does on their command line.
    ///
    /// It must name a host: an empty destination, or one beginning with a
    /// dash (which a client reads as one of its own options), is refused by
    /// [`Engine::spawn`].
    pub target: String,
    /// The `nvim` binary on the far side, resolved against the remote
    /// user's own `PATH`. `"nvim"` by default.
    ///
    /// This is the binary a remote spawn runs; the local
    /// [`EngineConfig::nvim_bin`] has no bearing on one.
    pub remote_nvim_bin: String,
    /// The port passed to the client as `-p`, or `None` to leave the
    /// client's own resolution (`~/.ssh/config`, the default 22) alone.
    pub port: Option<u16>,
    /// `KEY=VALUE` pairs, each passed to the client as its own `-o`
    /// argument, in the order given.
    ///
    /// They follow view's own options rather than preceding them, and a
    /// client takes the *first* value it obtains for an option. An entry
    /// here that names an option view already set is therefore accepted and
    /// has no effect: `BatchMode=no` cannot re-arm the interactive prompt an
    /// embedded editor has no way to answer, and a `-o Port=` entry does not
    /// displace [`port`](Self::port). Everything else applies normally.
    pub extra_ssh_opts: Vec<String>,
    /// The local ssh client to run. `"ssh"` by default, resolved on the
    /// spawning process's own `PATH`.
    ///
    /// A field rather than a hardcoded program name because a remote spawn
    /// applies no environment to the local client at all (its plan belongs
    /// to the editor on the far side, and an override such as `HOME` or
    /// `PATH` applied here would redirect the client's own key and
    /// configuration lookup instead). With no environment to configure,
    /// there is nothing to select a different client through short of the
    /// spawning process's own `PATH`, which is process-global. An operator
    /// pinning one build of the client, and a test double standing in for
    /// it, both go here.
    pub ssh_bin: PathBuf,
}

impl RemoteSpec {
    /// A spec for `target`, in ssh's own `[user@]host` syntax, with every
    /// other setting at the client's own default.
    #[must_use]
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            remote_nvim_bin: String::from("nvim"),
            port: None,
            extra_ssh_opts: vec![],
            ssh_bin: PathBuf::from("ssh"),
        }
    }

    /// The `nvim` binary to run on the far side, replacing the remote
    /// `PATH` lookup of `nvim`.
    #[must_use]
    pub fn with_remote_nvim_bin(mut self, bin: impl Into<String>) -> Self {
        self.remote_nvim_bin = bin.into();
        self
    }

    /// The port the client connects to, replacing its own resolution.
    #[must_use]
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = Some(port);
        self
    }

    /// Appends one `KEY=VALUE` client option, passed through as `-o`. An
    /// option view sets for itself wins over one appended here (see
    /// [`extra_ssh_opts`](Self::extra_ssh_opts)).
    #[must_use]
    pub fn with_ssh_opt(mut self, opt: impl Into<String>) -> Self {
        self.extra_ssh_opts.push(opt.into());
        self
    }

    /// The local ssh client to run, replacing the `PATH` lookup of `ssh`
    /// (see the [`ssh_bin`](Self::ssh_bin) field).
    #[must_use]
    pub fn with_ssh_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.ssh_bin = bin.into();
        self
    }

    /// The arguments the client receives ahead of the remote command: view's
    /// own two connection options, the port when one was resolved, every
    /// entry from [`extra_ssh_opts`](Self::extra_ssh_opts), and finally the
    /// destination. Everything the client reads for itself, and nothing it
    /// sends.
    ///
    /// `BatchMode=yes` is the transport analogue of the rule that no paint
    /// ever waits on RPC: an embedded, headless client has no way to render
    /// a password or host-key prompt and no keyboard to answer one with, so
    /// a client permitted to ask would hang the handshake with the question
    /// invisible. `-T` is the same reason from the other direction -- a pty
    /// on the far side would put a terminal discipline in the middle of a
    /// binary msgpack stream.
    ///
    /// Public because a caller that must open a *second* connection to the
    /// same destination -- diagnosing why the spawn's own connection failed
    /// -- has to configure it exactly as the spawn's was configured, and a
    /// second derivation of these arguments is free to drift from the one
    /// the spawn actually used. It answers a different question than the
    /// spawn's if it connects on a different port, under different options,
    /// or with prompting re-armed.
    #[must_use]
    pub fn connection_args(&self) -> Vec<String> {
        // view's own options lead, and a client takes the first value it
        // obtains for an option: a caller's `BatchMode=no` therefore cannot
        // re-arm the interactive prompt an embedded editor has no way to
        // answer
        let mut args = vec![
            String::from("-T"),
            String::from("-o"),
            String::from("BatchMode=yes"),
        ];
        if let Some(port) = self.port {
            args.push(String::from("-p"));
            args.push(port.to_string());
        }
        for opt in &self.extra_ssh_opts {
            args.push(String::from("-o"));
            args.push(opt.clone());
        }
        // every argument from here on is the client's to send, not to read
        args.push(self.target.clone());
        args
    }
}

/// Backoff applied between successive reconnect attempts when the dead
/// engine's config carries a `RemoteSpec`. A local engine restarts
/// immediately since a crashed local process is not going to become
/// reachable by waiting; a remote engine's unreachability is often
/// transient (network blip, host reboot window), so retrying immediately
/// every time would just spin `ssh` uselessly.
pub const REMOTE_RECONNECT_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// How many reconnect attempts a dropped remote connection is given before
/// the failure is handed back to the user. The waits double from
/// [`REMOTE_RECONNECT_BACKOFF_BASE`], so five of them hold the session for
/// the 31s derived from that base before giving up.
pub const REMOTE_RECONNECT_MAX_ATTEMPTS: u32 = 5;

/// The wait owed before reconnect attempt `attempt`, counted from one:
/// `base` doubled once per attempt already spent.
///
/// `base` is a parameter rather than [`REMOTE_RECONNECT_BACKOFF_BASE`] read
/// directly, so the doubling rule has one implementation and a caller
/// proving the sequence against waits it can afford to wait out proves the
/// shipped rule rather than a second copy of it.
///
/// Saturating rather than wrapping at the top: the cap is
/// [`REMOTE_RECONNECT_MAX_ATTEMPTS`], and an attempt number past it is a
/// caller's arithmetic error, which must read as a very long wait rather
/// than as a zero-length one that spins.
#[must_use]
pub fn remote_reconnect_backoff(base: Duration, attempt: u32) -> Duration {
    let doublings = attempt.saturating_sub(1);
    base.saturating_mul(1u32.checked_shl(doublings).unwrap_or(u32::MAX))
}

/// The pinned engine a release archive ships beside the `view` executable:
/// the binary itself and the runtime directory it was built against.
///
/// Resolution is paths and nothing else. What version the layout turns out
/// to be running is the engine's own answer, obtained from a live handshake
/// rather than from a file beside it: a version written down here would be
/// what the archive *claimed*, which is exactly the reading that cannot
/// notice a binary somebody replaced.
///
/// `#[non_exhaustive]`: cross-crate callers obtain one from
/// [`resolve`](Self::resolve) rather than building one, so a field added
/// here reaches them through the same constructor.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundledEngine {
    /// The pinned nvim binary shipped beside this executable.
    pub bin: PathBuf,
    /// The runtime directory that binary was built against, which
    /// [`EngineConfig::with_bundled`] exports as the child's `$VIMRUNTIME`.
    pub runtime: PathBuf,
}

impl BundledEngine {
    /// The layout shipped beside the running executable, or `None` in a
    /// build that has none.
    ///
    /// `None` is a legitimate answer, not a failure: a development build
    /// runs out of a target directory with no archive layout around it, and
    /// the spawn falls back to the `PATH` lookup
    /// [`EngineConfig::default`] carries.
    #[must_use]
    pub fn resolve() -> Option<Self> {
        Self::resolve_from(&std::env::current_exe().ok()?)
    }

    /// The layout relative to an arbitrary executable path, so the
    /// resolution is testable without installing anything.
    ///
    /// The shape is the one the release archive produces, spelled here and
    /// nowhere else so the producer and the consumer cannot drift:
    ///
    /// ```text
    /// <prefix>/bin/view              the running executable
    /// <prefix>/libexec/view/nvim     the pinned engine
    /// <prefix>/libexec/view/share/nvim/runtime
    /// ```
    ///
    /// Both halves must be present. A binary with no runtime beside it
    /// starts and then sources not one runtime file, so a half-planted
    /// layout answers `None` and leaves the working `PATH` engine in place
    /// rather than replacing it with a crippled bundled one.
    #[must_use]
    pub fn resolve_from(exe: &Path) -> Option<Self> {
        let engine = exe.parent()?.parent()?.join("libexec").join("view");
        let bin = engine.join(bundled_engine_file_name());
        let runtime = engine.join("share").join("nvim").join("runtime");
        (bin.is_file() && runtime.is_dir()).then_some(Self { bin, runtime })
    }
}

/// The engine's file name inside a bundled layout, carrying the host's own
/// executable suffix: the archive ships `nvim.exe` on Windows and `nvim`
/// everywhere else, and a name written without the suffix resolves to
/// nothing on the one platform that has one.
fn bundled_engine_file_name() -> String {
    format!("nvim{}", std::env::consts::EXE_SUFFIX)
}

/// `dir` ahead of `inherited`, in the syntax this host's own `PATH` uses.
///
/// A directory whose name carries the separator cannot be expressed in a
/// `PATH` list on any platform, so there is no case to detect here: an
/// install path holding one is already unusable to every program that reads
/// `PATH`, this one included.
fn front_path(dir: &Path, inherited: Option<OsString>) -> OsString {
    let mut fronted = dir.to_path_buf().into_os_string();
    match inherited.filter(|rest| !rest.is_empty()) {
        Some(rest) => {
            fronted.push(if cfg!(windows) { ";" } else { ":" });
            fronted.push(rest);
            fronted
        }
        None => fronted,
    }
}

/// Configuration for spawning an embedded Neovim process.
///
/// `#[non_exhaustive]`: the hermetic environment plan an isolated spawn
/// applies is a private field rather than a seventh public one, so a caller
/// cannot construct a config that looks isolated and is not.
/// Cross-crate callers build one from [`default`](Self::default) or
/// [`isolated`](Self::isolated) and the `with_*` methods below.
#[non_exhaustive]
pub struct EngineConfig {
    /// Path to the `nvim` binary. Defaults to `"nvim"`, resolved via `PATH`;
    /// [`with_bundled`](Self::with_bundled) replaces that default with the
    /// engine a release archive ships beside the executable.
    ///
    /// A remote spawn does not use it: the editor runs on the far side, and
    /// [`RemoteSpec::remote_nvim_bin`] names it there.
    pub nvim_bin: PathBuf,
    /// Additional arguments passed to `nvim` after `--embed`.
    pub extra_args: Vec<OsString>,
    /// Environment overrides applied on top of the environment the child
    /// inherits. Empty by default: an engine spawned on a user's behalf
    /// must see the environment that user's own `nvim` would see.
    pub env: Vec<(OsString, OsString)>,
    /// Environment variables removed from the environment the child
    /// inherits. Applied after [`env`](Self::env), so a name in both is
    /// removed: an override pushed later must not reinstate a variable a
    /// caller asked to be rid of.
    pub env_remove: Vec<OsString>,
    /// Maximum time to wait for the `nvim_get_api_info` handshake response
    /// during [`Engine::spawn`]. Defaults to 5 seconds. A process that
    /// spawns but never replies (wedged, wrong binary, hung under a
    /// debugger) fails `spawn()` with `EngineError::Timeout`, or
    /// `EngineError::RemoteHandshakeTimeout` for a remote spawn, instead of
    /// blocking the caller forever; the child is reaped before the error
    /// is returned.
    pub handshake_timeout: Duration,
    /// Maximum time to wait for the child to exit on its own after a
    /// graceful `qa!` is sent during shutdown ([`Engine::shutdown`] or
    /// `Drop`). Defaults to 500 milliseconds. A child still running once
    /// this elapses is force-killed instead.
    pub shutdown_timeout: Duration,
    /// Whether [`crate::env`]'s hermetic environment plan is applied to the
    /// child. Private, and applied strictly after both public vectors (see
    /// [`env_plan`](Self::env_plan)): hermeticity that a caller's own
    /// `env` entry or a `env_remove.clear()` could discard is hermeticity
    /// that holds only while nobody touches the config, and a child that
    /// lost it looks exactly like one that kept it.
    hermetic: bool,
    /// A duplicate of the caller's own stdin, relayed into the child at a
    /// fixed descriptor (`crate::nvim_api::STDIN_RELAY_CHILD_FD`) rather
    /// than child fd 0, which `--embed` already claims for the
    /// msgpack-RPC channel (see `:help ui-startup-stdin`). Private: a
    /// caller arms it through [`with_stdin_relay`](Self::with_stdin_relay)
    /// and reads it back only through
    /// [`stdin_relay_requested`](Self::stdin_relay_requested), never the
    /// fd itself, since [`build_command`] is the only place that must ever
    /// touch it directly.
    #[cfg(unix)]
    stdin_relay: Option<std::os::fd::OwnedFd>,
    /// The layout [`with_bundled`](Self::with_bundled) pinned this spawn to,
    /// whose runtime and binary directory [`env_plan`](Self::env_plan)
    /// exports. Private for the reason `hermetic` is: which engine runs and
    /// which runtime it reads are one decision, and a caller that could set
    /// this field alone would describe a bundled engine reading whatever
    /// runtime the host carries.
    bundled: Option<BundledEngine>,
    /// The terminal geometry the startup chunk lays the child out at, or
    /// `None` for a child that is not given one. Private for the reason
    /// `hermetic` is: it decides `--headless` and the startup chunk
    /// together (see [`late_attach_cmd`] and [`EngineConfig::attaches_late`]),
    /// and a caller that could set the size alone would describe a child
    /// nobody ever hooked.
    late_attach: Option<(u16, u16)>,
    /// Whether [`SWAP_RECOVERY_CMD`] loads every file of the argument list
    /// ([`EngineConfig::reopening`]). Private because it is the other half
    /// of the file list that call writes.
    reopen: bool,
    /// The remote target [`build_command`] routes the spawn through, or
    /// `None` for a local child. Private for the same reason `hermetic` is:
    /// where the child runs decides what its whole environment plan means,
    /// and a caller that could set this field directly on a config built by
    /// [`isolated`](Self::isolated) would produce one describing a local
    /// isolation the far side never receives.
    remote: Option<RemoteSpec>,
}

/// How long a spawn waits for the child's handshake, unless the config
/// says otherwise ([`EngineConfig::with_handshake_timeout`]).
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a stop waits for the child to exit before killing it, unless
/// the config says otherwise ([`EngineConfig::with_shutdown_timeout`]).
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// How long a stop gives an editor that is leaving to exit. On its way out
/// nvim asks its jobs to end, and on Unix kills their process groups 2 s
/// later (`KILL_TIMEOUT_MS`). An editor killed before then leaves those jobs
/// running with nothing left to end them.
///
/// A quit restores the terminal as soon as the editor has announced its
/// exit, and view exits once the editor has, so the shell prompt comes back
/// when the editor's jobs have ended, as it does after bare nvim. Under
/// `--remote` the child is `ssh`, so the bound covers the far side's
/// teardown plus the round trip, and a teardown longer than the bound exits
/// view with 137.
pub const JOB_KILL_GRACE: Duration = Duration::from_millis(2500);

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            nvim_bin: PathBuf::from("nvim"),
            extra_args: vec![],
            env: vec![],
            env_remove: vec![],
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            hermetic: false,
            late_attach: None,
            reopen: false,
            #[cfg(unix)]
            stdin_relay: None,
            bundled: None,
            remote: None,
        }
    }
}

impl EngineConfig {
    /// A config whose child ignores every nvim setting the host carries: no
    /// user config, plugins or shada (`--clean`), no swap file once a UI is
    /// attached (`-n`), and none of the environment variables that reach
    /// past those flags to redirect the child's configuration anyway (see
    /// [`crate::env`]).
    ///
    /// `-n` and `--cmd` carry that caveat: nvim applies both only after
    /// `remote_ui_wait_for_attach` returns, which for an `--embed` child is
    /// where it parks servicing RPC. A caller that drives such a child
    /// without ever attaching a UI runs every command it sends ahead of
    /// that, with `'updatecount'` at its default, so [`Engine::spawn`] sets
    /// it to 0 over RPC right after the handshake of any child spawned
    /// with `-n`. [`crate::env::prepare_hermetic_home`] owns the swap
    /// directory before either starts.
    ///
    /// For everything that measures the engine rather than a user's editor
    /// (the oracle's reference sessions, the engine's own tests), whose
    /// results must not turn on which machine happens to run them.
    ///
    /// Never for an engine spawned on a user's behalf, and never for one
    /// whose configuration is the thing being measured. `--clean` discards
    /// the user's config and plugins outright, which is the point here and
    /// exactly wrong there: the `view` binary spawns through
    /// [`EngineConfig::default`], and the measurement matrix measures that
    /// same binary against pinned fixture configurations it delivers
    /// through `XDG_CONFIG_HOME`. Routing that spawn through this
    /// constructor would measure a plugin-free editor against baselines
    /// recorded with the fixture's full plugin set, and the resulting
    /// number would pass its gate as a large improvement. Nothing about a
    /// stripped-down child fails loudly, so the invariant is pinned by test
    /// on every side: that `default` carries neither arguments nor an
    /// environment plan, that the config the `view` binary's own CLI builds
    /// is that `default` one, and that the specs the matrix builds carry no
    /// `--clean`.
    ///
    /// It also keeps the child's exit path open, which a host config can
    /// close off outright: any message emitted during startup parks `qa!`
    /// in nvim's `wait_return` prompt waiting for the keypress that
    /// acknowledges it, and an embedded nvim with no UI attached has no
    /// source for that keypress. Such a child never exits on its own at
    /// all, on any host, at any speed, and only the force-kill fallback
    /// ends it.
    ///
    /// The child writes no swap file from its first command on. Every
    /// isolated child shares one swap directory under the hermetic home,
    /// and nvim applies `-n` only after the config has run, so a config
    /// that edits the unnamed buffer would race every concurrent child for
    /// one swap name and stop at `E300` or `E303` with the rest unread. A
    /// child no UI attaches to takes the same `'updatecount'` from the
    /// spawn's first request, so two of them naming one file (`:file`,
    /// `:help`) meet no `E325` or `E303`.
    #[must_use]
    pub fn isolated() -> Self {
        Self {
            extra_args: vec![
                OsString::from("--clean"),
                OsString::from("-n"),
                OsString::from("--cmd"),
                OsString::from("set updatecount=0"),
            ],
            hermetic: true,
            ..Self::default()
        }
    }

    /// The `nvim` binary to spawn, replacing the `PATH` lookup. A remote
    /// spawn resolves its editor through
    /// [`RemoteSpec::remote_nvim_bin`] instead and ignores this one.
    #[must_use]
    pub fn with_nvim_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.nvim_bin = bin.into();
        self
    }

    /// Spawns the engine `layout` names, with the runtime that binary was
    /// built against ([`BundledEngine`]).
    ///
    /// Three things at once, because they are one decision: the binary
    /// replaces the `PATH` lookup, `$VIM`/`$VIMRUNTIME` name the layout's
    /// own runtime rather than whatever the host exports or the engine
    /// would derive for itself, and the binary's directory is fronted on
    /// the child's `PATH` so a plugin shelling out to `nvim`, or reading
    /// the runtime out of `PATH`, sees the pin instead of whatever else the
    /// machine carries.
    ///
    /// The environment half rides [`env_plan`](Self::env_plan) and is
    /// applied after everything else there, including a hermetic config's
    /// own clearing of `$VIM`/`$VIMRUNTIME`: that clearing exists so a
    /// child derives its runtime rather than inheriting the host's, and a
    /// layout is the derivation, named outright. A remote spawn ignores the
    /// layout entirely -- its paths are this machine's, and name nothing on
    /// the far side.
    #[must_use]
    pub fn with_bundled(mut self, layout: BundledEngine) -> Self {
        self.nvim_bin = layout.bin.clone();
        self.bundled = Some(layout);
        self
    }

    /// Appends one argument after `--embed`.
    #[must_use]
    pub fn with_arg(mut self, arg: impl Into<OsString>) -> Self {
        self.extra_args.push(arg.into());
        self
    }

    /// Appends one environment override. Overridden in turn by a hermetic
    /// config's own plan, which applies last (see [`env_plan`](Self::env_plan)).
    #[must_use]
    pub fn with_env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// Appends one environment removal, which outranks any override of the
    /// same name.
    #[must_use]
    pub fn with_env_remove(mut self, name: impl Into<OsString>) -> Self {
        self.env_remove.push(name.into());
        self
    }

    /// Arms a remote spawn: [`Engine::spawn`] routes through the system
    /// `ssh` client instead of the local [`nvim_bin`](Self::nvim_bin), and
    /// [`env_plan`](Self::env_plan) rides the single command string that
    /// client hands the remote shell, rather than the local child's own
    /// environment, which is the `ssh` process itself and forwards nothing.
    ///
    /// Compatible with [`isolated`](Self::isolated), on terms
    /// [`env_plan`](Self::env_plan) spells out entry by entry: the plan's
    /// removals cross as they stand, two of its overrides name a substitute
    /// that needs no local directory behind it, and `HOME` is exempt and
    /// stays the remote user's own. The local directory preparation
    /// [`Engine::spawn`] performs for an isolated child is skipped, since a
    /// remote child is pointed at none of it.
    ///
    /// The local [`nvim_bin`](Self::nvim_bin) is unused once this is armed:
    /// the editor runs on the far side, and
    /// [`RemoteSpec::remote_nvim_bin`] names it there.
    ///
    /// Also mutually exclusive with
    /// [`with_stdin_relay`](Self::with_stdin_relay), which describes a
    /// descriptor of this host's own that a remote child cannot be handed,
    /// and refused the same way.
    #[must_use]
    pub fn with_remote(mut self, remote: RemoteSpec) -> Self {
        self.remote = Some(remote);
        self
    }

    /// Starts the child at `width` x `height` with the one `--cmd` chunk
    /// that gives init-time layout code the real terminal size and registers
    /// every hook that has to exist before the user's config is sourced (see
    /// [`late_attach_cmd`]), and -- unless a stdin relay is armed -- with
    /// `--headless`, so that startup runs ahead of the UI (`:help --embed`,
    /// "startup will continue without waiting for `nvim_ui_attach`").
    ///
    /// The size is the terminal's, not the grid's: it is what nvim lays out
    /// against while it sources, and the attach that follows names whatever
    /// the session has reserved for its own chrome by then.
    ///
    /// For the editor a user launched, and for the replacement a restart
    /// brings up. Never for a harness that spawns an engine and drives it
    /// without attaching: startup no longer waits, so a command such a
    /// caller sends races the config it means to run against.
    #[must_use]
    pub fn with_late_attach(mut self, width: u16, height: u16) -> Self {
        self.late_attach = Some((width, height));
        self
    }

    /// The geometry the startup chunk was armed with, or `None` for a child
    /// that was given none.
    ///
    /// Readable so a caller that has already handed the config over can
    /// still report the shape it spawned, rather than keeping a second copy
    /// of the answer beside the config that owns it.
    #[must_use]
    pub fn late_attach(&self) -> Option<(u16, u16)> {
        self.late_attach
    }

    /// This config with the files it opens replaced by `open`, in order,
    /// every one of them loaded before startup ends and the last one left
    /// on screen. An empty `open` leaves the config as it is.
    ///
    /// nvim loads only the first file of its argument list at startup, and
    /// a swap is recovered only for a buffer nvim loads, so each later file
    /// is edited in turn at `VimEnter` by [`SWAP_RECOVERY_CMD`] itself,
    /// armed with [`REOPEN_ARM`], inside the window that chunk reads. The
    /// launch's own `-c` arguments are kept, and the reopen spends none.
    #[must_use]
    pub fn reopening(mut self, open: &[String]) -> Self {
        if open.is_empty() {
            return self;
        }
        let mut dropped: Vec<usize> = file_operands(&self.extra_args)
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        // the separator goes with the files after it, since the list below
        // brings its own
        dropped.extend(self.extra_args.iter().position(|arg| arg == "--"));
        let mut args: Vec<OsString> = std::mem::take(&mut self.extra_args)
            .into_iter()
            .enumerate()
            .filter(|(index, _)| !dropped.contains(index))
            .map(|(_, arg)| arg)
            .collect();
        self.reopen = open.len() > 1;
        args.push("--".into());
        args.extend(open.iter().map(OsString::from));
        self.extra_args = args;
        self
    }

    /// Whether this child runs its whole startup before a UI attaches, and
    /// so owes its caller an attach only once it says `VimEnter`.
    ///
    /// Two spawns keep the barrier, and both keep it because nvim does
    /// something during startup that it can only do for a UI that is
    /// already there. Either one still gets the startup chunk and still
    /// owes its caller an attach; what neither gets is `--headless`.
    ///
    /// A relayed stdin is the first: nvim reads piped content once, during
    /// startup, from the descriptor a UI named in `stdin_fd` (`:help
    /// ui-startup-stdin`) -- so a child that did not wait for that UI reads
    /// its own RPC descriptor instead and opens an empty buffer.
    ///
    /// A caller's own [`RECOVERY_ARG`] is the second, and it is the
    /// destructive one. `create_windows` runs the recovery and leaves
    /// through `getout(1)` when it produced no buffer, and the prompt that
    /// stands between those two on an interactive startup is a prompt only
    /// a UI can be shown: measured on the pinned engine, `nvim --embed
    /// --headless -n <file> -r` with no swap left to read exits 1 before
    /// `VimEnter`, where the same spawn without `--headless` parks and lets
    /// its caller read what the recovery raised. A recovery that ends the
    /// child has nobody left to tell the user their buffer came up empty,
    /// which is the whole account view owes on that path. view adds the
    /// flag to no spawn of its own ([`RECOVERY_ARG`]), so what reaches here
    /// is what the user typed.
    #[must_use]
    pub fn attaches_late(&self) -> bool {
        self.late_attach.is_some() && !self.stdin_relay_requested() && !self.recovers_a_swap()
    }

    /// Whether this spawn carries nvim's own recovery flag, which only a
    /// caller's own arguments can put there.
    #[must_use]
    fn recovers_a_swap(&self) -> bool {
        self.extra_args.iter().any(|arg| arg == RECOVERY_ARG)
    }

    /// The remote target a caller armed with [`with_remote`](Self::with_remote),
    /// or `None` for a local spawn.
    ///
    /// Readable so a caller can report what was resolved (which client,
    /// which destination, which port) when a spawn fails, without keeping a
    /// second copy of the spec alongside the config that owns it.
    #[must_use]
    pub fn remote(&self) -> Option<&RemoteSpec> {
        self.remote.as_ref()
    }

    /// The handshake timeout, replacing the 5 second default.
    #[must_use]
    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// The graceful-shutdown timeout, replacing the 500 millisecond default.
    #[must_use]
    pub fn with_shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = timeout;
        self
    }

    /// Arranges for `fd` -- a duplicate of the caller's own stdin -- to
    /// reach the child at a descriptor `--embed` has not already claimed
    /// (see the `stdin_relay` field doc), so a caller whose own stdin is
    /// piped (`ls | view -`) can still deliver that content to nvim once it
    /// also attaches through
    /// [`EngineHandle::ui_attach_with_stdin_relay`](crate::nvim_api),
    /// rather than the plain [`ui_attach`](crate::nvim_api), which nvim's
    /// `stdin_fd` option depends on.
    #[cfg(unix)]
    #[must_use]
    pub fn with_stdin_relay(mut self, fd: std::os::fd::OwnedFd) -> Self {
        self.stdin_relay = Some(fd);
        self
    }

    /// Whether a caller armed [`with_stdin_relay`](Self::with_stdin_relay).
    /// Always `false` off Unix, where no relay mechanism exists yet.
    ///
    /// The caller must read this *before* passing `self` to
    /// [`Engine::spawn`], which consumes the config by value: the choice
    /// between `ui_attach` and `ui_attach_with_stdin_relay` depends on the
    /// answer, and there is no config left to ask once `spawn` has it.
    #[must_use]
    pub fn stdin_relay_requested(&self) -> bool {
        #[cfg(unix)]
        {
            self.stdin_relay.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// The environment plan this config applies to a child: `Some(value)`
    /// for an override, `None` for a removal, in application order and with
    /// one entry per name.
    ///
    /// [`env`](Self::env) first, then [`env_remove`](Self::env_remove), then
    /// -- for a config from [`isolated`](Self::isolated) -- [`crate::env`]'s
    /// hermetic plan, which therefore cannot be clobbered by anything a
    /// caller pushed. Public so the plan can be asserted on without spawning
    /// anything: an override or removal that silently stopped being applied
    /// would leave a child reading the host's own editor configuration, and
    /// nothing about that fails visibly.
    ///
    /// The hermetic plan itself is three layers, in this order:
    ///
    /// 1. [`crate::env::HERMETIC_STDPATH_VARS`], the four standard-path
    ///    roots, each pointed under the hermetic home. Ahead of the sweep
    ///    and skipping a name a caller already planned, for the same reason
    ///    the sweep skips one: these are what a child gets when nobody
    ///    chose, and the sweep taking them straight back would leave the
    ///    child deriving its own roots again -- from `HOME` on Unix, and
    ///    from the operator's own `%LOCALAPPDATA%` on Windows, which is the
    ///    gap that constant exists to close.
    /// 2. [`crate::env::hermetic_sweep`], which removes every host variable
    ///    the allowlist does not name, and skips a name a caller already
    ///    planned: the sweep drops what the host merely happens to export,
    ///    and a variable a caller asked for is not that.
    /// 3. [`crate::env::HOST_REDIRECT_VARS`],
    ///    [`crate::env::HOST_SEARCH_PATH_VARS`],
    ///    [`crate::env::HOST_SUBPROCESS_CONFIG_VARS`] and
    ///    [`crate::env::HERMETIC_HOME_VAR`], unconditionally. The
    ///    sweep already covers a host that exports them; this layer also
    ///    covers the caller who set one deliberately, which is what an
    ///    isolated config must refuse whoever asks.
    ///
    /// A config carrying a [`BundledEngine`] adds one more layer after all
    /// of those, for the reason [`with_bundled`](Self::with_bundled) states:
    /// the runtime a bundled binary reads is not a preference any of the
    /// layers above may overrule.
    ///
    /// # A hermetic plan for a child on another machine
    ///
    /// Where the child runs decides both what the first layer may enumerate
    /// and what the second layer's value-bearing entries may name, so a
    /// config that is both hermetic and [`remote`](Self::remote) plans four
    /// of them differently.
    ///
    /// - The first layer is [`crate::env::REMOTE_SWEEP_VARS`], a named list,
    ///   rather than [`crate::env::hermetic_sweep`]'s inversion of this
    ///   host's own environment. That constant's documentation carries the
    ///   reasoning; the consequence here is that the remote command line is
    ///   the same string on every machine that builds it.
    /// - [`crate::env::HOST_REDIRECT_VARS`] crosses unchanged, each name as
    ///   its own `env -u` on the remote command line.
    /// - `XDG_CONFIG_DIRS`/`XDG_DATA_DIRS` and
    ///   `GIT_CONFIG_GLOBAL`/`GIT_CONFIG_SYSTEM` are pointed at
    ///   [`crate::env::REMOTE_UNPLANTABLE_PATH`] rather than at the two
    ///   prepared local directories, which name nothing on the far side.
    ///   The substitute neutralizes the same lookups and needs no
    ///   preparation to do it.
    /// - The standard-path defaults are not planned either, for the reason
    ///   `HOME` is not: each names a directory under a home this host
    ///   prepared, which is a path the far side does not have. The remote
    ///   plan removes the same four instead
    ///   ([`crate::env::REMOTE_SWEEP_VARS`]), leaving the remote child to
    ///   derive them from its own home.
    /// - `HOME` is the exemption: it is not planned at all, and the remote
    ///   child keeps the one its own login environment gives it. A hermetic
    ///   home is *written* by its holder -- an embedded Neovim creates
    ///   `$HOME/.local/state/nvim` as it starts -- so the value has to be a
    ///   writable directory that exists, which is a preparation, and a
    ///   command string handed to a far-side shell performs none. Removal
    ///   is not the fallback: unset, libc and LuaJIT resolve no home at all
    ///   and the child's own `expand('~')` fails (see
    ///   [`crate::env::HERMETIC_HOME_VAR`]).
    ///
    /// ## What a remote hermetic plan does not reach
    ///
    /// Both directions are load-bearing, and only one of them is a list of
    /// names. What crosses is stated above. What does not:
    ///
    /// - Everything the far side's own login environment exports that no
    ///   list here enumerates. `LD_PRELOAD` or `LD_LIBRARY_PATH` from the
    ///   remote `/etc/environment`, `SSH_AUTH_SOCK` from agent forwarding,
    ///   an `XDG_*` name outside [`crate::env::REMOTE_SWEEP_VARS`] -- each
    ///   reaches the far-side child intact, so the remote editor can link
    ///   different libraries or a subprocess it spawns can authenticate
    ///   against a forwarded agent while the config it started from says
    ///   `isolated`. Closing that class needs the neutralization to *run on
    ///   the far side* (an `env -i` plus an allowlist, executed there), and
    ///   a command line built here cannot be one: it can only name what
    ///   somebody enumerated, and no enumeration written on this host can be
    ///   complete about a shell it has never seen.
    /// - A name this host exports that the local client is configured to
    ///   forward and the remote server to accept, beyond the standard set
    ///   [`crate::env::CLIENT_FORWARDED_VARS`] enumerates. That set is
    ///   accounted for -- each of its names is either hermetic passthrough
    ///   or on [`crate::env::REMOTE_SWEEP_VARS`] -- but a `SendEnv` line
    ///   somebody added locally, met by an `AcceptEnv *` server, carries a
    ///   name no list here knows, and it arrives *before* this plan runs.
    ///   That direction is the mirror of the one above: the value is this
    ///   host's rather than the far side's, and it is equally out of reach
    ///   of a command line.
    /// - The layer `HOME` closes locally -- everything a subprocess resolves
    ///   through it without an environment variable of its own (`.netrc`,
    ///   `.ssh/`, the `core.excludesFile` default) -- still resolves out of
    ///   the remote user's own home, so a fetch that authenticates there is
    ///   authenticating as that user.
    ///
    /// Neither is a defect of the plan; both are the boundary of what a
    /// single command string can do, and a caller relying on `isolated`
    /// across a hop is relying on exactly this much.
    #[must_use]
    pub fn env_plan(&self) -> Vec<(OsString, Option<OsString>)> {
        let mut plan: Vec<(OsString, Option<OsString>)> = Vec::new();
        for (name, value) in &self.env {
            plan_set(&mut plan, name, Some(value.clone()));
        }
        for name in &self.env_remove {
            plan_set(&mut plan, name, None);
        }
        if self.hermetic {
            let far_side = self.remote.is_some();
            if !far_side {
                for (name, dir) in crate::env::hermetic_stdpath_dirs() {
                    plan_default(&mut plan, OsStr::new(name), Some(dir.into_os_string()));
                }
            }
            if far_side {
                for name in crate::env::REMOTE_SWEEP_VARS {
                    plan_default(&mut plan, OsStr::new(name), None);
                }
            } else {
                for (name, _) in crate::env::hermetic_sweep() {
                    plan_default(&mut plan, &name, None);
                }
            }
            for name in crate::env::HOST_REDIRECT_VARS {
                plan_set(&mut plan, OsStr::new(name), None);
            }
            let (empty, absent) = if far_side {
                let unplantable = OsString::from(crate::env::REMOTE_UNPLANTABLE_PATH);
                (unplantable.clone(), unplantable)
            } else {
                (
                    crate::env::empty_search_path().into_os_string(),
                    crate::env::absent_config_file().into_os_string(),
                )
            };
            for name in crate::env::HOST_SEARCH_PATH_VARS {
                plan_set(&mut plan, OsStr::new(name), Some(empty.clone()));
            }
            for name in crate::env::HOST_SUBPROCESS_CONFIG_VARS {
                plan_set(&mut plan, OsStr::new(name), Some(absent.clone()));
            }
            if !far_side {
                plan_set(
                    &mut plan,
                    OsStr::new(crate::env::HERMETIC_HOME_VAR),
                    Some(crate::env::hermetic_home().into_os_string()),
                );
            }
        }
        // last, and unconditionally: which engine binary runs decides which
        // runtime is the right one, so this layer outranks both a caller's
        // own value and the hermetic layer's clearing. A remote spawn is
        // exempt for the reason `HOME` is -- these paths are this machine's
        if let Some(layout) = self.bundled.as_ref().filter(|_| self.remote.is_none()) {
            if let Some(vim) = layout.runtime.parent() {
                plan_set(
                    &mut plan,
                    OsStr::new("VIM"),
                    Some(vim.to_path_buf().into_os_string()),
                );
            }
            plan_set(
                &mut plan,
                OsStr::new("VIMRUNTIME"),
                Some(layout.runtime.clone().into_os_string()),
            );
            if let Some(dir) = layout.bin.parent() {
                // the plan's own PATH when a caller set one, since fronting
                // must prepend to what the child would otherwise receive
                let inherited = plan
                    .iter()
                    .find(|(name, _)| crate::env::env_names_eq(name, OsStr::new("PATH")))
                    .map_or_else(|| std::env::var_os("PATH"), |(_, value)| value.clone());
                plan_set(
                    &mut plan,
                    OsStr::new("PATH"),
                    Some(front_path(dir, inherited)),
                );
            }
        }
        plan
    }
}

/// Records `name`'s disposition in `plan`, replacing any earlier one rather
/// than appending a second entry for the same variable: the plan is applied
/// to a process environment, where a name has one value or none, so a later
/// entry silently winning over an earlier one in `Command`'s own map would
/// make the inspectable plan disagree with the spawned child.
fn plan_set(plan: &mut Vec<(OsString, Option<OsString>)>, name: &OsStr, value: Option<OsString>) {
    match plan
        .iter_mut()
        .find(|(known, _)| crate::env::env_names_eq(known, name))
    {
        Some(entry) => entry.1 = value,
        None => plan.push((name.to_os_string(), value)),
    }
}

/// Records `name`'s disposition only where the plan does not already carry
/// one, leaving any entry it does carry alone: the shape of both layers
/// whose subject is what nobody chose -- the hermetic sweep (`None`, what
/// the host merely happens to export) and the standard-path defaults
/// (`Some`, what the sweep just took away).
///
/// A caller that set a variable deliberately gets to keep it, and one that
/// asked for something an isolated spawn refuses outright loses it to the
/// unconditional layer applied after this one instead.
///
/// The name is the whole test here, and that is deliberately *not* the test
/// the pty and plain-`Command` funnel applies, which compares the builder's
/// value against the host's because those builders cannot report whether a
/// caller set a name at all. The two rules agree everywhere except one
/// edge: a caller that sets a swept name to exactly the value the host
/// already holds is kept here and dropped there. This side is the one with
/// the caller's intent in hand -- `env` and `env_remove` say so outright --
/// so it is the side that answers correctly, and matching the weaker rule
/// to make the two identical would mean discarding a variable a caller
/// asked for because of what some unrelated machine happens to export.
fn plan_default(
    plan: &mut Vec<(OsString, Option<OsString>)>,
    name: &OsStr,
    value: Option<OsString>,
) {
    if !plan
        .iter()
        .any(|(known, _)| crate::env::env_names_eq(known, name))
    {
        plan.push((name.to_os_string(), value));
    }
}

/// Which of the two shutdown paths ended the child: it exited on its own
/// after `qa!`, or it was still running at the deadline and was killed.
///
/// Recorded where the branch is taken rather than inferred afterwards from
/// the exit status, because the status does not carry the distinction. A
/// child that exits between the last poll and the `kill` is signalled only
/// after it is already gone, so `wait` reports the ordinary exit code it
/// chose for itself and the forced path looks graceful; a child that dies
/// of its own fault while processing `qa!` reports a signal though nothing
/// forced it, and the graceful path looks forced. Reading the path off the
/// status therefore both misses forced kills and invents them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShutdownPath {
    /// The child exited on its own before `shutdown_timeout` elapsed.
    /// Nothing was signalled to it.
    Graceful,
    /// The child was still running when `shutdown_timeout` elapsed, so it
    /// was force-killed and reaped.
    Forced,
}

/// How a child's shutdown ended: which path ran, and the exit status the
/// child produced.
#[derive(Debug)]
#[non_exhaustive]
pub struct ShutdownOutcome {
    /// The path taken. See [`ShutdownPath`] for why it is a recorded fact
    /// rather than something `status` can be read for.
    pub path: ShutdownPath,
    /// The child's exit status, as `wait` reported it.
    pub status: ExitStatus,
}

/// The engine's reported API version and RPC channel id, from
/// `nvim_get_api_info`.
pub struct ApiInfo {
    /// The msgpack-RPC channel id assigned to this connection.
    pub channel_id: u64,
    /// Major version component of the running Neovim's API.
    pub version_major: u64,
    /// Minor version component of the running Neovim's API.
    pub version_minor: u64,
}

/// A spawned embedded Neovim process with its RPC handle and damage pump.
///
/// `Engine` owns the child process for its entire lifetime: once
/// `Engine::spawn` returns `Ok`, dropping the `Engine` always shuts the
/// child down (`Drop` attempts a graceful `qa!` first, then force-kills and
/// reaps; see [`shutdown`](Self::shutdown) for the same sequence with an
/// observable exit status). The child itself is a private field: callers
/// cannot block on it directly, only read its pid, attach the runtime
/// loop's damage pump, wait for its exit on another thread through a
/// [`Reaper`](crate::reaper::Reaper), or consume the `Engine` to shut it
/// down explicitly.
pub struct Engine {
    /// The RPC client for issuing requests to the engine. `Clone` and
    /// `Send`, so requests can be issued from other threads while the
    /// runtime loop owns the [`DamagePump`] returned by
    /// [`start_pump`](Self::start_pump).
    pub handle: EngineHandle,
    child: Arc<Mutex<Child>>,
    shutdown_timeout: Duration,
    /// Whether a wait left an editor that announced its exit still ending
    /// its jobs, so its exit status is [`finish_exit`](Self::finish_exit)'s
    /// to read.
    leaving: bool,
    /// The engine's API version and channel id, captured at handshake time.
    pub api_info: ApiInfo,
    /// Damage/request pump state, live from `spawn` so redraws and known
    /// requests arriving before [`start_pump`](Self::start_pump) attaches a
    /// sink are staged rather than lost. See `crate::damage` for the full
    /// contract.
    pump: Arc<PumpShared>,
    /// The read side's liveness watch, fed by a prober thread this engine
    /// spawned and folded by whichever thread observes it. A public field
    /// rather than an accessor because the one caller reads it in the same
    /// expression as [`handle`](Self::handle), which an accessor borrowing
    /// all of `Engine` would forbid.
    pub heartbeat: HeartbeatWatch,
    command_line: Vec<OsString>,
    /// Whether the child is an ssh client rather than a local editor (see
    /// [`is_remote`](Self::is_remote)).
    remote: bool,
    /// The directory a local editor's server socket lives in, removed once
    /// the editor is reaped and again when this engine drops.
    socket: Option<socket::SocketDir>,
}

// A comment saying the feature must never be shipped is not a mechanism, so
// an optimized build carrying it has to name the campaign it exists for:
// `task heartbeat-ab` sets VIEW_BENCH_NO_HEARTBEAT for the two
// counterfactual binaries it builds, and nothing else in the tree sets it,
// so every other release build with the prober compiled out fails to
// compile instead of becoming an artifact with no supervision in it.
// `debug_assertions` is what separates the two cases: a debug build cannot
// be mistaken for a shipped editor, so a lint or test leg may compile the
// arm below with no ceremony, while the builds that could plausibly leave
// the machine must be deliberate. `option_env!` is tracked by cargo, so
// flipping the variable rebuilds rather than reusing a cached verdict.
#[cfg(all(feature = "bench-no-heartbeat", not(debug_assertions)))]
const _: () = assert!(
    option_env!("VIEW_BENCH_NO_HEARTBEAT").is_some(),
    "bench-no-heartbeat compiles out read-side hang supervision and must never \
     ship: set VIEW_BENCH_NO_HEARTBEAT=1 in the build environment (as `task \
     heartbeat-ab` does) if this optimized build really is the paired \
     campaign's counterfactual arm"
);

/// Starts the one thread that owns the heartbeat cadence, ticking `prober`
/// every [`crate::heartbeat::HEARTBEAT_PROBE_INTERVAL`] against `handle`.
///
/// A thread of its own because neither the request seam the probe rides nor
/// the reply seam its answer comes back on has any notion of a clock: they
/// send when told and deliver when answered. It cannot be the runtime
/// loop's thread, which must never originate the send, nor the reader
/// thread, which must never block -- and a timer is a block.
///
/// Detached, and ends itself: the first tick the connection refuses retires
/// it -- paused or armed alike, which is the whole reason
/// [`HeartbeatProber::tick`] answers for the connection before it answers
/// for the pause -- so a replaced engine leaves no prober behind and a
/// process shutting down waits for nothing. That costs at most one interval
/// of lag between the connection closing and the thread noticing, during
/// which the ticks it issues are refused rather than written.
///
/// Under `bench-no-heartbeat` there is no thread and no tick at all: the
/// measurement arm that binary exists for has to be the absence of this
/// cadence, not a paused copy of it, so the counterfactual is a compilation
/// without the prober rather than one that still wakes on the interval.
/// [`Engine::start_pump`] leaves the watch paused to match, since an armed
/// watch whose anchor nothing advances asks the runtime loop for a wakeup
/// every threshold forever -- a periodic wakeup on the arm whose whole
/// premise is that it has none.
fn spawn_prober(prober: HeartbeatProber, handle: EngineHandle) {
    // consumed rather than returned around: the arm below is compiled out
    // in this configuration, so nothing follows this to skip
    #[cfg(feature = "bench-no-heartbeat")]
    let _ = (prober, handle);
    #[cfg(not(feature = "bench-no-heartbeat"))]
    if let Err(e) = view_proc::spawn_thread("view-heartbeat", move || loop {
        std::thread::sleep(crate::heartbeat::HEARTBEAT_PROBE_INTERVAL);
        if prober.tick(&handle).is_err() {
            break;
        }
    }) {
        crate::diagnose(|| format!("no heartbeat prober: {e}"));
    }
}

/// Owns a spawned child during [`Engine::spawn`] so every early-return path
/// (pipe capture failure, handshake error or timeout) reaps it instead of
/// leaking a zombie. Disarmed via `.0.take()` once `spawn` has everything it
/// needs to build the long-lived `Engine`, which then owns reaping itself.
///
/// This guard only covers the pre-handshake window, where the child has
/// never answered anything, so there is no session state worth saving; it
/// always force-kills rather than attempting the graceful shutdown
/// `Engine`'s own `Drop` uses once a connection is actually live.
struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            // best-effort: the child may already be gone (e.g. it exited on
            // its own before the guard dropped), so errors here are not
            // actionable and are discarded rather than propagated
            let _ = child.kill();
            let _ = view_proc::wait(&mut child);
        }
    }
}

/// Why one spawn attempt failed, split by whether repeating it can change
/// the answer.
///
/// The distinction exists for one condition only: an editor started in the
/// moment an installer is still writing the binary. Linux refuses that exec
/// outright and [`spawn_past_busy_text`] retries the refusal; macOS lets the
/// exec through and the kernel kills the image instead, so the same race
/// arrives here, as a handshake nothing can answer.
enum SpawnAttempt {
    /// A failure a second attempt cannot get past: a missing binary, a
    /// refused config, a child that started and then failed the handshake
    /// on its own terms.
    Fatal(EngineError),
    /// The child was killed by the kernel before it could answer, inside
    /// the window an exec-time kill lands in (see [`killed_at_spawn`]).
    KilledAtSpawn(EngineError),
    /// The child exited because it could not bind the socket view handed
    /// it: an `nvim_bin` that runs the editor as another user, or in a
    /// sandbox that cannot reach view's directory, on this host or the far
    /// side.
    ListenRefused(EngineError),
}

impl SpawnAttempt {
    /// The error to report once no attempt is left: both variants carry the
    /// failure the caller would have seen without any retry at all.
    fn into_error(self) -> EngineError {
        match self {
            Self::Fatal(err) | Self::KilledAtSpawn(err) | Self::ListenRefused(err) => err,
        }
    }
}

impl From<EngineError> for SpawnAttempt {
    fn from(err: EngineError) -> Self {
        Self::Fatal(err)
    }
}

impl From<std::io::Error> for SpawnAttempt {
    fn from(err: std::io::Error) -> Self {
        Self::Fatal(EngineError::Io(err))
    }
}

impl Engine {
    /// Spawns `nvim --embed` per `cfg` and performs the `nvim_get_api_info`
    /// handshake. The child carries the swap-prompt autocommand every spawn
    /// is given (see [`SWAP_RECOVERY_CMD`]).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Io` if the process fails to spawn or its pipes
    /// cannot be captured, or the error returned by the handshake request
    /// itself (`EngineError::Rpc`, `Remote`, `Closed`, or `Timeout` if the
    /// engine does not answer within `cfg.handshake_timeout`). A remote
    /// spawn returns `RemoteHandshakeTimeout` in place of `Timeout` and
    /// `RemoteHandshakeClosed` in place of `Closed`, each naming the ssh
    /// client that ran and the bytes it relayed. On any error
    /// after a successful process spawn, the child is killed and reaped
    /// before the error is returned; no zombie survives a failed `spawn`.
    ///
    /// A child the kernel kills before it can answer -- an editor started in
    /// the moment an installer is still writing the binary, which macOS
    /// presents as a successful exec and an immediate `SIGKILL` rather than
    /// as the `ETXTBSY` Linux refuses the exec with -- is respawned up to
    /// [`BUSY_TEXT_ATTEMPTS`] times before its handshake failure is
    /// reported. See [`killed_at_spawn`] for what separates that from a
    /// death worth reporting.
    ///
    /// A local child listens in a [`SocketDir`], and a remote one in the far
    /// side's equivalent. One that exits saying it cannot bind there is
    /// started once more on its own default address. A child that cannot
    /// bind its default address, or one its caller named, fails the spawn
    /// with nvim's own words for the refusal.
    ///
    /// A remote `cfg` returns `EngineError::Io` before anything is prepared
    /// or started when it carries a setting a remote spawn cannot honour (a
    /// stdin relay) or a destination that does not name a host (empty, or
    /// beginning with a dash).
    ///
    /// An isolated `cfg` for a *local* child also returns `EngineError::Io`
    /// when the hermetic search path cannot be established empty (see
    /// [`crate::env::prepare_empty_search_path`]) or the hermetic home holds
    /// a planted entry (see [`crate::env::prepare_hermetic_home`]), before
    /// any process is started: a child pointed at a directory somebody
    /// planted a plugin or credential file in is not isolated, and refusing
    /// the spawn is the only way that says so. An isolated remote `cfg`
    /// prepares neither, because it points its child at neither: the plan
    /// that crosses names what a far-side shell can be handed in one command
    /// string, and [`EngineConfig::env_plan`] states which entries that
    /// changes.
    pub fn spawn(cfg: EngineConfig) -> Result<Self, EngineError> {
        refuse_incoherent_remote(&cfg)?;
        if cfg.hermetic && cfg.remote.is_none() {
            crate::env::prepare_empty_search_path()?;
            crate::env::prepare_hermetic_home()?;
        }
        let attempt_once = || match Self::spawn_once(&cfg, true) {
            Err(SpawnAttempt::ListenRefused(_)) => Self::spawn_once(&cfg, false),
            outcome => outcome,
        };
        for attempt in 1..BUSY_TEXT_ATTEMPTS {
            match attempt_once() {
                Err(SpawnAttempt::KilledAtSpawn(_)) => {
                    std::thread::sleep(BUSY_TEXT_BACKOFF * attempt);
                }
                outcome => return outcome.map_err(SpawnAttempt::into_error),
            }
        }
        attempt_once().map_err(SpawnAttempt::into_error)
    }

    /// One spawn-and-handshake attempt, reporting whether the failure it
    /// returns is one a second attempt can get past (see
    /// [`SpawnAttempt`]). `listen` false starts the child on its own
    /// default address.
    fn spawn_once(cfg: &EngineConfig, listen: bool) -> Result<Self, SpawnAttempt> {
        let remote = cfg.remote.is_some();
        let placed = listen && !socket::listens_by_caller(cfg);
        let socket = if !placed || remote {
            None
        } else {
            socket::SocketDir::create()
        };
        let mut command = build_command(cfg, socket.as_ref(), placed)?;
        // a remote child is its ssh client, whose standard error carries the
        // far side's
        command.stderr(Stdio::piped());
        // read back off the `Command` that is about to be spawned rather than
        // re-derived from `cfg`: a second derivation is free to drift from
        // what the child actually receives, and the whole point of exposing
        // this is to be able to assert on the real thing
        let command_line: Vec<OsString> = std::iter::once(command.get_program().to_os_string())
            .chain(command.get_args().map(std::ffi::OsStr::to_os_string))
            .collect();
        // the stdin `Stdio::piped()` would build on Windows is opened without
        // the right to read its own attributes, which is the right the
        // outbox's readiness query needs, and no later call can widen it. A
        // pipe built here answers that query; the child is handed its read
        // end and cannot tell the difference.
        #[cfg(windows)]
        let our_stdin = {
            let (theirs, ours) = crate::winpipe::child_stdin_pipe()?;
            command.stdin(Stdio::from(theirs));
            ours
        };
        let spawned_at = Instant::now();
        let mut guard = ChildGuard(Some(spawn_engine_child(command)?));
        // unreachable ok_or: nothing clears guard.0 before this point
        let child = guard
            .0
            .as_mut()
            .ok_or_else(|| EngineError::Io(std::io::Error::other("child slot empty")))?;
        let relayed = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let stdout = remote::Counted {
            inner: child.stdout.take().ok_or_else(|| {
                EngineError::Io(std::io::Error::other("stdout pipe not captured"))
            })?,
            bytes: Arc::clone(&relayed),
        };
        let stderr = child
            .stderr
            .take()
            .map(socket::EarlyStderr::read)
            .transpose()?;
        // a refusal of an address view placed is retried on the editor's own;
        // any other one is the spawn's failure, in nvim's words
        let placed_here = placed && (remote || socket.is_some());
        let refused = |guard: &mut ChildGuard, err: EngineError| match stderr
            .as_ref()
            .zip(guard.0.as_mut())
            .and_then(|(stderr, child)| stderr.refused(child))
        {
            Some(said) if placed_here => SpawnAttempt::ListenRefused(said),
            Some(said) => SpawnAttempt::Fatal(said),
            None => SpawnAttempt::Fatal(err),
        };
        #[cfg(not(windows))]
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EngineError::Io(std::io::Error::other("stdin pipe not captured")))?;
        // built before EngineHandle::start_pumped so the reader thread can
        // fold and stage from its very first message, before start_pump is
        // ever called
        let pump = PumpShared::new();
        // a second handle on the same pipe, so the outbox can ask whether a
        // small write completes now without borrowing the writer it would
        // then have to write through
        #[cfg(unix)]
        let handle = {
            use std::os::fd::AsFd;
            let pipe = stdin.as_fd().try_clone_to_owned().ok();
            EngineHandle::start_pumped(stdout, stdin, Arc::clone(&pump), pipe)
        };
        #[cfg(windows)]
        let handle = {
            let pipe = our_stdin.try_clone().ok();
            EngineHandle::start_pumped(
                stdout,
                std::fs::File::from(our_stdin),
                Arc::clone(&pump),
                pipe,
            )
        };
        #[cfg(not(any(unix, windows)))]
        let handle = EngineHandle::start_pumped(stdout, stdin, Arc::clone(&pump));
        // a remote handshake the far side never completed names the client
        // that ran and what it relayed, which tells one ssh build from
        // another on a host that has two
        let unanswered = |guard: &ChildGuard, err: EngineError| {
            if !remote {
                return err;
            }
            let program = command_line
                .first()
                .map_or(OsStr::new(""), OsString::as_os_str);
            let ssh = guard.0.as_ref().map_or_else(
                || PathBuf::from(program),
                |child| remote::client_program(program, child),
            );
            // a close the writer saw first can reach here before the reader
            // has counted what the client relayed ahead of its end of file
            if matches!(err, EngineError::Closed) {
                handle.wait_until_settled(cfg.handshake_timeout);
            }
            let relayed = relayed.load(std::sync::atomic::Ordering::Relaxed);
            match err {
                EngineError::Timeout { timeout, .. } => EngineError::RemoteHandshakeTimeout {
                    ssh,
                    relayed,
                    timeout,
                },
                EngineError::Closed => EngineError::RemoteHandshakeClosed { ssh, relayed },
                err => err,
            }
        };
        let api_info =
            match handle.request_timeout("nvim_get_api_info", vec![], cfg.handshake_timeout) {
                Ok(reply) => decode_api_info(reply)?,
                Err(err) => {
                    let err = unanswered(&guard, err);
                    // unreachable else: nothing clears guard.0 before this point
                    let killed = guard
                        .0
                        .as_mut()
                        .is_some_and(|child| killed_at_spawn(child, spawned_at));
                    return Err(if killed {
                        SpawnAttempt::KilledAtSpawn(err)
                    } else {
                        refused(&mut guard, err)
                    });
                }
            };
        // nvim answers the handshake before it binds, so a refused address
        // shows up as the next request failing. The swap-off sends one only
        // for `-n`, so this one is made whatever the arguments are.
        let servername = vec![Value::from("servername")];
        handle
            .request_timeout("nvim_get_vvar", servername, cfg.handshake_timeout)
            .map_err(|err| {
                let err = unanswered(&guard, err);
                refused(&mut guard, err)
            })?;
        crate::swap_off::follow_no_swap(&handle, &cfg.extra_args, cfg.handshake_timeout)
            .map_err(SpawnAttempt::Fatal)?;
        // handshake succeeded: disarm the guard and hand the child to the
        // long-lived Engine, which now owns reaping it via its own Drop
        // unreachable else: nothing clears guard.0 before this point
        let Some(child) = guard.0.take() else {
            return Err(SpawnAttempt::Fatal(EngineError::Io(std::io::Error::other(
                "child slot empty",
            ))));
        };
        // before the first clone leaves this function: every copy of the
        // handle has to be able to name the channel a generated `rpcnotify`
        // must come back over (see `EngineHandle::with_channel_id`)
        let handle = handle.with_channel_id(api_info.channel_id);
        let heartbeat = HeartbeatWatch::default();
        spawn_prober(heartbeat.prober(), handle.clone());
        Ok(Self {
            handle,
            child: Arc::new(Mutex::new(child)),
            shutdown_timeout: cfg.shutdown_timeout,
            leaving: false,
            api_info,
            pump,
            heartbeat,
            command_line,
            remote,
            socket,
        })
    }

    /// Tears the current child down and brings a fresh one up from `cfg`,
    /// which opens what its predecessor left in a swap file rather than what
    /// is on disk: the replacement carries [`SWAP_RECOVERY_CMD`] like every
    /// other spawn, and that answers the swap prompt with "recover" the
    /// moment nvim opens a file that still has one.
    ///
    /// The teardown is the existing `Drop` sequence, unchanged and not
    /// duplicated: `qa!`, a bounded wait, then `SIGKILL` and a reap. The old
    /// handle is consumed and the new one returned, matching
    /// [`spawn`](Self::spawn)'s own ownership shape -- there is never a
    /// moment at which two live engines exist for one session, and a caller
    /// cannot keep addressing the connection it just replaced.
    ///
    /// The replacement carries a fresh [`heartbeat`](Self::heartbeat),
    /// because it is a fresh [`spawn`](Self::spawn): a watch carried across
    /// the boundary would arrive holding the dead engine's unanswered
    /// probes and the silence they accumulated, and would read the healthy
    /// replacement as wedged on the first observation.
    ///
    /// Recovers exactly what nvim's own swap file holds and nothing else.
    /// view keeps no copy of buffer text to reconcile against -- nvim owns
    /// it -- so the guarantee here is nvim's own crash-recovery guarantee,
    /// no stronger: edits made since the last swap flush are gone, and the
    /// window layout is not recovered at all.
    ///
    /// # Errors
    ///
    /// The same shapes [`spawn`](Self::spawn) returns, for the same reasons.
    /// A restart that fails leaves no engine at all: the old child is
    /// already gone by then, so a caller holds nothing to retry with and
    /// owes the user a report rather than a silent second attempt.
    pub fn restart(self, cfg: EngineConfig) -> Result<Self, EngineError> {
        // explicit, and the whole teardown: `Drop` runs the graceful-then-
        // forced sequence on every drop path, so re-implementing it here
        // would be a second copy free to drift from the one every other
        // shutdown takes
        drop(self);
        Self::spawn(cfg)
    }

    /// Whether this engine's child is the ssh client of a remote spawn
    /// rather than a local editor, as resolved from the config it was
    /// spawned with.
    ///
    /// Read off the spawn rather than re-derived from the command line: a
    /// second derivation is free to drift from the config that actually
    /// routed the spawn, and the question decides how a death is recovered
    /// from.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        self.remote
    }

    /// Attaches the runtime loop's bounded `Msg` channel and returns the
    /// [`DamagePump`] handle for draining compacted damage from it, plus
    /// [`SinkCutover`]: everything that arrived between `spawn` and this
    /// call (a `view_vim_enter` firing during the window before this call,
    /// most notably, plus whether damage was already pending), returned
    /// rather than sent into `sink`. `sink` has no guaranteed consumer yet
    /// at the moment this call is made, so nothing here performs a send at
    /// all -- see [`PumpShared::attach_sink`]'s doc comment for why. The
    /// caller resolves the returned state through its own dispatch path
    /// once a consumer is guaranteed (see `view`'s `startup::run_cutover`).
    ///
    /// The caller owes `sink` a consumer for the engine's whole lifetime,
    /// and a draining one: an undeliverable `Msg::EngineRequest` is fatal to
    /// the reader thread, which stops reading the wire (see [`damage`]'s
    /// module doc), and a sink whose receiver is merely full stalls every
    /// message queued behind it. Dropping the receiver -- the shape a test
    /// falls into by binding it as `_rx` -- is therefore not a way to ignore
    /// the traffic; it is a way to lose the session.
    ///
    /// [`damage`]: crate::damage
    #[must_use]
    pub fn start_pump(
        &mut self,
        sink: impl MsgSink + Send + Sync + 'static,
    ) -> (DamagePump, SinkCutover) {
        // the heartbeat is armed here rather than at spawn because this is
        // the first moment a reply can reach the consumer that folds it:
        // anything the pump staged before this call is returned as
        // `SinkCutover` and replayed through the caller's own dispatch,
        // never through the acknowledgement path, so a probe issued before
        // now would be charged to the engine as silence it did not owe.
        // After the attach, not before: a tick landing in the window
        // between the two would have its reply staged rather than sunk, and
        // that generation would stay outstanding for the session's life.
        let attached = self.pump.attach_sink(sink);
        // and not armed at all under `bench-no-heartbeat`, where no prober
        // was spawned to advance the cadence: an armed watch over a frozen
        // anchor reads as a cadence that stopped and keeps asking the
        // runtime loop to look again one threshold later, forever. The
        // counterfactual arm is the absence of the cadence including the
        // wakeups it costs, so the watch that measures it stays paused and
        // the loop's wait stays unbounded (see `spawn_prober`).
        #[cfg(not(feature = "bench-no-heartbeat"))]
        self.heartbeat.resume(Duration::ZERO);
        attached
    }

    /// How long a stop resolution waits for the reader thread to publish
    /// what it found, once the child itself is already reaped. It is a
    /// drain of an at-EOF stream, not work: this is a ceiling on a thread
    /// that never wakes, not a budget anything is expected to spend.
    const READER_SETTLE: Duration = Duration::from_millis(250);

    /// Resolves the whole stop: the child's real exit status, and whether
    /// the engine announced it was leaving before the connection went
    /// ([`EngineHandle::announced_exit`](crate::handle::EngineHandle::announced_exit)).
    ///
    /// One call rather than two reads because the two are only meaningful
    /// together and only in this order. The status is resolved first, which
    /// reaps the child and so guarantees the reader's stream is at EOF; the
    /// wait that follows is what makes the announcement's absence mean
    /// "there was none" rather than "the reader had not got to it yet".
    ///
    /// A bounded (up to `shutdown_timeout` plus [`READER_SETTLE`]) block, on
    /// a transition that happens at most once per engine.
    pub fn stop_report(&mut self) -> (ExitInfo, bool) {
        let exit = self.wait_exit();
        self.settled_report(exit)
    }

    /// The same report, but only for a child that has *already* exited or
    /// has announced its exit: `None` means the child is still running
    /// unannounced, so whatever went wrong was the caller's write and not
    /// the engine. An announced child still running reports `code: None`,
    /// as [`wait_exit`](Self::wait_exit) does.
    ///
    /// The distinction is the whole point of the method. [`stop_report`]
    /// resolves a stop by *causing* one -- its `wait_exit` runs
    /// `graceful_kill`, whose first act is to send nvim `qa!` -- which is
    /// correct once the connection is known to be gone and catastrophic
    /// before then: a single failed write would quit a healthy editor, run
    /// its `VimLeavePre`, and hand the caller an announced clean exit
    /// indistinguishable from the user's own `:q`. A caller holding only a
    /// write error has to ask this one.
    ///
    /// An unreadable status reads as "still running" for the same reason:
    /// it routes to supervision, which is recoverable, rather than to a
    /// silent exit, which is not.
    ///
    /// A child not yet reaped is asked about a second way before it is
    /// called alive, and the discriminator is the connection rather than the
    /// process table. "nvim has closed the embed channel but has not been
    /// reaped" is a real window -- it is spent writing shada and running
    /// `VimLeave` -- and a write losing its pipe inside it is the user's own
    /// `:q` arriving a hair before the reader's `Msg::EngineStopped`.
    /// Calling that transient would leave the session running against a
    /// corpse until the stop caught up. A reader that has finished with
    /// the stream is the only thing that makes a failed write genuinely the
    /// write's fault, and
    /// [`wait_until_settled`](crate::handle::EngineHandle::wait_until_settled)
    /// asks the reader for that rather than the shared closed flag, which
    /// the writer sets as well. So a connection the writer has just closed
    /// pays the whole `READER_SETTLE` here, where it used to return at
    /// once: the bytes that say why the pipe went are exactly the ones
    /// still in flight when it does.
    ///
    /// That cost is bounded, and it lands at most once per connection. It
    /// is spent on the runtime loop's own thread -- the answer decides
    /// whether the session is dead or merely unwritable, and there is no
    /// frame worth painting until it is in -- so a lost write can hold
    /// that loop for up to `READER_SETTLE` before the stop resolves. It
    /// reaches the bound only where the connection is already gone, which
    /// is a session with no frame left to paint that does not depend on the
    /// answer, and a reader slower than the bound resolves to `write_lost`
    /// -- the recoverable reading, and the safe one to be wrong in.
    ///
    /// [`stop_report`]: Self::stop_report
    #[must_use]
    pub fn stop_report_if_exited(&mut self) -> Option<(ExitInfo, bool)> {
        let exited = view_proc::try_wait(&mut self.child()).ok().flatten();
        if let Some(status) = exited {
            return Some(self.settled_report(exit_info_from_status(status)));
        }
        // the runtime loop is the thread inside this wait, and the answer
        // decides whether the session is dead or merely unwritable, so the
        // loop holds rather than paint a frame against a guess
        if !self.handle.wait_until_settled(Self::READER_SETTLE) {
            return None;
        }
        // the connection is gone, so the child is on its way out rather than
        // merely unwritable, and still no `qa!` -- there is nothing left to
        // send one down
        let exit = match self.announced_wait() {
            Some(exit) => exit,
            None => exit_info_from_status(
                wait_for_exit(&mut self.child(), self.shutdown_timeout)
                    .ok()
                    .flatten()?,
            ),
        };
        Some(self.settled_report(exit))
    }

    /// Tears the child down for a replacement that is about to take its
    /// place: reaps one already gone, and `kill`s one still running.
    ///
    /// Never [`wait_exit`](Self::wait_exit), which opens with `qa!`. A
    /// restart's whole promise is that the session comes back with what the
    /// swap file held, and `qa!` unloads nvim's buffers *normally*, which
    /// deletes exactly those swap files. Asking a live child to quit
    /// politely is therefore the one teardown a restart must not perform:
    /// the wedges that reach a restart with a live child (a broken write
    /// path, an engine that stopped answering) are precisely the ones
    /// holding unsaved work.
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::io::Error` if `try_wait`, `kill` or
    /// `wait` on the child fails.
    pub fn kill_exit(&mut self) -> std::io::Result<ExitStatus> {
        let status = (|| {
            let mut child = self.child();
            if let Some(status) = view_proc::try_wait(&mut child)? {
                return Ok(status);
            }
            child.kill()?;
            view_proc::wait(&mut child)
        })();
        self.release_socket_if_reaped();
        status
    }

    /// Removes the socket directory once the child is reaped. A quit leaves
    /// through `std::process::exit`, which runs no drop.
    fn release_socket_if_reaped(&self) {
        if let Some(socket) = &self.socket {
            if matches!(view_proc::try_wait(&mut self.child()), Ok(Some(_))) {
                socket.remove();
            }
        }
    }

    /// Pairs a resolved exit status with the announcement that qualifies
    /// it, waiting out the reader's own publish first (see
    /// [`EngineHandle::wait_until_settled`](crate::handle::EngineHandle::wait_until_settled)).
    fn settled_report(&mut self, exit: ExitInfo) -> (ExitInfo, bool) {
        self.release_socket_if_reaped();
        let settled = self.handle.wait_until_settled(Self::READER_SETTLE);
        let announced = self.handle.announced_exit();
        crate::diagnose(|| format!("stop resolved settled={settled} announced={announced}"));
        (exit, announced)
    }

    /// Resolves the engine's exit status into an [`ExitInfo`], for the
    /// runtime loop to call once its reader signals `Msg::EngineStopped`
    /// (the reader thread's stream ended, so the connection is already
    /// gone; this determines the child's real exit status).
    ///
    /// Reuses `graceful_kill`'s bounded-wait-then-kill sequence rather
    /// than duplicating it: sending `qa!` again here is a harmless no-op
    /// once the connection is already closed (`notify` just fails silently
    /// and the very next `try_wait` typically finds the child already
    /// exited). `code: None` means the exit status itself was unreadable
    /// (a `std::io::Error` from `try_wait`/`kill`/`wait`), which `update()`
    /// maps to exit code 1 rather than treating as success.
    ///
    /// An editor that announced its exit is not waited for: one that is
    /// still running is ending its jobs, and is left running with its status
    /// unread (`code: None`) for [`finish_exit`](Self::finish_exit) to
    /// collect once the terminal is restored.
    #[must_use]
    pub fn wait_exit(&mut self) -> ExitInfo {
        let exit = match self.announced_wait() {
            Some(exit) => exit,
            None => match graceful_kill(&self.handle, &mut self.child(), self.shutdown_timeout) {
                Ok(outcome) => exit_info_from_status(outcome.status),
                Err(_) => ExitInfo {
                    code: None,
                    by_signal: false,
                },
            },
        };
        self.release_socket_if_reaped();
        exit
    }

    /// The exit of an editor that announced it, read with one `try_wait`,
    /// and `None` for one that did not announce it. One still running is
    /// marked leaving and reads `code: None`: nothing recovers an announced
    /// stop, so a wait here would only hold the restore.
    fn announced_wait(&mut self) -> Option<ExitInfo> {
        if !self.handle.announced_exit() {
            return None;
        }
        let status = view_proc::try_wait(&mut self.child());
        Some(match status {
            Ok(Some(status)) => exit_info_from_status(status),
            Ok(None) => {
                self.leaving = true;
                ExitInfo {
                    code: None,
                    by_signal: false,
                }
            }
            Err(_) => ExitInfo {
                code: None,
                by_signal: false,
            },
        })
    }

    /// Ends the engine for good: asks it to quit, waits up to
    /// [`JOB_KILL_GRACE`] for it to exit, and kills it then. Returns the
    /// exit [`wait_exit`](Self::wait_exit) or
    /// [`stop_report_if_exited`](Self::stop_report_if_exited) left unread,
    /// and `None` where neither left one.
    #[must_use]
    pub fn finish_exit(&mut self) -> Option<ExitInfo> {
        let exit = match graceful_kill(&self.handle, &mut self.child(), JOB_KILL_GRACE) {
            Ok(outcome) => exit_info_from_status(outcome.status),
            Err(_) => ExitInfo {
                code: None,
                by_signal: false,
            },
        };
        self.release_socket_if_reaped();
        std::mem::take(&mut self.leaving).then_some(exit)
    }

    /// How long a stop waits for the child to exit before killing it.
    #[must_use]
    pub fn shutdown_timeout(&self) -> Duration {
        self.shutdown_timeout
    }

    /// A [`Reaper`](crate::reaper::Reaper) of this engine's child, which
    /// waits for its exit on whichever thread holds it.
    #[must_use]
    pub fn reaper(&self) -> crate::reaper::Reaper {
        crate::reaper::Reaper::new(Arc::clone(&self.child))
    }

    /// The child, also when a thread that held it panicked: its state is
    /// the kernel's, which no panic leaves half-written.
    fn child(&self) -> MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// This connection's generation: an id no other connection this process
    /// opens has held, carried by every `Msg::EngineStopped` its reader
    /// routes.
    ///
    /// One loop channel serves every engine a session opens, and the reader
    /// of an engine being replaced posts its stop *after* the replacement is
    /// live -- the teardown [`restart`](Self::restart) performs is what
    /// produces that stop. Comparing this against the stop's own stamp is
    /// how a caller separates a stop from the connection it currently runs
    /// from a stop belonging to one it already replaced.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.pump.generation()
    }

    /// The exact command line this engine's child was spawned with, program
    /// name first: read off the `Command` at spawn time, never re-derived
    /// from the config.
    ///
    /// The one place [`build_command`]'s argument shaping can be asserted
    /// for what it actually delivered on every platform. Reading
    /// it back out of the OS process table instead is a Linux-only luxury
    /// (`/proc/<pid>/cmdline`), and a test written against that alone proves
    /// nothing anywhere else.
    #[must_use]
    pub fn command_line(&self) -> &[OsString] {
        &self.command_line
    }

    /// The OS process id of the spawned child. For diagnostics and tests
    /// that need to verify the process was actually reaped; does not block
    /// or observe exit status (see [`shutdown`](Self::shutdown) for that).
    pub fn pid(&self) -> u32 {
        self.child().id()
    }

    /// Consumes the `Engine` and runs the same graceful-then-forced
    /// shutdown sequence as `Drop`, returning which path it took and the
    /// child's real exit status.
    ///
    /// `Drop` alone cannot surface this: it runs on every drop path
    /// (including a panic unwinding through an `Engine`), discards errors,
    /// and has no return value. Call `shutdown` explicitly to learn whether
    /// the child exited on its own or had to be killed
    /// ([`ShutdownOutcome::path`]) or to forward the real exit code, such
    /// as via `std::process::exit`.
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::io::Error` if `try_wait`, `kill`, or
    /// `wait` on the child process fails.
    pub fn shutdown(self) -> std::io::Result<ShutdownOutcome> {
        graceful_kill(&self.handle, &mut self.child(), self.shutdown_timeout)
    }
}

impl Drop for Engine {
    /// Attempts a graceful shutdown (`qa!`, then a wait of up to
    /// [`JOB_KILL_GRACE`] so the editor ends its jobs) and falls back to
    /// `SIGKILL` + reap on every drop path. Errors are discarded: a `kill()`
    /// on an already-exited process (e.g. one whose exit status a caller
    /// already collected via [`shutdown`](Self::shutdown)) is not
    /// actionable and must not panic or be surfaced from a `Drop` impl.
    fn drop(&mut self) {
        let _ = graceful_kill(&self.handle, &mut self.child(), JOB_KILL_GRACE);
    }
}

/// Answers an otherwise unanswered swap-file prompt with "recover", on every
/// spawn, before any file is opened.
///
/// Finding a swap file is a question nvim asks its user
/// (`[O]pen/[E]dit/[R]ecover/[D]elete/[Q]uit`) and then blocks its own main
/// loop until somebody answers. An embedded engine meets that question at
/// the two moments it can least afford to stop: during startup, before the
/// frontend has a frame to draw the question in, and inside the `:edit` a
/// later file open turns into, which then never returns. `v:swapchoice` is
/// nvim's own documented way for an autocommand to answer on the user's
/// behalf (`:help SwapExists`), and `r` is the answer that keeps the work --
/// recover from the swap.
///
/// It is also the whole of how a restart gets its predecessor's unsaved work
/// back. nvim's own [`RECOVERY_ARG`] would do the same thing where a swap
/// file is there and end the child where one is not, and only the host
/// holding the file can tell those apart -- which is this host for a local
/// engine and the far side for a remote one. This runs on whichever host
/// that is, so neither spawn has to guess (see [`RECOVERY_ARG`] for the
/// measurement).
///
/// # Only the swap nobody still owns
///
/// The answer is given only when `v:swapchoice` is still empty, which is the
/// difference between recovering a dead session's work and stealing a live
/// one's. nvim ships its own `SwapExists` handler in the `nvim.swapfile`
/// group, it runs first, and against the pinned engine it decides the two
/// cases apart: a swap whose owning process is gone reads back
/// `swapinfo().pid == 0`, so nvim leaves `v:swapchoice` empty for a human to
/// answer -- the crash case, and the one this recovers. A swap whose owner is
/// still running is answered `e` with a `W325` warning, and a second view
/// started on that file must keep exactly that behavior: two sessions
/// recovering one swap end holding divergent unsaved copies of the file, with
/// nothing on screen to say so.
///
/// # In a group of its own
///
/// nvim passes `-u` through verbatim, so a migrated vimrc runs whatever it
/// already said, and a bare `autocmd!` at the top of one is a common way for
/// a config to claim the autocommands from there on. Ungrouped, that line
/// deletes this guard and silently reinstates both hangs. The named group is what survives
/// it, the same hardening nvim's own defaults use for the same reason.
///
/// # Why a startup argument
///
/// Measured against the pinned engine rather than assumed. An autocommand
/// registered over the RPC channel after the handshake and before
/// `nvim_ui_attach` does fire: it runs, and `v:swapchoice` reads back `r`
/// inside it from both Lua and Vimscript. nvim still shows `E325` and parks
/// the session on the dialog, then applies the dialog's own default, which
/// opens the file from disk and drops everything the swap held. The identical
/// autocommand given as `--cmd` recovers the swap, which is also what a real
/// terminal nvim does with it.
///
/// Answering erases the trace of the *prompt*: no `E325` notice, and a
/// recovered buffer that looks exactly like a buffer whose file simply held
/// that text. It erases nothing of the replay itself, which nvim reports in
/// several lines whatever answered for it -- see below.
///
/// # Why the recovery redraws, and only sometimes
///
/// nvim writes its own multi-line report about every swap it replays (the
/// swap file's name, `Recovery completed`, what to check). Where that report
/// goes is the attached UI's answer, not this autocommand's, and the two
/// answers are not the same session:
///
/// - With `ext_messages` attached, nvim puts no message in the grid at all.
///   The report crosses as `msg_show`, becomes view's own overlay, and view
///   decides when it is over (`view_core::update::supervision`, which redraws
///   only where the reading says the recovery went well).
/// - Without it -- `[native] notifications = false` -- nvim keeps its message
///   area and writes the report into the grid. Measured on the pinned engine:
///   the report overflows the last row, `need_wait_return` is set, and the
///   main loop parks on `Press ENTER` the moment `VimEnter` returns. Every
///   *deferred* request is swallowed for as long as that prompt stands, view's
///   own swap probe among them, so the session comes up on a screen of nvim's
///   report with no account of the recovery anywhere and no engine answering.
///
/// So the `VimEnter` handler issues `:redraw` in exactly the second case,
/// which repaints the buffer over the report and clears the pending
/// hit-enter (`ex_redraw`'s own `need_wait_return = false`). Both terms are
/// load-bearing: without `ext_messages` in the test, a startup would repaint
/// over a report view had not decided about yet, and without the recovery
/// term it would clear a hit-enter prompt raised by the *user's* config on
/// every launch. `nvim_list_uis` is the predicate because it is nvim's own
/// (`ui_has(kUIMessages)` is true when any attached UI carries it).
///
/// A swap met mid-session gets no redraw: the window is closed by then, and a
/// hit-enter prompt there is ordinary nvim behavior that the user's next key
/// answers.
///
/// # The recovery window, and why the reading is taken inside it
///
/// `v:errmsg` holds the last error raised at any point in the session, so on
/// its own it cannot say whether a recovery went wrong -- and a session's
/// arguments cannot say it either, since the two ways a swap gets replayed
/// look nothing alike from `v:argv` (the prompt path carries no
/// [`RECOVERY_ARG`], and every first launch after a crash takes it). What
/// answers the question is the recovery itself, so these autocommands watch
/// it happen.
///
/// The window opens where the recovery is decided and closes at `VimEnter`,
/// with `v:errmsg` snapshotted as it opens. Every buffer event inside it
/// compares `v:errmsg` against that snapshot, so what is recorded in
/// `g:view_swap_error` is an error this recovery raised and never one that
/// was already standing. Measured on the pinned engine: a corrupt swap raises
/// its `E309` between the reads of a window opened this way, on both the
/// prompt path and the [`RECOVERY_ARG`] path, and a config that raises `E313`
/// on an ordinary launch opens no window at all.
///
/// Where that moment is differs by path, and only one of the two announces
/// itself. The prompt path opens on the `SwapExists` answer, which nvim
/// raises before it replays anything. A [`RECOVERY_ARG`] spawn raises no
/// event at all before the replay: measured on the pinned engine with an
/// event trace, the first autocommand of that startup is a `BufReadPre` that
/// already carries the recovery's own `E308`, so a window opened there
/// snapshots the error it exists to catch and compares it away. The last
/// moment that provably precedes the replay is this `--cmd` itself -- nvim
/// runs it before sourcing any config and before opening any file -- so a
/// spawn carrying [`RECOVERY_ARG`] opens its window here, on a `v:errmsg`
/// the same trace reads as empty.
///
/// The window is a span rather than one event because nvim reads the file
/// more than once while recovering it -- the recovery's own error lands on
/// the last of those reads, after a boundary drawn at any single read has
/// already closed.
///
/// A window opened there spans the config sourcing that follows, and that is
/// what `fault` bounds: it recognizes only the codes a recovery itself raises
/// (`E305`-`E312`, plus the `E295` a swap read fault raises under one),
/// never the `E300`-`E304` an ordinary session raises writing its own swap
/// file. A config that cannot open a swap file of its own raises `E303`
/// while the window is open, and it is not this recovery's to report.
///
/// `g:view_swap_read` is a separate mark, set by the first file read of a
/// startup rather than by the window, because the reading below needs the
/// two apart: a startup that opened a window and one that got as far as
/// reading a file are the same thing on the prompt path and different things
/// on a [`RECOVERY_ARG`] spawn, whose window is open before nvim has done
/// anything at all. Its `BufReadPre` autocommand is deleted once `VimEnter`
/// has run, so a file read later in the session runs none of view's.
///
/// A swap met mid-session opens nothing. `VimEnter` is the only close there
/// is and it cannot fire twice, so a window opened after it would stay open
/// for the rest of the session, recording every later error as a recovery's
/// and counting every modified buffer as recovered work. The prompt is still
/// answered -- an editor that parks on a dialog nobody can see is the hang
/// this guard exists to prevent -- and nvim's own recovery report is left
/// standing, since nothing asks for the redraw that takes it away.
///
/// `g:view_swap_recovered` counts the buffers that came back holding work the
/// file on disk does not have, read off `&modified` at the close of the
/// window. It counts recoveries that returned something, never prompts
/// answered: a swap nvim could not read answers its prompt exactly like one
/// it could, and counting the prompt is how a session ends up announcing work
/// that is gone. `g:view_swap_paths` names those same buffers, so a notice can
/// say which files came back.
///
/// # The reopen
///
/// A spawn built by [`EngineConfig::reopening`] carries [`REOPEN_ARM`] on the
/// end of this chunk, which makes the `VimEnter` close edit every file of the
/// argument list after the first before it closes the window, so each of
/// their recoveries is read inside it. nvim loads only the first file of its
/// argument list at startup, and a swap is recovered only for a buffer nvim
/// loads. The close is `nested` so those edits raise `SwapExists` and the
/// reads, and `:hide` keeps a recovered buffer loaded under a config that
/// turns `'hidden'` off. It rides this `--cmd` because nvim allows ten `-c`
/// arguments and a caller's own launch may already spend all of them.
const SWAP_RECOVERY_CMD: &str = "lua \
     local group = vim.api.nvim_create_augroup('view_swap_recovery', { clear = true }) \
     local window = false \
     local before = '' \
     local reopen, reopening = false, false \
     local function fault(err) \
     local code = tonumber(err:match('^E(%d+):') or '') \
     return code == 295 or (code ~= nil and code >= 305 and code <= 312) \
     end \
     local function open() \
     if window then return end \
     window = true \
     before = vim.v.errmsg \
     end \
     local function grid_messages() \
     for _, ui in ipairs(vim.api.nvim_list_uis()) do \
     if ui.ext_messages then return false end \
     end \
     return true \
     end \
     local function look() \
     if not window then return end \
     vim.g.view_swap_reported = 1 \
     local err = vim.v.errmsg \
     if err ~= before then \
     before = err \
     if fault(err) then \
     vim.g.view_swap_error = err \
     vim.g.view_swap_empty = (vim.api.nvim_buf_line_count(0) == 1 \
     and vim.api.nvim_buf_get_lines(0, 0, 1, false)[1] == '') and 1 or 0 \
     end \
     end \
     if vim.bo.modified and not vim.b.view_swap_counted then \
     vim.b.view_swap_counted = true \
     vim.g.view_swap_recovered = (vim.g.view_swap_recovered or 0) + 1 \
     local paths = vim.g.view_swap_paths or {} \
     table.insert(paths, vim.api.nvim_buf_get_name(0)) \
     vim.g.view_swap_paths = paths \
     end \
     end \
     if vim.tbl_contains(vim.v.argv, '-r') then open() end \
     vim.api.nvim_create_autocmd('SwapExists', { \
     group = group, \
     pattern = '*', \
     desc = 'Recover a swap file no live process still owns', \
     callback = function() \
     if vim.v.swapchoice ~= '' then return end \
     vim.v.swapchoice = 'r' \
     if vim.v.vim_did_enter == 0 or reopening then open() end \
     end, \
     }) \
     local mark = vim.api.nvim_create_autocmd('BufReadPre', { \
     group = group, \
     pattern = '*', \
     desc = 'Mark the startup that got as far as reading a file', \
     callback = function() \
     if vim.v.vim_did_enter == 0 then vim.g.view_swap_read = 1 end \
     end, \
     }) \
     vim.api.nvim_create_autocmd({ 'BufReadPost', 'BufWinEnter' }, { \
     group = group, \
     pattern = '*', \
     desc = 'Read what the recovery raised while it is still the recovery', \
     callback = look, \
     }) \
     vim.api.nvim_create_autocmd('VimEnter', { \
     group = group, \
     desc = 'Close the recovery window the startup has finished', \
     nested = true, \
     callback = function() \
     if reopen then \
     reopening = true \
     for i = 2, vim.fn.argc() do \
     pcall(vim.cmd, 'hide ' .. i .. 'argument') \
     end \
     reopening = false \
     end \
     local recovering = window \
     look() \
     window = false \
     pcall(vim.api.nvim_del_autocmd, mark) \
     if recovering and grid_messages() then vim.cmd('redraw') end \
     end, \
     })";

/// The single `--cmd` a late-attaching spawn adds
/// ([`EngineConfig::with_late_attach`]), and everything that has to be in
/// place before the user's `init.lua` is sourced.
///
/// `--headless` removes the barrier that used to guarantee that window:
/// startup no longer waits for `nvim_ui_attach`, so nothing sent over RPC
/// after the spawn is serviced until the config has finished sourcing --
/// measured against the pinned engine, a notify written in the very first
/// burst still ran with `v:vim_did_enter` at 1 and the config's own
/// `:colorscheme` already applied. A `--cmd` runs before any of it, which
/// is why the `VimEnter` hook, the `view_bridge` group and the
/// `vim.notify` reading all ride here rather than over the channel. The
/// `:View` command rides here too, so a `-c` argument and a config that
/// call it find it defined.
///
/// The channel is discovered rather than passed: an `--embed` child's
/// stdio channel exists by the time `--cmd` arguments run, and a spawn has
/// no reply to read a channel id out of yet.
///
/// The two chunks are loaded verbatim through `load` rather than pasted in,
/// so what runs here is byte for byte what
/// [`EngineHandle::register_bridge`](crate::nvim_api::EngineHandle::register_bridge)
/// and
/// [`EngineHandle::read_notify_sink`](crate::nvim_api::EngineHandle::read_notify_sink)
/// send over the channel for a caller that does not spawn this way.
///
/// `g:view` is set for a config that wants to branch on which editor is
/// driving it. Nothing in this workspace reads it; it is a user-facing
/// marker and is set before the config that would read it.
///
/// # The UI that is not there yet
///
/// A plugin decides what to claim while it is setting itself up, and what
/// it asks is `nvim_list_uis()`. On this spawn that list is empty for the
/// whole of startup, and every such plugin therefore decides against a
/// session it is being told does not exist: measured on the pinned engine
/// against the compat suite's cmdline-replacing scenario, the config
/// claims the cmdline, the message area and the popup menu through
/// `vim.ui_attach` and keeps routing them after view's own attach lands,
/// so a `vim.notify` view holds still ends up in that config's own
/// history. A plugin manager reads the same list to decide it is running
/// headless.
///
/// So the list answers for a UI, and the one it answers for is nvim's own
/// terminal UI: the real size, `ext_linegrid` alone, `rgb` as the attach
/// carries it. Startup then configures every plugin exactly as `nvim`
/// itself does -- a config's health check passes silently instead of
/// raising three errors into its own notifier, and nothing drags a
/// markdown float and its `FileType` chain into `init.lua`. What view
/// externalizes is settled afterwards, at the attach, by holding the
/// channels that draw each surface, because a plugin that configured for
/// a plain UI cannot be asked to re-decide when `ext_*` appears
/// mid-session.
///
/// The shim delegates the moment a real UI exists, which makes it correct
/// for the rest of the session rather than only until `VimEnter`, and it is
/// the Lua binding alone -- a vimscript `nvim_list_uis()` still answers for
/// what has attached.
///
/// Every key nvim's own `nvim_list_uis()` reports is spelled out, with the
/// value the terminal UI answers: the three externalizations view has no
/// vocabulary for (`ext_hlstate` and `ext_wildmenu` off, `ext_termcolors`
/// on), the tty flags true, and `term_name` read out of the child's own
/// `$TERM` rather than guessed here, because the child's environment is
/// what a plugin asking would have seen. A missing key is not the same
/// answer as a false one for a plugin that iterates the table or reads
/// `term_name` to decide what its terminal can draw.
///
/// `term_colors` is derived from that same `$TERM` (and `$COLORTERM`)
/// rather than from terminfo: nothing has opened a terminal on this side,
/// and 256-vs-8 is the whole of what a plugin branches on.
///
/// # The attach applied inside `VimEnter`
///
/// The hook answers with a `vim.wait`, and that wait is the difference
/// between one redraw of the settled screen and two. nvim stops draining
/// the channel the moment the reply it is blocked on arrives, so
/// everything written behind that reply -- and everything that arrived in
/// the same read as it -- sits parked on the channel's own queue:
/// measured on the pinned engine against the `user` fixture, the
/// `nvim_ui_attach` view writes while answering this hook is not applied
/// until the loop's first turn after startup, by which time nvim has
/// already drawn the whole screen once for the UI that was not there, and
/// the attach then asks for all of it again. The wait drains that queue
/// here instead, so the attach, the takeover behind it and the colorscheme
/// are in force before the startup does its own drawing, and the frame
/// that drawing produces is the one view paints.
///
/// What the wait costs is spent inside `VimEnter`, and some of it is not
/// view's own: the attach and the takeover run before the rest of startup
/// rather than after it, and the loop turns the wait gives nvim also run
/// whatever else is queued on it -- a callback a plugin armed with
/// `vim.schedule` or `vim.defer_fn` while `init.lua` was sourcing runs
/// here, ahead of every other plugin's `VimEnter`, rather than after
/// startup. `vim.wait` is the only sanctioned way to let nvim service a
/// channel from inside a callback, so that is the price of servicing it.
///
/// The condition reads the `nvim_list_uis` this chunk saved before
/// shimming it, because the shim answers for a UI that has not attached
/// yet and would end the wait on its first check. The 200 ms bound is for
/// the one case that has no attach coming -- a view that died between the
/// reply and the attach -- and it bounds a single startup, not something
/// anything waits on twice. That whole bound is spent inside `VimEnter`
/// when it is spent at all, so the rest of the user's startup waits it
/// out. A spawn that keeps the startup barrier
/// ([`EngineConfig::attaches_late`]) has attached before this hook runs at
/// all, and its wait returns on the first check.
///
/// # The parse the hook runs, before nvim draws
///
/// Where a treesitter highlighter is attached to the current buffer, the
/// callback parses its tree over the lines the window shows, in the hook
/// itself: `LanguageTree:parse(range)` with no callback runs to completion
/// rather than in the slices the asynchronous path schedules, and nvim's
/// own first screen update -- which comes when startup ends, ahead of
/// everything the loop has queued -- then finds a valid tree and draws the
/// file with its colours. Left to that update the parse starts inside it,
/// the highlighter's decoration provider taking its first slice there and
/// scheduling the rest, and the continuations queue behind every plugin
/// the config loads from `UIEnter`, so the colours arrive well after the
/// text they belong to and read as a second paint of a screen that had
/// already settled.
///
/// Running the parse rather than waiting the asynchronous one out, because
/// a wall-clock deadline is the wrong instrument for this race. Inside
/// `vim.wait` nvim services its deferred-event queue, its uv timers and
/// the channel, so the parse's own continuations are queued behind the
/// config's startup work and that work is what spends the deadline. What
/// the wait answers is whether the deadline passed rather than whether the
/// parse finished, because the predicate is only tested between callbacks
/// and a callback that overruns the deadline can be the one the parse
/// completes inside. And it bounds nothing: a callback longer than the
/// deadline runs to its end before the deadline is tested again, so a
/// plugin load queued ahead of the waiter is charged to startup in full.
///
/// The byte limit is on the buffer rather than on the range, because the
/// root region is the whole document whatever the window shows: parsing
/// any range of it parses all of it. A buffer big enough for that to cost
/// more than a frame keeps the asynchronous path, which is the case that
/// path exists for -- but the asynchronous path is not free: on a plugin
/// config it lands the colour behind whatever else `UIEnter` queues, so
/// the limit is not set where the inline parse first crosses a frame. It
/// is set where the inline parse stays well under the delay the
/// asynchronous path costs on a plugin config, priced per KiB by the
/// probe in the change that set it, for rust, lua and typescript alike on
/// the pinned engine with the community parsers installed -- and the
/// readings are in that change's body.
///
/// A grammar whose injection query carries combined injections gets a
/// smaller bound of its own, because that scan is the whole document
/// whatever range is asked (`languagetree.lua`'s `full_scan`) and is paid
/// on top of the root parse the bound above covers. A buffer over the
/// smaller bound keeps the asynchronous path -- the text goes out at once
/// and the colours arrive in slices, which is what bare nvim does with it.
///
/// Only the root's own flag decides that, so a grammar injecting a
/// combined child while carrying none itself -- elixir routing
/// `@moduledoc` into markdown, java its `javadoc` -- rides the byte bound
/// like every other grammar: reading the child names costs a query load
/// each on a path whose whole purpose is to finish inside a frame, and
/// that load raises outright on an injected language whose query files
/// ship without its parser, which is most of them on most machines.
///
/// The buffer and the range are read where this callback runs, which is
/// before every `VimEnter` autocommand the config registers: a dashboard,
/// a split or a session restore that changes the window afterwards is
/// drawn first with the range this parse was given, so the parse buys
/// colours for the lines the hook saw rather than for the ones that frame
/// shows.
///
/// Only where the spawn had no UI before `VimEnter`, which is view's own
/// shape: a spawn that had one (the stdin relay, `nvim -r` recovery, an
/// attach deadline that fired early) gets nvim's own `UIEnter` when
/// `VimEnter` returns, so the event scheduled below would be a second one
/// running every non-`once` handler again. The parse stays under that same
/// guard rather than in a startup shape nothing here has measured.
///
/// # The `UIEnter` this hook fires, and the one it leaves to nvim
///
/// nvim gives a UI applied inside a `vim.wait` no `UIEnter` at all: the
/// event it fires for a UI that attached during startup has already gone
/// by the time `VimEnter` runs, and the one it fires for a UI attaching
/// afterwards needs the loop. So the hook fires that event itself, and
/// only for an attach that landed while this callback was running. A spawn
/// that had attached before the hook ran (the stdin relay, `nvim -r`
/// recovery, an attach deadline that fired ahead of `VimEnter`) gets
/// nvim's own event once `VimEnter` returns, and firing a second one here
/// would run every non-`once` `UIEnter` autocommand twice. The reading
/// that tells the two apart is taken on the callback's first line rather
/// than after the request: nvim answers a request that arrives in its own
/// read while it is blocked here, so an attach can land inside the request
/// as well as inside the wait, and both are attaches nvim fires nothing
/// for.
///
/// `vim.schedule` rather than inline, which is where nvim would have put
/// it: on the loop's next turn, after every other `VimEnter` autocommand
/// has run. A handler registered from a plugin's own `VimEnter`, or from a
/// lazy `config` that runs there, is therefore registered before the event
/// arrives -- a notifier's documented lazy spec installs it at exactly
/// that event, and `view-engine/tests/notify_sink_takeover.rs` reads that
/// notifier back.
///
/// What the event cannot carry is `v:event.chan`: `nvim_exec_autocmds`
/// hands its `data` to the callback as `args.data`, and no API sets
/// `v:event`, so a config reading the channel where `:help UIEnter`
/// documents it reads nothing where nvim's own event gives it a number.
/// `data.chan` is the channel, and is what a config can read here.
///
/// The `stdout_tty` reading is masked for the length of that event,
/// because nvim's own OSC 52 plugin queries the terminal from `UIEnter`
/// whenever it finds a `stdout_tty` UI.
/// [`crate::nvim_api::EngineHandle::claim_stdout_tty`] travels in the same
/// read as the attach and is therefore in force by the time this event
/// fires, where nvim firing it itself would have fired it on a UI that had
/// not claimed the option yet -- and view answers no terminal query, so
/// the plugin's would sit unanswered. Scheduling the event moves it out of
/// `VimEnter` and onto the loop, which is where an unanswered query stops
/// being startup's problem, but it does not answer the query: the mask
/// stays, and what it costs is that a config deciding at this event
/// whether it is on a terminal decides from the masked reading. Anything
/// asking after the event, `SafeState` included, reads the real one.
/// The byte size up to which the startup hook parses a buffer inline
/// before nvim's first draw. The root parse is the whole document however
/// few lines are visible, and the asynchronous path this bound refuses is
/// not a frame later but behind whatever a plugin config queues at
/// `UIEnter`, so the bound sits where the inline parse stays well under
/// that delay on the pinned engine with the community parsers installed.
pub const SYNC_PARSE_BYTES: usize = 256 * 1024;

/// The tighter bound for a root grammar whose injection query is combined:
/// that scan covers the whole document whatever range is asked, so the
/// cost rides on the file and fits a frame only over a shorter one.
pub const COMBINED_PARSE_BYTES: usize = 16 * 1024;

fn late_attach_cmd(width: u16, height: u16) -> String {
    let vocabulary: Vec<String> = crate::nvim_api::UI_EXT_OPTIONS_MULTIGRID
        .iter()
        .map(|name| format!("'{name}'"))
        .collect();
    let vocabulary = vocabulary.join(", ");
    let bridge = crate::nvim_api::REGISTER_BRIDGE_CHUNK;
    let throttle = crate::nvim_api::FLOAT_SCAN_THROTTLE_MS;
    let notify_sink = crate::nvim_api::NOTIFY_SINK_CHUNK;
    let window_status = crate::nvim_api::REGISTER_WINDOW_STATUS_CHUNK;
    let buffers = crate::nvim_api::REGISTER_BUFFERS_CHUNK;
    let command_chunk = crate::nvim_api::REGISTER_COMMAND_CHUNK;
    let command_entries = crate::nvim_api::command_entries_lua();
    let command = view_core::native::mappings::COMMAND;
    let sync_parse_bytes = SYNC_PARSE_BYTES;
    let combined_parse_bytes = COMBINED_PARSE_BYTES;
    format!(
        "lua vim.o.columns = {width} vim.o.lines = {height}\n\
         vim.g.view = 1\n\
         local sync_parse_bytes = {sync_parse_bytes}\n\
         local combined_parse_bytes = {combined_parse_bytes}\n\
         local channel\n\
         for _, chan in ipairs(vim.api.nvim_list_chans()) do\n\
         if chan.stream == 'stdio' then channel = chan.id end\n\
         end\n\
         local term = vim.env.TERM or ''\n\
         local pending = {{\n\
         chan = channel,\n\
         width = {width},\n\
         height = {height},\n\
         rgb = true,\n\
         override = false,\n\
         stdin_tty = true,\n\
         stdout_tty = true,\n\
         term_name = term,\n\
         term_background = '',\n\
         term_colors = (term:find('256', 1, true) or\n\
         vim.env.COLORTERM) and 256 or 8,\n\
         ext_hlstate = false,\n\
         ext_wildmenu = false,\n\
         ext_termcolors = true,\n\
         }}\n\
         for _, ext in ipairs({{ {vocabulary} }}) do pending[ext] = false end\n\
         pending.ext_linegrid = true\n\
         local attached = vim.api.nvim_list_uis\n\
         local quiet_tty = false\n\
         vim.api.nvim_list_uis = function()\n\
         local uis = attached()\n\
         if #uis > 0 then\n\
         if quiet_tty then\n\
         for _, ui in ipairs(uis) do ui.stdout_tty = false end\n\
         end\n\
         return uis\n\
         end\n\
         return {{ pending }}\n\
         end\n\
         vim.api.nvim_create_autocmd('VimEnter', {{\n\
         once = true,\n\
         callback = function()\n\
         local had_ui = #attached() > 0\n\
         vim.rpcrequest(channel, 'view_vim_enter', vim.g.mapleader)\n\
         vim.wait(200, function() return #attached() > 0 end, 1)\n\
         if not had_ui and #attached() > 0 then\n\
         -- in the hook rather than on the loop: nvim's own first screen\n\
         -- update draws this buffer when startup ends, before the loop\n\
         -- drains anything scheduled here. Under its own pcall, as the\n\
         -- dispatch below is: a raise costs the colours, never the event\n\
         pcall(function()\n\
         local buf = vim.api.nvim_get_current_buf()\n\
         -- the buffer flag first: the highlighter sets it when it\n\
         -- attaches, so a startup with no highlighter never loads the\n\
         -- module to ask, and one that has it takes a memo hit\n\
         local h = vim.b[buf].ts_highlight\n\
         and require('vim.treesitter.highlighter').active[buf]\n\
         local bytes = vim.api.nvim_buf_get_offset(buf,\n\
         vim.api.nvim_buf_line_count(buf))\n\
         if h and bytes <= sync_parse_bytes then\n\
         -- the bytes first: every buffer under the smaller bound is\n\
         -- parsed inline whatever it injects\n\
         if bytes > combined_parse_bytes then\n\
         -- the public field, and the root's own query alone: the\n\
         -- highlighter fetched that query to start at all, so this is a\n\
         -- memo hit, and the root's parser is loaded by construction so\n\
         -- the compile behind it cannot raise. A renamed private field\n\
         -- would read nil and run the parse this bound is here to hold\n\
         local q = vim.treesitter.query.get(h.tree:lang(), 'injections')\n\
         if q and q.has_combined_injections then return end\n\
         end\n\
         -- the range the highlighter's own on_start asks for, 0-based:\n\
         -- no callback, so it runs to completion here\n\
         h.tree:parse({{ vim.fn.line('w0') - 1, vim.fn.line('w$') + 1 }})\n\
         end\n\
         end)\n\
         vim.schedule(function()\n\
         quiet_tty = true\n\
         pcall(vim.api.nvim_exec_autocmds, 'UIEnter',\n\
         {{ data = {{ chan = channel }} }})\n\
         quiet_tty = false\n\
         end)\n\
         end\n\
         end,\n\
         }})\n\
         assert(load([==[\n\
         {bridge}\n\
         ]==]))(channel, {throttle})\n\
         assert(load([==[\n\
         {notify_sink}\n\
         ]==]))(channel)\n\
         assert(load([==[\n\
         {window_status}\n\
         ]==]))(channel)\n\
         assert(load([==[\n\
         {buffers}\n\
         ]==]))(channel)\n\
         assert(load([==[\n\
         {command_chunk}\n\
         ]==]))(channel, {command_entries}, '{command}')"
    )
}

/// Everything a started engine can say about a swap recovery it performed,
/// as one vimscript expression answering
/// `[recovered, reported, failure, empty, paths, swap_off, entered]`.
///
/// `paths` names the `recovered` buffers by their full paths, and `swap_off`
/// reads `'swapfile'` off, so a restart can say which unsaved buffers came
/// back and why the others did not. `entered` marks the final reading, taken
/// after `VimEnter`.
///
/// Almost every field is a read of what [`SWAP_RECOVERY_CMD`]'s autocommands
/// recorded while the recovery was happening, rather than a reconstruction
/// afterwards from session-wide state. `recovered` is the buffers that came
/// back holding work the file on disk does not have, `reported` says nvim
/// replayed a swap at all -- and therefore wrote the multi-line report that
/// sits over the buffer until something redraws it, which is view's own call
/// wherever `ext_messages` routes that report to view rather than to the grid
/// (see [`SWAP_RECOVERY_CMD`]) -- and `failure` is the
/// error the recovery raised, or empty.
///
/// Asked twice per connection, and the two readings answer different halves.
///
/// The recovery is not final until that connection's own `VimEnter`: nvim
/// opens the files it was given -- and answers their swap prompts -- after
/// config sourcing. So every field but the park below is gated on
/// `v:vim_did_enter` and reads as "nothing yet" before it, which is what
/// makes the earlier of the two readings harmless: a reading taken halfway
/// through a recovery would otherwise announce a success the error arriving
/// one read later contradicts.
///
/// # The one startup that never finishes
///
/// The earlier reading exists because `VimEnter` is not guaranteed to arrive
/// at all. A startup that could not open the swap it was sent to read parks
/// nvim at its own "press any key" prompt, and measured on the pinned engine
/// **no autocommand runs at all** on that path -- not `BufReadPre`, not
/// `VimEnter`, not a timer callback. There is no window to open, so there is
/// nothing for the window to have recorded, and a chain hung only off the
/// recording would go silent on the case that most needs a voice: the buffer
/// is empty where the user's file should be, and writing it truncates the
/// file on disk. Asking as soon as the connection is attached reaches it,
/// since nvim answers RPC while it waits at that prompt.
///
/// That park is the one place this reads `v:errmsg` directly, under three
/// conditions -- no file read ever started (`g:view_swap_read` unset), the
/// startup never finished, and the spawn asked for a recovery by carrying
/// [`RECOVERY_ARG`] -- and a fourth that does the discriminating: what the
/// error says.
///
/// The three conditions alone do not settle whose error it is. A config that
/// parks a [`RECOVERY_ARG`] startup meets every one of them while the
/// recovery has not begun, so an error it raised reads exactly like one the
/// recovery raised.
///
/// Most of the family is separated by the code. Measured against the pinned
/// engine, a `-r` startup parks on `E305` with no swap file to read, on
/// `E307` over a file that is not a swap, and on `E295` over one truncated
/// inside its blocks, and the codes `E305`-`E312` are raised by nothing but a
/// recovery. `E293`/`E294`/`E296`-`E298` are the seek and write faults of the
/// swap traffic every session has, `E313`/`E314` are `:preserve` refusing,
/// which auto-save plugins raise on a timer, and `E315` upwards are internal
/// `ml_get` faults. Enumerated out of the pinned engine, not assumed from the
/// prefix.
///
/// `E300`-`E304` are the exception, and the code cannot settle them.
/// Creating a swap file is something every session does *and* something a
/// recovery does for the buffer it recovers into, so `E303: Unable to open
/// swap file for "…", recovery impossible` is raised on both sides.
/// Measured, same engine, both parked before `VimEnter` with an intact swap
/// on disk: a config that opens a file of its own while `'directory'` is
/// unwritable raises it for *that* file, and a recovery whose `'directory'`
/// refuses a new swap (an immutable or read-only directory, a full or
/// quota-bound filesystem) raises it for the file it was told to recover,
/// having recovered nothing -- the buffer is empty where the user's file
/// should be, and nvim never paints the error, so a reading that dropped it
/// left no account of the loss anywhere.
///
/// What separates those two is the file the message names, which is why
/// `E300`-`E304` are admitted only when the message names a file and that
/// file is one this spawn was told to recover. `argv()` is that list and it
/// is populated before the config runs; both sides go through
/// `fnamemodify(':p')` because either can be relative -- measured, a `-r`
/// spawn given a relative path raises the error quoting that same relative
/// path.
///
/// The naming test therefore refuses `E300`, `E301`, `E302` and `E304`
/// outright: `E303` is the only one of the five whose message quotes a path
/// at all, and the others are read as naming nothing rather than as naming
/// the recovery target. The emptiness of the match has to be tested on its
/// own, because `fnamemodify('', ':p')` answers with the working directory
/// rather than with the empty string -- without that conjunct the four
/// path-less codes degenerate into "is the working directory one of
/// `argv()`'s entries", which any directory operand resolving to it
/// satisfies, and a directory operand is an ordinary way to start the editor.
///
/// An ordinary launch says nothing about this: it is excluded by the
/// [`RECOVERY_ARG`] term long before the code is looked at, so measuring
/// `E303` on one establishes nothing about whether a recovery raises it too.
///
/// # What `empty` is for
///
/// A failure is not one shape. `E305` leaves the buffer empty where the
/// file's contents should be, which is the destructive case and worth saying
/// out loud; an `E309` mid-recovery leaves the disk contents in place, and a
/// notice claiming an empty buffer there would be telling the user their
/// intact text is gone. So emptiness is read, at the same moment the error is
/// recorded, and the wording follows the reading.
///
/// A session with no swap file to recover is not exotic -- `set noswapfile`
/// in the user's own config, an unwritable `'directory'`, or a `-n` reaching
/// the engine's arguments all reach a restart with nothing to replay -- and
/// supervision restarts the first few deaths unattended, so the user never
/// opts into it.
///
/// Public because the readings are not all consumed in this crate: what a
/// recovered session says to its user is decided in `view-core` off the
/// values this produces, and a second hand-written copy of the expression
/// would be free to drift from the autocommands that feed it.
pub const SWAP_RECOVERY_PROBE: &str = "[\
     v:vim_did_enter ? get(g:, 'view_swap_recovered', 0) : 0, \
     v:vim_did_enter && get(g:, 'view_swap_reported', 0), \
     v:vim_did_enter ? get(g:, 'view_swap_error', '') : \
     (get(g:, 'view_swap_read', 0) == 0 && index(v:argv, '-r') >= 0 && \
     (v:errmsg =~# '^E\\(295\\|30[5-9]\\|31[0-2]\\):' || \
     (v:errmsg =~# '^E30[0-4]:' && \
     matchstr(v:errmsg, '\"\\zs[^\"]*\\ze\"') != '' && \
     index(map(argv(), 'fnamemodify(v:val, \":p\")'), \
     fnamemodify(matchstr(v:errmsg, '\"\\zs[^\"]*\\ze\"'), ':p')) >= 0)) \
     ? v:errmsg : ''), \
     get(g:, 'view_swap_empty', line('$') == 1 && getline(1) == ''), \
     v:vim_did_enter ? get(g:, 'view_swap_paths', []) : [], \
     v:vim_did_enter && !&swapfile, \
     v:vim_did_enter]";

/// nvim's own crash-recovery flag, which view recognises on a caller's
/// argument list and never adds to one.
///
/// The flag reads the swap file on the machine nvim runs on, and the machine
/// that decides whether to pass it is this one -- the same host for a local
/// engine and the wrong host for a remote one, which cannot stat the far
/// side's disk and would be passing the flag on a guess. What the flag does
/// on a guess that is wrong is end the replacement: `create_windows` runs
/// the recovery, leaves through `getout(1)` because it produced no buffer,
/// and parks in `wait_return` on the `E305` it raised, so a child with a UI
/// attached looks alive until the user's first keystroke answers the prompt
/// and takes the session out with exit code 1.
///
/// [`SWAP_RECOVERY_CMD`] answers the same question where the disk is, on
/// both kinds of spawn, and needs no guess to do it -- so view passes no
/// recovery flag at all and lets nvim's own swap lookup find what is there.
/// Measured on the pinned engine, hermetic home, one operand holding an
/// unsaved edit a killed session left in its swap file:
///
/// | spawn | swap present | swap gone |
/// | --- | --- | --- |
/// | `--cmd <this> -r <file>` | exit 0, recovered text, `view_swap_recovered = 1` | exit 1, `E305`, nothing ran |
/// | `--cmd <this> <file>` | exit 0, recovered text, `view_swap_recovered = 1` | exit 0, the file as it is on disk |
///
/// The recovered buffer, nvim's own multi-line recovery report and all four
/// readings [`SWAP_RECOVERY_PROBE`] takes are identical across the top row;
/// the bottom row is the whole difference, and it is the one a restart under
/// `swapfile = false` takes on every operand.
///
/// It stays named here because a caller's own argument list may still carry
/// it -- view forwards what the user typed -- and a spawn that does changes
/// shape ([`EngineConfig::attaches_late`]).
const RECOVERY_ARG: &str = "-r";

/// Appended to [`SWAP_RECOVERY_CMD`] for [`EngineConfig::reopening`], where
/// it sets that chunk's own `reopen` flag.
const REOPEN_ARM: &str = " reopen = true";

/// The `--cmd` every spawn carries: [`SWAP_RECOVERY_CMD`], armed with
/// [`REOPEN_ARM`] when the spawn reopens a session's files.
fn swap_recovery_cmd(cfg: &EngineConfig) -> std::borrow::Cow<'static, str> {
    if cfg.reopen {
        format!("{SWAP_RECOVERY_CMD}{REOPEN_ARM}").into()
    } else {
        SWAP_RECOVERY_CMD.into()
    }
}

/// Builds the command `cfg` describes: the local `nvim --embed` child, or
/// the `ssh` client that starts that same child on a remote host when
/// [`EngineConfig::with_remote`] armed one. A local child listens on
/// `socket`, if any; `place` false starts a remote one without the far
/// side's socket script, on its own default address.
///
/// The stdio shape is one shape for both, set here rather than in either
/// branch: two pipes and a discarded stderr, which is what the RPC channel
/// needs. [`Engine::spawn`] pipes the stderr as well, to read a refused
/// address off it. An `ssh` client's own standard input and output
/// are the remote command's, so the branch that wraps one hands back a
/// child indistinguishable from a local `nvim` to everything downstream.
///
/// # The one `--cmd` this spends
///
/// [`SWAP_RECOVERY_CMD`] rides every spawn as a `--cmd`, and nvim caps how
/// many of those it accepts. Measured against the pinned engine (v0.12.4):
/// `--cmd` and `-c`/`+cmd` are budgeted separately at ten each, so a config
/// whose [`EngineConfig::extra_args`] carry ten `-c` arguments is unaffected
/// and one carrying ten `--cmd` arguments is one over. Going over is a hard
/// startup failure, never a dropped argument: nvim prints `Too many
/// "+command", "-c command" or "--cmd command" arguments` and exits 1 before
/// the RPC channel exists, which a caller sees as a handshake that never
/// happens. Nine `--cmd` arguments are what a config may still spend.
///
/// # Errors
///
/// Only the remote branch can fail, and only over a token it cannot forward
/// without altering it (see [`remote::token_bytes`]). The local branch is
/// infallible: `Command` carries an `OsStr` to the child verbatim.
fn build_command(
    cfg: &EngineConfig,
    socket: Option<&socket::SocketDir>,
    place: bool,
) -> Result<Command, EngineError> {
    let mut command = match &cfg.remote {
        None => local_command(cfg, socket),
        Some(remote) => remote_command(remote, cfg, place)?,
    };
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    if let Some(relay) = &cfg.stdin_relay {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        // copied out to a plain integer so the pre_exec closure below (which
        // must be `'static`) does not have to borrow `cfg`, which does not
        // outlive this function
        let source = relay.as_raw_fd();
        // SAFETY: `relay_stdin_fd` only calls `dup2` and `mem::forget`, both
        // async-signal-safe, and touches no heap allocator or lock -- the
        // constraint `pre_exec` imposes on code running between `fork` and
        // `exec` in the child. See its own doc comment for why the
        // `mem::forget` is required, not incidental.
        #[allow(unsafe_code)]
        unsafe {
            command.pre_exec(move || relay_stdin_fd(source));
        }
    }
    Ok(command)
}

/// Refuses a remote config whose other settings describe a spawn that
/// cannot happen, before anything is prepared and before any process runs.
///
/// Every case here is one that is otherwise accepted and silently
/// ineffective, and a remote editor that quietly lost a setting looks
/// exactly like one that kept it.
///
/// A stdin relay is a duplicate of this caller's own descriptor, handed to
/// the child at a fixed fd number. A client's own standard input is already
/// the remote command's, and `--embed` has claimed that for the RPC
/// channel, so there is no second descriptor at the far end for the relay
/// to arrive on: the fd would reach the local client and die there while
/// the remote editor was told to read its startup content from a
/// descriptor belonging to whatever opened it on that host.
///
/// A destination beginning with a dash is read by a client as one of its
/// own options rather than as a host, which turns a target into local
/// option injection (`-o ProxyCommand=...` runs a command on this
/// machine). OpenSSH refuses such a destination itself, but that refusal
/// belongs to whichever client [`RemoteSpec::ssh_bin`] names, and this one
/// does not.
fn refuse_incoherent_remote(cfg: &EngineConfig) -> Result<(), EngineError> {
    let Some(remote) = &cfg.remote else {
        return Ok(());
    };
    let refuse = |reason: &str| Err(EngineError::Io(std::io::Error::other(reason.to_string())));
    if cfg.stdin_relay_requested() {
        return refuse(
            "a stdin relay hands the child a descriptor of this host's own, \
             which a remote spawn has no way to deliver: the ssh client's \
             standard input is already the RPC channel. Relay stdin to a \
             local engine, or open the remote one without it",
        );
    }
    if remote.target.is_empty() {
        return refuse("a remote spawn needs a destination, and this one is empty");
    }
    if remote.target.starts_with('-') {
        return refuse(
            "a remote destination beginning with a dash is read by the ssh \
             client as one of its own options, not as a host, so it would \
             configure the connection instead of naming its far end",
        );
    }
    Ok(())
}

/// The local half of [`build_command`]: `nvim --embed` run on this host,
/// with [`EngineConfig::env_plan`] applied entry by entry so the environment
/// the child gets is the plan a caller can inspect, never a second
/// derivation of it.
fn local_command(cfg: &EngineConfig, socket: Option<&socket::SocketDir>) -> Command {
    let mut command = Command::new(&cfg.nvim_bin);
    // ahead of `extra_args`, which is where a caller's file arguments live:
    // nvim runs `--cmd` commands before it opens any of them, and an
    // autocommand registered after the file it is meant to guard is already
    // open guards nothing
    command
        .arg("--embed")
        .arg("--cmd")
        .arg(swap_recovery_cmd(cfg).as_ref());
    if let Some((width, height)) = cfg.late_attach {
        if cfg.attaches_late() {
            command.arg("--headless");
        }
        command.arg("--cmd").arg(late_attach_cmd(width, height));
    }
    if let Some(socket) = socket {
        command.arg("--listen").arg(socket.socket());
    }
    command.args(&cfg.extra_args);
    for (name, value) in cfg.env_plan() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    command
}

/// The remote half of [`build_command`]: the system `ssh` client, carrying
/// its own connection options and then the one string the far side's shell
/// re-parses into the same `nvim --embed` invocation the local half runs
/// directly.
///
/// The environment plan is deliberately *not* applied to this `Command`.
/// `Command::env` would set it on the local `ssh` process, which is not the
/// process the plan describes and does not forward it: an override landing
/// there is at best inert and at worst a redirection of the client's own
/// key and configuration lookup (`HOME`, `PATH`). It rides the remote
/// command line instead (see [`remote_command_line`]).
///
/// The connection half comes from [`RemoteSpec::connection_args`], which
/// documents `BatchMode=yes` and `-T` and is the one place either is
/// spelled: a diagnostic connection opened after this one fails has to
/// carry the same options to be describing the same connection at all.
fn remote_command(
    remote: &RemoteSpec,
    cfg: &EngineConfig,
    place: bool,
) -> Result<Command, EngineError> {
    let mut command = Command::new(&remote.ssh_bin);
    command.args(remote.connection_args());
    // the destination ends the client's own arguments; the single command
    // string the far side's shell re-parses follows it
    command.arg(remote_command_line(remote, cfg, place)?);
    Ok(command)
}

/// Duplicates `source` onto the child's fd
/// [`crate::nvim_api::STDIN_RELAY_CHILD_FD`], for a caller's own real stdin
/// to reach nvim over a descriptor `--embed`'s RPC channel does not already
/// claim (child fd 0 is the RPC write end nvim reads its own commands from;
/// see `:help ui-startup-stdin`).
///
/// Runs inside [`std::process::Command::pre_exec`], after `fork` and
/// before `exec`, where only async-signal-safe calls are sound:
/// `rustix::io::dup2`/`fcntl_setfd` are, wrapping the raw `dup2(2)`/
/// `fcntl(2)` syscalls directly. `OwnedFd::from_raw_fd` performs no syscall
/// of its own -- it only wraps an integer -- so wrapping the fixed
/// descriptor number here is exactly as safe as anywhere else; what makes
/// it a real, open descriptor is the `dup2` call itself. The `mem::forget`
/// right after is required, not optional: without it, this function's
/// return drops `target`, which closes the very descriptor `dup2` just
/// installed, before `exec` ever replaces the process image and gets a
/// chance to use it.
///
/// `source == STDIN_RELAY_CHILD_FD` is a real, reachable case, not a
/// theoretical one: `std`'s own `AsFd::try_clone_to_owned` (what
/// `main::maybe_relay_stdin` calls on the process's own stdin) allocates at
/// the lowest free descriptor via `F_DUPFD_CLOEXEC`, and with only stdio
/// open at the point `engine_config` runs -- before `Term::init`, before
/// any pipe exists -- that lowest free descriptor already IS fd 3. A
/// `dup2`/`dup3` of a descriptor onto itself is platform-inconsistent
/// (`dup2` is a documented no-op that leaves `FD_CLOEXEC` set, so `exec`
/// closes it anyway; `dup3` rejects equal descriptors with `EINVAL`
/// outright), so this case is handled separately: the descriptor is
/// already the right one, and only its close-on-exec flag needs clearing.
#[cfg(unix)]
fn relay_stdin_fd(source: std::os::fd::RawFd) -> std::io::Result<()> {
    use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd};
    // SAFETY: `source` is a raw copy of the fd `EngineConfig::stdin_relay`
    // owns; that `EngineConfig` (and therefore the fd) outlives the whole
    // `Command::spawn()` call this closure runs inside of, in
    // `Engine::spawn`.
    #[allow(unsafe_code)]
    let source_fd = unsafe { BorrowedFd::borrow_raw(source) };
    if source == crate::nvim_api::STDIN_RELAY_CHILD_FD {
        rustix::io::fcntl_setfd(source_fd, rustix::io::FdFlags::empty())?;
        return Ok(());
    }
    // SAFETY: see this function's own doc comment.
    #[allow(unsafe_code)]
    let mut target = unsafe { OwnedFd::from_raw_fd(crate::nvim_api::STDIN_RELAY_CHILD_FD) };
    rustix::io::dup2(source_fd, &mut target)?;
    std::mem::forget(target);
    Ok(())
}

/// Spawns the engine child and takes ownership of the `Command` for the
/// length of that call.
///
/// By value rather than by reference because the `Command` must be dropped
/// once the child exists: it holds any handle it was configured with until
/// then, so on Windows this is what closes the parent's copy of the child's
/// stdin read end -- without it a child that died during the handshake could
/// not break its own stdin pipe, and detection would rest on the stdout EOF
/// and the handshake timeout alone. Unix closes the child-side ends in the
/// parent as part of the spawn, so there it costs nothing and reads the
/// same.
///
/// Through [`view_proc::spawn_tied_with`] so the child does not outlive an
/// engine's owner that was killed outright, and so the `ETXTBSY` retry
/// happens on the same thread the fork does -- the parent-death signal names
/// a thread, and a retry that moved between threads would arm one and fork
/// from another.
fn spawn_engine_child(command: Command) -> std::io::Result<Child> {
    view_proc::spawn_tied_with(command, |command| spawn_past_busy_text(command, || {}))
}

/// Spawns `command`, waiting out a program another process is still
/// writing.
///
/// `ETXTBSY` says nothing about the program: it says some other process
/// holds a write descriptor on that file across its own `fork`, and the
/// kernel refuses the exec until every such descriptor is closed. The window
/// belongs to that process's startup, not to anything the caller did wrong,
/// and it closes on its own -- so failing the spawn reports a permanent
/// error for a program that runs perfectly a millisecond later. The two
/// places this actually bites are an editor started moments after an
/// installer wrote its binary, and a test suite whose parallel threads
/// write executables while their siblings fork.
///
/// Bounded rather than patient: a file genuinely held open for writing must
/// still surface as an error, and no caller may be held on a spawn that
/// never returns.
///
/// This is only the half of the race that `ETXTBSY` reports. macOS does not
/// refuse the exec at all -- it kills the image afterwards -- so on that
/// platform the same writer arrives at the handshake instead, and
/// [`killed_at_spawn`] is what retries it.
///
/// `refused` runs after each refusal, before its backoff. Production passes
/// `|| {}`, which monomorphises away; the retry test releases its writer
/// from here, so the release is ordered by the refusal itself rather than
/// raced against the backoff by a sleeping thread.
fn spawn_past_busy_text(
    command: &mut Command,
    mut refused: impl FnMut(),
) -> std::io::Result<Child> {
    for attempt in 1..BUSY_TEXT_ATTEMPTS {
        match command.spawn() {
            Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                refused();
                std::thread::sleep(BUSY_TEXT_BACKOFF * attempt);
            }
            outcome => return outcome,
        }
    }
    command.spawn()
}

/// How many spawns the installer race is given before its failure is
/// reported as the program's own. Shared by both halves of the race,
/// because it is one window: the exec Linux refuses and the image macOS
/// kills are the same writer holding the same descriptor.
pub const BUSY_TEXT_ATTEMPTS: u32 = 6;
/// The growth of the wait between the spawns [`BUSY_TEXT_ATTEMPTS`] counts.
pub const BUSY_TEXT_BACKOFF: Duration = Duration::from_millis(10);

/// How long after an exec a death is still the kernel's own doing rather
/// than something that happened to a running editor. Measured on macOS
/// 26.2/arm64: a binary this host has already run, re-exec'd while a writer
/// holds it, is `SIGKILL`ed a fraction of a millisecond after the spawn
/// returns, and one written
/// under a live process dies as promptly. Bounded rather than open-ended so
/// a child `SIGKILL`ed late (an out-of-memory kill during a slow handshake,
/// a session torn down by hand) is reported, not respawned six times.
/// Read on Unix alone, with the reader it bounds: no other platform lets an
/// exec of a file open for writing through, so the whole race is gated away
/// there.
pub const KILLED_AT_SPAWN_WINDOW: Duration = Duration::from_millis(500);

/// How long a spawn inside [`KILLED_AT_SPAWN_WINDOW`] whose handshake
/// failed is waited on to report its death.
pub const KILLED_AT_SPAWN_REAP_GRACE: Duration = Duration::from_millis(100);

/// Whether `child` is a spawn the installer race killed: exec succeeded and
/// the kernel killed the image before it could answer the handshake.
///
/// macOS is where this happens. An open write descriptor never makes
/// `execve` fail there, so the retry `spawn_past_busy_text` performs
/// against Linux's `ETXTBSY` has nothing to catch; what the kernel does
/// instead is let the exec through and then kill the image whose text the
/// writer invalidated, and the race reaches the handshake as a connection
/// that closed before it opened. Measured on macOS 26.2/arm64 against a
/// copy of the real editor: an `nvim` the host had already run, spawned
/// while an installer holds it, dies `SIGKILL` every time; released a
/// moment later, the second attempt handshakes.
///
/// Bounded, never a plain `wait`: a child that is merely slow to answer
/// must stay the handshake's problem, and this is asked on the thread the
/// spawn is blocking. The grace is not zero because the death is read
/// through two kernel facts that land in that order -- the pipe EOF the
/// handshake failed on, then the status a `waitpid` can see -- so a single
/// poll answers "still running" for a child that is already gone, and did
/// so reproducibly under a loaded test suite.
#[cfg(unix)]
fn killed_at_spawn(child: &mut Child, spawned_at: Instant) -> bool {
    use std::os::unix::process::ExitStatusExt as _;
    // the raw number, not a libc constant: view-engine has no libc dependency
    const SIGKILL: i32 = 9;
    spawned_at.elapsed() < KILLED_AT_SPAWN_WINDOW
        && matches!(
            wait_for_exit(child, KILLED_AT_SPAWN_REAP_GRACE),
            Ok(Some(status)) if status.signal() == Some(SIGKILL)
        )
}

/// Non-Unix: there is no signal to read, and no platform here allows an
/// exec of a file that is open for writing in the first place.
#[cfg(not(unix))]
fn killed_at_spawn(_child: &mut Child, _spawned_at: Instant) -> bool {
    false
}

/// Polls `child` until it has exited or `timeout` elapses; `None` means it
/// was still running when the budget ran out.
///
/// A poll rather than a blocking `wait`: every caller is bounded, because
/// none of them may hold the loop thread on a child that has decided not to
/// leave, and std has no bounded wait. The poll starts at 1 ms and backs off
/// to 10 ms, because an editor that has closed its connection exits about a
/// millisecond later and every quit waits here.
fn wait_for_exit(child: &mut Child, timeout: Duration) -> std::io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(status) = view_proc::try_wait(child)? {
            return Ok(Some(status));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        std::thread::sleep(pause.min(deadline - now));
        pause = (pause * 2).min(Duration::from_millis(10));
    }
}

/// Sends `qa!` as a fire-and-forget notification, polls `try_wait` until
/// the child exits or `shutdown_timeout` elapses, then force-kills and
/// reaps it. Shared by [`Engine::shutdown`] and `Engine`'s `Drop` impl so
/// the two sequences can never drift apart.
///
/// Reports which branch it took in the returned [`ShutdownOutcome`],
/// tagged at the branch itself: that is the only place the two are
/// distinguishable, since by the time a status is in hand the kill and the
/// child's own exit have already merged into one value.
///
/// The `notify` call is best-effort: if the writer thread is already gone
/// (connection already closed, e.g. nvim crashed or the peer wrote garbage
/// mid-session), sending `qa!` fails and this falls straight through to the
/// poll loop, which sees the child has already exited on the very first
/// `try_wait`.
fn graceful_kill(
    handle: &EngineHandle,
    child: &mut Child,
    shutdown_timeout: Duration,
) -> std::io::Result<ShutdownOutcome> {
    let _ = handle.notify("nvim_command", vec![Value::from("qa!")]);
    if let Some(status) = wait_for_exit(child, shutdown_timeout)? {
        return Ok(ShutdownOutcome {
            path: ShutdownPath::Graceful,
            status,
        });
    }
    crate::diagnose(|| "shutdown forced: the child outlasted the timeout".to_string());
    child.kill()?;
    Ok(ShutdownOutcome {
        path: ShutdownPath::Forced,
        status: view_proc::wait(child)?,
    })
}

/// Maps a child's raw `ExitStatus` to [`ExitInfo`]: a normal exit passes its
/// code through unchanged; a signal death (no exit code at all on Unix) maps
/// to `128 + signal`, the conventional mapping shells already use (`$?`
/// after a `SIGKILL`ed process is 137), so `update()`'s `Effect::Quit` exit
/// code matches what a caller's shell would report for the same death.
#[cfg(unix)]
fn exit_info_from_status(status: ExitStatus) -> ExitInfo {
    use std::os::unix::process::ExitStatusExt;
    match status.code() {
        Some(code) => ExitInfo {
            code: Some(code),
            by_signal: false,
        },
        None => ExitInfo {
            code: status.signal().map(|sig| 128 + sig),
            by_signal: true,
        },
    }
}

/// Non-Unix fallback: there is no signal concept to map, so a missing exit
/// code becomes `None` (unreadable) rather than the misleading default of
/// success.
#[cfg(not(unix))]
fn exit_info_from_status(status: ExitStatus) -> ExitInfo {
    ExitInfo {
        code: status.code(),
        by_signal: false,
    }
}

fn decode_api_info(v: Value) -> Result<ApiInfo, EngineError> {
    let bad = || EngineError::Remote(Value::from("unexpected api_info shape"));
    let Value::Array(parts) = v else {
        return Err(bad());
    };
    let channel_id = parts.first().and_then(Value::as_u64).ok_or_else(bad)?;
    let meta = parts.get(1).ok_or_else(bad)?;
    let version = map_get(meta, "version").ok_or_else(bad)?;
    Ok(ApiInfo {
        channel_id,
        version_major: map_get(&version, "major")
            .and_then(|v| v.as_u64())
            .ok_or_else(bad)?,
        version_minor: map_get(&version, "minor")
            .and_then(|v| v.as_u64())
            .ok_or_else(bad)?,
    })
}

fn map_get(v: &Value, key: &str) -> Option<Value> {
    let Value::Map(pairs) = v else { return None };
    crate::wire::map_find(pairs, key).cloned()
}

/// `target_os = "linux"`, not `unix`: refusing the exec is what Linux does
/// with a file someone holds open for writing (`deny_write_access` in
/// `do_open_execat`, applied to `#!` scripts too), and macOS does something
/// else with it. `execve(2)` documents `ETXTBSY` there too, but measured on
/// macOS 26.2/arm64 no spawn raises it: the `#!` script these tests use
/// runs to completion with a writer holding it. So the control test's
/// premise is false on macOS and the retry test would pass vacuously.
///
/// The retry path itself stays compiled everywhere, and the macOS shape has
/// its own mechanism rather than a note: [`killed_at_spawn`] retries the
/// spawn whose child the kernel killed, pinned by
/// `busy_text_kill_tests` below.
#[cfg(all(test, target_os = "linux"))]
mod busy_text_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// Writes a runnable no-op program and hands back a write descriptor
    /// still open on it, which is the whole `ETXTBSY` condition: the kernel
    /// refuses to exec a file anyone can still write.
    fn busy_program(dir: &std::path::Path) -> (std::path::PathBuf, std::fs::File) {
        let program = dir.join("noop");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&program)
            .unwrap();
        (program, writer)
    }

    #[test]
    fn a_program_someone_is_still_writing_is_refused_outright_by_a_plain_spawn() {
        let dir = view_test_support::ScratchDir::new("busy-text-control").unwrap();
        let (program, _writer) = busy_program(&dir);

        let err = Command::new(&program).spawn().expect_err(
            "the premise of the retry: an open write descriptor is what makes an exec fail",
        );
        assert_eq!(err.kind(), std::io::ErrorKind::ExecutableFileBusy);
    }

    #[test]
    fn a_spawn_waits_out_the_writer_rather_than_reporting_a_runnable_program_broken() {
        let dir = view_test_support::ScratchDir::new("busy-text-retry").unwrap();
        let (program, writer) = busy_program(&dir);

        // released from inside the retry's own refusal hook: the first
        // attempt is refused with the writer still open, the second runs
        // free -- ordered by construction, never by racing a sleep
        let mut writer = Some(writer);
        let mut refusals = 0u32;
        let mut child = spawn_past_busy_text(&mut Command::new(&program), || {
            refusals += 1;
            drop(writer.take());
        })
        .expect("a program whose writer let go is a program that runs");
        assert!(child.wait().unwrap().success());
        assert_eq!(
            refusals, 1,
            "the retry was exercised exactly once, on the attempt the open \
             writer refused"
        );
    }
}

/// The macOS half of the installer race, pinned on any unix: what
/// [`killed_at_spawn`] answers is "the kernel killed this child before it
/// could answer", and a child that kills itself the same way is
/// indistinguishable from one XNU killed -- so the mechanism can be proven
/// on the platform CI runs the suite on, rather than only on the one where
/// the race occurs.
#[cfg(all(test, unix))]
mod busy_text_kill_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A stand-in `nvim` that `SIGKILL`s itself on its first `kills`
    /// invocations and then becomes the real editor, counting every
    /// invocation into `counter`. That is the shape of the race: the
    /// spawns that land while the writer still holds the binary die, and
    /// the one after it lets go runs.
    fn flaky_nvim(dir: &std::path::Path, kills: u32, real_nvim: &str) -> std::path::PathBuf {
        let wrapper = dir.join("nvim-killed-at-spawn");
        let counter = dir.join("attempts");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\n\
                 n=$(cat {counter} 2>/dev/null || echo 0)\n\
                 n=$((n+1))\n\
                 echo $n > {counter}\n\
                 [ \"$n\" -le {kills} ] && kill -9 $$\n\
                 exec {real_nvim} \"$@\"\n",
                counter = counter.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        wrapper
    }

    fn attempts(dir: &std::path::Path) -> u32 {
        std::fs::read_to_string(dir.join("attempts"))
            .map(|s| s.trim().parse().unwrap())
            .unwrap_or(0)
    }

    fn real_nvim() -> String {
        let out = Command::new("sh")
            .args(["-c", "command -v nvim"])
            .output()
            .unwrap();
        let path = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert!(!path.is_empty(), "the suite needs nvim on PATH");
        path
    }

    #[test]
    fn a_child_the_kernel_kills_at_spawn_is_respawned_until_the_writer_lets_go() {
        let dir = view_test_support::ScratchDir::new("killed-at-spawn-retry").unwrap();
        let wrapper = flaky_nvim(&dir, 2, &real_nvim());

        let engine = Engine::spawn(EngineConfig::isolated().with_nvim_bin(&wrapper))
            .expect("a child the kernel killed at spawn is a spawn to repeat, not a broken editor");

        assert!(engine.api_info.channel_id >= 1);
        assert_eq!(
            attempts(&dir),
            3,
            "two deaths, then the editor that ran: the retry must be what produced this engine"
        );
    }

    #[test]
    fn a_child_that_exits_on_its_own_terms_is_reported_after_one_attempt() {
        let dir = view_test_support::ScratchDir::new("killed-at-spawn-control").unwrap();
        let counter = dir.join("attempts");
        let wrapper = dir.join("nvim-exits");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nn=$(cat {c} 2>/dev/null || echo 0)\necho $((n+1)) > {c}\nexit 1\n",
                c = counter.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let failed = Engine::spawn(
            EngineConfig::isolated()
                .with_nvim_bin(&wrapper)
                .with_handshake_timeout(Duration::from_secs(2)),
        );

        assert!(failed.is_err(), "a child that exits 1 has no engine in it");
        assert_eq!(
            attempts(&dir),
            1,
            "an ordinary death is the program's answer, and repeating the question changes nothing"
        );
    }
}

#[cfg(test)]
mod config_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::remote::shell_quote;
    use super::*;

    /// The `:View` command is defined by the startup `--cmd`, ahead of the
    /// config and every `-c`, with the whole completion list.
    #[test]
    fn the_startup_command_defines_the_view_command() {
        let cmd = late_attach_cmd(80, 24);
        assert!(
            cmd.contains(crate::nvim_api::REGISTER_COMMAND_CHUNK),
            "{cmd}"
        );
        assert!(
            cmd.contains(&crate::nvim_api::command_entries_lua()),
            "{cmd}"
        );
    }

    /// The startup `--cmd`, every chunk it loads included, spawns a process
    /// from one place: the bridge's `read_branch`, which runs only after the
    /// segment `--startuptime`'s `NVIM STARTED` closes. A spawn added
    /// anywhere else in that text runs inside the segment on every launch.
    #[test]
    fn the_startup_command_spawns_only_from_read_branch() {
        let cmd = late_attach_cmd(80, 24);
        let spawns: Vec<(usize, &str)> = [
            "vim.system(",
            "jobstart",
            "vim.fn.system",
            "uv.spawn",
            "loop.spawn",
            "io.popen",
            "os.execute",
        ]
        .iter()
        .flat_map(|needle| cmd.match_indices(needle))
        .collect();
        assert_eq!(
            spawns.len(),
            1,
            "spawn sites in the startup --cmd: {spawns:?}"
        );
        let start = cmd
            .find("local function read_branch()")
            .expect("the bridge chunk defines read_branch");
        let end = start
            + cmd[start..]
                .find("\nend\n")
                .expect("read_branch closes at the chunk's own indent");
        assert!(
            (start..end).contains(&spawns[0].0),
            "the one spawn stands outside read_branch: {spawns:?}"
        );
    }

    /// The environment the spawn path actually hands a child, read back off
    /// the built `Command` rather than off [`EngineConfig::env_plan`]: the
    /// plan is what the assertions below are about, and a plan that stopped
    /// reaching `Command` at all would satisfy every one of them.
    fn spawned_env(cfg: &EngineConfig) -> Vec<(OsString, Option<OsString>)> {
        build_command(cfg, None, true)
            .expect("a local config always builds a command")
            .get_envs()
            .map(|(name, value)| (name.to_os_string(), value.map(OsStr::to_os_string)))
            .collect()
    }

    #[test]
    fn the_default_config_alters_neither_arguments_nor_environment() {
        let cfg = EngineConfig::default();
        assert!(
            cfg.extra_args.is_empty(),
            "the default spawn is the one the editor uses on a user's \
             behalf and the one the measurement matrix measures a fixture \
             config through; an argument added here (--clean above all) \
             would discard that config and still measure and gate green, \
             got {:?}",
            cfg.extra_args
        );
        assert!(spawned_env(&cfg).is_empty(), "{:?}", spawned_env(&cfg));
        assert!(cfg.env_plan().is_empty(), "{:?}", cfg.env_plan());
    }

    #[test]
    fn an_isolated_config_neutralizes_every_host_config_variable() {
        let plan = spawned_env(&EngineConfig::isolated());
        for name in crate::env::HOST_REDIRECT_VARS {
            assert!(
                plan.contains(&(OsString::from(*name), None)),
                "{name} survives into an isolated child's environment; plan {plan:?}"
            );
        }
        let empty = crate::env::empty_search_path().into_os_string();
        for name in crate::env::HOST_SEARCH_PATH_VARS {
            assert!(
                plan.contains(&(OsString::from(*name), Some(empty.clone()))),
                "{name} is not pointed at an empty directory, so the child \
                 searches a system-wide default; plan {plan:?}"
            );
        }
    }

    #[test]
    fn a_removal_outranks_an_override_of_the_same_variable() {
        let cfg = EngineConfig::default()
            .with_env("VIMINIT", "echo leaked")
            .with_env_remove("VIMINIT");
        assert!(
            spawned_env(&cfg).contains(&(OsString::from("VIMINIT"), None)),
            "an override reinstated a variable a caller asked to be rid of"
        );
    }

    /// The hermetic plan is not a set of entries a caller happens to find in
    /// the two public vectors: emptying both leaves it in force. Compiles
    /// either way, and a child that lost its isolation to it reports
    /// nothing at all.
    #[test]
    fn emptying_a_callers_vectors_leaves_an_isolated_config_isolated() {
        let mut cfg = EngineConfig::isolated();
        cfg.env.clear();
        cfg.env_remove.clear();
        let plan = spawned_env(&cfg);
        assert!(
            plan.contains(&(OsString::from("VIMINIT"), None)),
            "clearing the caller's vectors took the isolation with it; plan {plan:?}"
        );
        let empty = crate::env::empty_search_path().into_os_string();
        assert!(
            plan.contains(&(OsString::from("XDG_CONFIG_DIRS"), Some(empty))),
            "clearing the caller's vectors took the isolation's search path \
             with it; plan {plan:?}"
        );
    }

    /// The other half of the same guarantee: an entry a caller pushes for a
    /// name the hermetic plan covers loses to it, whichever vector it went
    /// into. The composed shape (`with_env` for a variable an isolated spawn
    /// clears) is the one that compiles most readily and silently.
    #[test]
    fn a_callers_own_entry_cannot_outrank_the_isolation() {
        let cfg = EngineConfig::isolated()
            .with_env("VIMINIT", "echo leaked")
            .with_env("XDG_CONFIG_DIRS", "/host/xdg")
            .with_env_remove("XDG_CONFIG_DIRS");
        let plan = spawned_env(&cfg);
        assert!(
            plan.contains(&(OsString::from("VIMINIT"), None)),
            "a caller's override reinstated a variable the isolation \
             removes; plan {plan:?}"
        );
        let empty = crate::env::empty_search_path().into_os_string();
        assert!(
            plan.contains(&(OsString::from("XDG_CONFIG_DIRS"), Some(empty))),
            "a caller's own entry outranked the isolation's search path, so \
             the child searches somewhere the isolation did not choose; plan \
             {plan:?}"
        );
    }

    /// One entry per variable, whichever vector named it: `Command` holds
    /// one disposition per name, so a plan carrying two would report a
    /// variable's fate differently from how the child receives it.
    #[test]
    fn the_plan_carries_one_entry_per_variable() {
        let cfg = EngineConfig::isolated()
            .with_env("VIMINIT", "echo leaked")
            .with_env("XDG_CONFIG_DIRS", "/host/xdg")
            .with_env_remove("XDG_CONFIG_DIRS");
        let mut names: Vec<OsString> = cfg.env_plan().into_iter().map(|(name, _)| name).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(total, names.len(), "the plan names a variable twice");
    }

    /// The enumerations are the second layer, not the whole rule: a variable
    /// nobody wrote down still must not reach an isolated child. A denylist
    /// cannot state this, and its incompleteness reports nothing -- the child
    /// starts, measures, and disagrees with another host only once somebody
    /// compares the two.
    #[test]
    fn an_isolated_plan_removes_every_host_variable_the_allowlist_does_not_name() {
        let plan = spawned_env(&EngineConfig::isolated());
        let swept = crate::env::hermetic_sweep();
        assert!(
            !swept.is_empty(),
            "this host exports nothing outside the allowlist, so nothing here \
             is actually asserted"
        );
        let overridden = crate::env::empty_search_path().into_os_string();
        let home = crate::env::hermetic_home().into_os_string();
        let roots = crate::env::hermetic_stdpath_dirs();
        for (name, _) in swept {
            let expected = if crate::env::HOST_SEARCH_PATH_VARS
                .iter()
                .any(|search| crate::env::env_names_eq(&name, OsStr::new(search)))
            {
                Some(overridden.clone())
            } else if crate::env::env_names_eq(&name, OsStr::new(crate::env::HERMETIC_HOME_VAR)) {
                Some(home.clone())
            } else if let Some((_, root)) = roots
                .iter()
                .find(|(root, _)| crate::env::env_names_eq(&name, OsStr::new(root)))
            {
                Some(root.clone().into_os_string())
            } else {
                None
            };
            assert!(
                plan.contains(&(name.clone(), expected.clone())),
                "{name:?} is exported by this host, is on no allowlist, and \
                 the isolated plan does not give it {expected:?}; plan {plan:?}"
            );
        }
    }

    /// The other half: the sweep is a filter, not an `env_clear`. A child
    /// handed nothing at all cannot resolve a shell, a home directory or its
    /// own runtime files, and every assertion about what the sweep drops
    /// would pass just as green against it.
    #[test]
    fn an_isolated_plan_leaves_the_allowlisted_variables_alone() {
        let plan = spawned_env(&EngineConfig::isolated());
        for name in crate::env::HERMETIC_PASSTHROUGH_VARS {
            assert!(
                !plan
                    .iter()
                    .any(|(planned, _)| crate::env::env_names_eq(planned, OsStr::new(name))),
                "{name} is allowlisted and the isolated plan touches it \
                 anyway; plan {plan:?}"
            );
        }
    }

    /// The programs an isolated child spawns resolve their own configuration
    /// and credentials through `HOME`, which the editor's `XDG_*_HOME`
    /// overrides do nothing about. An isolated plan closes that on two
    /// levels: the git configuration files are pointed at a missing path,
    /// and `HOME` itself at the hardened empty directory for everything no
    /// variable of git's diverts (`.netrc`, `.ssh/`, the ignore-file
    /// default).
    ///
    /// The two file layers are asserted by literal name rather than by
    /// iterating the const the code under test iterates: an entry dropped
    /// from that const would otherwise shrink this assertion along with the
    /// plan, and nothing can plant `/etc/gitconfig` to catch the system
    /// half's loss downstream.
    #[test]
    fn an_isolated_plan_closes_the_config_layers_a_child_subprocess_reads_from_home() {
        let plan = spawned_env(&EngineConfig::isolated());
        let absent = crate::env::absent_config_file().into_os_string();
        for name in ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"] {
            assert!(
                plan.contains(&(OsString::from(name), Some(absent.clone()))),
                "{name} does not select a missing configuration file, so a \
                 subprocess of an isolated child reads the operator's own; \
                 plan {plan:?}"
            );
        }
        let home = crate::env::hermetic_home().into_os_string();
        assert!(
            plan.contains(&(OsString::from("HOME"), Some(home))),
            "HOME still names the operator's own home, so a subprocess of an \
             isolated child resolves its credentials out of it; plan {plan:?}"
        );
    }

    /// A local isolated plan names every standard-path root outright rather
    /// than leaving the child to derive one. The derivation is a `HOME`
    /// derivation on Unix only: Windows resolves the state, data and cache
    /// roots from passthrough variables of the operator's own, so a plan
    /// that named none of them handed every child there one shared state
    /// directory (see [`crate::env::HERMETIC_STDPATH_VARS`]).
    #[test]
    fn an_isolated_plan_names_every_standard_path_root_under_the_hermetic_home() {
        let plan = spawned_env(&EngineConfig::isolated());
        for (name, dir) in crate::env::hermetic_stdpath_dirs() {
            assert!(
                plan.contains(&(OsString::from(name), Some(dir.clone().into_os_string()))),
                "{name} is not pointed at {}, so the child derives its own \
                 standard paths; plan {plan:?}",
                dir.display()
            );
        }
    }

    /// The half that keeps the measurement matrix working: a caller
    /// delivering a pinned configuration through one of these roots outranks
    /// the default, unlike `HOME`, which an isolated spawn refuses whoever
    /// asks.
    #[test]
    fn a_callers_own_standard_path_root_outranks_the_hermetic_default() {
        let planted = crate::env::hermetic_home().join("caller-chosen-config");
        let cfg = EngineConfig::isolated().with_env("XDG_CONFIG_HOME", &planted);
        let plan = spawned_env(&cfg);
        assert!(
            plan.contains(&(
                OsString::from("XDG_CONFIG_HOME"),
                Some(planted.clone().into_os_string())
            )),
            "the hermetic default clobbered the configuration a caller \
             delivered at {}, so an isolated spawn can no longer measure a \
             configuration at all; plan {plan:?}",
            planted.display()
        );
    }

    /// One entry per variable means one entry per *variable*, not per
    /// spelling: a process environment folds names exactly where its host
    /// does, so a plan that kept two spellings apart where the child merges
    /// them would report a disposition the child does not apply.
    ///
    /// The expectation is `cfg!(windows)` rather than the comparison the
    /// code under test uses, so this states something on both platforms and
    /// cannot agree with a broken rule by consulting it: Windows must fold
    /// the two spellings into one entry, Unix must keep them as the two
    /// variables they are there.
    #[test]
    fn the_plan_folds_two_spellings_of_a_name_exactly_where_the_host_does() {
        let cfg = EngineConfig::default()
            .with_env("Path", "first")
            .with_env("PATH", "second");
        let plan = cfg.env_plan();
        let expected = if cfg!(windows) { 1 } else { 2 };
        assert_eq!(
            plan.len(),
            expected,
            "the plan carries {} entries for two spellings the host treats as \
             {expected}; plan {plan:?}",
            plan.len()
        );
    }

    /// The one edge on which this funnel and the pty/`Command` funnel
    /// disagree, pinned so the divergence stays a decision rather than an
    /// accident: a caller who sets a swept name to exactly the host's own
    /// value keeps it here, because this side knows the caller set it.
    #[test]
    fn a_callers_override_matching_the_hosts_value_survives_the_engine_sweep() {
        let (host, value) = crate::env::hermetic_sweep()
            .into_iter()
            .find(|(name, _)| {
                !crate::env::HOST_REDIRECT_VARS
                    .iter()
                    .chain(crate::env::HOST_SEARCH_PATH_VARS)
                    .chain(crate::env::HOST_SUBPROCESS_CONFIG_VARS)
                    .chain(std::iter::once(&crate::env::HERMETIC_HOME_VAR))
                    .any(|fixed| crate::env::env_names_eq(name, OsStr::new(fixed)))
            })
            .expect("this host exports nothing the sweep would drop");
        let plan = spawned_env(&EngineConfig::isolated().with_env(&host, &value));
        assert!(
            plan.contains(&(host.clone(), Some(value.clone()))),
            "{host:?} was swept though the caller planned it; the value \
             matching the host's own is not what decides it on this side; \
             plan {plan:?}"
        );
    }

    /// A caller's own override of a name the sweep would otherwise drop
    /// survives it. The variables a measurement delivers to its child --
    /// fixture `XDG_*_HOME` directories, a tap descriptor, a probe socket --
    /// are all of this shape, and a sweep that took them would leave the
    /// child measuring something other than what the row named.
    #[test]
    fn a_callers_own_override_survives_the_sweep() {
        // taken from the host's own environment rather than invented: a name
        // the sweep never visits would demonstrate nothing about surviving it
        let host = crate::env::hermetic_sweep()
            .into_iter()
            .map(|(name, _)| name)
            .find(|name| {
                !crate::env::HOST_REDIRECT_VARS
                    .iter()
                    .chain(crate::env::HOST_SEARCH_PATH_VARS)
                    .chain(std::iter::once(&crate::env::HERMETIC_HOME_VAR))
                    .any(|fixed| crate::env::env_names_eq(name, OsStr::new(fixed)))
            })
            .expect("this host exports nothing the sweep would drop");
        let cfg = EngineConfig::isolated().with_env(&host, "caller-chose-this");
        let plan = spawned_env(&cfg);
        assert!(
            plan.contains(&(host.clone(), Some(OsString::from("caller-chose-this")))),
            "the sweep dropped {host:?} though the caller set it deliberately; \
             plan {plan:?}"
        );
    }

    /// The program and argument vector the spawn path would hand the
    /// operating system, read back off the built `Command` for the same
    /// reason [`spawned_env`] reads the environment off it.
    fn built(cfg: &EngineConfig) -> (OsString, Vec<OsString>) {
        let command = build_command(cfg, None, true).expect("this config must build a command");
        (
            command.get_program().to_os_string(),
            command.get_args().map(OsStr::to_os_string).collect(),
        )
    }

    /// The one string the client joins everything trailing the destination
    /// into, which is the whole of what the remote shell re-parses.
    fn remote_line(cfg: &EngineConfig) -> String {
        let (_, args) = built(cfg);
        args.last()
            .expect("a remote command carries at least the command string")
            .to_string_lossy()
            .into_owned()
    }

    /// `token` as it appears in the assembled command line: the quoting
    /// under test, rendered back as text the assertions can search for.
    fn quoted(token: &str) -> String {
        String::from_utf8_lossy(&shell_quote(token.as_bytes())).into_owned()
    }

    fn osv(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_remote_config_spawns_the_ssh_client_instead_of_the_local_nvim() {
        let cfg = EngineConfig::default()
            .with_nvim_bin("/local/bin/nvim")
            .with_remote(RemoteSpec::new("user@host"));
        let (program, args) = built(&cfg);
        assert_eq!(
            program,
            OsString::from("ssh"),
            "a remote config must run the ssh client; running the local nvim \
             instead edits this host's files while reporting the remote's"
        );
        assert!(
            args.contains(&OsString::from("user@host")),
            "the destination never reached the client; args {args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg == OsStr::new("/local/bin/nvim")),
            "the local nvim path leaked into the remote command; args {args:?}"
        );
    }

    /// Everything the client parses for itself comes before the
    /// destination, and exactly one argument comes after it: the client
    /// joins every trailing argument into one string regardless, so a
    /// second one here would be a boundary the far side never sees.
    #[test]
    fn a_remote_spawn_carries_the_clients_own_options_ahead_of_the_destination() {
        let spec = RemoteSpec::new("host")
            .with_port(2222)
            .with_ssh_opt("ConnectTimeout=4")
            .with_ssh_opt("StrictHostKeyChecking=yes");
        let cfg = EngineConfig::default().with_remote(spec);
        let (_, args) = built(&cfg);
        let destination = args
            .iter()
            .position(|arg| arg == OsStr::new("host"))
            .expect("the destination must appear in the argument vector");
        assert_eq!(
            args[..destination],
            osv(&[
                "-T",
                "-o",
                "BatchMode=yes",
                "-p",
                "2222",
                "-o",
                "ConnectTimeout=4",
                "-o",
                "StrictHostKeyChecking=yes",
            ])[..],
            "a pty on the far side would corrupt a binary msgpack stream, \
             and a client permitted to prompt hangs a handshake nothing can \
             answer; args {args:?}"
        );
        assert_eq!(
            args.len(),
            destination + 2,
            "everything trailing the destination is joined into one string \
             by the client, so a second trailing argument is an argv \
             boundary the remote shell never receives; args {args:?}"
        );
    }

    /// What a caller opening a second connection to the same destination
    /// builds it from is the spawn's own connection, argument for argument.
    /// The two drifting apart is silent by construction: a diagnosis made
    /// over a connection configured differently -- another port, without
    /// the caller's own options, with prompting re-armed -- reads exactly
    /// like a diagnosis of the connection that failed.
    #[test]
    fn a_diagnostic_connection_is_built_from_the_spawns_own_arguments() {
        let spec = RemoteSpec::new("host")
            .with_port(2222)
            .with_ssh_opt("ConnectTimeout=4");
        let cfg = EngineConfig::default().with_remote(spec.clone());
        let (_, args) = built(&cfg);
        let connection: Vec<OsString> =
            spec.connection_args().into_iter().map(Into::into).collect();
        assert_eq!(
            args[..connection.len()],
            connection[..],
            "the client's own arguments must be the built command's own \
             prefix; args {args:?}"
        );
        assert_eq!(
            args.len(),
            connection.len() + 1,
            "only the single remote command string follows them; args {args:?}"
        );
    }

    /// The environment plan reaches the far side on the command line, ahead
    /// of the binary it applies to.
    #[test]
    fn a_planned_environment_override_rides_the_single_remote_command_line() {
        let cfg = EngineConfig::default()
            .with_env("NVIM_APPNAME", "work")
            .with_remote(RemoteSpec::new("host").with_remote_nvim_bin("/opt/nvim/bin/nvim"));
        let line = remote_line(&cfg);
        let planned = line
            .find("'NVIM_APPNAME=work'")
            .expect("the override must ride the remote command line");
        let binary = line
            .find("'/opt/nvim/bin/nvim'")
            .expect("the remote binary must appear in the command line");
        assert!(
            planned < binary,
            "an assignment after the program name is an argument to it, not \
             an environment entry; line {line}"
        );
        let end_of_options = line
            .find("'--'")
            .expect("the command line must end env's own option parsing");
        assert!(
            end_of_options < planned,
            "every env implementation measured reads an operand after the \
             assignments as the program to run, and refuses this one with \
             `--: No such file or directory`; line {line}"
        );
    }

    /// The remote command line carries the same startup shape the local
    /// spawn does, `--headless` included, and drops it on exactly the
    /// shapes that keep nvim's attach barrier.
    ///
    /// Read off the joined line rather than off `attaches_late()`: the
    /// predicate answering `true` proves nothing about a token nobody
    /// appended, and the far side re-parses this string and nothing else.
    #[test]
    fn a_late_attaching_remote_line_runs_the_editor_headless() {
        let remote = RemoteSpec::new("host");
        let cfg = EngineConfig::default()
            .with_remote(remote.clone())
            .with_late_attach(120, 40);
        let line = remote_line(&cfg);
        let headless = line
            .find("'--headless'")
            .expect("a late-attaching remote editor must not wait for a UI");
        let geometry = line
            .find("vim.o.columns = 120")
            .expect("the geometry --cmd must ride the remote command line");
        assert!(
            headless < geometry,
            "nvim reads its own options before the --cmd chunks; line {line}"
        );

        let recovering = EngineConfig::default()
            .with_remote(remote)
            .with_late_attach(120, 40)
            .with_arg(RECOVERY_ARG)
            .with_arg("notes.txt");
        let line = remote_line(&recovering);
        assert!(
            !line.contains("'--headless'"),
            "a recovery parks at a prompt only a UI can answer; line {line}"
        );
    }

    /// `Command::env` on the remote branch would configure the local client,
    /// not the editor: at best inert, at worst a redirection of the client's
    /// own key and configuration lookup.
    #[test]
    fn a_remote_spawn_leaves_the_local_ssh_clients_own_environment_alone() {
        let cfg = EngineConfig::default()
            .with_env("HOME", "/planted")
            .with_remote(RemoteSpec::new("host"));
        assert!(
            spawned_env(&cfg).is_empty(),
            "the plan was applied to the ssh client's own environment, which \
             is not the process it describes; env {:?}",
            spawned_env(&cfg)
        );
        assert!(
            remote_line(&cfg).contains("'HOME=/planted'"),
            "the plan reached neither the client nor the far side; line {}",
            remote_line(&cfg)
        );
    }

    /// Uniform escaping, asserted on the values that break a design which
    /// escapes only what it judges to need it: the client hands the remote
    /// shell one string, so a bare space word-splits and bare shell syntax
    /// runs.
    #[test]
    fn every_remote_token_is_escaped_whatever_it_carries() {
        let cfg = EngineConfig::default()
            .with_env("SPACED", "/home/a user/init.lua")
            .with_env("QUOTED", "it's here")
            .with_env("SHELLY", "$(id); `id`; rm -rf /")
            .with_remote(RemoteSpec::new("host"));
        let line = remote_line(&cfg);
        assert!(
            line.contains("'SPACED=/home/a user/init.lua'"),
            "a space-bearing value must survive as one word; line {line}"
        );
        assert!(
            line.contains(r"'QUOTED=it'\''s here'"),
            "a quote-bearing value must close, escape and reopen the quote; \
             line {line}"
        );
        assert!(
            line.contains("'SHELLY=$(id); `id`; rm -rf /'"),
            "shell syntax in a value must reach the far side as text, never \
             as syntax; line {line}"
        );
    }

    /// A removal names a variable that must be absent from the child, which
    /// is a different claim from undoing this host's own export: a remote
    /// editor inherits the remote user's login environment, so a redirect
    /// variable set in an `~/.zshenv` there reaches it exactly as one set
    /// here would.
    #[test]
    fn a_removal_reaches_the_remote_editor_as_an_unset() {
        let cfg = EngineConfig::default()
            .with_env_remove("VIMINIT")
            .with_remote(RemoteSpec::new("host"));
        let line = remote_line(&cfg);
        let unset = line
            .find("'-u' 'VIMINIT'")
            .expect("a removal must cross as an unset, not be dropped");
        let end_of_options = line
            .find("'--'")
            .expect("the command line must end env's own option parsing");
        assert!(
            unset < end_of_options,
            "`-u` is one of env's own options, so an unset placed after the \
             `--` that ends option parsing is read as a program to run; line \
             {line}"
        );
    }

    /// The remote path must be as faithful as the local one, which carries
    /// an `OsStr` to the child untouched. A filename or a path-shaped value
    /// that is not valid UTF-8 is ordinary on a POSIX filesystem, and
    /// decoding it lossily would point the remote editor at a different
    /// path than the caller named, silently, and create a file there on
    /// write.
    #[cfg(unix)]
    #[test]
    fn every_byte_of_a_token_crosses_unchanged() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        // a latin-1 e-acute: a filename on countless real filesystems, and
        // not valid UTF-8
        let raw = b"caf\xe9.md";
        let value = OsString::from_vec(b"/home/caf\xe9/init.lua".to_vec());
        let cfg = EngineConfig::default()
            .with_env("VIEW_PROBE", &value)
            .with_arg(OsString::from_vec(raw.to_vec()))
            .with_remote(RemoteSpec::new("host"));
        let (_, args) = built(&cfg);
        let line = args
            .last()
            .expect("a remote command carries at least the command string")
            .as_bytes()
            .to_vec();
        for needle in [raw.as_slice(), value.as_bytes()] {
            assert!(
                line.windows(needle.len()).any(|window| window == needle),
                "{:?} did not survive into the command line, so the remote \
                 editor is pointed somewhere the caller did not name; line \
                 {:?}",
                OsStr::from_bytes(needle),
                OsStr::from_bytes(&line)
            );
        }
        assert!(
            !line.windows(3).any(|window| window == [0xef, 0xbf, 0xbd]),
            "a replacement character reached the command line, which is the \
             lossy decode this forbids; line {:?}",
            OsStr::from_bytes(&line)
        );
    }

    /// The other side of that guarantee, on a platform with no byte view of
    /// an `OsStr` to forward: the token is refused by name rather than
    /// transcoded. Windows filenames are UTF-16 sequences that need not be
    /// well-formed, so a lone surrogate is a name a real file can carry and
    /// no UTF-8 encoding exists for. Silently replacing it would send the
    /// remote editor to a different path than the caller named -- the same
    /// defect the Unix arm above forbids, reached from the opposite
    /// direction.
    #[cfg(windows)]
    #[test]
    fn a_token_with_no_byte_view_is_refused_rather_than_transcoded() {
        use std::os::windows::ffi::OsStringExt;
        // `s`, a lone high surrogate, `h`: well-formed UTF-16 it is not, a
        // valid Windows filename it is
        let lone = OsString::from_wide(&[0x0073, 0xD800, 0x0068]);
        let cfg = EngineConfig::default()
            .with_arg(lone)
            .with_remote(RemoteSpec::new("host"));
        let refused = build_command(&cfg, None, true)
            .expect_err("a token with no byte view must be refused, not forwarded")
            .to_string();
        assert!(
            refused.contains("not valid Unicode"),
            "the refusal must say what it could not carry: {refused}"
        );
        assert!(
            !refused.contains('\u{fffd}'),
            "the refusal itself must not be the lossy decode it refuses: \
             {refused}"
        );
    }

    /// The same guarantee the local path pins, on the branch that builds its
    /// command line as text: nvim runs `--cmd` commands before it opens any
    /// file, so the swap answer must precede the caller's own arguments.
    #[test]
    fn a_remote_spawn_carries_the_swap_answer_ahead_of_the_files_it_opens() {
        let cfg = EngineConfig::default()
            .with_arg("notes.md")
            .with_remote(RemoteSpec::new("host"));
        let line = remote_line(&cfg);
        let answer = line
            .find(&quoted(SWAP_RECOVERY_CMD))
            .expect("the swap answer must ride a remote spawn too");
        let file = line
            .find("'notes.md'")
            .expect("the caller's file must reach the far side");
        assert!(
            answer < file,
            "an autocommand registered after the file it guards is already \
             open guards nothing; line {line}"
        );
    }

    /// A Windows editor serves on a named pipe, which leaves no file behind,
    /// so its spawn names no socket.
    #[cfg(not(unix))]
    #[test]
    fn a_spawn_on_a_named_pipe_platform_names_no_socket() {
        let socket = socket::SocketDir::create();
        assert!(
            socket.is_none(),
            "a socket directory was made for a named pipe"
        );
        let command = build_command(&EngineConfig::isolated(), socket.as_ref(), true).unwrap();
        assert!(
            !command.get_args().any(|arg| arg == "--listen"),
            "the spawn names a socket: {:?}",
            command.get_args().collect::<Vec<_>>()
        );
    }

    /// The far side places its socket in view's own directory, unless the
    /// caller hands the editor an address of its own, which `--listen` would
    /// override.
    #[test]
    fn a_remote_spawn_places_its_socket_unless_the_caller_names_an_address() {
        let script = quoted(socket::REMOTE_LISTEN_SCRIPT);
        let cfg = EngineConfig::default().with_remote(RemoteSpec::new("host"));
        let line = remote_line(&cfg);
        let placed = line
            .find(&format!("'sh' '-c' {script} 'sh' 'nvim' '--embed'"))
            .expect("the far side must run the editor through the socket script");
        assert!(
            line.find("'--'").is_some_and(|end| end < placed),
            "the script must run under the planned environment; line {line}"
        );
        let remote = || EngineConfig::default().with_remote(RemoteSpec::new("host"));
        let addressed = remote().with_env("NVIM_LISTEN_ADDRESS", "/srv/nvim.sock");
        let listening = remote().with_arg("--listen").with_arg("/srv/nvim.sock");
        for cfg in [addressed, listening] {
            let line = remote_line(&cfg);
            assert!(
                !line.contains(&script),
                "a caller's own address was overridden by view's; line {line}"
            );
        }
    }

    #[test]
    fn with_remote_records_the_target_a_caller_armed() {
        let cfg = EngineConfig::default().with_remote(RemoteSpec::new("user@host").with_port(2222));
        let remote = cfg.remote().expect("with_remote must record the spec");
        assert_eq!(remote.target, "user@host");
        assert_eq!(remote.port, Some(2222));
        assert_eq!(remote.remote_nvim_bin, "nvim");
        assert!(
            EngineConfig::default().remote().is_none(),
            "a config nobody armed must stay local"
        );
    }

    /// The hermetic plan a remote config carries, entry by entry: the two
    /// override groups that name a local directory locally must name the
    /// substitute instead, because the local paths mean nothing on the far
    /// side and would point the child at whatever sits there.
    #[test]
    fn a_remote_hermetic_plan_replaces_the_paths_only_this_host_prepares() {
        let plan = EngineConfig::isolated()
            .with_remote(RemoteSpec::new("host"))
            .env_plan();
        for name in crate::env::HOST_SEARCH_PATH_VARS
            .iter()
            .chain(crate::env::HOST_SUBPROCESS_CONFIG_VARS)
        {
            let entry = plan
                .iter()
                .find(|(known, _)| crate::env::env_names_eq(known, OsStr::new(name)));
            assert_eq!(
                entry.map(|(_, value)| value.clone()),
                Some(Some(OsString::from(crate::env::REMOTE_UNPLANTABLE_PATH))),
                "{name} rode a remote plan pointing at a directory only this \
                 host prepares; plan {plan:?}"
            );
        }
    }

    /// The exemption, pinned from both ends: the remote child keeps its own
    /// login `HOME`, and the sweep must not take it either. Unset, the child
    /// resolves no home at all -- and a plan that removed it would look
    /// exactly like this one until somebody ran `expand('~')` on the far
    /// side.
    #[test]
    fn a_remote_hermetic_plan_leaves_the_far_sides_own_home_alone() {
        let plan = EngineConfig::isolated()
            .with_remote(RemoteSpec::new("host"))
            .env_plan();
        assert!(
            !plan.iter().any(|(name, _)| crate::env::env_names_eq(
                name,
                OsStr::new(crate::env::HERMETIC_HOME_VAR)
            )),
            "a remote hermetic plan carries an entry for {}, so the far side \
             receives a home this host chose or no home at all; plan {plan:?}",
            crate::env::HERMETIC_HOME_VAR
        );
        let local = EngineConfig::isolated().env_plan();
        assert!(
            local.contains(&(
                OsString::from(crate::env::HERMETIC_HOME_VAR),
                Some(crate::env::hermetic_home().into_os_string())
            )),
            "the local plan stopped pointing {} at the prepared home, so the \
             exemption above is no longer an exemption from anything; plan \
             {local:?}",
            crate::env::HERMETIC_HOME_VAR
        );
    }

    /// The removals are the half that crosses unchanged, and they are what
    /// the far side's own login environment is neutralized by.
    #[test]
    fn a_remote_hermetic_plan_still_removes_every_redirect_variable() {
        let plan = EngineConfig::isolated()
            .with_remote(RemoteSpec::new("host"))
            .env_plan();
        for name in crate::env::HOST_REDIRECT_VARS {
            assert!(
                plan.contains(&(OsString::from(*name), None)),
                "{name} is not removed on the remote path, so a remote login \
                 environment that exports it redirects the editor; plan \
                 {plan:?}"
            );
        }
    }

    /// A caller's own removal of the exempt name is still the caller's:
    /// holding the sweep off `HOME` must not also override somebody who
    /// asked for it to go.
    #[test]
    fn a_callers_own_home_removal_survives_the_remote_exemption() {
        let plan = EngineConfig::isolated()
            .with_env_remove(crate::env::HERMETIC_HOME_VAR)
            .with_remote(RemoteSpec::new("host"))
            .env_plan();
        assert!(
            plan.contains(&(OsString::from(crate::env::HERMETIC_HOME_VAR), None)),
            "the exemption swallowed a removal the caller asked for; plan {plan:?}"
        );
    }

    /// The far-side child's own standard paths, which a remote login profile
    /// sets and which redirect every `stdpath()` lookup it makes.
    #[test]
    fn a_remote_hermetic_plan_removes_the_editors_own_standard_paths() {
        let plan = EngineConfig::isolated()
            .with_remote(RemoteSpec::new("host"))
            .env_plan();
        for name in crate::env::REMOTE_SWEEP_VARS {
            assert!(
                plan.contains(&(OsString::from(*name), None)),
                "{name} is not removed on the remote path, so a remote login \
                 profile that exports it moves every standard path the \
                 far-side editor resolves; plan {plan:?}"
            );
        }
    }

    /// The property the named list exists for: a remote plan is a function
    /// of these constants and the caller's own entries alone, never of what
    /// the machine building it happens to export.
    ///
    /// Asserted as a closed set rather than by planting a variable, because
    /// planting one means mutating this process's environment while sibling
    /// tests read it. Every name outside the union is a name the invoking
    /// shell contributed, which is the whole failure: a command line that
    /// differs between two machines running the same command, carrying this
    /// host's list of variable names to somebody else's account.
    #[test]
    fn a_remote_hermetic_plan_names_only_what_this_module_enumerates() {
        let plan = EngineConfig::isolated()
            .with_remote(RemoteSpec::new("host"))
            .env_plan();
        let enumerated: Vec<&str> = crate::env::REMOTE_SWEEP_VARS
            .iter()
            .chain(crate::env::HOST_REDIRECT_VARS)
            .chain(crate::env::HOST_SEARCH_PATH_VARS)
            .chain(crate::env::HOST_SUBPROCESS_CONFIG_VARS)
            .copied()
            .collect();
        for (name, _) in &plan {
            assert!(
                enumerated
                    .iter()
                    .any(|known| crate::env::env_names_eq(name, OsStr::new(known))),
                "{name:?} rode a remote plan without being named by any list \
                 here, so the command line depends on the environment of the \
                 machine that built it; plan {plan:?}"
            );
        }
        assert_eq!(
            plan.len(),
            enumerated.len(),
            "the remote plan and the lists it is built from no longer have one \
             entry each; plan {plan:?}"
        );
    }

    /// Plants the layout a release archive ships -- the executable under
    /// `bin/`, the engine and its runtime under `libexec/view/` -- and
    /// answers with the executable's path, which is what
    /// [`BundledEngine::resolve_from`] resolves against.
    fn plant_layout(root: &Path, with_runtime: bool) -> PathBuf {
        let engine = root.join("libexec").join("view");
        if with_runtime {
            std::fs::create_dir_all(engine.join("share").join("nvim").join("runtime")).unwrap();
        } else {
            std::fs::create_dir_all(&engine).unwrap();
        }
        std::fs::write(engine.join(bundled_engine_file_name()), b"").unwrap();
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join(format!("view{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, b"").unwrap();
        exe
    }

    #[test]
    fn bundled_layout_resolves_beside_the_executable() {
        let root = view_test_support::ScratchDir::new("bundled-layout").unwrap();
        let exe = plant_layout(&root, true);
        let engine = root.join("libexec").join("view");
        assert_eq!(
            BundledEngine::resolve_from(&exe),
            Some(BundledEngine {
                bin: engine.join(bundled_engine_file_name()),
                runtime: engine.join("share").join("nvim").join("runtime"),
            }),
            "the layout a release archive ships is not the one the editor \
             resolves beside itself, so a released binary spawns whatever \
             nvim the machine happens to carry"
        );
    }

    /// A development build has no layout beside its executable, and neither
    /// has an installation missing half of one: both answer `None`, and the
    /// spawn falls back to the `PATH` lookup
    /// [`EngineConfig::default`] carries.
    ///
    /// The half-planted case is the silent one. A binary with no runtime
    /// beside it starts and then fails to source a single runtime file, so
    /// resolving it would trade a working `PATH` engine for a crippled
    /// bundled one.
    #[test]
    fn absent_layout_falls_back_to_path_nvim() {
        let root = view_test_support::ScratchDir::new("bundled-absent").unwrap();
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let bare = bin.join(format!("view{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&bare, b"").unwrap();
        assert_eq!(BundledEngine::resolve_from(&bare), None);

        let half = view_test_support::ScratchDir::new("bundled-half").unwrap();
        let exe = plant_layout(&half, false);
        assert_eq!(
            BundledEngine::resolve_from(&exe),
            None,
            "a layout whose runtime is missing resolved anyway, so the \
             editor spawns an engine that can source none of its own \
             runtime files"
        );

        assert_eq!(
            EngineConfig::default().nvim_bin,
            PathBuf::from("nvim"),
            "the fallback a build with no layout lands on is not the PATH \
             lookup"
        );
    }

    /// The plan half of the two live-child proofs in
    /// `tests/env_isolation.rs`: the child is handed the layout's own
    /// runtime rather than the parent's value or none, and `$VIM` names the
    /// directory the engine derives every other runtime path from.
    #[test]
    fn a_bundled_plan_exports_the_layouts_own_runtime() {
        let root = view_test_support::ScratchDir::new("bundled-runtime").unwrap();
        let exe = plant_layout(&root, true);
        let layout = BundledEngine::resolve_from(&exe).expect("the layout was just planted");
        let plan = spawned_env(&EngineConfig::default().with_bundled(layout.clone()));
        let planned = |name: &str| {
            plan.iter()
                .find(|(known, _)| known == name)
                .and_then(|(_, value)| value.clone())
        };
        assert_eq!(
            planned("VIMRUNTIME").map(PathBuf::from),
            Some(layout.runtime.clone()),
            "the child resolves its runtime files somewhere other than the \
             layout beside it; plan {plan:?}"
        );
        assert_eq!(
            planned("VIM").map(PathBuf::from),
            layout.runtime.parent().map(Path::to_path_buf),
            "$VIM does not name the directory the layout's runtime sits in, \
             so the child derives its other runtime paths from elsewhere; \
             plan {plan:?}"
        );
    }

    /// Fronting is a prepend, never a replacement: the child resolves the
    /// bundled engine first, and every entry the parent had is still behind
    /// it, so `:terminal` and `system()` still find the user's own tools.
    #[test]
    fn path_fronting_prepends_and_never_replaces() {
        let root = view_test_support::ScratchDir::new("bundled-path").unwrap();
        let exe = plant_layout(&root, true);
        let layout = BundledEngine::resolve_from(&exe).expect("the layout was just planted");
        let cfg = EngineConfig::default()
            .with_env("PATH", "/decoy/bin")
            .with_bundled(layout.clone());
        let (_, path) = cfg
            .env_plan()
            .into_iter()
            .find(|(name, _)| name == "PATH")
            .expect("a bundled plan fronts the child's PATH");
        let path = path.expect("the fronted PATH is a value, not a removal");
        let entries: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(
            entries.first().map(PathBuf::as_path),
            layout.bin.parent(),
            "the bundled engine's own directory is not what a child \
             resolves `nvim` from first; PATH {path:?}"
        );
        assert!(
            entries.contains(&PathBuf::from("/decoy/bin")),
            "fronting replaced the PATH the parent had instead of \
             prepending to it, so a child shells out to none of the user's \
             own tools; PATH {path:?}"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::remote::shell_quote;
    use super::*;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::ExitStatusExt;
    use view_test_support::ScratchDir;

    #[test]
    fn wait_exit_mapping_passes_normal_exit_code_through() {
        // raw wait-status encoding: exit code lives in bits 8-15
        let status = ExitStatus::from_raw(5 << 8);
        let info = exit_info_from_status(status);
        assert_eq!(info.code, Some(5));
        assert!(!info.by_signal);
    }

    #[test]
    fn wait_exit_mapping_maps_signal_death_to_128_plus_signal() {
        // raw wait-status encoding: a nonzero low 7 bits with no exit code
        // means "terminated by signal N", here SIGKILL (9)
        let status = ExitStatus::from_raw(9);
        let info = exit_info_from_status(status);
        assert_eq!(info.code, Some(137));
        assert!(info.by_signal);
    }

    /// `build_command`'s `pre_exec` closure is opaque to `Command`'s own
    /// introspection (`get_envs`/`get_args` say nothing about it), so
    /// *whether the closure gets installed at all* is only provable
    /// end-to-end against a spawned child; what a unit test can pin here is
    /// the flag that decides that. `relay_stdin_fd`'s own fd-flag effect,
    /// once installed, is directly testable without a spawn at all -- see
    /// `relay_stdin_fd_clears_cloexec_in_place_when_source_already_is_fd_3`
    /// below.
    #[test]
    fn stdin_relay_requested_tracks_whether_a_relay_fd_was_armed() {
        assert!(!EngineConfig::default().stdin_relay_requested());
        let dev_null = std::fs::File::open("/dev/null").expect("/dev/null always opens");
        let cfg = EngineConfig::default().with_stdin_relay(dev_null.into());
        assert!(cfg.stdin_relay_requested());
    }

    /// Every spawn shape that keeps nvim's wait-for-attach barrier, read
    /// off the one predicate that decides it, because the two that keep it
    /// keep it for reasons that look nothing alike -- a descriptor nvim
    /// reads piped content from, and a startup path that ends the child --
    /// and a third shape added without an answer here would silently take
    /// `--headless` from the default branch.
    #[test]
    fn a_relayed_stdin_and_a_swap_recovery_each_keep_the_attach_barrier() {
        let plain = EngineConfig::default().with_late_attach(80, 24);
        assert!(
            plain.attaches_late(),
            "an ordinary late attach runs headless"
        );

        let dev_null = std::fs::File::open("/dev/null").expect("/dev/null always opens");
        let relaying = EngineConfig::default()
            .with_late_attach(80, 24)
            .with_stdin_relay(dev_null.into());
        assert!(
            !relaying.attaches_late(),
            "a child whose stdin is relayed has to be attached before it reads it"
        );

        let recovering = EngineConfig::default()
            .with_late_attach(80, 24)
            .with_arg(RECOVERY_ARG)
            .with_arg("notes.txt");
        assert!(
            !recovering.attaches_late(),
            "a swap recovery has to be attached before nvim can park at its prompt"
        );
        assert!(
            EngineConfig::default()
                .with_late_attach(80, 24)
                .with_arg("notes.txt")
                .attaches_late(),
            "a spawn view shaped itself carries no recovery flag and runs headless"
        );
    }

    /// `relay_stdin_fd`'s own fd-flag effect, isolated from the spawn
    /// plumbing above: calls it directly against a descriptor already
    /// forced onto `STDIN_RELAY_CHILD_FD` with `FD_CLOEXEC` explicitly SET
    /// beforehand, then reads the flag straight back with `fcntl`
    /// (`F_GETFD`).
    ///
    /// The explicit re-arm matters: `dup2` to a *different* destination fd
    /// unconditionally clears `FD_CLOEXEC` on arrival regardless of the
    /// source's own flags, so landing the probe on fd 3 and calling
    /// `relay_stdin_fd` right after -- without setting the flag back first
    /// -- would start from "already cleared" and could never tell the
    /// self-dup branch's own no-op-preserves-whatever-was-there behavior
    /// apart from the fix's explicit clear: both would land on the same
    /// end state by accident, not because the code under test did
    /// anything. Confirmed falsifiable by hand: reverting
    /// `relay_stdin_fd`'s self-dup branch to a plain
    /// `dup2(source_fd, &mut target)` (dup2-onto-self, a documented no-op
    /// that leaves whatever `FD_CLOEXEC` state was already there
    /// untouched) makes this test fail; the real fix
    /// (`fcntl_setfd(FdFlags::empty())`) passes.
    ///
    /// Seizing the process-global fd slot 3 can't happen in the shared
    /// `--lib` test binary's process: `task test` runs that binary
    /// multi-threaded, and sibling tests elsewhere in the crate (file
    /// opens in particular) can legitimately hold or want that slot at the
    /// same moment, racing this test's `dup2`/`fcntl` calls. So this
    /// function is a thin re-exec wrapper: absent the child marker env
    /// var, it spawns a *fresh* invocation of this same test binary
    /// filtered to itself alone (`--exact ... --test-threads=1`) and waits
    /// on it; only the resulting child process, which owns fd 3 with no
    /// other test running anywhere in it, does the actual seizure below.
    #[test]
    fn relay_stdin_fd_clears_cloexec_in_place_when_source_already_is_fd_3() {
        const CHILD_MARKER: &str = "VIEW_ENGINE_FD3_TEST_CHILD";
        const TEST_PATH: &str =
            "process::tests::relay_stdin_fd_clears_cloexec_in_place_when_source_already_is_fd_3";

        if std::env::var_os(CHILD_MARKER).is_none() {
            let exe = std::env::current_exe()
                .expect("the running test binary always resolves its own path");
            let status = std::process::Command::new(exe)
                .arg(TEST_PATH)
                .arg("--exact")
                .arg("--test-threads=1")
                .arg("--nocapture")
                .env(CHILD_MARKER, "1")
                .status()
                .expect("spawn the isolated child that owns fd 3 alone");
            assert!(
                status.success(),
                "the isolated fd-3 child test failed ({status:?}); its own \
                 stderr (inherited, not captured by this wrapper) carries \
                 the actual assertion failure"
            );
            return;
        }

        use rustix::fd::AsFd;
        use rustix::io::FdFlags;

        let scratch = ScratchDir::new("engine-relay-stdin-fd-unit")
            .expect("a directory for the fd under test");
        let content = scratch.join("probe.txt");
        std::fs::write(&content, "probe").expect("scratch file for the fd under test");
        let opened = std::fs::File::open(&content).expect("just wrote it");
        std::fs::remove_file(&content).ok();

        // Land the probe on a scratch fd first, never fd 3 directly, so
        // nothing here ever holds two `OwnedFd`s pointing at the same raw
        // number at once -- std aborts on drop if it catches that.
        let source: OwnedFd =
            rustix::io::fcntl_dupfd_cloexec(opened.as_fd(), 64).expect("dup onto a scratch fd");
        drop(opened);

        // Force it onto fd 3 via dup2-to-a-different-destination (clears
        // `FD_CLOEXEC` on arrival, as noted above), then explicitly set the
        // flag back so the probe starts from the state this test needs.
        // Safe here specifically because this process was spawned solely
        // to run this one test: no sibling test anywhere in it holds or
        // expects anything at fd 3.
        #[allow(unsafe_code)]
        let mut relay_fd = unsafe { OwnedFd::from_raw_fd(crate::nvim_api::STDIN_RELAY_CHILD_FD) };
        rustix::io::dup2(source.as_fd(), &mut relay_fd).expect("force the probe onto fd 3");
        drop(source);
        rustix::io::fcntl_setfd(relay_fd.as_fd(), FdFlags::CLOEXEC)
            .expect("re-arm FD_CLOEXEC before the call under test");
        assert!(
            rustix::io::fcntl_getfd(relay_fd.as_fd())
                .expect("read the flag back")
                .contains(FdFlags::CLOEXEC),
            "test setup must start with FD_CLOEXEC set, or this test can't \
             discriminate the pre-fix self-dup2 no-op from the fix"
        );

        relay_stdin_fd(crate::nvim_api::STDIN_RELAY_CHILD_FD)
            .expect("relay_stdin_fd must succeed against fd 3 with itself as the source");

        let flags_after = rustix::io::fcntl_getfd(relay_fd.as_fd()).expect("read the flag back");
        assert!(
            !flags_after.contains(FdFlags::CLOEXEC),
            "relay_stdin_fd must clear FD_CLOEXEC on fd 3 in place when the \
             source already is fd 3, or the descriptor is silently closed \
             at exec and the piped content never reaches the child -- got \
             {flags_after:?}"
        );

        // Unlike the production `pre_exec` caller this mirrors (which
        // `mem::forget`s because `exec` immediately takes the process
        // over), no `exec` follows here -- this process's only job was
        // this one test, and it's done, so close the fd deterministically
        // rather than leaking it for whatever remains of the process.
        drop(relay_fd);
    }

    fn args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// Whether [`file_operands`] reads a file out of `args` at all, which is
    /// the reading a relayed stdin is armed and stripped by.
    fn names_a_file(args: &[OsString]) -> bool {
        !file_operands(args).is_empty()
    }

    /// The outcome of a spawn, as text, so a refusal can be asserted on
    /// without an `Engine` ever existing to unwrap.
    fn spawn_outcome(cfg: EngineConfig) -> String {
        match Engine::spawn(cfg) {
            Ok(_) => String::from("the spawn was accepted"),
            Err(err) => err.to_string(),
        }
    }

    /// A relay is a descriptor of this host's own. The client's standard
    /// input is already the remote command's, and `--embed` has claimed
    /// that for the RPC channel, so there is no second descriptor at the
    /// far end for one to arrive on: accepting the pair points the remote
    /// editor at whatever happens to be open on that fd over there.
    #[test]
    fn a_remote_spawn_refuses_an_armed_stdin_relay() {
        let dev_null = std::fs::File::open("/dev/null").expect("/dev/null always opens");
        let outcome = spawn_outcome(
            EngineConfig::default()
                .with_stdin_relay(dev_null.into())
                .with_remote(RemoteSpec::new("host")),
        );
        assert!(
            outcome.contains("stdin relay"),
            "a relay a remote spawn cannot deliver must be refused, not \
             accepted and dropped, got: {outcome}"
        );
    }

    /// A destination is a host, and a client reads a leading dash as one of
    /// its own options: accepting one turns a target into local option
    /// injection, and only the client's own validation would stand in the
    /// way of it.
    #[test]
    fn a_remote_destination_that_is_not_a_hostname_is_refused() {
        let injected = spawn_outcome(
            EngineConfig::default().with_remote(RemoteSpec::new("-oProxyCommand=touch /tmp/view")),
        );
        assert!(
            injected.contains("dash"),
            "a destination the client would read as an option must be \
             refused, got: {injected}"
        );
        let empty = spawn_outcome(EngineConfig::default().with_remote(RemoteSpec::new("")));
        assert!(
            empty.contains("destination"),
            "an empty destination names no host and must be refused, got: {empty}"
        );
    }

    /// The flag view never passes, on either kind of spawn.
    ///
    /// Deciding it here means deciding it from this host's disk, which is
    /// the far side's for a remote spawn and a guess for it -- and a guess
    /// that goes the wrong way ends the replacement at nvim's hit-enter
    /// prompt on the `E305` its recovery raised. Every configuration below
    /// is one an earlier build handed `-r`; what recovers them now is
    /// [`SWAP_RECOVERY_CMD`], on the host that holds the file.
    #[test]
    fn no_spawn_view_shapes_carries_nvims_recovery_flag() {
        // read off the built command rather than off `extra_args`, so the
        // remote branch is asked about the one string its far-side shell
        // re-parses rather than about a list that never crosses. The remote
        // half splits on the join rather than searching for the quoted flag,
        // because `SWAP_RECOVERY_CMD` carries `'-r'` in its own text
        let carries = |cfg: &EngineConfig| {
            build_command(cfg, None, true)
                .expect("these configs all build a command")
                .get_args()
                .any(|arg| {
                    let text = arg.to_string_lossy();
                    text == RECOVERY_ARG || text.split(' ').any(|token| token == "'-r'")
                })
        };
        let editing = |cfg: EngineConfig| cfg.with_arg("--clean").with_arg("notes.md");

        assert!(
            !carries(&editing(EngineConfig::default())),
            "a local spawn on a file whose swap is right here still asks \
             nvim's own SwapExists answer for it"
        );
        assert!(
            !carries(&editing(
                EngineConfig::default().with_remote(RemoteSpec::new("host"))
            )),
            "a remote spawn's swap sits on a disk this host cannot stat, and \
             the flag on a guess is what ends the far replacement"
        );
        assert!(
            !carries(&editing(EngineConfig::default().with_late_attach(80, 24))),
            "a late-attaching restart is the spawn the flag used to ride"
        );
        assert!(
            carries(&editing(EngineConfig::default()).with_arg(RECOVERY_ARG)),
            "a caller's own -r is forwarded like any other passthrough \
             argument, and is the only way one reaches nvim"
        );
    }

    /// A restart's file list replaces the launch's own and keeps every
    /// option with its value, and more than one file brings the command
    /// that loads the rest.
    #[test]
    fn a_reopening_replaces_the_files_and_keeps_the_options() {
        let launched = |list: &[&str]| EngineConfig {
            extra_args: args(list),
            ..EngineConfig::default()
        };
        let open = ["/w/a.md".to_string(), "/w/b.md".to_string()];
        assert_eq!(
            launched(&["-c", "set nu", "README.md", "-u", "NONE"])
                .reopening(&open)
                .extra_args,
            args(&["-c", "set nu", "-u", "NONE", "--", "/w/a.md", "/w/b.md"])
        );
        assert!(launched(&["README.md"]).reopening(&open).reopen);
        let single = launched(&["-R", "--", "-odd", "x"]).reopening(&open[..1]);
        assert_eq!(single.extra_args, args(&["-R", "--", "/w/a.md"]));
        assert!(!single.reopen, "one file needs no reopen");
        assert_eq!(
            launched(&["README.md"]).reopening(&[]).extra_args,
            args(&["README.md"])
        );
    }

    /// The reading that names a file: a plain word nvim would open.
    #[test]
    fn a_plain_argument_is_the_file_nvim_opens() {
        assert!(names_a_file(&args(&["notes.md"])));
        assert!(names_a_file(&args(&["--clean", "-n", "notes.md"])));
        assert!(names_a_file(&args(&["-R", "notes.md", "other.md"])));
        assert!(names_a_file(&args(&["--", "-not-an-option"])));
        assert!(names_a_file(&args(&["+42", "notes.md"])));
        assert!(names_a_file(&args(&["--cmd=set nu", "notes.md"])));
        // `cmd | view -`: the dash is the buffer, and the word after one is
        // never its value
        assert!(names_a_file(&args(&["-"])));
        assert!(names_a_file(&args(&["-", "notes.md"])));
        assert!(names_a_file(&args(&["--clean", "-"])));
    }

    /// Every reading that must name nothing. The value cases are the ones
    /// that matter: a scan that mistook `NONE` for an operand would strip an
    /// argument the engine still needs back out of a restart's own list.
    #[test]
    fn an_option_value_is_never_mistaken_for_a_file() {
        assert!(!names_a_file(&args(&[])));
        assert!(!names_a_file(&args(&["--clean", "-n"])));
        assert!(!names_a_file(&args(&["-u", "NONE"])));
        assert!(!names_a_file(&args(&["--cmd", "set nu"])));
        assert!(!names_a_file(&args(&["-c", "q"])));
        assert!(!names_a_file(&args(&["--listen", "127.0.0.1:1234"])));
        assert!(!names_a_file(&args(&["-l", "script.lua", "notes.md"])));
        assert!(!names_a_file(&args(&["--"])));
        // an option this build has never heard of is assumed to consume the
        // next word, which is the reading that withholds the flag
        assert!(!names_a_file(&args(&["--future-option", "value"])));
    }

    /// The dash a caller may relay a descriptor for, told apart from the one
    /// an option is carrying. A caller that armed a relay for `-c -` would
    /// hand a live fd to a session that reads no stdin, and one that stripped
    /// that dash back out on a restart would leave `-c` holding whatever word
    /// came next.
    #[test]
    fn a_dash_is_an_operand_only_where_no_option_is_carrying_it() {
        assert_eq!(stdin_operands(&args(&["-"])), vec![0]);
        assert_eq!(stdin_operands(&args(&["--clean", "-"])), vec![1]);
        assert_eq!(stdin_operands(&args(&["-", "notes.md"])), vec![0]);
        assert_eq!(stdin_operands(&args(&["notes.md", "-"])), vec![1]);
        assert_eq!(stdin_operands(&args(&["--", "-"])), vec![1]);

        assert!(stdin_operands(&args(&[])).is_empty());
        assert!(stdin_operands(&args(&["notes.md"])).is_empty());
        assert!(
            stdin_operands(&args(&["-c", "-"])).is_empty(),
            "the dash is the command -c carries, not a buffer"
        );
        assert!(stdin_operands(&args(&["-u", "-"])).is_empty());
        assert!(
            stdin_operands(&args(&["-l", "script.lua", "-"])).is_empty(),
            "-l hands everything after it to a Lua script"
        );
        assert_eq!(
            stdin_operands(&args(&["-c", "-", "-"])),
            vec![2],
            "only the dash past the one -c consumed is an operand"
        );
    }

    /// Position is the whole guarantee here: nvim runs `--cmd` commands in
    /// the order it is given them and before it opens any file, so the
    /// autocommand must precede whatever the caller put in `extra_args`.
    #[test]
    fn every_spawn_carries_the_swap_answer_ahead_of_the_files_it_opens() {
        let command = build_command(&EngineConfig::default().with_arg("notes.md"), None, true)
            .expect("a local config always builds a command");
        let spawned: Vec<OsString> = command
            .get_args()
            .map(std::ffi::OsStr::to_os_string)
            .collect();
        assert_eq!(
            spawned,
            args(&["--embed", "--cmd", SWAP_RECOVERY_CMD, "notes.md"]),
            "the swap answer must ride every spawn, ahead of its files"
        );
    }

    /// A reopening arms the swap answer's own `--cmd` and spends no `-c`, so a
    /// launch that already carries nvim's ten still restarts, locally and
    /// over ssh.
    #[test]
    fn a_reopening_spends_no_command_slot() {
        let mut launch: Vec<&str> = Vec::new();
        for _ in 0..10 {
            launch.extend(["-c", "set nu"]);
        }
        launch.push("README.md");
        let cfg = EngineConfig {
            extra_args: args(&launch),
            ..EngineConfig::default()
        }
        .reopening(&["/w/a.md".to_string(), "/w/b.md".to_string()]);
        let spawned: Vec<OsString> = build_command(&cfg, None, true)
            .expect("a local config always builds a command")
            .get_args()
            .map(std::ffi::OsStr::to_os_string)
            .collect();
        let slots = spawned.iter().filter(|arg| *arg == "-c").count();
        assert_eq!(slots, 10, "the reopen spent a -c slot: {spawned:?}");
        let armed = format!("{SWAP_RECOVERY_CMD}{REOPEN_ARM}");
        assert_eq!(
            spawned.get(2).and_then(|arg| arg.to_str()),
            Some(armed.as_str()),
            "the reopen rides the swap answer's --cmd"
        );
        let remote = cfg.with_remote(RemoteSpec::new("host"));
        let line = remote_command_line(
            remote.remote.as_ref().expect("the remote was armed"),
            &remote,
            true,
        )
        .expect("a UTF-8 remote config always builds a line");
        assert!(
            line.to_string_lossy()
                .contains(&*String::from_utf8_lossy(&shell_quote(armed.as_bytes()))),
            "the remote spawn dropped the reopen: {line:?}"
        );
    }

    /// The two properties a live test proves end to end, pinned here as text
    /// as well, since either can be dropped by an edit that still leaves the
    /// autocommand firing and every command line unchanged: the group that
    /// survives a vimrc's `autocmd!`, and the emptiness check that leaves a
    /// live owner's swap to nvim.
    #[test]
    fn the_swap_answer_is_grouped_and_answers_only_an_unclaimed_prompt() {
        assert!(
            SWAP_RECOVERY_CMD.contains("nvim_create_augroup('view_swap_recovery'"),
            "an ungrouped autocommand is deleted by a vimrc's bare autocmd!: \
             {SWAP_RECOVERY_CMD}"
        );
        assert!(
            SWAP_RECOVERY_CMD.contains("if vim.v.swapchoice ~= '' then return end"),
            "an unconditional answer overrules nvim's own verdict on a swap \
             a live process still owns: {SWAP_RECOVERY_CMD}"
        );
    }

    /// Both terms the recovery's own redraw is conditioned on, pinned as text
    /// because dropping either leaves a session that still recovers and still
    /// answers: without the recovery term view clears a config's own startup
    /// output on every launch, and without the grid term it repaints over a
    /// report `ext_messages` had already routed to view, where the decision to
    /// take it away is view's own and not this startup's.
    #[test]
    fn the_recovery_redraw_needs_both_a_recovery_and_a_grid_message_area() {
        assert!(
            SWAP_RECOVERY_CMD
                .contains("if recovering and grid_messages() then vim.cmd('redraw') end"),
            "the recovery redraw lost a term it cannot be issued without: \
             {SWAP_RECOVERY_CMD}"
        );
    }

    /// One `--cmd`, never two: nvim caps them at ten (see [`build_command`]),
    /// and a second one spent here would come out of the caller's own budget.
    #[test]
    fn a_spawn_spends_exactly_one_cmd_argument() {
        let cfg = EngineConfig::isolated();
        let command =
            build_command(&cfg, None, true).expect("a local config always builds a command");
        fn cmd_count<'a>(args: impl Iterator<Item = &'a std::ffi::OsStr>) -> usize {
            args.filter(|arg| *arg == std::ffi::OsStr::new("--cmd"))
                .count()
        }
        let callers = cmd_count(cfg.extra_args.iter().map(OsString::as_os_str));
        assert_eq!(
            cmd_count(command.get_args()) - callers,
            1,
            "the swap answer must cost the caller one --cmd slot, no more"
        );
    }
}
