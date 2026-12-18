//! Detachable sessions on a remote host: the far side's launch script, run
//! through one ssh command, which places the session exactly as a local one
//! is placed (`<far state home>/view/sessions/<name>.sock` and `<name>.pid`
//! in a directory only the far user can read) and starts its server
//! detached.

use super::{env_tokens, joined_line, token_bytes, RemoteSpec};
use crate::handle::EngineError;
use crate::process::attach::{AttachTarget, EngineAddr};
use crate::process::{late_attach_cmd, swap_recovery_cmd, EngineConfig};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

/// How many tenths of a second [`FAR_LAUNCH_SCRIPT`] waits for the server
/// it started to bind its socket, holding the name's `<name>.start` guard.
pub(crate) const FAR_START_WAIT_TENTHS: u32 = 100;

/// How long a detachable launch on another host waits for its answer when
/// a session's handshake is given `handshake`: that time, and the time the
/// far launch waits for the server it started to bind its socket.
#[must_use]
pub const fn far_launch_within(handshake: Duration) -> Duration {
    handshake.saturating_add(Duration::from_millis(100).saturating_mul(FAR_START_WAIT_TENTHS))
}

/// How many minutes old a `<name>.start` guard is before whoever finds it,
/// the far launch or a view placing a session on that host, removes it.
pub(crate) const FAR_START_STALE_MINUTES: u64 = 1;

/// The line a far launch, list or stop prints ahead of its reply; whatever
/// a far login shell printed before it is skipped.
pub(crate) const FAR_REPLY_MARK: &str = "view-far-reply";

