//! The ssh forward a remote session is attached through: `ssh -N -L
//! <local>:<far>` with the options the remote spec already carries, its
//! local socket in a [`SocketDir`] of view's own.

use super::RemoteSpec;
use crate::handle::EngineError;
use crate::process::socket::SocketDir;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How often [`Forward::open`] looks for the local socket.
const STEP: Duration = Duration::from_millis(10);

/// A running forward of a far socket to a local one. Dropping it kills and
/// reaps the client and removes the local socket's directory.
pub(crate) struct Forward {
    child: Child,
    local: PathBuf,
    _dir: SocketDir,
}

impl Forward {
    /// Starts the client forwarding `far` on the host `remote` names, and
    /// waits up to `within` for the local end to accept.
    ///
    /// # Errors
    ///
    /// No runtime directory for the local socket, the client's own spawn
    /// error, and `TimedOut` naming the host when the local end does not
    /// accept in time or the client exits first.
    pub(crate) fn open(
        remote: &RemoteSpec,
        far: &Path,
        within: Duration,
    ) -> Result<Self, EngineError> {
        let dir = SocketDir::create().ok_or_else(|| {
            io(
                std::io::ErrorKind::NotFound,
                "no runtime directory to hold the forward's socket".to_string(),
            )
        })?;
        let local = dir.socket();
        // `-L` reads a `:` as the end of the local half
        if local.to_string_lossy().contains(':') || far.to_string_lossy().contains(':') {
            return Err(io(
                std::io::ErrorKind::InvalidInput,
                format!("{} or {} has a ':' in it", local.display(), far.display()),
            ));
        }
        let mut spec = local.clone().into_os_string();
        spec.push(":");
        spec.push(far);
        let mut command = Command::new(&remote.ssh_bin);
        command
            .args(forward_args(remote, spec))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = view_proc::spawn_tied_to_this_process(command)?;
        // drained for the forward's whole life, since a client blocked on a
        // full pipe stops relaying
        let said = super::far_sessions::read_off(child.stderr.take());
        let mut forward = Self {
            child,
            local,
            _dir: dir,
        };
        let deadline = Instant::now() + within;
        loop {
            if std::os::unix::net::UnixStream::connect(&forward.local).is_ok() {
                return Ok(forward);
            }
            let ended = view_proc::try_wait(&mut forward.child)?.is_some();
            if ended || Instant::now() >= deadline {
                let said = said.recv_timeout(STEP * 10).unwrap_or_default();
                let why = super::far_sessions::last_line(&String::from_utf8_lossy(&said))
                    .unwrap_or_else(|| format!("it did not open within {within:?}"));
                return Err(io(
                    std::io::ErrorKind::TimedOut,
                    format!("the ssh forward to {}: {why}", remote.target),
                ));
            }
            std::thread::sleep(STEP);
        }
    }

    /// The local end.
    pub(crate) fn local(&self) -> &Path {
        &self.local
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = view_proc::wait(&mut self.child);
    }
}

/// The client's arguments for the forward `spec` (`<local>:<far>`): the
/// spec's connection options, then the forward's own. A path that dies
/// without a reset is noticed by the client's keepalive within about 15 s,
/// unless the person's own options set it.
fn forward_args(remote: &RemoteSpec, spec: std::ffi::OsString) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = remote
        .connection_args()
        .into_iter()
        .map(Into::into)
        .collect();
    let target = args.pop().unwrap_or_default();
    let keepalive = ["ServerAliveInterval", "ServerAliveCountMax"];
    let set_by_person = remote.extra_ssh_opts.iter().any(|opt| {
        let key = opt
            .trim_start()
            .split(['=', ' ', '\t'])
            .next()
            .unwrap_or("");
        keepalive.iter().any(|name| name.eq_ignore_ascii_case(key))
    });
    if !set_by_person {
        for opt in ["ServerAliveInterval=5", "ServerAliveCountMax=3"] {
            args.extend(["-o".into(), opt.into()]);
        }
    }
    for arg in [
        "-N",
        "-o",
        "StreamLocalBindUnlink=yes",
        "-o",
        "ExitOnForwardFailure=yes",
        "-L",
    ] {
        args.push(arg.into());
    }
    args.extend([spec, target]);
    args
}

fn io(kind: std::io::ErrorKind, message: String) -> EngineError {
    EngineError::Io(std::io::Error::new(kind, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(remote: &RemoteSpec) -> Vec<String> {
        forward_args(remote, "/l.sock:/f.sock".into())
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_forward_keeps_the_path_alive_unless_the_person_sets_it() {
        let plain = args(&RemoteSpec::new("devbox"));
        let alive = ["-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"];
        assert!(plain.windows(4).any(|four| four == alive), "{plain:?}");
        assert_eq!(plain.last().map(String::as_str), Some("devbox"));
        for opt in ["ServerAliveInterval=60", "serveralivecountmax 9"] {
            let own = args(&RemoteSpec::new("devbox").with_ssh_opt(opt));
            assert!(
                !own.iter()
                    .any(|arg| alive.contains(&arg.as_str()) && arg != "-o"),
                "{own:?}"
            );
            assert!(own.iter().any(|arg| arg == opt), "{own:?}");
        }
    }
}
