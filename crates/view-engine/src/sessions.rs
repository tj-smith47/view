//! Detachable sessions: an editor whose server outlives view, listening on
//! a socket named for the session in a directory only this user can read,
//! `<state>/view/sessions/<name>.sock`, with its pid in `<name>.pid`.
//!
//! `<state>` is `$XDG_STATE_HOME`, else `~/.local/state`: a directory that
//! outlives the user's last logout, which removes the runtime directory the
//! engine's own sockets live under ([`crate::SocketDir`]). No server of a
//! session listens on TCP: a name or
//! a path with a `:` in it is refused, since nvim reads such an address as
//! a host and a port.

use crate::handle::EngineError;
use crate::process::attach::{request_once, serves, write_once, AttachTarget, EngineAddr};
pub use crate::process::remote::far_sessions::{list_remote, stop_remote};
use crate::process::remote::session::FAR_START_STALE_MINUTES;
pub use crate::process::remote::session::{
    far_launch_within, far_waiting, launch_remote, FarSession, FarWaiting,
};
use crate::process::socket::{connect, SOCKET_PATH_MAX};
use crate::process::{Engine, EngineConfig};
use rmpv::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The directory under `<runtime>/view` that holds the sessions.
pub const SESSIONS_DIR: &str = "sessions";

/// How long a session's server has to answer a probe before it is called
/// silent.
pub const PROBE_WAIT: Duration = Duration::from_secs(1);

/// How old a `<name>.start` directory is before it is a guard nothing holds,
/// the age at which the far launch removes one as well.
const START_GUARD_STALE: Duration = Duration::from_secs(FAR_START_STALE_MINUTES * 60);

/// The name a session gets when its directory's name leaves nothing a
/// session name may hold.
const FALLBACK_NAME: &str = "session";

/// Why no session could be placed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    /// There is no state directory to keep sessions in.
    #[error("no directory to keep sessions in: set HOME or XDG_STATE_HOME")]
    NoStateDir,
    /// A directory on the way is readable by others, belongs to another
    /// user, or is not a directory.
    #[error(
        "{} {why}; view keeps sessions only in a directory of this user's own \
         that nobody else can read",
        path.display()
    )]
    NotPrivate {
        /// The directory refused.
        path: PathBuf,
        /// What is wrong with it.
        why: &'static str,
    },
    /// The sessions directory's path has a `:` in it.
    #[error("{} has a ':' in it, which the editor reads as a TCP address", path.display())]
    Colon {
        /// The path refused.
        path: PathBuf,
    },
    /// The socket's path is longer than a socket address holds.
    #[error("{} is too long for a socket address", path.display())]
    TooLong {
        /// The path refused.
        path: PathBuf,
    },
    /// A session name with a character outside the ones a name may hold, or
    /// opening with `-`.
    #[error(
        "{name:?} is not a session name: use letters, digits, '.', '_' and \
         '-', with no '-' first"
    )]
    BadName {
        /// The name refused.
        name: String,
    },
    /// The filesystem refused a step.
    #[error("{}: {source}", path.display())]
    Io {
        /// The path the step was on.
        path: PathBuf,
        /// The filesystem's error.
        source: std::io::Error,
    },
}

/// A session's place: its name, the socket its server listens on and the
/// file its server's pid is kept in. Made only by [`allocate`], which hands
/// it over holding the name's lock, an exclusive `flock` on `<name>.lock`
/// that the spawn keeps until its server is attached and lets go of then.
#[derive(Debug, Clone)]
pub struct SessionSlot {
    name: String,
    sock: PathBuf,
    pid_file: PathBuf,
    lock_file: PathBuf,
    held: Arc<Mutex<Option<std::fs::File>>>,
}

impl SessionSlot {
    /// The session's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The socket the session's server listens on.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.sock
    }

    /// The file the session's server's pid is kept in.
    #[must_use]
    pub fn pid_file(&self) -> &Path {
        &self.pid_file
    }

    /// Removes the socket once no server answers on it, and the pid file
    /// when it names `server`, holding the name's lock while it does, and
    /// says whether the socket is gone. A server still running, or another
    /// view holding the lock, keeps both; a pid file naming another server
    /// is kept.
    pub fn release_if_gone(&self, server: u32) -> bool {
        let Ok(Some(_lock)) = self.lock() else {
            return false;
        };
        if state(&self.sock) == Place::Taken {
            return false;
        }
        let _ = std::fs::remove_file(&self.sock);
        if recorded_pid(&self.pid_file) == Some(server) {
            let _ = std::fs::remove_file(&self.pid_file);
        }
        true
    }

    /// Ends the session after its server announced a quit: waits up to
    /// `grace` for `server` to exit, then kills it while it is still the
    /// process answering on the socket, and clears the slot as
    /// [`release_if_gone`](Self::release_if_gone) does.
    pub fn finish_quit(&self, server: u32, grace: std::time::Duration) {
        self.end(server, grace, true);
    }

    /// Waits up to `grace` for `server` to exit, kills it then when
    /// `signal` and it still serves the socket, and clears the slot.
    fn end(&self, server: u32, grace: std::time::Duration, signal: bool) {
        // the wait reads the pid and the path alone: a server hung on its
        // way out accepts nothing, and every connect would take a place in
        // its queue until the one that checks its pid finds none left
        let exited = || !view_proc::pid_running(server) || !self.sock.exists();
        if !wait_for(grace, exited)
            && signal
            && matches!(
                view_proc::kill_pid(server, || serves(&self.sock, server)),
                Ok(true)
            )
        {
            wait_for(grace, || !view_proc::pid_running(server));
        }
        self.release_if_gone(server);
    }

    /// Asks the session's server for
    /// [`SESSION_INFO_LUA`](crate::nvim_api::SESSION_INFO_LUA) within
    /// `within`. `None` when nothing listens on the socket.
    #[must_use]
    pub fn probe(&self, within: Duration) -> Option<Status> {
        probe_at(&self.sock, within).map(|status| match status {
            Status::Silent { .. } => Status::Silent {
                pid: recorded_pid(&self.pid_file),
            },
            answers @ Status::Answers(_) => answers,
        })
    }

    /// Whether the server on the session's socket is a restarted one still
    /// waiting for its UI: no view holds the name's lock, and the server
    /// answers within `within`, holds no UI, and has written no pid file,
    /// which it does once a UI attaches.
    #[must_use]
    pub fn waits_for_ui(&self, within: Duration) -> bool {
        // a view starting a server under the name holds the lock until its
        // UI is attached, and its server answers with none meanwhile
        let Ok(Some(_lock)) = try_lock(&self.lock_file) else {
            return false;
        };
        if !self.sock.exists() || self.pid_file.exists() {
            return false;
        }
        matches!(self.probe(within), Some(Status::Answers(info)) if info.uis() == 0)
    }

    /// Removes a dead server's socket and pid file under the name's lock,
    /// and leaves both while another view holds it.
    pub fn sweep(&self) {
        if let Ok(Some(_lock)) = self.lock() {
            self.clear_stale();
        }
    }

    /// Stops the session's server over its socket.
    ///
    /// Unforced, it sends `qa` and waits up to `within` for the reply and
    /// as long again for the server to exit, and never signals it: a server
    /// still serving the socket after that is left running. Forced, it
    /// writes `qa!` without waiting for a reply, gives the server
    /// [`JOB_KILL_GRACE`](crate::process::JOB_KILL_GRACE) to exit, and then
    /// kills it while the pid it reported, or a silent server's pid file
    /// names, still serves the socket. A socket nothing listens on is swept.
    ///
    /// # Errors
    ///
    /// [`StopError::NotRunning`] when nothing listens,
    /// [`StopError::Unsaved`] when buffers are modified and the stop is not
    /// forced, [`StopError::NotAnswering`] for a silent server unforced or
    /// with no pid file, [`StopError::Refused`] when the quit is refused,
    /// and [`StopError::StillRunning`] when the server outlives it all.
    pub fn stop(&self, force: bool, within: Duration) -> Result<(), StopError> {
        let server = match self.probe(within) {
            None => {
                self.sweep();
                return Err(StopError::NotRunning);
            }
            Some(Status::Answers(info)) if !force => {
                if !info.unsaved.is_empty() {
                    return Err(StopError::Unsaved(info.unsaved));
                }
                // a reply that times out is a server still running its quit,
                // which the wait below gives as long again and never signals
                let asked =
                    request_once(&self.sock, "nvim_command", vec![Value::from("qa")], within);
                if let Err(EngineError::Remote(err)) = asked {
                    return Err(StopError::Refused(remote_message(&err)));
                }
                self.end(info.pid, within, false);
                return self.stopped();
            }
            Some(Status::Answers(info)) => info.pid,
            Some(Status::Silent { pid }) => match pid {
                Some(pid) if force => pid,
                _ => return Err(StopError::NotAnswering),
            },
        };
        let _sent = write_once(&self.sock, "nvim_command", vec![Value::from("qa!")], within);
        self.end(server, crate::process::JOB_KILL_GRACE, true);
        self.stopped()
    }

    /// [`StopError::StillRunning`] while a server answers on the socket.
    fn stopped(&self) -> Result<(), StopError> {
        if state(&self.sock) == Place::Taken {
            return Err(StopError::StillRunning);
        }
        Ok(())
    }

    /// Removes a dead server's socket and pid file, whichever server the pid
    /// file names; the caller holds the name's lock. A name a far launch is
    /// starting a server under, its `<name>.start` guard younger than
    /// [`START_GUARD_STALE`], is taken; an older guard is removed.
    fn clear_stale(&self) -> bool {
        if state(&self.sock) == Place::Taken || self.far_start_held() {
            return false;
        }
        let _ = std::fs::remove_file(&self.sock);
        let _ = std::fs::remove_file(&self.pid_file);
        true
    }

    /// Whether a far launch holds this name's `<name>.start` guard, removing
    /// one older than [`START_GUARD_STALE`].
    fn far_start_held(&self) -> bool {
        let guard = self.sock.with_extension("start");
        let Ok(modified) = std::fs::metadata(&guard).and_then(|meta| meta.modified()) else {
            return false;
        };
        let age = modified.elapsed().unwrap_or_default();
        age < START_GUARD_STALE || std::fs::remove_dir(&guard).is_err()
    }

    /// The name's lock: the one [`allocate`] took, else a fresh
    /// non-blocking one, `None` while another view holds it.
    fn lock(&self) -> Result<Option<std::fs::File>, std::io::Error> {
        let held = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if held.is_some() {
            return Ok(held);
        }
        try_lock(&self.lock_file)
    }
}

