//! Where an editor's server socket lives: a directory view owns and
//! removes, so an editor that dies before it can unlink its own socket leaves
//! nothing behind in the user's runtime directory.
//!
//! nvim removes its socket on a clean quit only. Left to its default address
//! (`nvim.<pid>.0` in the runtime directory), every killed editor leaves one
//! socket behind, and a runtime directory is a tmpfs with a fixed inode count.

use super::remote::far_startup::FAR_START_REFUSED;
use super::startup_cmd::STARTUP_FILE_UNREAD;
use super::EngineConfig;
use crate::handle::EngineError;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::{Child, ChildStderr};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The variable nvim reads a server address from when no `--listen` is
/// given. `--listen` outranks it.
const LISTEN_VAR: &str = "NVIM_LISTEN_ADDRESS";

/// The socket's file name inside its directory.
const SOCKET_NAME: &str = "nvim.sock";

/// The file made in a socket directory with the directory itself. The editor
/// binds a moment later, and a cleaner that removes empty directories would
/// take the directory from under it in between.
#[cfg(unix)]
const KEEP_NAME: &str = "keep";

/// The bytes a socket path may hold, its terminating NUL included: macOS's
/// `sun_path` is 104 bytes, the shortest of the unixes view runs on.
#[cfg(unix)]
pub(crate) const SOCKET_PATH_MAX: usize = 104;

/// The far side's half of a remote spawn, run as `sh -c` with the editor's
/// program and arguments as its positional parameters.
///
/// It picks the same directory [`SocketDir::create`] picks on this host, named
/// for the shell's own pid, which `exec` hands on to the editor, and it makes
/// the same `keep` file there, since its sweep runs before the editor binds.
/// It removes every directory there whose pid is gone and whose socket is
/// missing or refuses a connection, the rule [`SocketDir::create`]'s sweep
/// keeps here: an editor in another pid namespace has a pid the far side's
/// shell cannot see.
/// The editor's own program, run headless, asks the socket, since a far side
/// has no other socket client to count on, and anything but a refusal or a
/// missing file keeps the directory. Those checks get one second in all: a
/// check still running when that second is up is killed within a tenth of a
/// second of it, and one that dies of a signal ends the checking at once.
/// The sessions directory is kept, as it is here.
/// Past either, every directory still holding a socket is kept unchecked, so
/// an editor that hangs costs the spawn one second for the whole sweep. A
/// directory with no socket is removed without a check. A path too long for
/// a socket, a directory that cannot be made, or a parent that is a link,
/// that this user does not own or that others can write to starts the editor
/// on its own default address, with nothing made or removed in it.
///
/// The second it gives the checks is [`REMOTE_SWEEP_BOUND`], and the tenth
/// is [`REMOTE_SWEEP_POLL`].
///
/// Behind the far side's startup reader, which names the chunk's file in
/// `VIEW_STARTUP_FILE`, the reader's own check finds this script's shell,
/// so the editor is checked here first: one that cannot be run removes the
/// chunk's directory and stops with status 1 and a line starting with
/// `FAR_START_REFUSED`.
pub(super) const REMOTE_LISTEN_SCRIPT: &str = concat!(
    "\
[ -z \"${VIEW_STARTUP_FILE-}\" ] || command -v \"$1\" >/dev/null || { \
case $VIEW_STARTUP_FILE in \
(*/view-startup.[!/][!/][!/][!/][!/][!/]/startup.lua) \
rm -rf \"${VIEW_STARTUP_FILE%/*}\";; esac; printf '%s: %s\\n' '",
    far_start_refused!(),
    "' \"$1 cannot be run\" >&2; exit 1; }; ",
    "\
b=${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}/nvim.${USER:-$(id -un)}}/view; \
s=$b/$$/nvim.sock; \
if [ ${#s} -lt 104 ] && (umask 077 && mkdir -p \"${b%/view}\") 2>/dev/null \
&& [ -O \"${b%/view}\" ] \
&& case $(ls -ld \"${b%/view}\") in (d????-??-*) ;; (*) false;; esac \
&& (umask 077 && mkdir -p \"$b\") 2>/dev/null && [ -O \"$b\" ] \
&& case $(ls -ld \"$b\") in (d????-??-*) ;; (*) false;; esac \
&& (umask 077 && mkdir -p \"$b/$$\" && : >\"$b/$$/keep\") 2>/dev/null; then \
t=$b/$$/late; d=; \
for e in \"$b\"/*; do p=${e##*/}; [ \"$p\" != sessions ] || continue; \
kill -0 \"${p%%.*}\" 2>/dev/null || { [ -S \"$e/nvim.sock\" ] && { \
[ -e \"$t\" ] || { [ -n \"$d\" ] || { (sleep 1; : >\"$t\") \
</dev/null >/dev/null 2>&1 & d=$!; }; \
! { VIEW_SWEEP_SOCKET=\"$e/nvim.sock\" \"$1\" --clean --headless \
-c \"lua local u = vim.uv or vim.loop local p = u.new_pipe(false) local r \
p:connect(os.getenv('VIEW_SWEEP_SOCKET'), function(e) r = e or '' end) \
vim.wait(100, function() return r ~= nil end, 5) vim.cmd('cquit ' .. \
((r and (r:match('^ECONNREFUSED') or r:match('^ENOENT'))) and 0 or 1))\" \
-c cq </dev/null >/dev/null 2>&1 & c=$!; \
(n=0; while [ $n -lt 10 ] && [ ! -e \"$t\" ]; do sleep 0.1; \
n=$((n+1)); done; kill -9 $c) </dev/null >/dev/null 2>&1 & k=$!; \
wait $c; r=$?; kill $k 2>/dev/null; wait $k; \
[ $r -lt 128 ] || : >\"$t\"; [ $r = 0 ]; }; }; }; } \
|| rm -rf \"$e\"; done; \
[ -z \"$d\" ] || { kill $d 2>/dev/null; wait $d; rm -f \"$t\"; }; \
n=$1; shift; exec \"$n\" --listen \"$s\" \"$@\"; \
fi; \
exec \"$@\""
);

