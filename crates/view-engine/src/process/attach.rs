//! Engines reached through a server's socket, and how the far side of every
//! engine ends.
//!
//! A server view did not spawn is no child of view: its pid comes from the
//! server itself at attach, and nothing can reap it. Ending it is a request
//! over the channel, and the one kill view sends it first asks the socket
//! which pid answers there.

use super::{
    exit_info_from_status, graceful_kill, wait_for_exit, Engine, EngineConfig, ShutdownOutcome,
};
use crate::handle::{EngineError, EngineHandle};
use rmpv::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use view_core::msg::ExitInfo;

/// Where a running engine answers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineAddr {
    /// A Unix socket on this host.
    Socket(PathBuf),
    /// A Unix socket on a remote host, reached through an ssh forward of
    /// its own that an attach opens and the engine ends when it drops.
    Forwarded {
        /// The host and the ssh options that reach it.
        remote: super::RemoteSpec,
        /// The socket on the remote host.
        far: PathBuf,
    },
}

impl EngineAddr {
    /// The socket `far` on the host `remote` names.
    #[must_use]
    pub fn forwarded(remote: super::RemoteSpec, far: PathBuf) -> Self {
        Self::Forwarded { remote, far }
    }
}

/// A running engine to attach to, and whether the session outlives view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachTarget {
    addr: EngineAddr,
    detachable: bool,
    started: Option<u32>,
}

impl AttachTarget {
    /// The engine at `addr`. A `detachable` one keeps running when the
    /// engine attached to it is dropped.
    #[must_use]
    pub fn new(addr: EngineAddr, detachable: bool) -> Self {
        Self {
            addr,
            detachable,
            started: None,
        }
    }

    /// The detachable session at `addr` whose server was just started as
    /// `pid`: the attach is refused unless `pid` answers, and readies the
    /// server as a spawn's attach does.
    #[must_use]
    #[cfg(unix)]
    pub(crate) fn started(addr: EngineAddr, pid: u32) -> Self {
        Self {
            addr,
            detachable: true,
            started: Some(pid),
        }
    }

    /// The pid of the server `started` names.
    #[cfg(unix)]
    pub(crate) fn started_pid(&self) -> Option<u32> {
        self.started
    }

    /// Where the engine answers.
    #[must_use]
    pub fn addr(&self) -> &EngineAddr {
        &self.addr
    }

    /// Whether the engine keeps running when the engine attached to it is
    /// dropped.
    #[must_use]
    pub fn detachable(&self) -> bool {
        self.detachable
    }
}

/// The pause between two connects to a socket nothing accepts on yet.
const CONNECT_STEP: Duration = Duration::from_millis(50);

/// How long the check before a kill gives the socket to answer.
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    ))
))]
const PID_PROBE_WAIT: Duration = Duration::from_millis(500);

/// The status of a server whose exit view cannot read.
const UNREAD: ExitInfo = ExitInfo {
    code: None,
    by_signal: false,
};

/// The process on the far side of an engine's channel.
#[derive(Clone)]
pub(crate) enum Far {
    /// A child view spawned, and reaps.
    Child(Arc<Mutex<Child>>),
    /// A server view did not spawn, by the pid it reported and the socket
    /// it answered on.
    // only a Unix socket is attached to, so no other target builds one
    #[cfg_attr(not(unix), allow(dead_code))]
    Adopted { pid: u32, sock: Arc<Path> },
    /// A server on another host, reached through an ssh forward: its pid
    /// names a process of that host, so it is never signalled, and it is
    /// gone for view once its channel is closed.
    #[cfg_attr(not(unix), allow(dead_code))]
    Forwarded { pid: u32, handle: Box<EngineHandle> },
}

impl Far {
    /// The far side's pid.
    pub(crate) fn pid(&self) -> u32 {
        match self {
            Self::Child(child) => lock(child).id(),
            Self::Adopted { pid, .. } | Self::Forwarded { pid, .. } => *pid,
        }
    }

    /// The exit once the far side is gone, `None` while it runs. An adopted
    /// server's status is never readable.
    pub(crate) fn exited(&self) -> std::io::Result<Option<ExitInfo>> {
        match self {
            Self::Child(child) => {
                Ok(view_proc::try_wait(&mut lock(child))?.map(exit_info_from_status))
            }
            Self::Adopted { pid, .. } => Ok((!view_proc::pid_running(*pid)).then_some(UNREAD)),
            Self::Forwarded { handle, .. } => Ok(handle.is_closed().then_some(UNREAD)),
        }
    }

    /// `exit`, with the status `quit` announced in place of one that could
    /// not be read, for an adopted server alone: a child's wait reads its
    /// status, and one it could not read is no clean exit.
    pub(crate) fn announced(&self, exit: ExitInfo, quit: Option<i32>) -> ExitInfo {
        match (self, exit.code) {
            (Self::Adopted { .. } | Self::Forwarded { .. }, None) => {
                ExitInfo { code: quit, ..exit }
            }
            _ => exit,
        }
    }

    /// Kills the far side: a child is killed and reaped, and its status
    /// returned. An adopted server is killed only while its socket is
    /// served by its pid, and has no status to return.
    pub(crate) fn kill(&self) -> std::io::Result<Killed> {
        match self {
            Self::Child(child) => {
                let mut child = lock(child);
                if let Some(status) = view_proc::try_wait(&mut child)? {
                    return Ok(Killed {
                        signalled: false,
                        status: Some(status),
                    });
                }
                child.kill()?;
                Ok(Killed {
                    signalled: true,
                    status: Some(view_proc::wait(&mut child)?),
                })
            }
            Self::Adopted { pid, sock } => Ok(Killed {
                signalled: view_proc::kill_pid(*pid, || serves(sock, *pid))?,
                status: None,
            }),
            Self::Forwarded { .. } => Ok(Killed {
                signalled: false,
                status: None,
            }),
        }
    }
}

/// What [`Far::kill`] did.
pub(crate) struct Killed {
    /// Whether a signal was sent.
    pub(crate) signalled: bool,
    /// A child's exit status, `None` for an adopted server.
    pub(crate) status: Option<ExitStatus>,
}

/// Whether the server listening on `sock` is `pid`, as the kernel records
/// the listener, which it answers also for a server that is stopped or
/// wedged. One connect is made: a wedged server accepts nothing, and its
/// queue holds few.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd"
))]
pub(crate) fn serves(sock: &Path, pid: u32) -> bool {
    use std::os::fd::AsFd;
    super::socket::connect(sock)
        .ok()
        .and_then(|fd| view_proc::peer_pid(fd.as_fd()))
        == Some(pid)
}

