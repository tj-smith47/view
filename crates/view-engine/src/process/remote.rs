//! The one string a remote spawn hands `ssh`: the far side's shell re-parses
//! it into the same `nvim --embed` invocation a local spawn runs directly.

use super::startup_cmd::far_loader;
use super::{late_attach_cmd, swap_recovery_cmd, EngineConfig};
use crate::handle::EngineError;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[cfg(unix)]
pub(crate) mod far_sessions;

/// The text of `FAR_START_REFUSED`, for the far side's scripts to carry.
macro_rules! far_start_refused {
    () => {
        "view: the far side cannot start"
    };
}

pub(super) mod far_startup;
#[cfg(unix)]
pub(crate) mod forward;
#[cfg(unix)]
pub(crate) mod session;

/// The variable an OpenSSH server on Windows leaves in a session it starts
/// without a terminal, naming the kind of each standard handle it gave its
/// own child. An ssh client that inherits it takes the pipes view gives it
/// for that kind, and forwards nothing through them.
const POSIX_FD_STATE_VAR: &str = "c28fc6f98a2c44abbbd89d6a3037d0d9_POSIX_FD_STATE";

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSpec {
    /// The destination, in ssh's own `[user@]host` syntax verbatim: it is
    /// handed to the client unparsed, so an alias defined in the user's own
    /// `~/.ssh/config` resolves exactly as it does on their command line.
    ///
    /// It must name a host: an empty destination, or one beginning with a
    /// dash (which a client reads as one of its own options), is refused by
    /// [`Engine::spawn`](super::Engine::spawn).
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
    /// Whether the startup chunk travels over the connection's standard
    /// input (see [`with_startup_over_stdin`](Self::with_startup_over_stdin)).
    startup_over_stdin: bool,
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
            startup_over_stdin: false,
        }
    }

    /// Sends the startup chunk over the connection's standard input when
    /// `on`, ahead of the RPC stream, where a far-side reader keeps it in a
    /// private file the editor reads and removes; on the remote command line
    /// otherwise, which is the default. A launch from Windows that carries
    /// the chunk is refused unless it is on, since the chunk is longer than
    /// the command line Windows takes.
    #[must_use]
    pub fn with_startup_over_stdin(mut self, on: bool) -> Self {
        self.startup_over_stdin = on;
        self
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

    /// The ssh client this spec names, with no arguments yet. Every ssh
    /// client view starts is built here.
    ///
    /// The client gets this process's environment less one variable, which
    /// an OpenSSH server on Windows sets and which makes a client under it
    /// hang on a piped standard input or output. No other system sets it,
    /// so removing it there changes nothing.
    #[must_use]
    pub fn client_command(&self) -> Command {
        let mut command = Command::new(&self.ssh_bin);
        command.env_remove(POSIX_FD_STATE_VAR);
        command
    }

    /// The ssh client that sends `line`, already quoted for the far shell,
    /// to the host this spec names over a connection made the way a
    /// session's is, with nothing on its standard input. The caller sets
    /// where its output goes.
    #[must_use]
    pub fn one_shot_command(&self, line: &OsStr) -> Command {
        let mut command = self.client_command();
        command
            // the Windows client never sees the end of a null input, so a
            // far command that reads its input would wait on it
            .arg("-n")
            .args(self.connection_args())
            .arg(line)
            .stdin(Stdio::null());
        command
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

    /// The one string `ssh` hands the far shell to run the far editor with
    /// `args` and nothing else: `env --`, [`remote_nvim_bin`](Self::remote_nvim_bin)
    /// and `args`, each word quoted as a session's own line quotes it.
    ///
    /// # Errors
    ///
    /// Off Unix, a line that is not valid Unicode, which no line built from
    /// text is.
    pub fn editor_line(&self, args: &[&str]) -> Result<OsString, EngineError> {
        let tokens: Vec<Vec<u8>> = self
            .editor_words(args)
            .iter()
            .map(|word| word.as_bytes().to_vec())
            .collect();
        joined_line(&tokens)
    }

    /// The words of [`editor_line`](Self::editor_line) before they are
    /// quoted: `env`, `--`, [`remote_nvim_bin`](Self::remote_nvim_bin) and
    /// `args`.
    #[must_use]
    pub fn editor_words<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        ["env", "--", self.remote_nvim_bin.as_str()]
            .into_iter()
            .chain(args.iter().copied())
            .collect()
    }
}