/// The most the far side's start-up sweep in a remote spawn spends on
/// checking sockets, however many directories it finds, give or take one
/// [`REMOTE_SWEEP_POLL`].
pub const REMOTE_SWEEP_BOUND: Duration = Duration::from_secs(1);

/// How often a far-side check looks for the end of [`REMOTE_SWEEP_BOUND`]:
/// a check under way when the bound is spent is killed at most this long
/// after it.
pub const REMOTE_SWEEP_POLL: Duration = Duration::from_millis(100);

/// The socket directory a child of `cfg` is told to listen in, or `None`
/// where it takes nvim's own default address: a remote child, one handed an
/// address by its caller, and a retry with `listen` false. An isolated
/// child left on that default address is logged, since its socket then sits
/// in the runtime directory a person's own editors share.
pub(super) fn placed_dir(cfg: &EngineConfig, listen: bool) -> Option<SocketDir> {
    if cfg.remote.is_some() || listens_by_caller(cfg) {
        return None;
    }
    if !cfg.isolated_sockets {
        return listen.then(SocketDir::create).flatten();
    }
    let dir = listen.then(SocketDir::isolated).flatten();
    // a named pipe leaves no file behind, so Windows has nothing to place
    if dir.is_none() && cfg!(unix) {
        crate::diagnose(|| {
            format!(
                "isolated socket placement fell back to nvim's default address (listen={listen}, root {})",
                crate::env::isolated_socket_root().display()
            )
        });
    }
    dir
}

/// Whether `cfg`'s child is handed an address of its own: a `--listen` in
/// its arguments, or [`LISTEN_VAR`] set by the caller's plan or, for a local
/// child the plan leaves it to, by this process's environment. Such a child
/// keeps that address and is given no socket directory.
pub(super) fn listens_by_caller(cfg: &EngineConfig) -> bool {
    if cfg.extra_args.iter().any(|arg| arg == "--listen") {
        return true;
    }
    let planned = cfg
        .env_plan()
        .into_iter()
        .find(|(name, _)| crate::env::env_names_eq(name, OsStr::new(LISTEN_VAR)));
    let address = match planned {
        Some((_, address)) => address,
        None if cfg.remote.is_none() => std::env::var_os(LISTEN_VAR),
        None => None,
    };
    address.is_some_and(|address| !address.is_empty())
}

/// A directory for one editor's server socket, `<runtime>/view/<pid>.<n>`
/// for this process's pid, removed on drop.
///
/// `<runtime>` is `$XDG_RUNTIME_DIR`, or nvim's own fallback without one:
/// `nvim.<user>` under the temporary directory. An editor started with
/// `--listen` on [`socket`](Self::socket) leaves nothing in the runtime
/// directory once this is dropped, however it ended. Keep it until the
/// editor is reaped: an editor started after the directory is gone cannot
/// bind and exits.
///
/// An engine's socket is also reached at nvim's own default address for the
/// engine's pid, `$XDG_RUNTIME_DIR/nvim.<pid>.0`, a symlink removed with the
/// directory, so a script that loops over every running editor's server
/// finds it. Under nvim's fallback no link is made: nvim puts each default
/// address in a directory of its own there. A remote editor and a Windows
/// one get no link either: the far side's socket stays in its own directory,
/// and a Windows server is a named pipe no listing finds.
pub struct SocketDir {
    dir: PathBuf,
    /// Where nvim puts a default address: the runtime directory, or `None`
    /// under nvim's fallback.
    #[cfg(unix)]
    defaults: Option<PathBuf>,
    /// The default-address link made to the socket, once one is.
    link: Option<PathBuf>,
}

impl SocketDir {
    /// Makes a new directory. `None` where there is no runtime directory to
    /// put it in, the socket path would be too long, the directory cannot be
    /// made, a parent of it belongs to another user, or the platform's
    /// server is a named pipe (Windows); the editor then listens on its own
    /// default address.
    ///
    /// The first call in a process removes every directory under `view/`
    /// whose pid is no longer running, and every default-address socket of
    /// an editor whose pid is no longer running. A socket a server still
    /// answers on is kept, with whatever directory holds it: an editor in
    /// another pid namespace that shares the runtime directory has a pid
    /// this process cannot see.
    #[cfg(unix)]
    #[must_use]
    pub fn create() -> Option<Self> {
        static SWEPT: std::sync::Once = std::sync::Once::new();
        Self::create_under(runtime_root()?, &SWEPT)
    }

    /// Makes a new directory as [`create`](Self::create) does, under
    /// [`crate::env::isolated_socket_root`] in place of the runtime
    /// directory: for an editor no person runs, a test's or a harness's,
    /// whose socket a person's own scripts must never find.
    #[cfg(unix)]
    #[must_use]
    pub fn isolated() -> Option<Self> {
        static SWEPT: std::sync::Once = std::sync::Once::new();
        Self::create_under((crate::env::isolated_socket_root(), false), &SWEPT)
    }