/// Waits up to `bound` for `done` to hold, and says whether it did.
fn wait_for(bound: std::time::Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + bound;
    while !done() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

/// The message of an error reply, `[type, message]`.
fn remote_message(err: &Value) -> String {
    err.as_array()
        .and_then(|parts| parts.get(1))
        .and_then(Value::as_str)
        .map_or_else(|| err.to_string(), str::to_owned)
}

/// The pid a pid file holds.
fn recorded_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// An exclusive non-blocking `flock` on `path`, created mode 0600, or
/// `None` when another process holds it.
fn try_lock(path: &Path) -> Result<Option<std::fs::File>, std::io::Error> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

/// `<state>/view/sessions`, created mode 0700 when missing, `<state>` being
/// `$XDG_STATE_HOME`, else `$HOME/.local/state`.
///
/// # Errors
///
/// [`SessionError::NoStateDir`] with neither variable set,
/// [`SessionError::NotPrivate`] when the state directory or `<state>/view`
/// is a link, writable by others or another user's, or the sessions
/// directory has any permission for others, and the filesystem's refusal
/// to make them.
pub fn sessions_dir() -> Result<PathBuf, SessionError> {
    let root = state_root_from(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
        .ok_or(SessionError::NoStateDir)?;
    sessions_under(&root)
}

/// `<root>/view/sessions`, `root` and its missing parents made mode 0700.
fn sessions_under(root: &Path) -> Result<PathBuf, SessionError> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .map_err(|source| SessionError::Io {
            path: root.to_path_buf(),
            source,
        })?;
    check_private(root, 0o022)?;
    let views = root.join("view");
    private_dir(&views, 0o022)?;
    let dir = views.join(SESSIONS_DIR);
    private_dir(&dir, 0o077)?;
    Ok(dir)
}

/// The state home: `state` when set and not empty, else `.local/state`
/// under `home`. The far launch script and `FAR_SESSIONS_LUA` spell the
/// same rule.
pub(crate) fn state_root_from(
    state: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    match state {
        Some(state) if !state.is_empty() => Some(PathBuf::from(state)),
        _ => home
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(".local").join("state")),
    }
}

/// The session name for a launch in `cwd`: the directory's own name with
/// every character a name may not hold removed, and the dashes it opens
/// with, or `session` when nothing is left.
#[must_use]
pub fn session_name_for(cwd: &Path) -> String {
    let base = cwd
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name: String = base.chars().filter(|&c| name_char(c)).collect();
    let name = name.trim_start_matches('-');
    if name.chars().all(|c| c == '.') {
        FALLBACK_NAME.to_string()
    } else {
        name.to_owned()
    }
}

/// The first free slot for a session called `base`: `base` itself, then
/// `base-2`, `base-3` and on while a server answers on the name or another
/// view holds the name's lock. A socket nothing answers on is a server that
/// died, and its name is reused. The slot holds its name's lock.
///
/// # Errors
///
/// [`SessionError::BadName`] for a name holding anything but letters,
/// digits, `.`, `_` and `-`, or opening with `-`, [`sessions_dir`]'s,
/// [`SessionError::Colon`] for a sessions directory with a `:` in its path,
/// and [`SessionError::TooLong`] when the socket's path would not fit a
/// socket address.
pub fn allocate(base: &str) -> Result<SessionSlot, SessionError> {
    allocate_in(&sessions_dir()?, base)
}

pub(crate) fn allocate_in(dir: &Path, base: &str) -> Result<SessionSlot, SessionError> {
    check_name(dir, base)?;
    let mut n = 1u32;
    loop {
        let name = if n == 1 {
            base.to_string()
        } else {
            format!("{base}-{n}")
        };
        let slot = slot_in(dir, name)?;
        let lock = try_lock(&slot.lock_file).map_err(|source| SessionError::Io {
            path: slot.lock_file.clone(),
            source,
        })?;
        if let Some(lock) = lock.filter(|_| slot.clear_stale()) {
            *slot.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(lock);
            return Ok(slot);
        }
        n = n.saturating_add(1);
    }
}