impl super::Engine {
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
        self.remote.is_some()
    }

    /// The far host this engine was spawned on, or `None` for a local editor
    /// and for an engine attached to.
    #[must_use]
    pub fn remote(&self) -> Option<&RemoteSpec> {
        self.remote.as_ref()
    }

    /// The address the far editor listens on, on the host
    /// [`remote`](Self::remote) names. `None` for a local editor, for one
    /// attached to, and where the far editor listens nowhere.
    #[must_use]
    pub fn far_listen(&self) -> Option<&str> {
        self.far_listen.as_deref()
    }
}

/// Where the editor that answered `servername` listens: the address of a
/// local one, and the name a `remote` one gives on its own host.
pub(super) fn listening(
    servername: &rmpv::Value,
    remote: bool,
) -> (Option<Arc<super::EngineAddr>>, Option<String>) {
    let name = servername.as_str();
    if remote {
        let far = name.filter(|name| !name.is_empty());
        return (None, far.map(str::to_owned));
    }
    // a Windows editor's address is a named pipe
    let addr = name
        .filter(|_| cfg!(unix))
        .map(|name| Arc::new(super::EngineAddr::Socket(PathBuf::from(name))));
    (addr, None)
}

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
/// Where the startup chunk travels over standard input
/// ([`RemoteSpec::with_startup_over_stdin`]), the line starts with the
/// reader [`far_startup::FAR_STARTUP_SCRIPT`] and its `--cmd` is the loader
/// that reads the reader's file.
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
    let mut tokens = env_tokens(cfg)?;
    let over_stdin = far_startup::chunk(cfg).map(|chunk| chunk.len());
    // `$0`, the chunk's length and then the rest of this line, which the
    // reader runs once the chunk is in its file
    if let Some(len) = over_stdin {
        for token in ["sh", "-c", far_startup::FAR_STARTUP_SCRIPT, "sh"] {
            tokens.push(token.as_bytes().to_vec());
        }
        tokens.push(len.to_string().into_bytes());
    }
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
        let cmd = match over_stdin {
            Some(_) => far_loader(width, height, None),
            None => late_attach_cmd(width, height, None),
        };
        tokens.push(cmd.into_bytes());
    }
    for arg in &cfg.extra_args {
        tokens.push(token_bytes(arg)?);
    }
    // sh and fish wait for the last command of a line, and a shell waiting
    // for an editor that runs on after a `:detach` holds the connection open
    let mut line = OsString::from("exec ");
    line.push(joined_line(&tokens)?);
    Ok(line)
}

/// `env`, the removals and the assignments `cfg`'s plan makes, and the `--`
/// between them, as the tokens a remote command line starts with.
///
/// # Errors
///
/// [`token_bytes`]'s.
fn env_tokens(cfg: &EngineConfig) -> Result<Vec<Vec<u8>>, EngineError> {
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
    Ok(tokens)
}