/// Whether the server listening on `sock` answers `getpid()` with `pid`
/// within `PID_PROBE_WAIT`, on a unix target whose kernel names no peer pid.
/// A server that is stopped or wedged does not answer, and is spared.
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    ))
))]
pub(crate) fn serves(sock: &Path, pid: u32) -> bool {
    answers_as(sock, pid, PID_PROBE_WAIT)
}

#[cfg(not(unix))]
pub(crate) fn serves(_sock: &Path, _pid: u32) -> bool {
    false
}

/// The child, also when a thread that held it panicked: its state is the
/// kernel's, which no panic leaves half-written.
fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An engine's far side and how a drop ends it.
pub(super) struct Link {
    far: Far,
    /// A detachable session: a drop closes the channel and nothing else.
    keep_alive: bool,
    /// The socket an attach connected through, `None` for a spawn.
    #[cfg(unix)]
    _channel: Option<Hangup>,
    /// The forward a remote server is attached through, ended with the link.
    #[cfg(unix)]
    // boxed: an engine is moved by value through every reattach, and most
    // carry no forward
    forward: Option<Box<super::remote::forward::Forward>>,
}

/// Shuts a socket down for every handle on it when dropped. The reader
/// thread holds a handle of its own and blocks in a read, so closing the
/// writer's would leave the channel open for as long as the server keeps
/// its end.
#[cfg(unix)]
pub(super) struct Hangup(std::os::unix::net::UnixStream);

#[cfg(unix)]
impl Drop for Hangup {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

impl Link {
    /// A child view spawned, ended with the engine.
    pub(super) fn owned(child: Child) -> Self {
        Self {
            far: Far::Child(Arc::new(Mutex::new(child))),
            keep_alive: false,
            #[cfg(unix)]
            _channel: None,
            #[cfg(unix)]
            forward: None,
        }
    }

    /// The far side.
    pub(super) fn far(&self) -> &Far {
        &self.far
    }

    /// Ends the forward a remote server is attached through, which removes
    /// its local socket directory, and leaves the far server as it is.
    #[cfg(unix)]
    pub(super) fn end_forward(&mut self) {
        self.forward = None;
    }

    /// [`Far::kill`], except that the far side of a detachable session is
    /// never signalled and reports what a server that is gone reports.
    pub(super) fn kill(&self) -> std::io::Result<Killed> {
        if self.keep_alive {
            return Ok(Killed {
                signalled: false,
                status: None,
            });
        }
        self.far.kill()
    }

    /// Polls until the far side has exited or `timeout` elapses.
    pub(super) fn wait_for_exit(&self, timeout: Duration) -> std::io::Result<Option<ExitInfo>> {
        match &self.far {
            Far::Child(child) => {
                Ok(wait_for_exit(&mut lock(child), timeout)?.map(exit_info_from_status))
            }
            Far::Adopted { .. } | Far::Forwarded { .. } => {
                let deadline = Instant::now() + timeout;
                loop {
                    if let Some(exit) = self.far.exited()? {
                        return Ok(Some(exit));
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(CONNECT_STEP.min(deadline - now));
                }
            }
        }
    }

    /// Ends the far side the way a drop does: nothing for a detachable
    /// session, `graceful_kill` for a child, and for an adopted server `qa`
    /// with a wait of up to `timeout`, at most `ADOPTED_QUIT_BOUND`, for its
    /// answer and again for its exit. A server that refuses the quit, does
    /// not answer within the bound, or whose channel is already closed, is
    /// left running.
    pub(super) fn end(
        &self,
        handle: &EngineHandle,
        timeout: Duration,
    ) -> std::io::Result<ExitInfo> {
        if self.keep_alive {
            return Ok(UNREAD);
        }
        self.stop(handle, timeout)
    }

    /// Ends the far side whether or not the session is detachable.
    fn stop(&self, handle: &EngineHandle, timeout: Duration) -> std::io::Result<ExitInfo> {
        match &self.far {
            Far::Child(child) => graceful_kill(handle, &mut lock(child), timeout)
                .map(|outcome| exit_info_from_status(outcome.status)),
            // a server no longer reachable cannot be asked, and is no child
            // to wait for
            Far::Adopted { .. } | Far::Forwarded { .. } if handle.is_closed() => Ok(UNREAD),
            Far::Adopted { .. } | Far::Forwarded { .. } => {
                let bound = timeout.min(super::ADOPTED_QUIT_BOUND);
                match handle.request_timeout("nvim_command", vec![Value::from("qa")], bound) {
                    // a quit that would lose unsaved changes is refused, and
                    // a server that cannot answer is left to its fuse
                    Err(EngineError::Remote(_) | EngineError::Timeout { .. }) => Ok(UNREAD),
                    _ => Ok(self.wait_for_exit(bound)?.unwrap_or(UNREAD)),
                }
            }
        }
    }

    /// [`Engine::shutdown`]'s sequence: a child's real outcome, and for an
    /// adopted server the same `qa` and wait as a drop, then an error
    /// saying no status is readable.
    pub(super) fn shutdown(
        &self,
        handle: &EngineHandle,
        timeout: Duration,
    ) -> std::io::Result<ShutdownOutcome> {
        match &self.far {
            Far::Child(child) => graceful_kill(handle, &mut lock(child), timeout),
            Far::Adopted { pid, .. } | Far::Forwarded { pid, .. } => {
                self.stop(handle, timeout)?;
                Err(not_a_child(*pid))
            }
        }
    }
}

/// The error for a status asked of a server view did not spawn.
pub(super) fn not_a_child(pid: u32) -> std::io::Error {
    std::io::Error::other(format!(
        "pid {pid} is no child of view, so its exit status cannot be read"
    ))
}

/// The error for a kill of a server view did not spawn: `NotFound` when it
/// no longer served its socket and was spared, [`not_a_child`] when it was
/// killed.
pub(super) fn adopted_kill(pid: u32, signalled: bool) -> std::io::Error {
    if signalled {
        return not_a_child(pid);
    }
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("pid {pid} no longer serves its socket, so it was not killed"),
    )
}

impl Engine {
    /// Connects to a running engine and performs the handshake a spawn
    /// does. The engine is adopted: dropping it asks it to quit with `qa`,
    /// which a server holding unsaved changes refuses, unless the target is
    /// detachable. Nothing is installed on the server;
    /// [`EngineHandle::arm_orphan_fuse`] is the caller's to send.
    ///
    /// The connect and the handshake are retried every 50 ms while nothing
    /// accepts on the socket or the channel closes before the handshake
    /// finishes, all of it inside one deadline of `cfg.handshake_timeout`.
    /// Blocks the calling thread for at most that, plus one connect wait of
    /// the socket module's when a server's queue is full, and holds no lock
    /// another thread of the engine takes.
    ///
    /// # Errors
    ///
    /// `EngineError::Io` with `TimedOut` when no handshake finished in time,
    /// naming the last refusal, the connect's own error for a refusal that
    /// is not retried, the handshake's other errors as
    /// [`spawn`](Self::spawn) returns them, and `Unsupported` off unix.
    pub fn attach(target: &AttachTarget, cfg: &EngineConfig) -> Result<Self, EngineError> {
        Self::connect(target, cfg, None)
    }

