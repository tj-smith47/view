//! The one string a remote spawn hands `ssh`: the far side's shell re-parses
//! it into the same `nvim --embed` invocation a local spawn runs directly.

use super::{late_attach_cmd, swap_recovery_cmd, EngineConfig, RemoteSpec};
use crate::handle::EngineError;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Builds the single string `ssh` hands to the remote shell for re-parsing.
///
/// `ssh` does not preserve [`Command::arg`] boundaries across the wire:
/// every argument trailing the destination is joined with spaces into one
/// string before the remote side ever sees it, so the string is constructed
/// here rather than left to an argv passthrough that does not exist. A
/// value carrying a space would otherwise word-split into extra remote
/// shell tokens, and one carrying `$`, a backtick or `;` would run as
/// remote shell syntax. Path-shaped variables that plausibly contain spaces
/// ([`crate::env::HOST_REDIRECT_VARS`]) are exactly what an engine forwards,
/// so both are reachable rather than theoretical.
///
/// Every token is single-quote-escaped uniformly, not only the ones judged
/// to need it: classifying which tokens are safe is the mistake that leaves
/// the one space-, quote- or `$`-bearing value unescaped.
///
/// Both halves of the plan cross, whatever put them in it -- a caller's own
/// overrides and removals, and a hermetic config's whole layer, which
/// [`EngineConfig::env_plan`] shapes for a far-side child before it gets
/// here. A `Some` entry becomes a `KEY=value`
/// assignment; a `None` entry becomes `env -u KEY`. A removal names a
/// variable that must be absent from the *child*, which is not the same
/// claim as undoing this host's own export: a remote editor started over
/// `ssh` inherits the remote user's login environment (sshd and PAM, then
/// the login shell's non-interactive startup files), and a redirect
/// variable set there reaches it exactly as one set here would.
///
/// `place` false leaves out the far side's socket script, which starts the
/// editor on its own default address.
///
/// # Errors
///
/// Off Unix, a token that is not valid Unicode has no byte view to forward
/// and is refused by name rather than transcoded (see [`token_bytes`]).
///
/// [`Command::arg`]: std::process::Command::arg
pub(super) fn remote_command_line(
    remote: &RemoteSpec,
    cfg: &EngineConfig,
    place: bool,
) -> Result<OsString, EngineError> {
    let mut tokens: Vec<Vec<u8>> = vec![b"env".to_vec()];
    let mut assignments: Vec<Vec<u8>> = Vec::new();
    for (name, value) in cfg.env_plan() {
        match value {
            Some(value) => {
                let mut assignment = token_bytes(&name)?;
                assignment.push(b'=');
                assignment.extend_from_slice(&token_bytes(&value)?);
                assignments.push(assignment);
            }
            // ahead of the `--` below, because `-u` is one of `env`'s own
            // options and `--` is what ends its option parsing
            None => {
                tokens.push(b"-u".to_vec());
                tokens.push(token_bytes(&name)?);
            }
        }
    }
    // `--` ends `env`'s own option parsing, so a remote nvim path beginning
    // with a dash is a program name rather than a flag. It goes here, ahead
    // of the assignments, and not between them and the program: every `env`
    // implementation measured (GNU, uutils, the BSD one macOS ships) reads
    // an operand after the assignments as the utility to run, and rejects
    // this one with `--: No such file or directory`.
    tokens.push(b"--".to_vec());
    tokens.append(&mut assignments);
    // `$0` and then the editor: the script places the socket on the far side
    // and runs the editor with the rest of this line as its arguments
    if place && !super::socket::listens_by_caller(cfg) {
        for token in ["sh", "-c", super::socket::REMOTE_LISTEN_SCRIPT, "sh"] {
            tokens.push(token.as_bytes().to_vec());
        }
    }
    tokens.push(remote.remote_nvim_bin.clone().into_bytes());
    // same order and the same reason as the local half: the swap answer
    // rides every spawn, ahead of the files it opens
    tokens.push(b"--embed".to_vec());
    tokens.push(b"--cmd".to_vec());
    tokens.push(swap_recovery_cmd(cfg).as_bytes().to_vec());
    // the same tokens the local half adds, in the same place: a remote
    // editor that waited for its UI would spend the whole ssh round trip
    // before sourcing anything
    if let Some((width, height)) = cfg.late_attach {
        if cfg.attaches_late() {
            tokens.push(b"--headless".to_vec());
        }
        tokens.push(b"--cmd".to_vec());
        tokens.push(late_attach_cmd(width, height).into_bytes());
    }
    for arg in &cfg.extra_args {
        tokens.push(token_bytes(arg)?);
    }
    let mut line: Vec<u8> = Vec::new();
    for token in &tokens {
        if !line.is_empty() {
            line.push(b' ');
        }
        line.extend_from_slice(&shell_quote(token));
    }
    line_into_os_string(line)
}