/// `tokens`, each single-quoted, joined with spaces into the one argument
/// `ssh` hands the far shell.
///
/// # Errors
///
/// [`line_into_os_string`]'s.
fn joined_line(tokens: &[Vec<u8>]) -> Result<OsString, EngineError> {
    let mut line: Vec<u8> = Vec::new();
    for token in tokens {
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
pub(super) fn refuse_incoherent_remote(cfg: &EngineConfig) -> Result<(), EngineError> {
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

/// The remote half of [`build_command`](super::build_command): the system
/// `ssh` client, carrying its own connection options and then the one string
/// the far side's shell re-parses into the same `nvim --embed` invocation the
/// local half runs directly.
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
///
/// # Errors
///
/// [`remote_command_line`]'s. On Windows, an `InvalidInput` where the
/// startup chunk would ride the command line (see `refusal_on_windows`).
pub(super) fn remote_command(
    remote: &RemoteSpec,
    cfg: &EngineConfig,
    place: bool,
) -> Result<Command, EngineError> {
    let mut command = remote.client_command();
    command.args(remote.connection_args());
    // the destination ends the client's own arguments; the single command
    // string the far side's shell re-parses follows it
    command.arg(remote_command_line(remote, cfg, place)?);
    #[cfg(windows)]
    if let Some(refusal) = refusal_on_windows(remote, cfg) {
        return Err(EngineError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            refusal,
        )));
    }
    Ok(command)
}

/// Why a remote launch of `cfg` through `remote` cannot be started from
/// Windows, or `None` where it carries no startup chunk or sends the chunk
/// over standard input.
///
/// The startup chunk alone is longer than the command line Windows takes.
#[cfg(any(windows, test))]
pub(super) fn refusal_on_windows(remote: &RemoteSpec, cfg: &EngineConfig) -> Option<&'static str> {
    (far_startup::carries(cfg) && !remote.startup_over_stdin).then_some(
        "the startup chunk does not fit on a Windows command line: send it \
         over standard input with RemoteSpec::with_startup_over_stdin(true)",
    )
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

    /// The far editor's line is `env --` and the editor, each word quoted
    /// the way a session's own line quotes it, so a name with a space or a
    /// quote reaches the far shell as one word.
    #[test]
    fn an_editor_line_quotes_every_word_the_way_a_session_line_does() {
        let spec = super::RemoteSpec::new("host").with_remote_nvim_bin("/opt/my nvim/it's");
        let line = spec.editor_line(&["--version"]).unwrap();
        assert_eq!(
            line.to_str().unwrap(),
            r"'env' '--' '/opt/my nvim/it'\''s' '--version'"
        );
        assert_eq!(
            spec.editor_words(&["--version"]),
            ["env", "--", "/opt/my nvim/it's", "--version"]
        );
    }

    /// A unix client's remote line carries the startup chunk as its last
    /// word, as it always has, and sends nothing ahead of the RPC stream. A
    /// line whose chunk travels over standard input starts the reader with
    /// the chunk's length and ends with the loader of the reader's file.
    #[test]
    fn the_chunk_rides_a_unix_line_and_the_reader_takes_it_otherwise() {
        use super::super::startup_cmd::{far_loader, file_body};
        use super::super::{late_attach_cmd, EngineConfig};
        use super::{far_startup, remote_command_line, shell_quote, RemoteSpec};
        let line = |remote: RemoteSpec| {
            let cfg = EngineConfig::default()
                .with_remote(remote.clone())
                .with_late_attach(500, 200);
            let line = remote_command_line(&remote, &cfg, true).unwrap();
            let sent = far_startup::chunk(&cfg);
            (line.to_string_lossy().into_owned(), sent)
        };
        let quoted = |text: &str| String::from_utf8(shell_quote(text.as_bytes())).unwrap();
        let (inline, sent) = line(RemoteSpec::new("host").with_startup_over_stdin(false));
        assert_eq!(sent, None);
        assert!(inline.ends_with(&format!(" {}", quoted(&late_attach_cmd(500, 200, None)))));
        assert!(!inline.contains("export VIEW_STARTUP_FILE"));
        assert!(!inline.contains("os.getenv('VIEW_STARTUP_FILE')"));
        assert_eq!(line(RemoteSpec::new("host")).0, inline);
        let (read, sent) = line(RemoteSpec::new("host").with_startup_over_stdin(true));
        let body = file_body();
        assert_eq!(sent.as_deref(), Some(body.as_str()));
        let reader = format!(
            "{} {} {} {} {}",
            quoted("sh"),
            quoted("-c"),
            quoted(far_startup::FAR_STARTUP_SCRIPT),
            quoted("sh"),
            quoted(&body.len().to_string())
        );
        assert!(read.starts_with(&format!("exec 'env' '--' {reader} 'sh' '-c' ")));
        assert!(read.ends_with(&format!(" {}", quoted(&far_loader(500, 200, None)))));
    }

    /// The default remote line, placed and unplaced, is byte for byte the
    /// one pinned here: the two lines, each ended by a newline, keep this
    /// length and FNV-1a hash, so a change to either is made on purpose.
    #[test]
    fn the_default_remote_line_keeps_its_pinned_length_and_hash() {
        use super::super::EngineConfig;
        use super::{remote_command_line, RemoteSpec};
        let remote = RemoteSpec::new("host");
        let cfg = EngineConfig::default()
            .with_remote(remote.clone())
            .with_late_attach(500, 200);
        let mut text = Vec::new();
        for place in [true, false] {
            let line = remote_command_line(&remote, &cfg, place).unwrap();
            text.extend_from_slice(line.as_encoded_bytes());
            text.push(b'\n');
        }
        let hash = view_core::hash::fnv1a(&text);
        assert_eq!((text.len(), hash), (86_334, 0x9af3_e2ee_1510_5767));
    }

    /// The client is the program the spec names, and its environment differs
    /// from this process's in the one variable removed.
    #[test]
    fn a_client_is_started_without_the_handle_variable_of_an_ssh_server() {
        let spec = super::RemoteSpec::new("host").with_ssh_bin("/opt/pinned/ssh");
        let command = spec.client_command();
        assert_eq!(command.get_program(), "/opt/pinned/ssh");
        assert_eq!(command.get_args().count(), 0);
        let removed = OsStr::new("c28fc6f98a2c44abbbd89d6a3037d0d9_POSIX_FD_STATE");
        assert_eq!(command.get_envs().collect::<Vec<_>>(), [(removed, None)]);
    }

    /// The connection's own arguments follow `-n` and end with the
    /// destination, and the line crosses as one argument.
    #[test]
    fn a_one_shot_client_sends_one_line_after_the_connection_arguments() {
        let spec = super::RemoteSpec::new("host")
            .with_port(2222)
            .with_ssh_opt("ProxyJump=bastion");
        let command = spec.one_shot_command(OsStr::new("'env' '--' 'nvim'"));
        assert_eq!(command.get_program(), "ssh");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "-n",
                "-T",
                "-o",
                "BatchMode=yes",
                "-p",
                "2222",
                "-o",
                "ProxyJump=bastion",
                "host",
                "'env' '--' 'nvim'"
            ]
        );
        assert_eq!(
            command.get_envs().collect::<Vec<_>>(),
            spec.client_command().get_envs().collect::<Vec<_>>()
        );
    }

    /// `Command` keeps its standard input to itself, so the far command here
    /// names what it was given.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_one_shot_client_is_given_a_null_input() {
        let client = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures/fake-ssh");
        let out = super::RemoteSpec::new("host")
            .with_ssh_bin(client)
            .one_shot_command(OsStr::new("readlink /proc/self/fd/0"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/dev/null\n");
    }

    /// A remote launch from Windows that carries a startup chunk is refused
    /// by name unless the chunk travels over standard input, and a launch
    /// from any other host is let through either way.
    #[test]
    fn a_remote_launch_from_windows_is_refused_unless_its_chunk_goes_over_stdin() {
        use super::super::EngineConfig;
        use super::{refusal_on_windows, remote_command, RemoteSpec};
        let cfg = |remote: &RemoteSpec| {
            EngineConfig::default()
                .with_remote(remote.clone())
                .with_late_attach(500, 200)
        };
        let inline = RemoteSpec::new("host");
        let refusal =
            refusal_on_windows(&inline, &cfg(&inline)).expect("a launch from Windows let through");
        assert_eq!(
            refusal,
            "the startup chunk does not fit on a Windows command line: \
             send it over standard input with \
             RemoteSpec::with_startup_over_stdin(true)"
        );
        let over_stdin = RemoteSpec::new("host").with_startup_over_stdin(true);
        assert_eq!(refusal_on_windows(&over_stdin, &cfg(&over_stdin)), None);
        let chunkless = EngineConfig::default().with_remote(inline.clone());
        assert_eq!(refusal_on_windows(&inline, &chunkless), None);
        let built = remote_command(&inline, &cfg(&inline), true);
        #[cfg(windows)]
        assert_eq!(built.unwrap_err().to_string(), refusal);
        #[cfg(not(windows))]
        assert!(built.is_ok(), "a launch from this host was refused");
        assert!(remote_command(&over_stdin, &cfg(&over_stdin), true).is_ok());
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