    /// Attaches to `target` in this engine's place, and hands it this
    /// engine's socket directory, default-address link included, which is
    /// not removed at any point between the two connections. A far side
    /// that answers at `target` from the same pid stays this engine's far
    /// side, so view's own child stays view's child. Any other far side is
    /// ended as a drop ends it, and the server at `target` is adopted as
    /// [`attach`](Self::attach) adopts one.
    ///
    /// `gone` is a pid that must not be the one answering: the old server
    /// at a `:restart`, which may still accept on the socket the restarted
    /// one binds. While it answers, the attach is retried.
    ///
    /// # Errors
    ///
    /// [`attach`](Self::attach)'s, with this engine handed back unchanged:
    /// its far side running, its socket directory in place.
    pub fn reattach(
        mut self,
        target: &AttachTarget,
        cfg: &EngineConfig,
        gone: Option<u32>,
    ) -> Result<Self, Box<ReattachError>> {
        let mut engine = match Self::connect(target, cfg, gone) {
            Ok(engine) => engine,
            Err(source) => {
                return Err(Box::new(ReattachError {
                    engine: self,
                    source,
                }))
            }
        };
        self.hand_over(&mut engine);
        drop(self);
        Ok(engine)
    }

    /// [`attach`](Self::attach), retried while `gone` is the pid answering,
    /// as [`reattach`](Self::reattach) retries: the connecting half of a
    /// reattach, for a caller that keeps the engine being replaced where it
    /// is until the attach is done and then calls
    /// [`hand_over`](Self::hand_over).
    ///
    /// # Errors
    ///
    /// [`attach`](Self::attach)'s.
    pub fn attach_replacing(
        target: &AttachTarget,
        cfg: &EngineConfig,
        gone: Option<u32>,
    ) -> Result<Self, EngineError> {
        Self::connect(target, cfg, gone)
    }

    /// The rest of a reattach: gives `fresh` this engine's socket
    /// directory, and this engine's far side when `fresh` answers from the
    /// same pid, so view's own child stays view's child. What this engine
    /// keeps is ended when it drops, as a drop ends it; a far side it gave
    /// away is left running.
    pub fn hand_over(&mut self, fresh: &mut Engine) {
        if let Some(socket) = self.socket.take() {
            fresh.socket = Some(socket);
        }
        if self.link.far.pid() == fresh.link.far.pid() {
            std::mem::swap(&mut fresh.link.far, &mut self.link.far);
            self.link.keep_alive = true;
        }
    }