    /// The directory under `root`, which is nvim's fallback when `nested`,
    /// sweeping `root` once per `swept`.
    #[cfg(unix)]
    fn create_under((root, nested): (PathBuf, bool), swept: &std::sync::Once) -> Option<Self> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);

        let views = root.join("view");
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = views.join(format!("{}.{seq}", std::process::id()));
        if dir.join(SOCKET_NAME).as_os_str().len() >= SOCKET_PATH_MAX {
            return None;
        }
        let owner = rustix::process::geteuid().as_raw();
        let private = |path: &std::path::Path| {
            std::fs::metadata(path)
                .is_ok_and(|meta| meta.uid() == owner && meta.mode() & 0o022 == 0)
        };
        // each parent is this user's own and closed to others before
        // anything is made or removed under it
        let mut parents = std::fs::DirBuilder::new();
        parents.recursive(true).mode(0o700);
        let make = || {
            for parent in [&root, &views] {
                parents.create(parent).ok()?;
                if !private(parent) {
                    return None;
                }
            }
            // a directory of this name was left by an earlier process that
            // held this pid, since this process never names one twice
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
            let keep = std::fs::File::create_new(dir.join(KEEP_NAME));
            if keep.is_err() {
                let _ = std::fs::remove_dir(&dir);
            }
            keep.ok()
        };
        // a cleaner can still pass between the directory and its file
        make().or_else(make)?;
        let made = Self {
            dir,
            defaults: (!nested).then(|| root.clone()),
            link: None,
        };
        swept.call_once(|| {
            sweep(&views);
            sweep_default_sockets(&root, nested);
        });
        Some(made)
    }

    /// No socket file outlives a Windows editor: its server is a named pipe.
    #[cfg(not(unix))]
    #[must_use]
    pub fn create() -> Option<Self> {
        None
    }

    /// No socket file outlives a Windows editor: its server is a named pipe.
    #[cfg(not(unix))]
    #[must_use]
    pub fn isolated() -> Option<Self> {
        None
    }

    /// The socket path the editor is told to listen on.
    #[must_use]
    pub fn socket(&self) -> PathBuf {
        self.dir.join(SOCKET_NAME)
    }

    /// Removes the default-address link, the directory and the socket in
    /// it. Called once the editor is reaped; a second call finds nothing and
    /// does nothing.
    pub(super) fn remove(&self) {
        if let Some(link) = &self.link {
            // the editor's pid is free once it is reaped, and a later editor
            // given it binds its own default address under this name
            if std::fs::read_link(link).is_ok_and(|to| to == self.socket()) {
                let _ = std::fs::remove_file(link);
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for SocketDir {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Links nvim's default address for the editor `pid`, `nvim.<pid>.0` in the
/// runtime directory, to the socket of `socket`
/// ([`SocketDir::socket`]). A name already there is kept, and a link that
/// cannot be made is logged and left out. Does nothing for `None`.
#[cfg(unix)]
pub(super) fn link_default_address(socket: Option<&mut SocketDir>, pid: u32) {
    let Some(socket) = socket else {
        return;
    };
    let Some(defaults) = &socket.defaults else {
        return;
    };
    let link = defaults.join(format!("nvim.{pid}.0"));
    match std::os::unix::fs::symlink(socket.socket(), &link) {
        Ok(()) => socket.link = Some(link),
        Err(err) => {
            crate::diagnose(|| format!("no default-address link at {}: {err}", link.display()));
        }
    }
}

/// No link is made for a Windows editor: its server is a named pipe, which
/// no listing finds.
#[cfg(not(unix))]
pub(super) fn link_default_address(_socket: Option<&mut SocketDir>, _pid: u32) {}

/// `$XDG_RUNTIME_DIR`, else `nvim.<user>` under the temporary directory,
/// which is where nvim itself falls back to. The flag says the fallback was
/// taken: nvim then puts each editor's default socket one directory further
/// down, in a directory of its own.
#[cfg(unix)]
pub(crate) fn runtime_root() -> Option<(PathBuf, bool)> {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => Some((PathBuf::from(dir), false)),
        _ => {
            let user = std::env::var_os("USER")
                .or_else(|| std::env::var_os("LOGNAME"))
                .filter(|user| !user.is_empty())?;
            let mut name = std::ffi::OsString::from("nvim.");
            name.push(user);
            Some((std::env::temp_dir().join(name), true))
        }
    }
}

/// Removes every entry of `views` whose name does not begin with the pid of a
/// running process and whose socket refuses a connection or is missing. A
/// local engine's directory is named `<view pid>.<n>` and a remote one's
/// `<editor pid>`, so the pid before the first dot is the process whose life
/// the directory lasts for.
/// The sessions directory (`crate::sessions::SESSIONS_DIR`) is kept.
#[cfg(unix)]
fn sweep(views: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(views) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        // the detachable sessions, whose servers outlive every view
        if name == crate::sessions::SESSIONS_DIR {
            continue;
        }
        let pid = name
            .to_str()
            .and_then(|name| name.split('.').next())
            .and_then(|pid| pid.parse::<u32>().ok());
        if !pid.is_some_and(view_proc::pid_running)
            && matches!(
                connect(&entry.path().join(SOCKET_NAME)).err(),
                Some(rustix::io::Errno::CONNREFUSED | rustix::io::Errno::NOENT)
            )
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Removes the default-address sockets, `nvim.<pid>.<n>`, that editors
/// whose pid is no longer running left in `root`, or with `nested` in the
/// directories directly under it other than `view`. Only sockets are removed, and only those
/// whose name carries both numbers. Each editor has a directory of its own
/// under a nested root, so a directory a dead editor's socket was removed
/// from goes too where nothing else is left in it. Returns how many sockets
/// were removed.
#[cfg(unix)]
fn sweep_default_sockets(root: &std::path::Path, nested: bool) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let views = root.join("view");
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if nested {
            let editors = kind.is_dir() && entry.file_name() != "view";
            if editors && sweep_default_sockets(&entry.path(), false) > 0 {
                let _ = std::fs::remove_dir(entry.path());
            }
        } else if remove_if_dead_socket(&entry, kind) {
            removed += 1;
        } else if kind.is_symlink() {
            remove_if_dangling_link(&entry, &views);
        }
    }
    removed
}

/// Removes `entry` when it is a symlink to a socket in a directory directly
/// under `views` and that directory is gone: the default-address link of an
/// engine whose view died before removing it.
#[cfg(unix)]
fn remove_if_dangling_link(entry: &std::fs::DirEntry, views: &std::path::Path) {
    use std::path::Component;
    // the directory and not the socket decides, since a link is made before
    // its editor has bound the socket it names
    let gone = |target: PathBuf| {
        let parts: Vec<Component> = target
            .strip_prefix(views)
            .map(|rest| rest.components().collect())
            .unwrap_or_default();
        matches!(parts[..], [Component::Normal(_), Component::Normal(name)] if name == SOCKET_NAME)
            && target.parent().is_some_and(|dir| {
                std::fs::symlink_metadata(dir)
                    .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
            })
    };
    if std::fs::read_link(entry.path()).is_ok_and(gone) {
        let _ = std::fs::remove_file(entry.path());
    }
}

/// Removes `entry` when it is a socket named `nvim.<pid>.<n>` for a pid that
/// is no longer running and it refuses a connection, and says whether it
/// did.
#[cfg(unix)]
fn remove_if_dead_socket(entry: &std::fs::DirEntry, kind: std::fs::FileType) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let name = entry.file_name();
    let pid = name
        .to_str()
        .and_then(|name| name.strip_prefix("nvim."))
        .and_then(|rest| rest.split_once('.'))
        .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|(pid, _)| pid.parse::<u32>().ok());
    kind.is_socket()
        && pid.is_some_and(|pid| !view_proc::pid_running(pid))
        && connect(&entry.path()).err() == Some(rustix::io::Errno::CONNREFUSED)
        && std::fs::remove_file(entry.path()).is_ok()
}