/// The bytes `token` contributes to a remote command line.
///
/// On Unix this is the `OsStr`'s own byte content, so a path or value the
/// local child would receive byte for byte crosses to the remote one
/// unchanged. Encoding is a property of the far side's filesystem and
/// locale, and a byte sequence that is not valid UTF-8 is an ordinary
/// filename there, not an error: decoding it lossily would silently point
/// the remote editor at a *different* path than the caller named, and
/// creating a file under that path on write is the same defect with a
/// permanent result.
///
/// # Errors
///
/// Off Unix there is no byte view of an `OsStr` at all, so a token that is
/// not valid Unicode is refused by name. A remote spawn from such a host is
/// rejected rather than silently altered.
fn token_bytes(token: &OsStr) -> Result<Vec<u8>, EngineError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(token.as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        match token.to_str() {
            Some(text) => Ok(text.as_bytes().to_vec()),
            None => Err(EngineError::Io(std::io::Error::other(format!(
                "a remote command line cannot carry {token:?}: it is not valid \
                 Unicode, and this platform offers no byte view of it to \
                 forward unchanged"
            )))),
        }
    }
}

/// Wraps the assembled command line back up as the single argument `ssh`
/// receives.
///
/// # Errors
///
/// Off Unix the bytes came from `str` and reassemble infallibly; the error
/// arm exists so no platform reaches for a lossy conversion.
fn line_into_os_string(line: Vec<u8>) -> Result<OsString, EngineError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(OsString::from_vec(line))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(line)
            .map(OsString::from)
            .map_err(|err| EngineError::Io(std::io::Error::other(err)))
    }
}

/// POSIX single-quote escaping: wraps `token` in `'...'` and replaces every
/// literal `'` inside it with `'\''` (close the quote, escape the quote,
/// reopen), the standard rule for a string a POSIX shell parses back as
/// exactly one word whatever its contents.
///
/// Byte-wise, never over `str`: single quoting is byte-transparent, and a
/// token that is not valid UTF-8 must survive it unchanged rather than be
/// decoded on the way through.
pub(super) fn shell_quote(token: &[u8]) -> Vec<u8> {
    let mut quoted = Vec::with_capacity(token.len() + 2);
    quoted.push(b'\'');
    for byte in token {
        if *byte == b'\'' {
            quoted.extend_from_slice(br"'\''");
        } else {
            quoted.push(*byte);
        }
    }
    quoted.push(b'\'');
    quoted
}

/// A child's standard output that counts the bytes read through it, so a
/// remote spawn whose handshake times out can say how much its client
/// passed back from the far side.
pub(super) struct Counted<R> {
    pub(super) inner: R,
    pub(super) bytes: Arc<AtomicU64>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.bytes
            .fetch_add(u64::try_from(read).unwrap_or(u64::MAX), Ordering::Relaxed);
        Ok(read)
    }
}

/// The file the ssh client `program` was run from: `program` itself where
/// it names a path, else the first `PATH` entry holding an executable of
/// that name, which is the search `exec` makes.
#[cfg(unix)]
pub(super) fn client_program(program: &OsStr, _child: &Child) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    if program.as_encoded_bytes().contains(&b'/') {
        return PathBuf::from(program);
    }
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join(program))
                .find(|candidate| {
                    std::fs::metadata(candidate)
                        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                })
        })
        .unwrap_or_else(|| PathBuf::from(program))
}

/// The image Windows started the ssh client `child` from. `Command`
/// searches the application and system directories ahead of `PATH`, so the
/// process itself is asked; `program` stands in where it cannot answer.
#[cfg(windows)]
pub(super) fn client_program(program: &OsStr, child: &Child) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};
    let mut name = vec![0_u16; 32_768];
    let mut len = u32::try_from(name.len()).unwrap_or(u32::MAX);
    // SAFETY: the handle is the child's own and stays open for the call,
    // and `len` holds the length of `name` in UTF-16 units.
    #[allow(unsafe_code)]
    let ok = unsafe {
        QueryFullProcessImageNameW(
            child.as_raw_handle(),
            PROCESS_NAME_WIN32,
            name.as_mut_ptr(),
            &mut len,
        )
    };
    match usize::try_from(len) {
        Ok(len) if ok != 0 && len <= name.len() => PathBuf::from(OsString::from_wide(&name[..len])),
        _ => PathBuf::from(program),
    }
}

/// The ssh client `program` as given, where no platform search applies.
#[cfg(not(any(unix, windows)))]
pub(super) fn client_program(program: &OsStr, _child: &Child) -> PathBuf {
    PathBuf::from(program)
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::client_program;
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::path::Path;

    /// A bare client name is named by the file the `PATH` search runs, and
    /// a client named by path as given.
    #[cfg(unix)]
    #[test]
    fn a_client_is_named_by_the_file_that_ran() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let bare = client_program(OsStr::new("sh"), &child);
        let named = client_program(OsStr::new("./no/such/ssh"), &child);
        child.wait().unwrap();
        assert!(
            bare.is_absolute() && bare.is_file() && bare.ends_with("sh"),
            "{bare:?}"
        );
        assert_eq!(named, Path::new("./no/such/ssh"));
    }

    /// A bare client name is named by the image Windows started, which the
    /// name alone does not give.
    #[cfg(windows)]
    #[test]
    fn a_client_is_named_by_the_image_that_ran() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit 0"])
            .spawn()
            .unwrap();
        let named = client_program(OsStr::new("cmd"), &child);
        child.wait().unwrap();
        assert!(named.is_absolute() && named.is_file(), "{named:?}");
        assert!(
            named
                .file_name()
                .is_some_and(|file| file.eq_ignore_ascii_case("cmd.exe")),
            "{named:?}"
        );
    }
}