/// Refuses a session name that is empty, holds anything but letters,
/// digits, `.`, `_` and `-`, or opens with `-`, on this host or another.
///
/// # Errors
///
/// [`SessionError::BadName`] naming the name refused.
pub fn check_session_name(name: &str) -> Result<(), SessionError> {
    if !valid_name(name) {
        return Err(SessionError::BadName {
            name: name.to_string(),
        });
    }
    Ok(())
}

/// Refuses a name holding anything but name characters, and a sessions
/// directory with a `:` in its path.
fn check_name(dir: &Path, name: &str) -> Result<(), SessionError> {
    check_session_name(name)?;
    if dir.to_string_lossy().contains(':') {
        return Err(SessionError::Colon {
            path: dir.to_path_buf(),
        });
    }
    Ok(())
}

/// The slot of the session `name` in `dir`, its lock not taken.
fn slot_in(dir: &Path, name: String) -> Result<SessionSlot, SessionError> {
    let sock = dir.join(format!("{name}.sock"));
    if sock.as_os_str().len() >= SOCKET_PATH_MAX {
        return Err(SessionError::TooLong { path: sock });
    }
    Ok(SessionSlot {
        pid_file: dir.join(format!("{name}.pid")),
        lock_file: dir.join(format!("{name}.lock")),
        held: Arc::default(),
        sock,
        name,
    })
}

/// The slot of the session called `name`, whether or not its server runs,
/// for a probe, a stop or an attach. Its lock is not taken.
///
/// # Errors
///
/// [`allocate`]'s, apart from a taken name.
pub fn find(name: &str) -> Result<SessionSlot, SessionError> {
    find_in(&sessions_dir()?, name)
}

fn find_in(dir: &Path, name: &str) -> Result<SessionSlot, SessionError> {
    check_name(dir, name)?;
    slot_in(dir, name.to_string())
}

/// The sessions of this user on this host, sorted by name, each probed
/// within `within`, all of them at once. A socket nothing listens on is a
/// server that died: its socket and pid file are removed, under the name's
/// lock, and it is not listed. A server that does not answer is listed and
/// kept.
///
/// # Errors
///
/// [`sessions_dir`]'s, and the filesystem's refusal to read it.
pub fn list(within: Duration) -> Result<Vec<Listed>, SessionError> {
    list_in(&sessions_dir()?, within)
}

fn list_in(dir: &Path, within: Duration) -> Result<Vec<Listed>, SessionError> {
    let io = |source| SessionError::Io {
        path: dir.to_path_buf(),
        source,
    };
    let mut slots = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let file = entry.map_err(io)?.file_name();
        let file = file.to_string_lossy();
        if let Some(name) = file.strip_suffix(".sock") {
            if let Ok(slot) = find_in(dir, name) {
                slots.push(slot);
            }
        }
    }
    slots.sort_by(|a, b| a.name.cmp(&b.name));
    let probes: Vec<Option<Status>> = std::thread::scope(|scope| {
        let running: Vec<_> = slots
            .iter()
            .map(|slot| scope.spawn(move || slot.probe(within)))
            .collect();
        running
            .into_iter()
            .map(|probe| probe.join().unwrap_or(None))
            .collect()
    });
    let mut listed = Vec::new();
    for (slot, probe) in slots.into_iter().zip(probes) {
        match probe {
            Some(status) => listed.push(Listed {
                name: slot.name,
                sock: slot.sock,
                status,
            }),
            None => slot.sweep(),
        }
    }
    Ok(listed)
}

/// Asks the server listening on `sock` for
/// [`SESSION_INFO_LUA`](crate::nvim_api::SESSION_INFO_LUA) within `within`.
/// `None` when nothing listens there; a silent server's pid is unknown.
#[must_use]
pub fn probe_at(sock: &Path, within: Duration) -> Option<Status> {
    let chunk = Value::from(crate::nvim_api::SESSION_INFO_LUA);
    let reply = request_once(
        sock,
        "nvim_exec_lua",
        vec![chunk, Value::Array(Vec::new())],
        within,
    );
    match reply {
        Ok(reply) => Some(
            SessionInfo::from_reply(&reply).map_or(Status::Silent { pid: None }, Status::Answers),
        ),
        Err(EngineError::Io(err))
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            None
        }
        Err(_) => Some(Status::Silent { pid: None }),
    }
}

/// What a session's server reported about itself through
/// [`SESSION_INFO_LUA`](crate::nvim_api::SESSION_INFO_LUA).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pid: u32,
    cwd: PathBuf,
    unsaved: Vec<String>,
    uis: u64,
}

impl SessionInfo {
    /// The server's pid.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The server's global working directory.
    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The names of the modified buffers, relative to [`cwd`](Self::cwd).
    #[must_use]
    pub fn unsaved(&self) -> &[String] {
        &self.unsaved
    }

    /// How many UIs are attached.
    #[must_use]
    pub fn uis(&self) -> u64 {
        self.uis
    }

    /// The table the chunk returns, or `None` for anything else.
    pub(crate) fn from_reply(reply: &Value) -> Option<Self> {
        let field = |key: &str| {
            reply
                .as_map()?
                .iter()
                .find(|(k, _)| k.as_str() == Some(key))
                .map(|(_, v)| v)
        };
        let unsaved = match field("unsaved")? {
            Value::Array(names) => names
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?,
            // an empty Lua table crosses as an empty map
            Value::Map(entries) if entries.is_empty() => Vec::new(),
            _ => return None,
        };
        Some(Self {
            pid: u32::try_from(field("pid")?.as_u64()?).ok()?,
            cwd: PathBuf::from(field("cwd")?.as_str()?),
            unsaved,
            uis: field("uis")?.as_u64()?,
        })
    }
}

/// What a probe of a session's socket found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The server answered.
    Answers(SessionInfo),
    /// Something accepts on the socket and gave no answer in time.
    Silent {
        /// The pid the session's pid file holds.
        pid: Option<u32>,
    },
}

/// A session [`list`] found running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    name: String,
    sock: PathBuf,
    status: Status,
}

impl Listed {
    /// A session a far host's list reported, its socket a path there.
    pub(crate) fn far(name: String, sock: PathBuf, status: Status) -> Self {
        Self { name, sock, status }
    }

    /// The session's socket, on the host it was listed on.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.sock
    }

    /// The session's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What its probe found.
    #[must_use]
    pub fn status(&self) -> &Status {
        &self.status
    }
}

/// Why [`SessionSlot::stop`] left a session running, or found none.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StopError {
    /// Nothing listens on the session's socket.
    #[error("no server listens on its socket")]
    NotRunning,
    /// Buffers hold unsaved changes and the stop was not forced.
    #[error("it has unsaved changes: {}", .0.join(", "))]
    Unsaved(Vec<String>),
    /// The server gave no answer in time and the stop was not forced, or
    /// no pid file names it.
    #[error("its server does not answer")]
    NotAnswering,
    /// The server refused the quit.
    #[error("its server refused to quit: {0}")]
    Refused(String),
    /// The server still runs after the quit, and after the kill when one
    /// was sent.
    #[error("its server is still running")]
    StillRunning,
    /// A forced stop of a server on another host that host cannot confirm
    /// serves the session's socket, so no signal was sent.
    #[error("its far host cannot confirm which process serves it")]
    Unconfirmed,
}