/// How long [`connect`] waits on a server whose queue of connections is
/// full.
#[cfg(unix)]
const CONNECT_WAIT: Duration = Duration::from_millis(100);

/// Connects to the socket at `path`, hanging up once the connection is
/// dropped. A refusal means no server is behind the file.
#[cfg(unix)]
pub(crate) fn connect(path: &std::path::Path) -> rustix::io::Result<std::os::fd::OwnedFd> {
    use rustix::net::{sockopt, AddressFamily, SocketAddrUnix, SocketType};
    let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
    // a server that is stopped with its queue full holds a blocking connect
    // until it accepts, and Linux bounds that wait by the send timeout
    sockopt::set_socket_timeout(&fd, sockopt::Timeout::Send, Some(CONNECT_WAIT))?;
    rustix::net::connect(&fd, &SocketAddrUnix::new(path)?)?;
    Ok(fd)
}

/// What nvim writes to its standard error when it cannot bind the address
/// `--listen` names, and exits.
const LISTEN_REFUSED: &[u8] = b"Failed to --listen";

/// How much of a child's standard error is kept for
/// [`EarlyStderr::exited_at_start`]: the last bytes written, since nvim says
/// it cannot listen just before it exits.
const KEPT_STDERR: usize = 4096;

/// How long a child whose handshake failed is given to exit and finish its
/// standard error before it is read for `LISTEN_REFUSED`,
/// `STARTUP_FILE_UNREAD` and `FAR_START_REFUSED`.
pub const REFUSAL_WAIT: Duration = Duration::from_millis(500);

/// The latest bytes of a child's standard error, read on a thread of its
/// own to the end so the child never blocks on a full pipe.
pub(super) struct EarlyStderr(Arc<(Mutex<Kept>, Condvar)>);

/// What the reader has kept of the pipe, and whether the pipe has closed.
#[derive(Default)]
struct Kept {
    bytes: Vec<u8>,
    closed: bool,
}

impl EarlyStderr {
    /// Starts reading `pipe`.
    ///
    /// # Errors
    ///
    /// Returns the error of a thread that cannot be started.
    pub(super) fn read(mut pipe: ChildStderr) -> std::io::Result<Self> {
        let shared = Arc::new((Mutex::new(Kept::default()), Condvar::new()));
        let kept = Arc::clone(&shared);
        view_proc::spawn_thread("view-engine-stderr", move || {
            use std::io::Read;
            let mut buf = [0u8; 1024];
            loop {
                let n = pipe.read(&mut buf).unwrap_or(0);
                let (lock, ready) = &*kept;
                let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                state
                    .bytes
                    .extend_from_slice(buf.get(..n).unwrap_or_default());
                let over = state.bytes.len().saturating_sub(KEPT_STDERR);
                state.bytes.drain(..over);
                if n == 0 {
                    state.closed = true;
                }
                ready.notify_all();
                if n == 0 {
                    return;
                }
            }
        })?;
        Ok(Self(shared))
    }

