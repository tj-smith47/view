//! Detachable sessions: an editor whose server outlives view, listening on
//! a socket named for the session in a directory only this user can read,
//! `<runtime>/view/sessions/<name>.sock`, with its pid in `<name>.pid`.
//!
//! `<runtime>` is the directory the engine's own sockets live under
//! ([`crate::SocketDir`]). No server of a session listens on TCP: a name or
//! a path with a `:` in it is refused, since nvim reads such an address as
//! a host and a port.

use crate::handle::EngineError;
use crate::process::attach::{serves, AttachTarget, EngineAddr};
use crate::process::socket::{connect, runtime_root, SOCKET_PATH_MAX};
use crate::process::{Engine, EngineConfig};
use rmpv::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The directory under `<runtime>/view` that holds the sessions.
pub const SESSIONS_DIR: &str = "sessions";

/// The name a session gets when its directory's name leaves nothing a
/// session name may hold.
const FALLBACK_NAME: &str = "session";

/// Why no session could be placed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    /// There is no runtime directory to keep sessions in.
    #[error("no runtime directory to keep sessions in: set XDG_RUNTIME_DIR")]
    NoRuntimeDir,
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
    #[error("{} has a ':' in it, which nvim reads as a TCP address", path.display())]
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
    /// A session name with a character outside the ones a name may hold.
    #[error("{name:?} is not a session name: use letters, digits, '.', '_' and '-'")]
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
        // the wait reads the pid and the path alone: a server hung on its
        // way out accepts nothing, and every connect would take a place in
        // its queue until the one that checks its pid finds none left
        let exited = || !view_proc::pid_running(server) || !self.sock.exists();
        if !wait_for(grace, exited)
            && matches!(
                view_proc::kill_pid(server, || serves(&self.sock, server)),
                Ok(true)
            )
        {
            wait_for(grace, || !view_proc::pid_running(server));
        }
        self.release_if_gone(server);
    }

    /// Removes a dead server's socket and pid file, whichever server the pid
    /// file names; the caller holds the name's lock.
    fn clear_stale(&self) -> bool {
        if state(&self.sock) == Place::Taken {
            return false;
        }
        let _ = std::fs::remove_file(&self.sock);
        let _ = std::fs::remove_file(&self.pid_file);
        true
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

/// `<runtime>/view`, created mode 0700 when missing.
///
/// # Errors
///
/// [`SessionError::NoRuntimeDir`] without a runtime directory,
/// [`SessionError::NotPrivate`] when it or the runtime directory is
/// writable by others or belongs to another user, and the filesystem's
/// refusal to make it.
pub fn runtime_dir() -> Result<PathBuf, SessionError> {
    let (root, fallback) = runtime_root().ok_or(SessionError::NoRuntimeDir)?;
    views_under(&root, fallback)
}

/// `<runtime>/view/sessions`, created mode 0700 when missing.
///
/// # Errors
///
/// [`runtime_dir`]'s, and [`SessionError::NotPrivate`] when the sessions
/// directory exists with any permission for others or another owner.
pub fn sessions_dir() -> Result<PathBuf, SessionError> {
    let (root, fallback) = runtime_root().ok_or(SessionError::NoRuntimeDir)?;
    sessions_under(&root, fallback)
}

/// `<root>/view`. A `fallback` root, the one taken without
/// `XDG_RUNTIME_DIR`, is made mode 0700 when missing; a set
/// `XDG_RUNTIME_DIR` has to exist.
fn views_under(root: &Path, fallback: bool) -> Result<PathBuf, SessionError> {
    let views = root.join("view");
    if fallback {
        private_dir(root, 0o022)?;
    } else {
        check_private(root, 0o022)?;
    }
    private_dir(&views, 0o022)?;
    Ok(views)
}

fn sessions_under(root: &Path, fallback: bool) -> Result<PathBuf, SessionError> {
    let dir = views_under(root, fallback)?.join(SESSIONS_DIR);
    private_dir(&dir, 0o077)?;
    Ok(dir)
}

/// The session name for a launch in `cwd`: the directory's own name with
/// every character a name may not hold removed, or `session` when nothing
/// is left.
#[must_use]
pub fn session_name_for(cwd: &Path) -> String {
    let base = cwd
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name: String = base.chars().filter(|&c| name_char(c)).collect();
    if name.chars().all(|c| c == '.') {
        FALLBACK_NAME.to_string()
    } else {
        name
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
/// digits, `.`, `_` and `-`, [`sessions_dir`]'s, [`SessionError::Colon`]
/// for a sessions directory with a `:` in its path, and
/// [`SessionError::TooLong`] when the socket's path would not fit a socket
/// address.
pub fn allocate(base: &str) -> Result<SessionSlot, SessionError> {
    allocate_in(&sessions_dir()?, base)
}

pub(crate) fn allocate_in(dir: &Path, base: &str) -> Result<SessionSlot, SessionError> {
    if base.is_empty() || !base.chars().all(name_char) {
        return Err(SessionError::BadName {
            name: base.to_string(),
        });
    }
    if dir.to_string_lossy().contains(':') {
        return Err(SessionError::Colon {
            path: dir.to_path_buf(),
        });
    }
    let mut n = 1u32;
    loop {
        let name = if n == 1 {
            base.to_string()
        } else {
            format!("{base}-{n}")
        };
        let sock = dir.join(format!("{name}.sock"));
        if sock.as_os_str().len() >= SOCKET_PATH_MAX {
            return Err(SessionError::TooLong { path: sock });
        }
        let slot = SessionSlot {
            pid_file: dir.join(format!("{name}.pid")),
            lock_file: dir.join(format!("{name}.lock")),
            held: Arc::default(),
            sock,
            name,
        };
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

fn name_char(c: char) -> bool {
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
/// chunk the server runs at startup waits for `g:view_channel`, which is
/// set here once the handshake is done, together with the hook that undoes
/// what view installs once its channel leaves.
///
/// The name's lock is held from before the socket is checked until
/// `g:view_channel` is set, and the attached server has to answer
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
    let server = view_proc::spawn_detached(crate::process::local_command(cfg, None))?;
    let pid = server.pid();
    if let Err(err) = std::fs::write(&slot.pid_file, format!("{pid}\n")) {
        crate::diagnose(|| format!("no pid file at {}: {err}", slot.pid_file.display()));
    }
    let target = AttachTarget::new(EngineAddr::Socket(slot.sock.clone()), true);
    let attached = Engine::attach(&target, cfg).and_then(|engine| {
        if engine.pid() != pid {
            return Err(EngineError::Io(std::io::Error::other(format!(
                "{} is served by another server than the one started",
                slot.sock.display()
            ))));
        }
        let id = Value::from(engine.api_info.channel_id);
        let set = vec![Value::from("view_channel"), id.clone()];
        engine
            .handle
            .request_timeout("nvim_set_var", set, cfg.handshake_timeout)?;
        // the spawn's own startup registers the bridge, so the hook that
        // undoes it when view's channel leaves is armed here
        engine.handle.request_timeout(
            "nvim_exec_lua",
            vec![
                Value::from(crate::nvim_api::CHANNEL_LEAVE_CHUNK),
                Value::Array(vec![id]),
            ],
            cfg.handshake_timeout,
        )?;
        Ok(engine)
    });
    if attached.is_err() {
        let _ = server.kill_group();
        let _ = std::fs::remove_file(&slot.pid_file);
    }
    attached
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(label: &str) -> view_test_support::ScratchDir {
        view_test_support::ScratchDir::for_sockets(label).unwrap()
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
        for name in ["", "a:b", "a/b", "a b"] {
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
    fn runtime_dir_is_created_0700() {
        let dir = scratch("sess-mode");
        let made = dir.path().join("sessions");
        private_dir(&made, 0o077).unwrap();
        let mode = std::fs::metadata(&made).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_world_readable_runtime_dir_is_refused() {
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

    /// Without `XDG_RUNTIME_DIR` the fallback root is made on a fresh host.
    #[test]
    fn a_missing_fallback_runtime_root_is_created_0700() {
        let dir = scratch("sess-fallback");
        let root = dir.path().join("nvim.someone");
        let missing = dir.path().join("unset");
        let err = views_under(&missing, false).unwrap_err();
        assert!(matches!(err, SessionError::Io { .. }), "{err}");
        let views = views_under(&root, true).unwrap();
        assert_eq!(views, root.join("view"));
        let mode = std::fs::metadata(&root).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let link = dir.path().join("nvim.link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let err = views_under(&link, true).unwrap_err();
        assert!(matches!(err, SessionError::NotPrivate { .. }), "{err}");
    }

    #[test]
    fn the_sessions_dir_lives_under_the_runtime_view_dir() {
        let dir = scratch("sess-rt");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let sessions = sessions_under(dir.path(), false).unwrap();
        assert_eq!(sessions, dir.path().join("view").join(SESSIONS_DIR));
        let mode = std::fs::metadata(&sessions).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = sessions_under(dir.path(), false).unwrap_err();
        assert!(matches!(err, SessionError::NotPrivate { .. }), "{err}");
    }

    fn refused(cfg: &EngineConfig, slot: &SessionSlot) -> String {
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
        let pid = view_proc::spawn_detached(crate::process::local_command(&cfg, None))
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
        let sessions = sessions_under(dir.path(), false).unwrap();
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o750)).unwrap();
        let err = sessions_under(dir.path(), false).unwrap_err();
        assert!(matches!(err, SessionError::NotPrivate { .. }), "{err}");
    }
}