/// Whether `name` is a session name: not empty, only [`name_char`]s, and
/// no `-` first, which `view --connect NAME` would read as a flag.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && name.chars().all(name_char)
}

pub(crate) fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// What stands at a session's socket path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Nothing, or a socket nothing answers on.
    Free,
    /// A server answering, or a file that is no socket.
    Taken,
}

fn state(sock: &Path) -> Place {
    use std::os::unix::fs::FileTypeExt;
    let Ok(meta) = std::fs::symlink_metadata(sock) else {
        return Place::Free;
    };
    let refused = matches!(
        connect(sock).err(),
        Some(rustix::io::Errno::CONNREFUSED | rustix::io::Errno::NOENT)
    );
    if meta.file_type().is_socket() && refused {
        Place::Free
    } else {
        Place::Taken
    }
}

/// Makes `dir` mode 0700 when it is missing, then refuses it as
/// [`check_private`] does.
fn private_dir(dir: &Path, mask: u32) -> Result<(), SessionError> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(source) => {
            return Err(SessionError::Io {
                path: dir.to_path_buf(),
                source,
            })
        }
    }
    check_private(dir, mask)
}

/// Refuses `dir` unless it is a directory (a link is refused), owned by
/// this user and with none of the permission bits in `mask`.
fn check_private(dir: &Path, mask: u32) -> Result<(), SessionError> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir).map_err(|source| SessionError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let euid = rustix::process::geteuid().as_raw();
    match refusal(meta.is_dir(), meta.uid(), meta.mode(), euid, mask) {
        None => Ok(()),
        Some(why) => Err(SessionError::NotPrivate {
            path: dir.to_path_buf(),
            why,
        }),
    }
}

fn refusal(is_dir: bool, uid: u32, mode: u32, euid: u32, mask: u32) -> Option<&'static str> {
    if !is_dir {
        Some("is not a directory")
    } else if uid != euid {
        Some("belongs to another user")
    } else if mode & mask != 0 {
        Some("is open to other users")
    } else {
        None
    }
}

/// Starts the server of `slot` and attaches to it: `nvim --headless
/// --listen <socket>` in a session of its own and untied from view, with
/// its pid written beside the socket. A socket a dead server left at the name
/// is removed first, so a session that died starts again under its name.
///
/// The attach is [`Engine::attach`]'s, detachable, and the late-attach
/// chunk the server runs at startup waits for `g:view_channels`, which is
/// set here once the handshake is done, together with the hook that undoes
/// what view installs once its channel leaves.
///
/// The name's lock is held from before the socket is checked until
/// `g:view_channels` is set, and the attached server has to answer
/// `getpid()` with the pid spawned here.
///
/// # Errors
///
/// `EngineError::Io` when another view holds the name's lock, the slot's
/// socket is taken by a running server, the cfg asks for a remote spawn or
/// a stdin relay, the process cannot be started, or the server attached to
/// is another than the one spawned, and [`Engine::attach`]'s. A server that
/// started and could not be attached to is killed, and its pid file
/// removed.
pub(crate) fn spawn_server(cfg: &EngineConfig, slot: &SessionSlot) -> Result<Engine, EngineError> {
    let refuse = |why: String| Err(EngineError::Io(std::io::Error::other(why)));
    if cfg.remote().is_some() {
        return refuse("a detachable session runs on this host".into());
    }
    if cfg.stdin_relay_requested() {
        return refuse("a detachable session cannot read standard input".into());
    }
    let Some(_lock) = slot.lock()? else {
        return refuse(format!("another view is starting session {}", slot.name));
    };
    if !slot.clear_stale() {
        return refuse(format!(
            "a server already answers at {}",
            slot.sock.display()
        ));
    }
    let server = view_proc::spawn_detached(crate::process::local_command(cfg, None)?)?;
    let pid = server.pid();
    let target = AttachTarget::new(EngineAddr::Socket(slot.sock.clone()), true);
    let attached =
        Engine::attach(&target, cfg).and_then(|engine| ready_started(engine, pid, &slot.sock, cfg));
    if attached.is_err() {
        let _ = server.kill_group();
        let _ = std::fs::remove_file(&slot.pid_file);
    }
    attached
}

/// Readies `engine`, attached to the server just started as `pid` on
/// `sock`: refused unless `pid` answers, then `g:view_channels` is set,
/// which the server's late-attach chunk waits for, and the hook that undoes
/// what view installs once its channel leaves is armed.
fn ready_started(
    engine: Engine,
    pid: u32,
    sock: &Path,
    cfg: &EngineConfig,
) -> Result<Engine, EngineError> {
    if engine.pid() != pid {
        return Err(EngineError::Io(std::io::Error::other(format!(
            "{} is served by another server than the one started",
            sock.display()
        ))));
    }
    let id = Value::from(engine.api_info.channel_id);
    let set = vec![Value::from("view_channels"), Value::Array(vec![id.clone()])];
    engine
        .handle
        .request_timeout("nvim_set_var", set, cfg.handshake_timeout)?;
    // the spawn's own startup registers the bridge, so the hook that undoes
    // it when view's channel leaves is armed here
    engine.handle.request_timeout(
        "nvim_exec_lua",
        vec![
            Value::from(crate::nvim_api::CHANNEL_LEAVE_CHUNK),
            Value::Array(vec![id]),
        ],
        cfg.handshake_timeout,
    )?;
    Ok(engine)
}