    /// Why `child` exited at its start, as an error carrying the line it
    /// wrote, and whether a launch on the editor's own address can get past
    /// it: nvim could not bind its `--listen` address, which one can, the
    /// loader could not read view's startup file, or a remote spawn's
    /// far-side reader stopped before the editor started, which none can. The
    /// child exits within [`REFUSAL_WAIT`] and its standard error says so
    /// by the end of that wait.
    pub(super) fn exited_at_start(&self, child: &mut Child) -> Option<(EngineError, bool)> {
        let deadline = Instant::now() + REFUSAL_WAIT;
        if !matches!(super::wait_for_exit(child, REFUSAL_WAIT), Ok(Some(_))) {
            return None;
        }
        let (lock, ready) = &*self.0;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let find = |marker: &[u8]| state.bytes.windows(marker.len()).position(|w| w == marker);
            let said = find(LISTEN_REFUSED)
                .map(|at| (at, true))
                .or_else(|| find(STARTUP_FILE_UNREAD.as_bytes()).map(|at| (at, false)))
                .or_else(|| find(FAR_START_REFUSED.as_bytes()).map(|at| (at, false)));
            let left = deadline.saturating_duration_since(Instant::now());
            if said.is_some() || state.closed || left.is_zero() {
                return said.map(|(at, retry)| (refusal(&state.bytes, at), retry));
            }
            state = ready
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// What the child wrote in `bytes`, from `at` to the end of its line, as
/// the spawn's error.
fn refusal(bytes: &[u8], at: usize) -> EngineError {
    let said = bytes.get(at..).unwrap_or_default();
    let end = said.iter().position(|&b| b == b'\n').unwrap_or(said.len());
    let said = String::from_utf8_lossy(said.get(..end).unwrap_or_default());
    EngineError::Io(std::io::Error::other(format!(
        "the editor exited at start: {}",
        said.trim_end()
    )))
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn an_isolated_child_is_placed_under_the_isolated_root_or_logged() {
        crate::handle::tests::capture_diagnostics();
        let placed = placed_dir(&EngineConfig::isolated(), true).unwrap();
        assert!(
            placed
                .socket()
                .starts_with(crate::env::isolated_socket_root()),
            "an isolated socket sits at {}",
            placed.socket().display()
        );
        assert!(placed_dir(&EngineConfig::isolated(), false).is_none());
        let logged = crate::handle::tests::DIAGNOSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(
            logged
                .iter()
                .any(|line| line.contains("fell back to nvim's default address (listen=false")),
            "the fallback left no log line: {logged:?}"
        );
    }

    #[test]
    fn the_remote_sweep_spends_the_bound_it_exports() {
        // the deadline, the poll and the count of polls that ends a check
        // on its own are written into the script as literals, which the
        // exported constants have to match
        let deadline = format!("(sleep {}; ", REMOTE_SWEEP_BOUND.as_secs());
        let poll = format!("do sleep {}; ", REMOTE_SWEEP_POLL.as_secs_f64());
        let polls = REMOTE_SWEEP_BOUND.as_millis() / REMOTE_SWEEP_POLL.as_millis();
        assert_eq!(REMOTE_SWEEP_BOUND.subsec_nanos(), 0);
        assert_eq!(
            REMOTE_SWEEP_BOUND.as_millis() % REMOTE_SWEEP_POLL.as_millis(),
            0
        );
        assert_eq!(REMOTE_LISTEN_SCRIPT.matches(&deadline).count(), 1);
        assert_eq!(REMOTE_LISTEN_SCRIPT.matches(&poll).count(), 1);
        let count = format!("[ $n -lt {polls} ]");
        assert_eq!(REMOTE_LISTEN_SCRIPT.matches(&count).count(), 1);
        assert_eq!(REMOTE_LISTEN_SCRIPT.matches("sleep ").count(), 2);
    }

    fn dead_socket(path: &std::path::Path) {
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
    }

    /// A server on `path` whose queue is full, with the connections that
    /// filled it; nothing accepts them.
    #[cfg(target_os = "linux")]
    fn full_queue(path: &std::path::Path) -> Vec<std::os::fd::OwnedFd> {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
        let server = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        rustix::net::bind(&server, &SocketAddrUnix::new(path).unwrap()).unwrap();
        rustix::net::listen(&server, 0).unwrap();
        let mut held = vec![server];
        while let Ok(fd) = connect(path) {
            held.push(fd);
            assert!(held.len() < 64, "a backlog of 0 never filled");
        }
        held
    }

    #[test]
    fn both_sweeps_keep_the_sessions_directory() {
        let scratch = view_test_support::ScratchDir::for_sockets("sweep-sessions").unwrap();
        let runtime = scratch.path().join("rt");
        let views = runtime.join("view");
        let sessions = views.join(crate::sessions::SESSIONS_DIR);
        std::fs::create_dir_all(&sessions).unwrap();
        use std::os::unix::fs::PermissionsExt;
        for dir in [&runtime, &views, &sessions] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        sweep(&views);
        assert!(sessions.exists(), "this side's sweep removed the sessions");
        let status = std::process::Command::new("sh")
            .args(["-c", REMOTE_LISTEN_SCRIPT, "sh"])
            .arg(EngineConfig::default().nvim_bin)
            .args(["--clean", "--headless", "-c", "qa!"])
            .env("XDG_RUNTIME_DIR", &runtime)
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "the far side's editor failed: {status}");
        assert!(
            sessions.exists(),
            "the far side's sweep removed the sessions"
        );
    }

    #[test]
    fn a_far_editors_socket_directory_holds_a_file_and_a_dead_one_holding_it_is_swept() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = view_test_support::ScratchDir::for_sockets("far-keep").unwrap();
        let runtime = scratch.path().join("rt");
        let views = runtime.join("view");
        let dead = views.join(view_test_support::unholdable_pid().to_string());
        std::fs::create_dir_all(&dead).unwrap();
        for dir in [&runtime, &views] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(dead.join(KEEP_NAME), b"").unwrap();
        let listing = scratch.path().join("listing");
        let status = std::process::Command::new("sh")
            .args(["-c", REMOTE_LISTEN_SCRIPT, "sh"])
            .arg(EngineConfig::default().nvim_bin)
            .args(["--clean", "--headless", "-c"])
            .arg("call writefile(readdir(fnamemodify(v:servername, ':h')), $LISTING)")
            .args(["-c", "qa!"])
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("LISTING", &listing)
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "the far side's editor failed: {status}");
        assert_eq!(
            std::fs::read_to_string(&listing).unwrap(),
            format!("{KEEP_NAME}\n{SOCKET_NAME}\n"),
            "a cleaner of empty directories takes the far socket directory"
        );
        assert!(!dead.exists(), "a dead far editor's directory survived");
    }

    /// A far runtime root that is a link, or that others can write to,
    /// gets nothing made in it and nothing swept from it: the far editor
    /// starts on its own default address.
    #[test]
    fn the_far_side_refuses_a_runtime_root_that_is_a_link_or_open_to_others() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = view_test_support::ScratchDir::for_sockets("far-root").unwrap();
        let target = scratch.path().join("target");
        let link = scratch.path().join("link");
        let open = scratch.path().join("open");
        let dead_name = view_test_support::unholdable_pid().to_string();
        for (root, mode) in [(&target, 0o700), (&open, 0o777)] {
            let dead = root.join("view").join(&dead_name);
            std::fs::create_dir_all(&dead).unwrap();
            dead_socket(&dead.join(SOCKET_NAME));
            std::fs::set_permissions(root.join("view"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        std::os::unix::fs::symlink(&target, &link).unwrap();
        for (runtime, held) in [(&link, &target), (&open, &open)] {
            let status = std::process::Command::new("sh")
                .args(["-c", REMOTE_LISTEN_SCRIPT, "sh"])
                .arg(EngineConfig::default().nvim_bin)
                .args(["--clean", "--headless", "-c", "qa!"])
                .env("XDG_RUNTIME_DIR", runtime)
                .stdin(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "the far side's editor failed: {status}");
            let left: Vec<_> = std::fs::read_dir(held.join("view"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(
                left,
                [std::ffi::OsString::from(&dead_name)],
                "the far side made or swept a directory under {runtime:?}"
            );
        }
    }

    #[test]
    fn the_sweep_removes_a_dead_pids_directory_and_keeps_a_live_ones() {
        let scratch = view_test_support::ScratchDir::for_sockets("sweep-views").unwrap();
        let views = scratch.path().to_path_buf();
        let dead_pid = view_test_support::unholdable_pid();
        let live = views.join(format!("{}.3", std::process::id()));
        let remote = views.join(std::process::id().to_string());
        let dead = views.join(format!("{dead_pid}.0"));
        let junk = views.join("not-a-pid");
        let empty = views.join(dead_pid.to_string());
        let answering = views.join(format!("{dead_pid}.1"));
        for dir in [&live, &remote, &dead, &junk, &empty, &answering] {
            std::fs::create_dir(dir).unwrap();
        }
        for dir in [&live, &remote, &dead, &junk] {
            dead_socket(&dir.join(SOCKET_NAME));
        }
        let _server = std::os::unix::net::UnixListener::bind(answering.join(SOCKET_NAME)).unwrap();
        sweep(&views);
        assert!(live.exists(), "a running view's directory was swept");
        assert!(remote.exists(), "a running editor's directory was swept");
        assert!(!dead.exists(), "a dead pid's directory survived the sweep");
        assert!(
            !junk.exists(),
            "an entry naming no pid survived the sweep; its socket now answers {:?}",
            connect(&junk.join(SOCKET_NAME)).err()
        );
        assert!(!empty.exists(), "a dead pid's empty directory survived");
        assert!(
            answering.exists(),
            "a directory whose socket a server answers on was swept"
        );
    }

    #[test]
    fn the_default_socket_sweep_removes_only_dead_editors_sockets() {
        let scratch = view_test_support::ScratchDir::for_sockets("sweep-flat").unwrap();
        let root = scratch.path().to_path_buf();
        let dead = view_test_support::unholdable_pid();
        let gone = root.join(format!("nvim.{dead}.0"));
        let live = root.join(format!("nvim.{}.0", std::process::id()));
        let file = root.join(format!("nvim.{dead}.1"));
        let odd = root.join(format!("nvim.{dead}.x"));
        let answering = root.join(format!("nvim.{dead}.2"));
        let _server = std::os::unix::net::UnixListener::bind(&answering).unwrap();
        dead_socket(&gone);
        dead_socket(&live);
        dead_socket(&odd);
        std::fs::write(&file, b"").unwrap();
        assert_eq!(sweep_default_sockets(&root, false), 1);
        assert!(!gone.exists(), "a dead editor's socket survived the sweep");
        assert!(live.exists(), "a running editor's socket was swept");
        assert!(file.exists(), "a file that is no socket was swept");
        assert!(
            odd.exists(),
            "a socket nvim does not name that way was swept"
        );
        assert!(answering.exists(), "a socket a server answers on was swept");
    }

    /// Linux only: macOS refuses a connection to a full queue outright.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_connect_to_a_server_with_a_full_queue_gives_up_and_reads_as_a_server() {
        let scratch = view_test_support::ScratchDir::for_sockets("sweep-queue").unwrap();
        let path = scratch.path().join("full.sock");
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
        let server = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        rustix::net::bind(&server, &SocketAddrUnix::new(&path).unwrap()).unwrap();
        rustix::net::listen(&server, 0).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        // on a thread, so a connect that waits on the queue for good fails
        // the test at the deadline
        std::thread::spawn(move || {
            // a backlog of 0 queues a connection or two, and nothing here
            // accepts
            let mut queued = Vec::new();
            let met = loop {
                match connect(&path) {
                    Ok(fd) if queued.len() < 64 => queued.push(fd),
                    other => break other.err(),
                }
            };
            let _ = tx.send(met);
        });
        let met = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("a connect to a full queue never gave up");
        assert_eq!(
            met,
            Some(rustix::io::Errno::AGAIN),
            "a server with a full queue did not read as a server"
        );
    }

    /// The far side's sweep reads a server whose queue is full as a server,
    /// as [`connect`] does here. Linux only, as above.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_far_sides_sweep_keeps_a_directory_whose_server_has_a_full_queue() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-queue").unwrap();
        let runtime = scratch.path().join("rt");
        let views = runtime.join("view");
        let full = views.join(view_test_support::unholdable_pid().to_string());
        std::fs::create_dir_all(&full).unwrap();
        use std::os::unix::fs::PermissionsExt;
        for dir in [&runtime, &views] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let _server = full_queue(&full.join(SOCKET_NAME));
        let status = std::process::Command::new("sh")
            .args(["-c", REMOTE_LISTEN_SCRIPT, "sh"])
            .arg(EngineConfig::default().nvim_bin)
            .args(["--clean", "--headless", "-c", "qa!"])
            .env("XDG_RUNTIME_DIR", &runtime)
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "the far side's editor failed: {status}");
        assert!(
            full.exists(),
            "a directory whose server has a full queue was swept"
        );
    }

    /// Both of this side's sweeps read a server whose queue is full as a
    /// server, however many of them there are. Linux only, as above.
    #[cfg(target_os = "linux")]
    #[test]
    fn this_sides_sweeps_keep_every_server_with_a_full_queue() {
        let scratch = view_test_support::ScratchDir::for_sockets("sweep-queues").unwrap();
        let root = scratch.path().to_path_buf();
        let dead = view_test_support::unholdable_pid();
        let sockets: Vec<PathBuf> = (0..20)
            .map(|n| root.join(format!("nvim.{dead}.{n}")))
            .collect();
        let _servers: Vec<_> = sockets.iter().map(|path| full_queue(path)).collect();
        let views = root.join("view");
        let dir = views.join(format!("{dead}.0"));
        std::fs::create_dir_all(&dir).unwrap();
        let _server = full_queue(&dir.join(SOCKET_NAME));
        assert_eq!(sweep_default_sockets(&root, false), 0);
        sweep(&views);
        let swept: Vec<&PathBuf> = sockets.iter().filter(|path| !path.exists()).collect();
        assert!(
            swept.is_empty(),
            "sockets with a full queue were swept: {swept:?}"
        );
        assert!(
            dir.exists(),
            "a directory whose server has a full queue was swept"
        );
    }

    #[test]
    fn the_nested_sweep_removes_a_dead_editors_directory_and_keeps_the_rest() {
        let scratch = view_test_support::ScratchDir::for_sockets("sweep-nested").unwrap();
        let root = scratch.path().to_path_buf();
        let dead = view_test_support::unholdable_pid();
        let emptied = root.join("aB3xYz");
        let kept = root.join("kEpT01");
        let live = root.join("LiVe02");
        let views = root.join("view");
        for dir in [&emptied, &kept, &live, &views] {
            std::fs::create_dir(dir).unwrap();
        }
        dead_socket(&emptied.join(format!("nvim.{dead}.0")));
        dead_socket(&kept.join(format!("nvim.{dead}.0")));
        std::fs::write(kept.join("tmp-file"), b"").unwrap();
        dead_socket(&live.join(format!("nvim.{}.0", std::process::id())));
        dead_socket(&views.join(format!("nvim.{dead}.0")));
        assert_eq!(sweep_default_sockets(&root, true), 0);
        assert!(
            !emptied.exists(),
            "a dead editor's emptied directory survived"
        );
        assert!(kept.exists(), "a directory holding other files was removed");
        assert!(
            !kept.join(format!("nvim.{dead}.0")).exists(),
            "a dead editor's socket survived beside other files"
        );
        assert!(live.exists(), "a running editor's directory was swept");
        assert!(
            views.join(format!("nvim.{dead}.0")).exists(),
            "the sweep reached into view's own directory"
        );
    }

    /// A socket directory `view/<n>.0` under `runtime`, linking default
    /// addresses in `runtime`.
    fn socket_dir_in(runtime: &std::path::Path, n: u32) -> SocketDir {
        let dir = runtime.join("view").join(format!("{n}.0"));
        std::fs::create_dir_all(&dir).unwrap();
        SocketDir {
            dir,
            defaults: Some(runtime.to_path_buf()),
            link: None,
        }
    }

    #[test]
    fn the_default_address_links_to_the_socket_and_goes_with_the_directory() {
        let scratch = view_test_support::ScratchDir::for_sockets("link-made").unwrap();
        let runtime = scratch.path();
        let mut made = socket_dir_in(runtime, 1);
        link_default_address(Some(&mut made), 4242);
        let link = runtime.join("nvim.4242.0");
        assert_eq!(
            std::fs::read_link(&link).ok(),
            Some(made.socket()),
            "the default address does not link to the socket"
        );
        let dir = made.dir.clone();
        drop(made);
        assert!(
            link.symlink_metadata().is_err(),
            "the default-address link outlived its directory"
        );
        assert!(!dir.exists(), "a dropped socket directory survived");
    }

    #[test]
    fn a_name_already_at_the_default_address_is_kept() {
        let scratch = view_test_support::ScratchDir::for_sockets("link-taken").unwrap();
        let runtime = scratch.path();
        let taken = runtime.join("nvim.4242.0");
        std::fs::write(&taken, b"theirs").unwrap();
        let mut made = socket_dir_in(runtime, 1);
        link_default_address(Some(&mut made), 4242);
        drop(made);
        assert_eq!(
            std::fs::read(&taken).ok().as_deref(),
            Some(&b"theirs"[..]),
            "a name already at the default address was overwritten or removed"
        );
    }

    #[test]
    fn a_default_address_bound_by_a_later_editor_is_left_alone() {
        let scratch = view_test_support::ScratchDir::for_sockets("link-reused").unwrap();
        let runtime = scratch.path();
        let mut made = socket_dir_in(runtime, 1);
        link_default_address(Some(&mut made), 4242);
        let link = runtime.join("nvim.4242.0");
        made.remove();
        dead_socket(&link);
        drop(made);
        assert!(
            link.exists(),
            "a later editor's socket at the default address was removed"
        );
    }

    #[test]
    fn no_link_is_made_where_nvim_puts_default_addresses_elsewhere() {
        let scratch = view_test_support::ScratchDir::for_sockets("link-none").unwrap();
        let runtime = scratch.path();
        let mut made = socket_dir_in(runtime, 1);
        made.defaults = None;
        link_default_address(Some(&mut made), 4242);
        assert!(
            runtime.join("nvim.4242.0").symlink_metadata().is_err(),
            "a link was made with no default-address directory"
        );
    }

    #[test]
    fn the_default_socket_sweep_removes_only_links_into_views_gone_directories() {
        let scratch = view_test_support::ScratchDir::for_sockets("sweep-links").unwrap();
        let root = scratch.path().join("rt");
        let views = root.join("view");
        let live = views.join("7.0");
        std::fs::create_dir_all(&live).unwrap();
        let elsewhere = scratch.path().join("elsewhere");
        let link = |name: &str, target: PathBuf| {
            let path = root.join(name);
            std::os::unix::fs::symlink(target, &path).unwrap();
            path
        };
        let dead = view_test_support::unholdable_pid();
        let dangling = link("nvim.11.0", views.join("9.0").join(SOCKET_NAME));
        let unbound = link("nvim.12.0", live.join(SOCKET_NAME));
        let foreign = link("nvim.13.0", elsewhere.join("9.0").join(SOCKET_NAME));
        let deeper = link("nvim.14.0", views.join("9.0/x").join(SOCKET_NAME));
        let other = link("nvim.15.0", views.join("9.0").join("other.sock"));
        let socket = root.join(format!("nvim.{}.0", std::process::id()));
        dead_socket(&socket);
        let file = root.join("nvim.123.0");
        std::fs::write(&file, b"").unwrap();
        let answering = root.join(format!("nvim.{dead}.0"));
        let _server = std::os::unix::net::UnixListener::bind(&answering).unwrap();
        sweep_default_sockets(&root, false);
        let present = |path: &PathBuf| path.symlink_metadata().is_ok();
        assert!(
            !present(&dangling),
            "a link into a gone view directory survived"
        );
        assert!(
            present(&unbound),
            "a link into a live view directory was removed"
        );
        assert!(
            present(&foreign),
            "a link outside view's directory was removed"
        );
        assert!(
            present(&deeper),
            "a link deeper than a socket directory was removed"
        );
        assert!(present(&other), "a link to no view socket was removed");
        assert!(present(&socket), "a running editor's socket was removed");
        assert!(present(&file), "a regular file was removed");
        assert!(present(&answering), "an answering socket was removed");
    }

    /// A child that writes `noise` bytes and then nvim's refusal to its
    /// standard error, and exits, and the error read off it.
    fn refused_after(noise: usize) -> Option<String> {
        let script = format!(
            "head -c {noise} /dev/zero | tr '\\0' x >&2; \
             echo 'nvim: Failed to --listen: no such file' >&2; exit 1"
        );
        let mut child = std::process::Command::new("sh")
            .args(["-c", &script])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = EarlyStderr::read(child.stderr.take().unwrap()).unwrap();
        let refused = stderr.exited_at_start(&mut child);
        let _ = child.wait();
        refused.map(|(err, retry)| {
            assert!(
                retry,
                "a refused address is not retried on the editor's own"
            );
            err.to_string()
        })
    }

    #[test]
    fn a_refusal_written_after_a_flood_of_standard_error_is_read() {
        let said = "the editor exited at start: Failed to --listen: no such file";
        assert_eq!(
            refused_after(0).as_deref(),
            Some(said),
            "a refusal on its own was missed"
        );
        assert_eq!(
            refused_after(300_000).as_deref(),
            Some(said),
            "a refusal after 300 kB of standard error was missed"
        );
    }

    /// A root other users can write to is refused before anything is made
    /// under it.
    #[test]
    fn a_root_open_to_others_is_refused_before_anything_is_made_in_it() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = view_test_support::ScratchDir::new("socket-open-root").unwrap();
        let root = scratch.path().join("run");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
        let swept = std::sync::Once::new();

        assert!(SocketDir::create_under((root.clone(), true), &swept).is_none());
        assert!(
            !root.join("view").exists(),
            "a directory was made in an open root"
        );
    }

    #[test]
    fn a_made_directory_is_private_and_gone_once_removed() {
        let made = SocketDir::create()
            .expect("no socket directory on a host with a runtime directory or a user");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&made.dir).unwrap().permissions().mode();
        assert_eq!(
            mode & 0o777,
            0o700,
            "the socket directory is readable by others"
        );
        assert!(made.socket().as_os_str().len() < SOCKET_PATH_MAX);
        let dir = made.dir.clone();
        assert!(
            std::fs::remove_dir(&dir).is_err(),
            "a cleaner of empty directories takes the socket directory"
        );
        drop(made);
        assert!(!dir.exists(), "a dropped socket directory survived");
    }
}