/// The far side's launch, run as `sh -c SCRIPT sh BASE HINT NVIM ARGS...`.
///
/// `BASE` is the session's name, or empty to name it after `HINT`: the far
/// directory the editor opens, its parent when it names a file, the far
/// `$HOME` when empty. The name is numbered `-2`, `-3` and on while a
/// server runs under it, and the check and the start are guarded by a
/// `<name>.start` directory, since POSIX `sh` has no `flock`; a guard older
/// than [`FAR_START_STALE_MINUTES`] is removed. The server is
/// `NVIM --listen <name>.sock ARGS...` in the background with its standard
/// streams on `/dev/null`, so it outlives the ssh session that started it;
/// its pid goes to `<name>.pid`. Once its socket is bound the script prints
/// [`FAR_REPLY_MARK`] and three lines, the name, the pid and the socket,
/// and exits 0.
///
/// A far host with no `NVIM` exits 127, and a refused directory or an editor
/// that never binds its socket exits 1, each with one line on stderr.
pub(crate) const FAR_LAUNCH_SCRIPT: &str = r#"b=${XDG_STATE_HOME:-$HOME/.local/state}
d=$b/view/sessions
x=$3
command -v "$x" >/dev/null 2>&1 || { echo "view: no $x to run" >&2; exit 127; }
case $d in (*:*) echo "view: $d has a ':' in it" >&2; exit 1;; esac
if ! (umask 077 && mkdir -p "$b") 2>/dev/null || [ ! -O "$b" ]; then
echo "view: $d cannot be made a directory of this user's own" >&2; exit 1; fi
case $(ls -ld "$b") in (d????-??-*) ;; (*) echo "view: $b is a link or open to other users" >&2; exit 1;; esac
if ! (umask 077 && mkdir -p "$b/view") 2>/dev/null || [ ! -O "$b/view" ]; then
echo "view: $d cannot be made a directory of this user's own" >&2; exit 1; fi
case $(ls -ld "$b/view") in (d????-??-*) ;; (*) echo "view: $b/view is a link or open to other users" >&2; exit 1;; esac
if ! (umask 077 && mkdir -p "$d") 2>/dev/null || [ ! -O "$d" ]; then
echo "view: $d cannot be made a directory of this user's own" >&2; exit 1; fi
case $(ls -ld "$d") in (drwx------*) ;; (*) echo "view: $d is a link or open to other users" >&2; exit 1;; esac
n=$1
case $n in (*[!A-Za-z0-9._-]*) echo "view: a session name holds only letters, digits, '.', '_' and '-'" >&2; exit 1;; esac
if [ -z "$n" ]; then
p=$2
case $p in ("") p=$HOME;; ("~") p=$HOME;; ("~/"*) p=$HOME/${p#"~/"};; (/*) ;; (*) p=$HOME/$p;; esac
[ -d "$p" ] || p=$(dirname "$p")
n=$(basename "$p" | tr -cd 'A-Za-z0-9._-')
case $n in (*[!.]*) ;; (*) n=session;; esac
fi
i=1
while :; do
m=$n; [ $i = 1 ] || m=$n-$i
s=$d/$m.sock
if [ ${#s} -ge 104 ]; then echo "view: $s is too long for a socket address" >&2; exit 1; fi
find "$d/$m.start" -prune -type d -mmin +1 -exec rmdir {} \; 2>/dev/null
if mkdir "$d/$m.start" 2>/dev/null; then
q=$(cat "$d/$m.pid" 2>/dev/null)
if [ -S "$s" ] && { [ -z "$q" ] || kill -0 "$q" 2>/dev/null; }; then rmdir "$d/$m.start"; else break; fi
fi
i=$((i+1))
done
rm -f "$s" "$d/$m.pid"
shift 3
"$x" --listen "$s" "$@" </dev/null >/dev/null 2>&1 &
q=$!
echo "$q" >"$d/$m.pid"
k=0
while [ ! -S "$s" ] && [ $k -lt 100 ] && kill -0 "$q" 2>/dev/null; do sleep 0.1; k=$((k+1)); done
rmdir "$d/$m.start"
if [ ! -S "$s" ]; then rm -f "$d/$m.pid"; echo "view: the editor did not start on $s" >&2; exit 1; fi
printf 'view-far-reply\n%s\n%s\n%s\n' "$m" "$q" "$s""#;

/// The `--cmd` that writes a session server's pid to `<name>.pid`, again
/// at `VimEnter` when the file no longer names it, and removes the file
/// when it exits, unless it names another server by then; nvim removes its
/// own socket. A local session's server runs it as a far one does: a
/// `:restart` starts a server with these arguments that neither view nor
/// the far script started.
pub(crate) const SESSION_PID_FILE: &str =
    "lua local file = vim.v.servername:gsub('%.sock$', '.pid') \
     local own = tostring(vim.fn.getpid()) \
     local function held() local f = io.open(file) \
     local pid = f and f:read('*l') if f then f:close() end return pid end \
     local function write() local out = io.open(file, 'w') \
     if out then out:write(own, '\\n') out:close() end end \
     if file ~= vim.v.servername then write() \
     local group = vim.api.nvim_create_augroup('view_far_session', {}) \
     vim.api.nvim_create_autocmd('VimEnter', {group = group, once = true, \
     callback = function() if held() ~= own then write() end end}) \
     vim.api.nvim_create_autocmd('VimLeave', {group = group, \
     callback = function() if held() == own then os.remove(file) end end}) end";

/// The command line a remote detachable launch hands `ssh`: `cfg`'s
/// environment plan, then [`FAR_LAUNCH_SCRIPT`] with `base` and `hint`, then
/// the editor as a session's server is started: `--headless`, the swap
/// answer, the hook that writes its pid file and removes it at exit, the
/// late-attach chunk that quits a server no view attaches to, and `cfg`'s
/// arguments.
///
/// # Errors
///
/// Off Unix, a token that is not valid Unicode.
pub(crate) fn far_launch_line(
    remote: &RemoteSpec,
    cfg: &EngineConfig,
    base: &str,
    hint: &str,
) -> Result<OsString, EngineError> {
    let mut tokens = env_tokens(cfg)?;
    for token in ["sh", "-c", FAR_LAUNCH_SCRIPT, "sh", base, hint] {
        tokens.push(token.as_bytes().to_vec());
    }
    tokens.push(remote.remote_nvim_bin.clone().into_bytes());
    tokens.push(b"--headless".to_vec());
    tokens.push(b"--cmd".to_vec());
    tokens.push(swap_recovery_cmd(cfg).as_bytes().to_vec());
    tokens.push(b"--cmd".to_vec());
    tokens.push(SESSION_PID_FILE.as_bytes().to_vec());
    if let Some((width, height)) = cfg.late_attach {
        let wait = cfg.handshake_timeout.saturating_mul(2);
        tokens.push(b"--cmd".to_vec());
        tokens.push(late_attach_cmd(width, height, Some(wait)).into_bytes());
    }
    for arg in &cfg.extra_args {
        tokens.push(token_bytes(arg)?);
    }
    joined_line(&tokens)
}

/// A detachable session [`launch_remote`] started on a remote host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FarSession {
    remote: RemoteSpec,
    name: String,
    pid: u32,
    sock: PathBuf,
}

impl FarSession {
    /// The session's name on the far host.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The far server's pid, a process of the far host.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The first attach to the server just started: through a forward of
    /// its socket, refused unless the server answering there is the one
    /// started.
    #[must_use]
    pub fn started(&self) -> AttachTarget {
        AttachTarget::started(self.reattach().addr().clone(), self.pid)
    }

    /// Any later attach to the session, as `--connect` attaches to one.
    #[must_use]
    pub fn reattach(&self) -> AttachTarget {
        let addr = EngineAddr::forwarded(self.remote.clone(), self.sock.clone());
        AttachTarget::new(addr, true)
    }
}

/// Starts a detachable session on the host `cfg`'s remote spec names
/// through one ssh command running `FAR_LAUNCH_SCRIPT`, named `base`, or
/// after the far directory `hint` when `base` is empty. Bounded by the
/// handshake timeout beside the script's own wait for the socket; a client
/// still running then is killed.
///
/// # Errors
///
/// One line naming the host and what went wrong: no remote spec, no client
/// to run, a far host with no editor, a refusal the far script printed, or
/// a launch that did not answer in time.
pub fn launch_remote(cfg: &EngineConfig, base: &str, hint: &str) -> Result<FarSession, String> {
    let Some(remote) = cfg.remote() else {
        return Err("a remote session needs a host".to_owned());
    };
    let host = &remote.target;
    let line = far_launch_line(remote, cfg, base, hint).map_err(|err| format!("{host}: {err}"))?;
    let within = far_launch_within(cfg.handshake_timeout);
    let out = super::far_sessions::run_far(remote, line, within)?;
    launched(remote, &out)
}

/// Why a far launch answering a name outside the name characters is
/// refused.
const BAD_LAUNCH_NAME: &str =
    "the launch answered a session name with characters a session name never holds";

/// The session the far launch script's reply `out` names: its name, pid
/// and socket, a line each. A name outside the name characters is refused,
/// since it is printed to this terminal and typed back in an attach.
fn launched(remote: &RemoteSpec, out: &[u8]) -> Result<FarSession, String> {
    let host = &remote.target;
    let out = String::from_utf8_lossy(out);
    let mut lines = out.lines();
    match (lines.next(), lines.next(), lines.next()) {
        (Some(name), _, _) if !crate::sessions::valid_name(name) => {
            Err(format!("{host}: {BAD_LAUNCH_NAME}"))
        }
        (Some(name), Some(pid), Some(sock)) => match pid.parse() {
            Ok(pid) => Ok(FarSession {
                remote: remote.clone(),
                name: name.to_owned(),
                pid,
                sock: PathBuf::from(sock),
            }),
            Err(_) => Err(format!("{host}: the launch answered no pid: {pid:?}")),
        },
        _ => Err(format!("{host}: the launch answered no session: {out:?}")),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Output;

    #[test]
    fn a_far_launch_answering_a_name_outside_the_name_characters_is_refused() {
        let remote = RemoteSpec::new("devbox");
        let far = launched(&remote, b"work\n42\n/far/work.sock\n").unwrap();
        assert_eq!((far.name(), far.pid), ("work", 42));
        for hostile in ["\x1b]52;c;QQ==\x07", "\x1b[2;5H", "\u{202e}"] {
            let out = format!("w{hostile}\n42\n/far/work.sock\n");
            let refused = launched(&remote, out.as_bytes()).err().unwrap();
            assert!(
                !refused.contains(['\x1b', '\x07', '\u{202e}']),
                "{refused:?}"
            );
            assert!(refused.starts_with("devbox: "), "{refused}");
        }
    }

    #[test]
    fn a_far_launch_waits_the_handshake_and_the_far_start_wait() {
        assert_eq!(
            far_launch_within(Duration::from_secs(5)),
            Duration::from_secs(15)
        );
    }

    /// Runs the launch script as the far shell would, with `rt` its state
    /// and runtime root, starting `nvim` with `args`.
    fn launch(rt: &Path, base: &str, hint: &str, nvim: &str, args: &[&str]) -> Output {
        std::process::Command::new("sh")
            .args(["-c", FAR_LAUNCH_SCRIPT, "sh", base, hint, nvim])
            .args(args)
            .env("XDG_RUNTIME_DIR", rt)
            .env("XDG_STATE_HOME", rt)
            .env("HOME", "/view/far-home")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    #[test]
    fn the_far_launch_refuses_a_socket_path_too_long_to_bind() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-long").unwrap();
        let rt = scratch.path().join("x".repeat(100));
        let nvim = EngineConfig::default().nvim_bin;
        let out = launch(&rt, "work", "", nvim.to_str().unwrap(), &["--clean"]);
        let _server = started(&out);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.contains("work.sock is too long"), "{err}");
    }

    #[test]
    fn the_far_launch_refuses_a_state_home_open_to_others() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-open-root").unwrap();
        let rt = scratch.path().join("rt");
        std::fs::create_dir(&rt).unwrap();
        std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o777)).unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        let out = launch(&rt, "work", "", nvim.to_str().unwrap(), &["--clean"]);
        let _server = started(&out);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.contains(rt.to_str().unwrap()), "{err}");
        assert!(
            !rt.join("view").exists(),
            "the launch made a directory in it"
        );
    }

    /// A state home that is a link is refused before anything is made in
    /// the directory it points at.
    #[test]
    fn the_far_launch_refuses_a_state_home_that_is_a_link() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-link-root").unwrap();
        let target = scratch.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let rt = scratch.path().join("rt");
        std::os::unix::fs::symlink(&target, &rt).unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        let out = launch(&rt, "work", "", nvim.to_str().unwrap(), &["--clean"]);
        let _server = started(&out);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("is a link or open to other users"), "{err}");
        assert!(
            !target.join("view").exists(),
            "the launch made a directory in it"
        );
    }

    /// Asks the server on `sock` to quit and waits for `pid` to go.
    fn quit(sock: &Path, pid: u32) {
        let _ = crate::process::attach::write_once(
            sock,
            "nvim_command",
            vec![rmpv::Value::from("qa!")],
            std::time::Duration::from_secs(2),
        );
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(5));
        while view_proc::pid_running(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The server a launch reported, asked to quit on drop and killed if it
    /// has not: it runs detached, so nothing else ends it once the test
    /// fails.
    struct Started {
        sock: PathBuf,
        stray: view_test_support::reap::Stray,
    }

    impl Drop for Started {
        fn drop(&mut self) {
            if let Some(pid) = self.stray.pid() {
                quit(&self.sock, pid);
            }
        }
    }

    /// Guards the server `out` reports, if it reports one.
    fn started(out: &Output) -> Option<Started> {
        let got = lines(out);
        let [_, pid, sock] = got.as_slice() else {
            return None;
        };
        Some(Started {
            sock: PathBuf::from(sock),
            stray: view_test_support::reap::Stray::new(pid.parse().ok()?, sock.as_str()),
        })
    }

    /// The lines of the script's reply, those after [`FAR_REPLY_MARK`].
    fn lines(out: &Output) -> Vec<String> {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .skip_while(|line| *line != FAR_REPLY_MARK)
            .skip(1)
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn the_far_launch_places_a_session_and_numbers_a_taken_name() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-launch").unwrap();
        let rt = scratch.path().join("rt");
        std::fs::create_dir(&rt).unwrap();
        std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
        let src = scratch.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        let nvim = nvim.to_str().unwrap();
        let args = ["--clean"];
        let first = launch(&rt, "", src.to_str().unwrap(), nvim, &args);
        let _first = started(&first);
        let got = lines(&first);
        assert!(first.status.success(), "{first:?}");
        let sessions = rt.join("view").join("sessions");
        let [name, pid, sock] = got.as_slice() else {
            panic!("three lines expected: {got:?}");
        };
        let pid: u32 = pid.parse().unwrap();
        let sock = Path::new(sock).to_path_buf();
        assert_eq!(name, "src");
        assert_eq!(sock, sessions.join("src.sock"));
        let mode = std::fs::metadata(&sessions).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(
            std::fs::read_to_string(sessions.join("src.pid")).unwrap(),
            format!("{pid}\n")
        );
        assert!(!sessions.join("src.start").exists(), "the guard was kept");
        let file = src.join("notes.md");
        let second = launch(&rt, "", file.to_str().unwrap(), nvim, &args);
        let _second = started(&second);
        let again = lines(&second);
        let mut started = vec![(sock.clone(), pid)];
        if let [_, pid2, sock2] = again.as_slice() {
            started.push((Path::new(sock2).to_path_buf(), pid2.parse().unwrap()));
        }
        let named = again.first().cloned();
        for (sock, pid) in &started {
            quit(sock, *pid);
        }
        assert_eq!(named.as_deref(), Some("src-2"), "{second:?}");
        for (_, pid) in &started {
            assert!(!view_proc::pid_running(*pid), "pid {pid} still runs");
        }
    }

    #[test]
    fn the_far_launch_removes_a_start_guard_nothing_holds() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-stale").unwrap();
        let rt = scratch.path().join("rt");
        let sessions = rt.join("view").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        for dir in [&rt, &rt.join("view"), &sessions] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let guard = sessions.join("work.start");
        std::fs::create_dir(&guard).unwrap();
        let age = std::time::Duration::from_secs(FAR_START_STALE_MINUTES * 60 + 61);
        std::fs::File::open(&guard)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        let out = launch(&rt, "work", "", nvim.to_str().unwrap(), &["--clean"]);
        let _server = started(&out);
        let got = lines(&out);
        assert_eq!(got.first().map(String::as_str), Some("work"), "{out:?}");
    }

    #[test]
    fn the_far_launch_refuses_a_name_outside_the_name_characters() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-bad-name").unwrap();
        let rt = scratch.path().join("rt");
        std::fs::create_dir(&rt).unwrap();
        std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        for name in ["../x", "a b", "x\ny"] {
            let out = launch(&rt, name, "", nvim.to_str().unwrap(), &["--clean"]);
            let _server = started(&out);
            assert_eq!(out.status.code(), Some(1), "{name:?}: {out:?}");
            assert!(out.stdout.is_empty(), "{name:?}");
        }
        let left: Vec<_> = std::fs::read_dir(rt.join("view"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            ["sessions"],
            "something was made outside the sessions"
        );
    }

    /// The far server writes its own pid file, as a server a `:restart`
    /// started has to, and at exit removes it only while it names that
    /// server.
    #[test]
    fn the_far_server_keeps_its_own_pid_file() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-pid-file").unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        for (name, other) in [("own", None), ("taken", Some("1"))] {
            let sock = scratch.path().join(format!("{name}.sock"));
            let file = scratch.path().join(format!("{name}.pid"));
            let entered = scratch.path().join(format!("{name}.entered"));
            let server = std::process::Command::new(&nvim)
                .args(["--clean", "--headless", "--listen"])
                .arg(&sock)
                .args(["--cmd", SESSION_PID_FILE])
                .args([
                    "--cmd",
                    "autocmd VimEnter * call writefile([], $VIEW_TEST_ENTERED)",
                ])
                .env("VIEW_TEST_ENTERED", &entered)
                .env("XDG_RUNTIME_DIR", scratch.path())
                .env("XDG_STATE_HOME", scratch.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut server =
                view_test_support::reap::ChildGuard::new(server, sock.to_string_lossy());
            let pid = server.id().to_string();
            let deadline = std::time::Instant::now()
                + view_test_support::host_deadline(Duration::from_secs(10));
            let written = loop {
                let held = std::fs::read_to_string(&file).unwrap_or_default();
                // the server writes the file again at VimEnter, which would
                // undo the overwrite below
                if (held.trim() == pid && entered.exists()) || std::time::Instant::now() >= deadline
                {
                    break held;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            if let Some(other) = other {
                std::fs::write(&file, format!("{other}\n")).unwrap();
            }
            // the pid file is written before the socket answers, so the quit
            // is sent until the server has gone
            let deadline = std::time::Instant::now()
                + view_test_support::host_deadline(Duration::from_secs(10));
            while matches!(server.child().try_wait(), Ok(None))
                && std::time::Instant::now() < deadline
            {
                let _ = crate::process::attach::write_once(
                    &sock,
                    "nvim_command",
                    vec![rmpv::Value::from("qa!")],
                    Duration::from_secs(2),
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            drop(server);
            assert_eq!(written.trim(), pid, "{name}: the server wrote no pid file");
            let left = std::fs::read_to_string(&file).ok();
            assert_eq!(left.as_deref().map(str::trim), other, "{name}");
        }
    }

    /// A pid file removed or overwritten after the server wrote it, as the
    /// old server's exit can at a `:restart`, is written again once the
    /// server has started.
    #[test]
    fn the_server_writes_its_pid_file_again_once_started() {
        let scratch = view_test_support::ScratchDir::for_sockets("pid-file-again").unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        for (name, after) in [
            ("removed", "os.remove(file)"),
            ("other", "io.open(file, 'w'):write('1')"),
        ] {
            let sock = scratch.path().join(format!("{name}.sock"));
            let file = scratch.path().join(format!("{name}.pid"));
            let clobber = format!("lua local file = {:?} {after}", file.to_str().unwrap());
            let mut server = std::process::Command::new(&nvim)
                .args(["--clean", "--headless", "--listen"])
                .arg(&sock)
                .args(["--cmd", SESSION_PID_FILE, "--cmd", &clobber])
                .env("XDG_RUNTIME_DIR", scratch.path())
                .env("XDG_STATE_HOME", scratch.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let pid = server.id().to_string();
            let deadline = std::time::Instant::now()
                + view_test_support::host_deadline(Duration::from_secs(10));
            let written = loop {
                let held = std::fs::read_to_string(&file).unwrap_or_default();
                if held.trim() == pid || std::time::Instant::now() >= deadline {
                    break held;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            let _ = server.kill();
            let _ = server.wait();
            assert_eq!(
                written.trim(),
                pid,
                "{name}: the pid file names {written:?}"
            );
        }
    }

    #[test]
    fn a_far_host_with_no_editor_says_so_in_one_line() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-no-nvim").unwrap();
        let rt = scratch.path().join("rt");
        std::fs::create_dir(&rt).unwrap();
        std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
        let out = launch(&rt, "work", "", "view-no-such-nvim", &[]);
        assert_eq!(out.status.code(), Some(127), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.contains("view-no-such-nvim"), "{err}");
        assert!(out.stdout.is_empty());
    }
}