/// Attaches to the running server `target` as view's engine: the attach is
/// [`Engine::attach`]'s, the server is asked to send its windows whole to
/// the next UI, `rows` high as the cfg's late attach names, and readied as
/// a reattach readies one, whose `view_vim_enter` takes the path a spawn's
/// `VimEnter` takes. Nothing is armed on it: a server view did not start
/// is never ended by view. A far server [`launch_remote`] just started is
/// readied as a spawn's own server is.
///
/// # Errors
///
/// [`Engine::attach`]'s, and `EngineError::Closed` once the connection's
/// writer has exited.
pub(crate) fn attach_server(
    cfg: &EngineConfig,
    target: &AttachTarget,
) -> Result<Engine, EngineError> {
    let engine = Engine::attach(target, cfg)?;
    if let Some(pid) = target.started_pid() {
        let (EngineAddr::Socket(sock) | EngineAddr::Forwarded { far: sock, .. }) = target.addr();
        return ready_started(engine, pid, sock, cfg);
    }
    if let Some((_, rows)) = cfg.late_attach() {
        // a window left out of the first redraw is a smaller loss than the
        // attach
        if let Err(err) = engine.drop_window_grids(rows, cfg.handshake_timeout) {
            crate::diagnose(|| format!("the window grids were kept: {err}"));
        }
    }
    engine.handle.reattach(engine.api_info.channel_id)?;
    Ok(engine)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(label: &str) -> view_test_support::ScratchDir {
        view_test_support::ScratchDir::for_sockets(label).unwrap()
    }

    fn info_reply(unsaved: Value) -> Value {
        Value::Map(vec![
            (Value::from("pid"), Value::from(41233)),
            (Value::from("cwd"), Value::from("/home/me/notes")),
            (Value::from("unsaved"), unsaved),
            (Value::from("uis"), Value::from(1)),
        ])
    }

    #[test]
    fn session_info_reads_the_table_the_chunk_returns() {
        let info =
            SessionInfo::from_reply(&info_reply(Value::Array(vec![Value::from("notes.md")])))
                .unwrap();
        assert_eq!(info.pid(), 41233);
        assert_eq!(info.cwd(), Path::new("/home/me/notes"));
        assert_eq!(info.unsaved(), ["notes.md"]);
        assert_eq!(info.uis(), 1);
        let none = SessionInfo::from_reply(&info_reply(Value::Map(Vec::new()))).unwrap();
        assert!(none.unsaved().is_empty(), "an empty table is no buffer");
        assert_eq!(SessionInfo::from_reply(&Value::Nil), None);
        assert_eq!(
            SessionInfo::from_reply(&info_reply(Value::from("notes.md"))),
            None
        );
    }

    #[test]
    fn list_drops_a_stale_socket_and_its_pid_file() {
        let dir = scratch("sess-list-stale");
        let sock = dir.path().join("gone.sock");
        drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
        std::fs::write(dir.path().join("gone.pid"), "1\n").unwrap();
        std::fs::write(dir.path().join("other.lock"), "").unwrap();
        assert_eq!(list_in(dir.path(), PROBE_WAIT).unwrap(), Vec::new());
        assert!(!sock.exists(), "the stale socket was kept");
        assert!(
            !dir.path().join("gone.pid").exists(),
            "the stale pid file was kept"
        );
    }

    #[test]
    fn list_shows_a_silent_server_and_keeps_it() {
        let dir = scratch("sess-list-silent");
        let sock = dir.path().join("wedged.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::fs::write(dir.path().join("wedged.pid"), "4242\n").unwrap();
        let listed = list_in(dir.path(), Duration::from_millis(200)).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name(), "wedged");
        assert_eq!(listed[0].status(), &Status::Silent { pid: Some(4242) });
        assert!(sock.exists(), "a silent server's socket was removed");
    }

    #[test]
    fn find_refuses_a_name_outside_the_name_characters() {
        let dir = scratch("sess-find");
        assert!(matches!(
            find_in(dir.path(), "a/b"),
            Err(SessionError::BadName { .. })
        ));
        let slot = find_in(dir.path(), "notes").unwrap();
        assert_eq!(slot.socket(), dir.path().join("notes.sock"));
        assert!(!slot.socket().exists(), "find made a socket");
    }

    #[test]
    fn stop_of_a_session_nothing_listens_for_is_not_running() {
        let dir = scratch("sess-stop-none");
        let slot = find_in(dir.path(), "notes").unwrap();
        drop(std::os::unix::net::UnixListener::bind(slot.socket()).unwrap());
        std::fs::write(slot.pid_file(), "1\n").unwrap();
        assert!(matches!(
            slot.stop(true, PROBE_WAIT),
            Err(StopError::NotRunning)
        ));
        assert!(!slot.socket().exists() && !slot.pid_file().exists());
    }

    #[test]
    fn stop_refuses_a_silent_server_unless_forced() {
        let dir = scratch("sess-stop-silent");
        let slot = find_in(dir.path(), "notes").unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(slot.socket()).unwrap();
        std::fs::write(slot.pid_file(), "4242\n").unwrap();
        let within = Duration::from_millis(200);
        assert!(matches!(
            slot.stop(false, within),
            Err(StopError::NotAnswering)
        ));
        assert!(slot.socket().exists() && slot.pid_file().exists());
    }

    /// The pid file alone never justifies a signal: the pid it names has
    /// to serve the socket.
    #[test]
    fn a_forced_stop_spares_a_pid_that_does_not_serve_the_socket() {
        let dir = scratch("sess-stop-spare");
        let slot = find_in(dir.path(), "notes").unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(slot.socket()).unwrap();
        let mut bystander = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::fs::write(slot.pid_file(), format!("{}\n", bystander.id())).unwrap();
        let outcome = slot.stop(true, Duration::from_millis(200));
        let alive = bystander.try_wait().unwrap().is_none();
        let _ = bystander.kill();
        let _ = bystander.wait();
        assert!(
            matches!(outcome, Err(StopError::StillRunning)),
            "{outcome:?}"
        );
        assert!(alive, "a pid that does not serve the socket was killed");
        assert!(slot.socket().exists(), "a live socket was removed");
    }

    #[test]
    fn session_name_strips_everything_but_name_characters() {
        assert_eq!(session_name_for(Path::new("/src/my notes!")), "mynotes");
        assert_eq!(session_name_for(Path::new("/src/v1.2_x-y")), "v1.2_x-y");
        assert_eq!(session_name_for(Path::new("/src/été")), "t");
        assert_eq!(session_name_for(Path::new("/")), "session");
        assert_eq!(session_name_for(Path::new("/src/..")), "session");
        assert_eq!(session_name_for(Path::new("/src/★")), "session");
    }

    /// A name a shell hands view as `--connect NAME` never opens with a
    /// dash, which the command line would read as a flag.
    #[test]
    fn a_derived_name_starts_with_no_dash() {
        assert_eq!(session_name_for(Path::new("/src/--notes")), "notes");
        assert_eq!(session_name_for(Path::new("/src/-.x")), ".x");
        assert_eq!(session_name_for(Path::new("/src/---")), "session");
        assert_eq!(session_name_for(Path::new("/src/a-b")), "a-b");
    }

    #[test]
    fn session_name_never_contains_a_colon() {
        for cwd in ["/src/host:1", "/src/:", "/src/a:b:c"] {
            let name = session_name_for(Path::new(cwd));
            assert!(!name.contains(':'), "{cwd} named {name}");
            assert!(!name.is_empty(), "{cwd}");
        }
    }

    #[test]
    fn a_name_outside_the_name_characters_is_refused() {
        let dir = scratch("sess-badname");
        for name in ["", "a:b", "a/b", "a b", "-x", "--"] {
            let err = allocate_in(dir.path(), name).unwrap_err();
            assert!(matches!(err, SessionError::BadName { .. }), "{name}: {err}");
        }
    }

    #[test]
    fn a_sessions_dir_with_a_colon_is_refused() {
        let dir = scratch("sess-colon");
        let colon = dir.path().join("a:b");
        std::fs::create_dir(&colon).unwrap();
        let err = allocate_in(&colon, "notes").unwrap_err();
        assert!(matches!(err, SessionError::Colon { .. }), "{err}");
    }

    #[test]
    fn a_socket_path_too_long_is_refused() {
        let dir = scratch("sess-long");
        let name = "n".repeat(SOCKET_PATH_MAX);
        let err = allocate_in(dir.path(), &name).unwrap_err();
        assert!(matches!(err, SessionError::TooLong { .. }), "{err}");
    }

    #[test]
    fn allocate_numbers_a_taken_name() {
        let dir = scratch("sess-taken");
        let _live = std::os::unix::net::UnixListener::bind(dir.path().join("notes.sock")).unwrap();
        let _live2 =
            std::os::unix::net::UnixListener::bind(dir.path().join("notes-2.sock")).unwrap();
        std::fs::write(dir.path().join("plain.sock"), "").unwrap();
        let slot = allocate_in(dir.path(), "notes").unwrap();
        assert_eq!(slot.name(), "notes-3");
        assert_eq!(slot.socket(), dir.path().join("notes-3.sock"));
        assert_eq!(slot.pid_file(), dir.path().join("notes-3.pid"));
        assert_eq!(allocate_in(dir.path(), "plain").unwrap().name(), "plain-2");
        assert_eq!(allocate_in(dir.path(), "free").unwrap().name(), "free");
    }

    #[test]
    fn allocate_numbers_a_name_a_far_launch_is_starting() {
        let dir = scratch("sess-starting");
        std::fs::create_dir(dir.path().join("notes.start")).unwrap();
        assert_eq!(allocate_in(dir.path(), "notes").unwrap().name(), "notes-2");
        assert!(dir.path().join("notes.start").is_dir());
    }

    #[test]
    fn allocate_removes_a_start_guard_older_than_any_launch() {
        let dir = scratch("sess-start-stale");
        let guard = dir.path().join("notes.start");
        std::fs::create_dir(&guard).unwrap();
        let old = std::time::SystemTime::now() - START_GUARD_STALE - Duration::from_secs(1);
        std::fs::File::open(&guard)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(allocate_in(dir.path(), "notes").unwrap().name(), "notes");
        assert!(!guard.exists(), "the stale guard was kept");
    }

    #[test]
    fn the_start_guard_outlives_the_far_scripts_own_wait() {
        let tenths = crate::process::remote::session::FAR_START_WAIT_TENTHS;
        let script = crate::process::remote::session::FAR_LAUNCH_SCRIPT;
        let wait = format!("[ $k -lt {tenths} ]");
        assert!(
            script.contains(&wait),
            "the script's wait is no longer {wait}"
        );
        let stale = format!("-mmin +{FAR_START_STALE_MINUTES} ");
        assert!(
            script.contains(&stale),
            "the script's stale age is no longer {stale}"
        );
        let probe = crate::process::remote::session::FAR_PROBE_WAIT_TENTHS;
        let probing = format!("[ $j -lt {probe} ]");
        assert!(
            script.contains(&probing),
            "the script's probe wait is no longer {probing}"
        );
        let held = u64::from(tenths) + u64::from(probe);
        assert!(START_GUARD_STALE > Duration::from_millis(held * 100));
    }

    #[test]
    fn allocate_reuses_a_stale_socket() {
        let dir = scratch("sess-stale");
        let sock = dir.path().join("notes.sock");
        drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
        std::fs::write(dir.path().join("notes.pid"), "1\n").unwrap();
        let slot = allocate_in(dir.path(), "notes").unwrap();
        assert_eq!(slot.name(), "notes");
        assert!(!sock.exists(), "the stale socket was kept");
        assert!(!slot.pid_file().exists(), "the stale pid file was kept");
    }

    /// A restarted server writes its pid file once a UI attaches, so one
    /// that answers with none beside its socket is waiting for a UI.
    #[test]
    fn a_server_with_no_pid_file_waits_for_its_ui() {
        let dir = scratch("sess-waiting");
        let slot = find_in(dir.path(), "notes").unwrap();
        assert!(!slot.waits_for_ui(PROBE_WAIT), "no socket, no server");
        let nvim = EngineConfig::isolated().nvim_bin;
        let server = std::process::Command::new(&nvim)
            .args(["--clean", "--headless", "--listen"])
            .arg(slot.socket())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let _server =
            view_test_support::reap::ChildGuard::new(server, slot.socket().to_string_lossy());
        assert!(
            wait_for_host(std::time::Duration::from_secs(10), || slot
                .waits_for_ui(PROBE_WAIT)),
            "a server with no pid file was not read as waiting"
        );
        let starting = try_lock(&slot.lock_file).unwrap();
        assert!(starting.is_some(), "the name's lock was held");
        assert!(
            !slot.waits_for_ui(PROBE_WAIT),
            "a server another view is still starting was read as waiting"
        );
        drop(starting);
        std::fs::write(slot.pid_file(), "1\n").unwrap();
        assert!(
            !slot.waits_for_ui(PROBE_WAIT),
            "a pid file marks a started server"
        );
    }

    #[test]
    fn a_running_servers_slot_is_kept_on_release() {
        let dir = scratch("sess-release");
        let slot = allocate_in(dir.path(), "notes").unwrap();
        let live = std::os::unix::net::UnixListener::bind(slot.socket()).unwrap();
        std::fs::write(slot.pid_file(), "1\n").unwrap();
        assert!(!slot.release_if_gone(1));
        assert!(slot.pid_file().exists());
        drop(live);
        // a child another test forks holds the listener until its exec
        assert!(wait_for_host(std::time::Duration::from_secs(5), || slot
            .release_if_gone(1)));
        assert!(!slot.pid_file().exists() && !slot.socket().exists());
    }

    #[test]
    fn a_private_dir_is_created_0700() {
        let dir = scratch("sess-mode");
        let made = dir.path().join("sessions");
        private_dir(&made, 0o077).unwrap();
        let mode = std::fs::metadata(&made).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_world_readable_private_dir_is_refused() {
        let dir = scratch("sess-open");
        let open = dir.path().join("sessions");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o744)).unwrap();
        let err = private_dir(&open, 0o077).unwrap_err();
        assert!(matches!(err, SessionError::NotPrivate { .. }), "{err}");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(check_private(&link, 0o077).is_err(), "a link was accepted");
    }

    #[test]
    fn a_directory_of_another_user_or_open_to_others_is_refused() {
        assert_eq!(refusal(true, 1000, 0o40700, 1000, 0o077), None);
        assert_eq!(
            refusal(true, 1001, 0o40700, 1000, 0o077),
            Some("belongs to another user")
        );
        assert_eq!(
            refusal(true, 1000, 0o40750, 1000, 0o077),
            Some("is open to other users")
        );
        assert_eq!(refusal(true, 1000, 0o40750, 1000, 0o022), None);
        assert_eq!(
            refusal(false, 1000, 0o100600, 1000, 0o077),
            Some("is not a directory")
        );
    }

    /// Sessions are kept under the state home, which outlives a logout:
    /// `$XDG_STATE_HOME`, else `$HOME/.local/state`.
    #[test]
    fn the_state_home_is_xdg_state_home_else_under_home() {
        let some = |value: &str| Some(std::ffi::OsString::from(value));
        assert_eq!(
            state_root_from(some("/s"), some("/h")),
            Some(PathBuf::from("/s"))
        );
        for unset in [None, some("")] {
            assert_eq!(
                state_root_from(unset, some("/h")),
                Some(PathBuf::from("/h/.local/state"))
            );
        }
        assert_eq!(state_root_from(None, some("")), None);
        assert_eq!(state_root_from(None, None), None);
    }

    /// A state home missing on a fresh host is made, its missing parents
    /// with it, mode 0700; one that is a link or open to others is refused.
    #[test]
    fn the_sessions_dir_lives_under_the_state_home() {
        let dir = scratch("sess-state");
        let root = dir.path().join("home").join(".local").join("state");
        let sessions = sessions_under(&root).unwrap();
        assert_eq!(sessions, root.join("view").join(SESSIONS_DIR));
        for made in [&root, &sessions] {
            let mode = std::fs::metadata(made).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{}", made.display());
        }
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let err = sessions_under(&link).unwrap_err();
        assert!(matches!(err, SessionError::NotPrivate { .. }), "{err}");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = sessions_under(&root).unwrap_err();
        assert!(matches!(err, SessionError::NotPrivate { .. }), "{err}");
    }

    fn refused(cfg: &EngineConfig, slot: &SessionSlot) -> String {
        // a server a refusal let through is ended on the panic below
        let _server =
            view_test_support::reap::Stray::holding(slot.socket().to_string_lossy()).if_started();
        match spawn_server(cfg, slot) {
            Ok(engine) => {
                let _ = view_proc::kill_pid(engine.pid(), || true);
                panic!("the spawn went ahead")
            }
            Err(err) => err.to_string(),
        }
    }

    #[test]
    fn a_session_spawn_refuses_a_remote_engine() {
        let dir = scratch("sess-remote");
        let slot = allocate_in(dir.path(), "work").unwrap();
        let cfg = EngineConfig::default().with_remote(crate::process::RemoteSpec::new("host"));
        let why = refused(&cfg, &slot);
        assert!(why.contains("runs on this host"), "{why}");
        assert!(!slot.pid_file().exists());
    }

    #[test]
    fn a_session_spawn_refuses_a_stdin_relay() {
        let dir = scratch("sess-stdin");
        let slot = allocate_in(dir.path(), "work").unwrap();
        let (reader, _writer) = std::io::pipe().unwrap();
        let cfg = EngineConfig::default().with_stdin_relay(reader.into());
        let why = refused(&cfg, &slot);
        assert!(why.contains("standard input"), "{why}");
        assert!(!slot.pid_file().exists());
    }

    #[test]
    fn a_session_spawn_refuses_a_socket_a_server_answers_on() {
        let dir = scratch("sess-live");
        let slot = allocate_in(dir.path(), "work").unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(slot.socket()).unwrap();
        let why = refused(&EngineConfig::default(), &slot);
        assert!(why.contains("already answers"), "{why}");
        assert!(slot.socket().exists(), "the live socket was removed");
    }

    /// A server that started and never answered is killed and its pid file
    /// removed.
    #[test]
    fn a_session_spawn_kills_a_server_it_cannot_attach_to() {
        let dir = scratch("sess-noattach");
        // every server started under the directory, ended on any exit path;
        // the one started here is killed inside the spawn, so no point exists
        // at which the test can see it running
        let _servers = view_test_support::reap::Stray::holding_dir(dir.path()).if_started();
        let slot = allocate_in(dir.path(), "work").unwrap();
        let recorded = dir.path().join("started");
        let bin =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-fixtures/nvim-mute");
        let cfg = EngineConfig::default()
            .with_nvim_bin(&bin)
            .with_env("VIEW_MUTE_PID", recorded.clone().into_os_string())
            .with_handshake_timeout(std::time::Duration::from_millis(500));
        let _ = refused(&cfg, &slot);
        assert!(!slot.pid_file().exists(), "the pid file was left");
        let pid_in = |path: &Path| -> u32 {
            std::fs::read_to_string(path)
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let pid = pid_in(&recorded);
        let child = pid_in(&dir.path().join("started.child"));
        let _child = Started(child);
        assert!(
            wait_for_host(std::time::Duration::from_secs(5), || {
                !view_proc::pid_running(pid) && !view_proc::pid_running(child)
            }),
            "the server that never answered, or its child, still runs"
        );
    }

    /// Kills a detached server a test started; the reaping thread holds
    /// its pid until it is gone, so the pid still names it.
    struct Started(u32);

    impl Drop for Started {
        fn drop(&mut self) {
            let _ = view_proc::kill_pid(self.0, || true);
        }
    }

    fn wait_for_host(bound: std::time::Duration, done: impl FnMut() -> bool) -> bool {
        wait_for(view_test_support::host_deadline(bound), done)
    }

    /// A server view never attaches to, as when view is killed between the
    /// spawn and the attach, quits once its wait for the channel runs out.
    #[test]
    fn a_session_server_nothing_attaches_to_quits_after_the_wait() {
        let dir = scratch("sess-orphan");
        let slot = allocate_in(dir.path(), "work").unwrap();
        let wait = std::time::Duration::from_millis(300);
        let cfg = EngineConfig::isolated()
            .with_late_attach(80, 24)
            .with_handshake_timeout(wait)
            .with_session(slot.clone());
        let pid = view_proc::spawn_detached(crate::process::local_command(&cfg, None).unwrap())
            .unwrap()
            .pid();
        let _started = Started(pid);
        assert!(
            wait_for_host(wait * 2 + std::time::Duration::from_secs(5), || {
                !view_proc::pid_running(pid) && !slot.socket().exists()
            }),
            "the server nothing attached to still runs"
        );
    }

    /// A far launch cannot see a local view's lock on the name, so the server
    /// it started can find the socket served by the local view's: the attach
    /// refuses once, and the local view's server and pid file are kept.
    #[test]
    fn a_far_launch_meeting_a_name_a_local_view_holds_is_refused_once() {
        let dir = scratch("sess-far-held");
        let slot = allocate_in(dir.path(), "work").unwrap();
        let cfg = EngineConfig::isolated().with_session(slot.clone());
        let local = spawn_server(&cfg, &slot).unwrap();
        let _started = Started(local.pid());
        let started = AttachTarget::started(
            EngineAddr::Socket(slot.socket().to_path_buf()),
            std::process::id(),
        );
        let Err(err) = attach_server(&cfg, &started) else {
            panic!("the far launch attached to the local view's server");
        };
        assert!(
            err.to_string()
                .contains("is served by another server than the one started"),
            "{err}"
        );
        assert!(
            view_proc::pid_running(local.pid()),
            "the local server ended"
        );
        assert!(slot.pid_file().exists(), "the local pid file was removed");
    }

    /// The pid `getpid()` answers on `sock`, over a fresh attach.
    fn served_by(sock: &Path) -> u32 {
        let target = AttachTarget::new(EngineAddr::Socket(sock.to_path_buf()), true);
        let engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        let pid = engine
            .handle
            .request_timeout(
                "nvim_call_function",
                vec![Value::from("getpid"), Value::Array(vec![])],
                std::time::Duration::from_secs(5),
            )
            .unwrap();
        u32::try_from(pid.as_u64().unwrap()).unwrap()
    }

    /// Two views started at once in one directory get a session each.
    #[test]
    fn two_sessions_started_at_once_under_one_name_get_a_name_each() {
        let dir = scratch("sess-race");
        // every server started under the directory, ended on any exit path
        let servers = view_test_support::reap::Stray::holding_dir(dir.path());
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let starts: Vec<_> = (0..2)
            .map(|_| {
                let dir = dir.path().to_path_buf();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let slot = allocate_in(&dir, "notes").unwrap();
                    let cfg = EngineConfig::isolated()
                        .with_late_attach(80, 24)
                        .with_session(slot.clone());
                    let engine = spawn_server(&cfg, &slot);
                    (slot, engine.map(|engine| engine.pid()))
                })
            })
            .collect();
        let started: Vec<_> = starts.into_iter().map(|t| t.join().unwrap()).collect();
        servers.assert_held();
        let _guards: Vec<_> = started
            .iter()
            .filter_map(|(_, pid)| pid.as_ref().ok().map(|&pid| Started(pid)))
            .collect();
        let mut names: Vec<_> = started
            .iter()
            .map(|(slot, _)| slot.name().to_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["notes", "notes-2"]);
        for (slot, pid) in &started {
            let pid = *pid.as_ref().unwrap();
            let recorded: u32 = std::fs::read_to_string(slot.pid_file())
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_eq!(recorded, pid, "{}'s pid file was overwritten", slot.name());
            assert_eq!(
                served_by(slot.socket()),
                pid,
                "{} answers for another server",
                slot.name()
            );
        }
    }

    /// A quitting view leaves a newer server's pid file of the same name.
    #[test]
    fn a_pid_file_holding_another_pid_is_kept_on_release() {
        let dir = scratch("sess-newer");
        let slot = allocate_in(dir.path(), "work").unwrap();
        drop(slot.lock().unwrap());
        std::fs::write(slot.pid_file(), "4242\n").unwrap();
        // a child another test forks holds the lock until its exec
        let free = std::time::Duration::from_secs(5);
        assert!(wait_for_host(free, || slot.release_if_gone(7)));
        assert!(
            slot.pid_file().exists(),
            "another server's pid file was removed"
        );
        drop(std::os::unix::net::UnixListener::bind(slot.socket()).unwrap());
        let mut other = None;
        assert!(wait_for_host(free, || {
            other = slot.lock().unwrap();
            other.is_some()
        }));
        assert!(
            !slot.release_if_gone(4242),
            "released under another view's lock"
        );
        assert!(slot.socket().exists() && slot.pid_file().exists());
        drop(other);
        assert!(wait_for_host(free, || slot.release_if_gone(4242)));
        assert!(!slot.socket().exists() && !slot.pid_file().exists());
    }

    /// A spawn while another view holds the name's lock starts nothing.
    #[test]
    fn a_session_spawn_refuses_a_name_another_view_is_starting() {
        let dir = scratch("sess-locked");
        let slot = allocate_in(dir.path(), "work").unwrap();
        let _other = slot.lock().unwrap().unwrap();
        let why = refused(&EngineConfig::default(), &slot);
        assert!(why.contains("another view is starting"), "{why}");
        assert!(!slot.pid_file().exists());
    }

    /// A server answering with another pid than the one spawned is refused,
    /// and the group view started is killed with it.
    #[test]
    fn a_session_spawn_refuses_a_server_that_is_not_the_one_it_started() {
        let dir = scratch("sess-forked");
        let slot = allocate_in(dir.path(), "work").unwrap();
        let bin =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-fixtures/nvim-forked");
        let wait = std::time::Duration::from_millis(1000);
        let cfg = EngineConfig::isolated()
            .with_nvim_bin(&bin)
            .with_late_attach(80, 24)
            .with_handshake_timeout(wait)
            .with_session(slot.clone());
        let why = refused(&cfg, &slot);
        assert!(why.contains("another server"), "{why}");
        assert!(!slot.pid_file().exists(), "the pid file was left");
        assert!(
            wait_for_host(wait * 2 + std::time::Duration::from_secs(5), || {
                state(slot.socket()) == Place::Free
            }),
            "the server that was not the one started still runs"
        );
    }

    #[test]
    fn a_sessions_dir_others_can_read_is_refused() {
        let dir = scratch("sess-readable");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let sessions = sessions_under(dir.path()).unwrap();
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o750)).unwrap();
        let err = sessions_under(dir.path()).unwrap_err();
        assert!(matches!(err, SessionError::NotPrivate { .. }), "{err}");
    }

    /// The `view_vim_enter` requests a server sends `engine` within a
    /// quiet window, each answered, as the `v:vim_did_enter` the server
    /// read while it asked.
    fn vim_enters(
        rx: &std::sync::mpsc::Receiver<view_core::msg::Msg>,
        engine: &Engine,
    ) -> Vec<Value> {
        let quiet = view_test_support::host_deadline(std::time::Duration::from_secs(1));
        let mut asked = Vec::new();
        // counted from the last request: a steady stream of other messages
        // would otherwise hold the window open for good
        let mut until = std::time::Instant::now() + quiet;
        while let Ok(msg) =
            rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
        {
            use view_core::msg::{EngineRequest, Msg};
            if let Msg::EngineRequest(EngineRequest::VimEnter { token, .. }) = msg {
                until = std::time::Instant::now() + quiet;
                let entered = engine
                    .handle
                    .request("nvim_eval", vec![Value::from("v:vim_did_enter")])
                    .unwrap();
                asked.push(entered);
                engine
                    .handle
                    .reply(token, view_core::msg::ReplyValue::Nil)
                    .unwrap();
            }
        }
        asked
    }

    /// The pid of the server answering at `sock`, if one does.
    fn answering(sock: &Path) -> Option<u32> {
        let target = AttachTarget::new(EngineAddr::Socket(sock.to_path_buf()), true);
        let engine = Engine::attach(&target, &EngineConfig::isolated()).ok()?;
        let pid = engine
            .handle
            .request_timeout(
                "nvim_call_function",
                vec![Value::from("getpid"), Value::Array(vec![])],
                std::time::Duration::from_secs(5),
            )
            .ok()?;
        u32::try_from(pid.as_u64()?).ok()
    }

    /// Readies the server at `sock` as a reattach does, with the UI
    /// attached behind it, and answers what it asks.
    fn readied(sock: &Path) -> (Engine, crate::DamagePump, Vec<Value>) {
        let target = AttachTarget::new(EngineAddr::Socket(sock.to_path_buf()), true);
        let mut engine = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(256);
        let (pump, cutover) = engine.start_pump(tx.clone());
        for msg in cutover.presink {
            tx.send(msg).unwrap();
        }
        engine.handle.reattach(engine.api_info.channel_id).unwrap();
        engine
            .handle
            .ui_attach_notify(80, 24, crate::nvim_api::UI_EXT_OPTIONS, false)
            .unwrap();
        let asked = vim_enters(&rx, &engine);
        (engine, pump, asked)
    }

    /// A server still waiting for its view is readied with no
    /// `view_vim_enter` of the reattach's own, and asks once, from the
    /// `VimEnter` hook its startup runs, and so does the server a
    /// `:restart` of it starts.
    #[test]
    fn a_server_still_starting_and_its_restart_each_ask_view_vim_enter_once() {
        let dir = scratch("sess-vim-enter");
        let slot = allocate_in(dir.path(), "work").unwrap();
        // the server `:restart` starts takes this socket before any pid of
        // it is known
        let servers = view_test_support::reap::Stray::holding(slot.socket().to_string_lossy());
        let cfg = EngineConfig::isolated()
            .with_late_attach(80, 24)
            .with_session(slot.clone());
        let old = view_proc::spawn_detached(crate::process::local_command(&cfg, None).unwrap())
            .unwrap()
            .pid();
        let _started = Started(old);
        assert!(
            wait_for_host(std::time::Duration::from_secs(10), || slot
                .socket()
                .exists()),
            "the server never listened"
        );
        let (engine, pump, asked) = readied(slot.socket());
        assert_eq!(
            asked,
            [Value::from(1)],
            "the server still starting asked view_vim_enter other than once at its VimEnter"
        );
        let _ = engine.handle.command("restart");
        let mut new = None;
        assert!(
            wait_for_host(std::time::Duration::from_secs(10), || {
                new = answering(slot.socket()).filter(|&pid| pid != old);
                new.is_some()
            }),
            "no restarted server answered"
        );
        let _restarted = Started(new.unwrap());
        servers.assert_held();
        drop((engine, pump));
        let (_engine, _pump, asked) = readied(slot.socket());
        assert_eq!(
            asked,
            [Value::from(1)],
            "the restarted server asked view_vim_enter other than once at its VimEnter"
        );
    }
}