    /// Makes the server this engine reached send the next multigrid UI,
    /// attaching `rows` high, every window whole and in its place, within
    /// `within`. A server sends a multigrid UI only the window cells that
    /// changed since the last one saw them, and no window place at the size
    /// the last one had, so a UI it has never sent the windows gets neither.
    /// A single-grid UI passing through at another height frees those
    /// grids and moves the server off that size.
    ///
    /// Nothing is done on a server another UI is attached to, which the
    /// pass would resize: there `REATTACH_CHUNK` sends the windows once the
    /// UI joins. Not for a restarted server: one starts only once
    /// a UI attaches, and has sent no UI its windows.
    ///
    /// # Errors
    ///
    /// The connect's and each request's, and `Unsupported` for an engine
    /// reached other than through a Unix socket, here or through a
    /// forward.
    pub fn drop_window_grids(&self, rows: u16, within: Duration) -> Result<(), EngineError> {
        #[cfg(unix)]
        if let Some(EngineAddr::Socket(sock)) = self.addr() {
            return pass_single_grid_ui(sock, rows, Instant::now() + within);
        }
        // a far server is reached through the forward's local end, which
        // relays every connection to it
        #[cfg(unix)]
        if let Some(forward) = &self.link.forward {
            return pass_single_grid_ui(forward.local(), rows, Instant::now() + within);
        }
        let _ = (rows, within);
        Err(EngineError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "only a server on a Unix socket, here or forwarded, keeps window grids for a UI",
        )))
    }

    /// Ends a server whose channel to view closed while it runs, as a
    /// `:connect` leaves one: asks it to quit with `qa` over a connection
    /// of its own to the server's socket, within
    /// [`ADOPTED_QUIT_BOUND`](super::ADOPTED_QUIT_BOUND) for the connect,
    /// again for the answer and again for the exit, and kills it as
    /// [`kill_exit`](Self::kill_exit) does when it refuses, as a server
    /// holding unsaved text does, or does not answer. Returns whether it
    /// was killed.
    ///
    /// # Errors
    ///
    /// [`kill_exit`](Self::kill_exit)'s, for a server that had to be
    /// killed, which for a server view did not spawn is always one.
    pub fn quit_through_socket(&mut self) -> std::io::Result<bool> {
        let bound = super::ADOPTED_QUIT_BOUND;
        if let Some(addr) = self.addr().cloned() {
            let cfg = EngineConfig::default().with_handshake_timeout(bound);
            let asked = Self::attach(&AttachTarget::new(addr, true), &cfg).and_then(|probe| {
                probe
                    .handle
                    .request_timeout("nvim_command", vec![Value::from("qa")], bound)
            });
            // a server that quits may close the channel before it answers
            let quit = matches!(asked, Ok(_) | Err(EngineError::Closed));
            if quit && self.link.wait_for_exit(bound)?.is_some() {
                return Ok(false);
            }
        }
        self.kill_exit().map(|_| true)
    }

    /// Where this engine answers: the socket a local editor listens on, or
    /// the one it was attached through. `None` for a remote editor and off
    /// unix.
    #[must_use]
    pub fn addr(&self) -> Option<&EngineAddr> {
        self.addr.as_deref()
    }

    /// Connects to `target` and performs the handshake, retrying both
    /// until `cfg.handshake_timeout` is spent while nothing accepts, the
    /// channel closes during the handshake, or `gone` answers.
    #[cfg(unix)]
    fn connect(
        target: &AttachTarget,
        cfg: &EngineConfig,
        gone: Option<u32>,
    ) -> Result<Self, EngineError> {
        let deadline = Instant::now() + cfg.handshake_timeout;
        let (mut forward, sock) = match &target.addr {
            EngineAddr::Socket(sock) => (None, sock.clone()),
            EngineAddr::Forwarded { remote, far } => {
                let forward =
                    super::remote::forward::Forward::open(remote, far, cfg.handshake_timeout)?;
                let local = forward.local().to_path_buf();
                (Some(forward), local)
            }
        };
        let sock = sock.as_path();
        // the last refusal that says more than that the time ran out
        let mut why = None;
        loop {
            let err = match Self::handshake(target, sock, deadline, cfg, &mut forward) {
                Ok(engine) if Some(engine.link.far.pid()) != gone => return Ok(engine),
                Ok(mut engine) => {
                    let pid = engine.link.far.pid();
                    engine.link.keep_alive = true;
                    drop(engine);
                    EngineError::Io(std::io::Error::new(
                        std::io::ErrorKind::AddrInUse,
                        format!("pid {pid}, the server being replaced, still answers"),
                    ))
                }
                Err(err) if retried(&err) => err,
                Err(err) => return Err(err),
            };
            if why.is_none() || !matches!(err, EngineError::Timeout { .. }) {
                why = Some(err);
            }
            let now = Instant::now();
            if now >= deadline {
                let why = why.map_or_else(String::new, |why| why.to_string());
                return Err(EngineError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "no editor answered at {} within {:?}: {why}",
                        sock.display(),
                        cfg.handshake_timeout
                    ),
                )));
            }
            std::thread::sleep(CONNECT_STEP.min(deadline - now));
        }
    }

    /// One connect and handshake, every step bounded by `deadline`.
    #[cfg(unix)]
    fn handshake(
        target: &AttachTarget,
        sock: &Path,
        deadline: Instant,
        cfg: &EngineConfig,
        forward: &mut Option<super::remote::forward::Forward>,
    ) -> Result<Self, EngineError> {
        use std::os::fd::AsFd;
        let left = || deadline.saturating_duration_since(Instant::now());
        let stream = connect_within(sock, left(), || {})?;
        let hangup = Hangup(stream.try_clone()?);
        let reader = stream.try_clone()?;
        let pipe = stream.as_fd().try_clone_to_owned().ok();
        let pump = crate::damage::PumpShared::new();
        let handle = EngineHandle::start_pumped(reader, stream, Arc::clone(&pump), pipe);
        let getpid = vec![Value::from("getpid"), Value::Array(vec![])];
        let (api_info, pid) = handle.request_pair_timeout(
            ("nvim_get_api_info", vec![]),
            ("nvim_call_function", getpid),
            left(),
            super::decode_api_info,
        )?;
        let pid = pid
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .ok_or_else(|| EngineError::Remote(Value::from("getpid() answered no pid")))?;
        let far = if forward.is_some() {
            Far::Forwarded {
                pid,
                handle: Box::new(handle.clone()),
            }
        } else {
            Far::Adopted {
                pid,
                sock: Arc::from(sock),
            }
        };
        let link = Link {
            far,
            keep_alive: target.detachable,
            _channel: Some(hangup),
            forward: forward.take().map(Box::new),
        };
        let handle = handle.with_channel_id(api_info.channel_id);
        let heartbeat = crate::heartbeat::HeartbeatWatch::default();
        super::spawn_prober(heartbeat.prober(), handle.clone());
        Ok(Self {
            handle,
            link,
            shutdown_timeout: cfg.shutdown_timeout,
            leaving: false,
            api_info,
            pump,
            heartbeat,
            command_line: Vec::new(),
            remote: None,
            socket: None,
            addr: Some(Arc::new(target.addr.clone())),
            far_listen: None,
            socket_held: false,
        })
    }

    #[cfg(not(unix))]
    fn connect(
        _target: &AttachTarget,
        _cfg: &EngineConfig,
        _gone: Option<u32>,
    ) -> Result<Self, EngineError> {
        Err(EngineError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "attaching to a running engine needs a Unix socket",
        )))
    }
}

/// Attaches a single-grid UI to the server at `sock` one row taller than
/// `rows`, whose resize redraws the server and so frees every window grid,
/// and detaches, each step bounded by `deadline`. Does nothing while
/// another UI is attached.
#[cfg(unix)]
fn pass_single_grid_ui(sock: &Path, rows: u16, deadline: Instant) -> Result<(), EngineError> {
    let left = || deadline.saturating_duration_since(Instant::now());
    let stream = connect_within(sock, left(), || {})?;
    let _hangup = Hangup(stream.try_clone()?);
    let reader = stream.try_clone()?;
    let handle = EngineHandle::start_pumped(reader, stream, crate::damage::PumpShared::new(), None);
    // the vimscript function answers for the UIs attached, where the Lua one
    // a spawn replaces never answers none
    let uis = vec![Value::from("nvim_list_uis"), Value::Array(Vec::new())];
    let (uis, cols) = handle.request_pair_timeout(
        ("nvim_call_function", uis),
        ("nvim_eval", vec![Value::from("&columns")]),
        left(),
        Ok,
    )?;
    if uis.as_array().is_some_and(|uis| !uis.is_empty()) {
        return Ok(());
    }
    let opts = crate::nvim_api::attach_options(crate::nvim_api::UI_EXT_OPTIONS);
    let size = vec![cols, Value::from(rows.saturating_add(1)), Value::Map(opts)];
    handle.request_timeout("nvim_ui_attach", size, left())?;
    handle.request_timeout("nvim_ui_detach", Vec::new(), left())?;
    Ok(())
}

/// Sends one request to the server listening on `sock`, over a connection
/// of its own that is closed afterwards, and returns its reply within
/// `within`. A socket nothing listens on is refused at once, with the
/// connect's own error.
#[cfg(unix)]
pub(crate) fn request_once(
    sock: &Path,
    method: &str,
    params: Vec<Value>,
    within: Duration,
) -> Result<Value, EngineError> {
    let fd = super::socket::connect(sock).map_err(std::io::Error::from)?;
    let stream = std::os::unix::net::UnixStream::from(fd);
    // a stopped server takes the request into its buffer and never reads
    // it, so a write that blocks is bounded too
    stream.set_write_timeout(Some(within))?;
    let _hangup = Hangup(stream.try_clone()?);
    let reader = stream.try_clone()?;
    let handle = EngineHandle::start_pumped(reader, stream, crate::damage::PumpShared::new(), None);
    handle.request_timeout(method, params, within)
}

/// Writes one request to the server listening on `sock` and returns the
/// connection, open, without reading a reply: the request is on the wire
/// when this returns. The write is bounded by `within`.
#[cfg(unix)]
pub(crate) fn write_once(
    sock: &Path,
    method: &str,
    params: Vec<Value>,
    within: Duration,
) -> Result<std::os::unix::net::UnixStream, EngineError> {
    let fd = super::socket::connect(sock).map_err(std::io::Error::from)?;
    let mut stream = std::os::unix::net::UnixStream::from(fd);
    stream.set_write_timeout(Some(within))?;
    let request = Value::Array(vec![
        Value::from(0),
        Value::from(0),
        Value::from(method),
        Value::Array(params),
    ]);
    rmpv::encode::write_value(&mut stream, &request).map_err(std::io::Error::from)?;
    Ok(stream)
}

/// A [`Engine::reattach`] that failed, holding the engine it was called on,
/// unchanged.
pub struct ReattachError {
    engine: Engine,
    source: EngineError,
}

impl ReattachError {
    /// The engine the reattach was called on, and why it failed.
    #[must_use]
    pub fn into_parts(self) -> (Engine, EngineError) {
        (self.engine, self.source)
    }
}

impl std::fmt::Debug for ReattachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReattachError")
            .field("pid", &self.engine.pid())
            .field("source", &self.source)
            .finish()
    }
}

impl std::fmt::Display for ReattachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "reattach failed: {}", self.source)
    }
}

impl std::error::Error for ReattachError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Whether a failed connect or handshake is worth another try: nothing is
/// bound yet, nothing accepts, the queue is full, the channel closed before
/// the handshake finished, as it does on a server that is exiting, or a
/// request ran out of time, which the caller's deadline then reports.
#[cfg(unix)]
fn retried(err: &EngineError) -> bool {
    use std::io::ErrorKind;
    match err {
        EngineError::Closed | EngineError::Timeout { .. } => true,
        EngineError::Io(err) => matches!(
            err.kind(),
            ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::WouldBlock
        ),
        _ => false,
    }
}

/// Connects to `sock`, retrying every [`CONNECT_STEP`] while nothing is
/// bound there or nothing accepts, until `budget` is spent. A server whose
/// queue is full holds each connect for at most the socket module's own
/// connect wait. `refused` runs once per retry.
#[cfg(unix)]
fn connect_within(
    sock: &Path,
    budget: Duration,
    mut refused: impl FnMut(),
) -> Result<std::os::unix::net::UnixStream, EngineError> {
    let deadline = Instant::now() + budget;
    loop {
        let err = match super::socket::connect(sock) {
            Ok(fd) => {
                let stream = std::os::unix::net::UnixStream::from(fd);
                // the connect's send timeout would otherwise bound every
                // write of the session
                stream.set_write_timeout(None)?;
                return Ok(stream);
            }
            Err(err) => std::io::Error::from(err),
        };
        if !retried(&EngineError::Io(std::io::Error::from(err.kind()))) {
            return Err(err.into());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(EngineError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "no editor answered at {} within {budget:?}: {err}",
                    sock.display()
                ),
            )));
        }
        refused();
        std::thread::sleep(CONNECT_STEP.min(deadline - now));
    }
}

/// The msgid of the one request [`answers_as`] sends.
#[cfg(all(
    unix,
    any(
        test,
        not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        ))
    )
))]
const PID_PROBE_MSGID: u64 = 1;

/// Whether a fresh connection to `sock` answers `getpid()` with `pid`
/// within `wait`.
#[cfg(all(
    unix,
    any(
        test,
        not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        ))
    )
))]
fn answers_as(sock: &Path, pid: u32, wait: Duration) -> bool {
    let Ok(fd) = super::socket::connect(sock) else {
        return false;
    };
    let mut stream = std::os::unix::net::UnixStream::from(fd);
    if stream.set_read_timeout(Some(wait)).is_err() || stream.set_write_timeout(Some(wait)).is_err()
    {
        return false;
    }
    let request = Value::Array(vec![
        Value::from(0),
        Value::from(PID_PROBE_MSGID),
        Value::from("nvim_call_function"),
        Value::Array(vec![Value::from("getpid"), Value::Array(vec![])]),
    ]);
    if rmpv::encode::write_value(&mut stream, &request).is_err() {
        return false;
    }
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        let Ok(Value::Array(message)) = rmpv::decode::read_value(&mut stream) else {
            return false;
        };
        if let [kind, msgid, error, result] = &message[..] {
            if kind.as_u64() == Some(1) && msgid.as_u64() == Some(PID_PROBE_MSGID) {
                return error.is_nil() && result.as_u64() == Some(u64::from(pid));
            }
        }
    }
    false
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};
    use view_test_support::ScratchDir;

    /// Only an adopted server, whose status view cannot read, takes the
    /// status its quit announced; a child keeps what its wait read.
    #[test]
    fn only_an_adopted_server_takes_the_announced_status() {
        let sleeper = Server(Command::new("sleep").arg("30").spawn().unwrap());
        let child = Far::Child(Arc::new(Mutex::new(Command::new("true").spawn().unwrap())));
        assert_eq!(child.announced(UNREAD, Some(0)).code, None);
        let adopted = Far::Adopted {
            pid: sleeper.0.id(),
            sock: Arc::from(Path::new("/view/a.sock")),
        };
        assert_eq!(adopted.announced(UNREAD, Some(3)).code, Some(3));
        let read = ExitInfo {
            code: Some(1),
            by_signal: false,
        };
        assert_eq!(adopted.announced(read, Some(0)).code, Some(1));
        if let Far::Child(child) = child {
            let _ = view_proc::wait(&mut lock(&child));
        }
    }

    /// A headless nvim listening on `sock`, killed and reaped on drop.
    struct Server(Child);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn server(sock: &Path) -> Server {
        let cfg = EngineConfig::isolated();
        let child = Command::new(&cfg.nvim_bin)
            .arg("--listen")
            .arg(sock)
            .args(["--headless", "--clean", "-n"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the pinned nvim must be on PATH");
        let server = Server(child);
        connect_within(
            sock,
            view_test_support::host_deadline(Duration::from_secs(10)),
            || {},
        )
        .expect("the server binds its socket");
        server
    }

    fn running(server: &mut Server) -> bool {
        server.0.try_wait().unwrap().is_none()
    }

    fn exited(server: &mut Server) -> ExitStatus {
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        loop {
            if let Some(status) = server.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "the server never exited");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn connect_retries_until_the_socket_is_bound() {
        let scratch = ScratchDir::for_sockets("attach-retry").unwrap();
        let sock = scratch.path().join("late.sock");
        let mut listener = None;
        let mut refusals = 0;
        let stream = connect_within(
            &sock,
            view_test_support::host_deadline(Duration::from_secs(5)),
            || {
                refusals += 1;
                if listener.is_none() {
                    listener = Some(UnixListener::bind(&sock).unwrap());
                }
            },
        )
        .expect("the connect lands once the socket is bound");
        assert_eq!(refusals, 1, "one refusal, then the bound socket accepts");
        assert_eq!(
            stream.write_timeout().unwrap(),
            None,
            "the connect's send timeout bounds the session's writes"
        );
        drop(stream);
    }

    #[test]
    fn connect_gives_up_inside_the_startup_budget() {
        let scratch = ScratchDir::for_sockets("attach-budget").unwrap();
        let sock = scratch.path().join("never.sock");
        let mut refusals = 0;
        let err = connect_within(&sock, CONNECT_STEP * 3, || refusals += 1).unwrap_err();
        let EngineError::Io(err) = err else {
            panic!("{err:?} is no connect failure");
        };
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
        assert!(refusals >= 1, "the connect was retried before it gave up");
    }

    #[test]
    fn a_connect_error_other_than_a_missing_server_is_not_retried() {
        let scratch = ScratchDir::for_sockets("attach-long").unwrap();
        let sock = scratch.path().join("x".repeat(200));
        let mut refusals = 0;
        let err = connect_within(&sock, Duration::from_secs(5), || refusals += 1).unwrap_err();
        assert_eq!(refusals, 0, "{err:?} was retried");
    }

    #[test]
    fn drop_of_a_keep_alive_link_leaves_the_server_running() {
        let scratch = ScratchDir::for_sockets("attach-keep").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let target = AttachTarget::new(EngineAddr::Socket(sock.clone()), true);
        let engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        assert_eq!(engine.pid(), server.0.id(), "the pid is the server's own");
        let other = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        let channels = |engine: &Engine| {
            engine
                .handle
                .request_timeout(
                    "nvim_eval",
                    vec![Value::from("len(nvim_list_chans())")],
                    view_test_support::host_deadline(Duration::from_secs(10)),
                )
                .unwrap()
        };
        let before = channels(&other).as_u64().unwrap();
        drop(engine);
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        while channels(&other).as_u64().unwrap() == before {
            assert!(
                Instant::now() < deadline,
                "the dropped engine's channel stayed open"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(other);
        assert!(
            running(&mut server),
            "a detachable session outlives its engine"
        );
        assert!(
            UnixListener::bind(&sock).is_err(),
            "the socket still serves"
        );
    }

    #[test]
    fn a_handshake_the_server_hangs_up_on_is_retried() {
        let scratch = ScratchDir::for_sockets("attach-hangup").unwrap();
        let sock = scratch.path().join("closing.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = Arc::clone(&done);
        let accepts = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut accepts = 0;
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                if let Ok((stream, _)) = listener.accept() {
                    accepts += 1;
                    drop(stream);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            accepts
        });
        let cfg = EngineConfig::isolated().with_handshake_timeout(Duration::from_millis(300));
        let target = AttachTarget::new(EngineAddr::Socket(sock), false);
        let attached = Engine::attach(&target, &cfg);
        done.store(true, std::sync::atomic::Ordering::Release);
        let err = match attached {
            Err(EngineError::Io(err)) => err,
            Err(other) => panic!("{other:?} is no timeout"),
            Ok(_) => panic!("a server that hangs up was attached to"),
        };
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
        assert!(accepts.join().unwrap() > 1, "the handshake was not retried");
    }

    #[test]
    fn a_server_that_must_be_gone_is_not_attached_to() {
        let scratch = ScratchDir::for_sockets("attach-gone").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let cfg = EngineConfig::isolated().with_handshake_timeout(Duration::from_millis(300));
        let target = AttachTarget::new(EngineAddr::Socket(sock), false);
        let err = match Engine::connect(&target, &cfg, Some(server.0.id())) {
            Err(EngineError::Io(err)) => err,
            Err(other) => panic!("{other:?} is no timeout"),
            Ok(_) => panic!("the server that must be gone was attached to"),
        };
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
        assert!(err.to_string().contains("still answers"), "{err}");
        assert!(running(&mut server), "the server refused is left running");
    }

    #[test]
    fn drop_of_an_adopted_link_quits_the_server() {
        let scratch = ScratchDir::for_sockets("attach-quit").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let target = AttachTarget::new(EngineAddr::Socket(sock), false);
        drop(Engine::attach(&target, &EngineConfig::isolated()).unwrap());
        let status = exited(&mut server);
        assert!(status.success(), "the server quit on qa: {status}");
    }

    #[test]
    fn drop_of_an_owned_link_kills_the_child() {
        let child = Command::new("sleep")
            .arg("30")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let link = Link::owned(child);
        let (handle, _rx) = EngineHandle::start(std::io::empty(), std::io::sink());
        let exit = link.end(&handle, Duration::ZERO).unwrap();
        assert!(exit.by_signal, "the child was killed: {exit:?}");
        assert!(link.far().exited().unwrap().is_some(), "and reaped");
    }

    /// A socket that answers the first request on it with `reply`.
    fn answering(scratch: &ScratchDir, reply: Value) -> PathBuf {
        let sock = scratch.path().join("fake.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = rmpv::decode::read_value(&mut stream);
            let _ = rmpv::encode::write_value(&mut stream, &reply);
            std::thread::sleep(Duration::from_millis(200));
        });
        sock
    }

    /// A socket whose one connection gets no reply until `batch` requests
    /// have arrived, then a reply from `answer` to each it answers, in
    /// arrival order or `reversed`, until the peer hangs up. A client that
    /// waits for a reply before sending the next of the batch finds the
    /// connection closed after `READ_BOUND`.
    fn answering_in_batches(
        scratch: &ScratchDir,
        batch: usize,
        reversed: bool,
        answer: fn(&str) -> Option<Value>,
    ) -> PathBuf {
        const READ_BOUND: Duration = Duration::from_millis(500);
        let sock = scratch.path().join("batch.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let mut batch = batch;
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(READ_BOUND)).unwrap();
            let mut arrived = 0;
            let mut held = Vec::new();
            while let Ok(Value::Array(request)) = rmpv::decode::read_value(&mut stream) {
                let msgid = request.get(1).and_then(Value::as_u64).unwrap_or_default();
                let method = request.get(2).and_then(Value::as_str).unwrap_or_default();
                arrived += 1;
                if let Some(result) = answer(method) {
                    held.push((msgid, result));
                }
                if arrived < batch {
                    continue;
                }
                arrived = 0;
                batch = 1;
                if reversed {
                    held.reverse();
                }
                for (msgid, result) in held.drain(..) {
                    let reply =
                        Value::Array(vec![Value::from(1), Value::from(msgid), Value::Nil, result]);
                    if rmpv::encode::write_value(&mut stream, &reply).is_err() {
                        return;
                    }
                }
            }
        });
        sock
    }

    fn handshake_answer(method: &str) -> Option<Value> {
        Some(match method {
            "nvim_get_api_info" => Value::Array(vec![
                Value::from(3),
                Value::Map(vec![(
                    Value::from("version"),
                    Value::Map(vec![
                        (Value::from("major"), Value::from(0)),
                        (Value::from("minor"), Value::from(12)),
                    ]),
                )]),
            ]),
            "nvim_call_function" => Value::from(4242),
            _ => Value::Nil,
        })
    }

    /// The api info and the pid are asked for together, so a far server
    /// costs the handshake one round trip for both, and each reply is
    /// matched to its own request whichever the server answers first.
    #[test]
    fn the_handshake_asks_for_the_api_info_and_the_pid_in_one_round_trip() {
        let scratch = ScratchDir::for_sockets("attach-batch").unwrap();
        let sock = answering_in_batches(&scratch, 2, true, handshake_answer);
        let wait = view_test_support::host_deadline(Duration::from_secs(2));
        let cfg = EngineConfig::isolated().with_handshake_timeout(wait);
        let target = AttachTarget::new(EngineAddr::Socket(sock), true);
        let engine = Engine::attach(&target, &cfg).unwrap();
        assert_eq!(engine.link.far.pid(), 4242);
        assert_eq!(engine.api_info.channel_id, 3);
    }

    /// A server whose api info is malformed is refused at once, without
    /// waiting on the pid it never answers: the shape error is not retried,
    /// where a pid that never comes would be retried until the handshake
    /// timeout.
    #[test]
    fn a_malformed_api_info_is_refused_without_waiting_for_the_pid() {
        let scratch = ScratchDir::for_sockets("attach-shape").unwrap();
        let sock = answering_in_batches(&scratch, 2, false, |method| {
            (method == "nvim_get_api_info").then_some(Value::Nil)
        });
        let wait = view_test_support::host_deadline(Duration::from_secs(2));
        let cfg = EngineConfig::isolated().with_handshake_timeout(wait);
        let target = AttachTarget::new(EngineAddr::Socket(sock), true);
        let err = Engine::attach(&target, &cfg).err().unwrap();
        assert!(
            err.to_string().contains("unexpected api_info shape"),
            "{err}"
        );
    }

    fn pass_answer(method: &str) -> Option<Value> {
        Some(match method {
            "nvim_call_function" => Value::Array(Vec::new()),
            "nvim_eval" => Value::from(80),
            _ => Value::Nil,
        })
    }

    /// The attached UIs and the width the pass attaches at are asked for
    /// together, ahead of the pass's attach and detach.
    #[test]
    fn the_grid_pass_asks_for_the_uis_and_the_width_in_one_round_trip() {
        let scratch = ScratchDir::for_sockets("attach-pass").unwrap();
        let sock = answering_in_batches(&scratch, 2, false, pass_answer);
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(2));
        pass_single_grid_ui(&sock, 24, deadline).unwrap();
    }

    fn response(kind: u64, msgid: u64, error: Value, pid: u64) -> Value {
        Value::Array(vec![
            Value::from(kind),
            Value::from(msgid),
            error,
            Value::from(pid),
        ])
    }

    #[test]
    fn the_pid_probe_reads_only_its_own_successful_response() {
        let wait = Duration::from_millis(100);
        for (reply, expected) in [
            (response(1, PID_PROBE_MSGID, Value::Nil, 42), true),
            (response(1, PID_PROBE_MSGID, Value::Nil, 43), false),
            (
                response(1, PID_PROBE_MSGID, Value::from("E5108"), 42),
                false,
            ),
            (response(1, PID_PROBE_MSGID + 1, Value::Nil, 42), false),
            (response(0, PID_PROBE_MSGID, Value::Nil, 42), false),
        ] {
            let scratch = ScratchDir::for_sockets("attach-probe").unwrap();
            let sock = answering(&scratch, reply.clone());
            assert_eq!(answers_as(&sock, 42, wait), expected, "{reply}");
        }
        let scratch = ScratchDir::for_sockets("attach-probe-none").unwrap();
        assert!(!answers_as(&scratch.path().join("none.sock"), 42, wait));
    }

    /// A socket at `path` whose queue is full, with the connections that
    /// filled it; nothing accepts them.
    #[cfg(target_os = "linux")]
    fn full_queue(path: &Path) -> Vec<std::os::fd::OwnedFd> {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
        let server = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        rustix::net::bind(&server, &SocketAddrUnix::new(path).unwrap()).unwrap();
        rustix::net::listen(&server, 0).unwrap();
        let mut held = vec![server];
        while let Ok(fd) = super::super::socket::connect(path) {
            held.push(fd);
            assert!(held.len() < 64, "a backlog of 0 never filled");
        }
        held
    }

    /// `run`'s answer, on a thread so a call that never returns fails the
    /// test at the deadline.
    #[cfg(target_os = "linux")]
    fn bounded<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(run());
        });
        rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("the call never returned")
    }

    /// The listener the kernel names is the one checked: its own pid is
    /// trusted, any other pid and a socket nothing listens on are not.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    ))]
    #[test]
    fn serves_trusts_only_the_pid_the_kernel_names_for_the_listener() {
        let scratch = ScratchDir::for_sockets("attach-serves").unwrap();
        let sock = scratch.path().join("own.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        let own = std::process::id();
        assert!(serves(&sock, own), "the listener's own pid was refused");
        assert!(!serves(&sock, own + 1), "another pid was trusted");
        assert!(!serves(&scratch.path().join("none.sock"), own));
    }

    /// Linux only: macOS refuses a connection to a full queue outright.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_connect_to_a_full_queue_gives_up_inside_its_budget() {
        let scratch = ScratchDir::for_sockets("attach-full").unwrap();
        let sock = scratch.path().join("full.sock");
        let _held = full_queue(&sock);
        let to = sock.clone();
        let met = bounded(move || connect_within(&to, CONNECT_STEP * 3, || {}).map(drop));
        let Err(EngineError::Io(err)) = met else {
            panic!("{met:?} is no connect failure");
        };
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_kill_checked_against_a_full_queue_returns_and_spares() {
        let scratch = ScratchDir::for_sockets("attach-full-kill").unwrap();
        let sock = scratch.path().join("full.sock");
        let _held = full_queue(&sock);
        let mut bystander = Server(
            Command::new("sleep")
                .arg("30")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let far = Far::Adopted {
            pid: bystander.0.id(),
            sock: Arc::from(sock.as_path()),
        };
        let killed = bounded(move || far.kill().map(|killed| killed.signalled));
        assert!(!killed.unwrap(), "a socket that never answered was trusted");
        assert!(running(&mut bystander));
    }

    #[test]
    fn kill_exit_kills_an_adopted_server_that_is_stopped() {
        let scratch = ScratchDir::for_sockets("attach-stopped").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let target = AttachTarget::new(EngineAddr::Socket(sock), false);
        let mut engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        let stopped = Command::new("kill")
            .args(["-STOP", &server.0.id().to_string()])
            .status()
            .unwrap();
        assert!(stopped.success());
        let err = engine.kill_exit().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Other, "{err}");
        let status = exited(&mut server);
        assert!(!status.success(), "the stopped server was killed: {status}");
    }

    #[test]
    fn kill_exit_never_signals_the_server_of_a_detachable_session() {
        let scratch = ScratchDir::for_sockets("attach-detachable").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let target = AttachTarget::new(EngineAddr::Socket(sock), true);
        let mut engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        let err = engine.kill_exit().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");
        drop(engine);
        assert!(
            running(&mut server),
            "the detachable session's server was killed"
        );
    }

    #[test]
    fn kill_exit_spares_an_adopted_server_that_stopped_serving() {
        let scratch = ScratchDir::for_sockets("attach-spared").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let target = AttachTarget::new(EngineAddr::Socket(sock), true);
        let mut engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        // killed and left unreaped, so its pid names no other process
        server.0.kill().unwrap();
        let pid = server.0.id();
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        while view_test_support::process_state(pid).as_deref() != Some("Z") {
            assert!(Instant::now() < deadline, "the server never exited");
            std::thread::sleep(Duration::from_millis(20));
        }
        let err = engine.kill_exit().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");
    }

    #[test]
    fn a_reaper_kills_an_adopted_server_still_serving_at_the_deadline() {
        let scratch = ScratchDir::for_sockets("attach-reap").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let target = AttachTarget::new(EngineAddr::Socket(sock), true);
        let engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        let reaper = engine.reaper();
        assert!(reaper.reap_by(Instant::now()).unwrap(), "it was not killed");
        assert!(!exited(&mut server).success());
        assert!(!reaper.reap_by(Instant::now()).unwrap(), "a gone one was");
    }

    #[test]
    fn a_wait_on_an_adopted_server_ends_at_its_timeout_or_its_exit() {
        let scratch = ScratchDir::for_sockets("attach-wait").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let target = AttachTarget::new(EngineAddr::Socket(sock), true);
        let engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        assert!(engine.link.wait_for_exit(CONNECT_STEP).unwrap().is_none());
        server.0.kill().unwrap();
        server.0.wait().unwrap();
        let exit = engine
            .link
            .wait_for_exit(view_test_support::host_deadline(Duration::from_secs(10)))
            .unwrap();
        assert!(
            matches!(exit, Some(ExitInfo { code: None, .. })),
            "a gone server reads exited: {exit:?}"
        );
    }

    #[test]
    fn a_reattach_to_another_server_ends_the_child_and_keeps_a_detachable_one() {
        let scratch = ScratchDir::for_sockets("attach-other").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
        let child = engine.pid();
        let target = AttachTarget::new(EngineAddr::Socket(sock), true);
        let engine = engine
            .reattach(&target, &EngineConfig::isolated(), None)
            .unwrap();
        assert_eq!(engine.pid(), server.0.id());
        assert!(
            !view_proc::pid_running(child),
            "view's own child outlived it"
        );
        drop(engine);
        assert!(running(&mut server), "a detachable server was ended");
    }

    #[test]
    fn an_adopted_server_is_killed_only_while_its_socket_answers_from_its_pid() {
        let scratch = ScratchDir::for_sockets("attach-kill").unwrap();
        let sock = scratch.path().join("nvim.sock");
        let mut server = server(&sock);
        let mut bystander = Server(
            Command::new("sleep")
                .arg("30")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let wrong = Far::Adopted {
            pid: bystander.0.id(),
            sock: Arc::from(sock.as_path()),
        };
        assert!(
            !wrong.kill().unwrap().signalled,
            "the bystander was signalled"
        );
        let right = Far::Adopted {
            pid: server.0.id(),
            sock: Arc::from(sock.as_path()),
        };
        assert!(
            right.exited().unwrap().is_none(),
            "a running server has no exit"
        );
        assert!(
            right.kill().unwrap().signalled,
            "the server was not signalled"
        );
        let status = exited(&mut server);
        assert!(!status.success(), "the server was killed: {status}");
        assert!(
            right.exited().unwrap().is_some(),
            "a gone server reads exited"
        );
        assert!(
            running(&mut bystander),
            "a pid the socket does not answer from is spared"
        );
    }
}
