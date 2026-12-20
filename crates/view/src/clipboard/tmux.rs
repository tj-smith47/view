//! A copy and a paste through tmux itself, for a view running inside it.
//!
//! nvim's own clipboard provider copies inside tmux with
//! `tmux load-buffer -w -` and pastes with
//! `tmux refresh-client -l && sleep 0.05 && tmux save-buffer -`. The `-w`
//! copy sets the clipboard of the terminal tmux runs in from tmux's own
//! side, whatever `set-clipboard` says, and it is not held back while tmux
//! redraws the pane the way an OSC 52 escape written into the pane can be.
//! tmux sends it to one terminal: the client attached to the session that
//! was used last, which is the terminal being typed in.
//!
//! [`route`] is the one rule for whether a copy goes this way, and `view
//! doctor`'s tmux row reads it too.
//!
//! Pictures reach the terminal behind tmux wrapped for tmux to pass on.
//! [`client`] reads what tmux says about one attached terminal: the name it
//! gave tmux, and from `show-messages -T` whether tmux writes it the two
//! colours a placeholder cell carries. [`Tmux::pictures`] reads every
//! client on the server in one call, for
//! [`view_core::model::tmux_pictures`] to decide from.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use view_core::model::{ClientName, TmuxClient, TmuxClients};

use crate::osc52::Osc52Job;

/// How long a copy through tmux may take before it is ended and the copy is
/// written as an escape.
pub(crate) const COPY_BOUND: Duration = Duration::from_secs(1);

/// How long tmux is given to say its version and the terminal of view's
/// pane, the answer [`route`] decides from.
pub(crate) const PROBE_BOUND: Duration = Duration::from_secs(1);

/// The pause between asking the outer terminal for its clipboard and reading
/// tmux's newest buffer, the `sleep 0.05` of nvim's provider. A fixed wait:
/// the terminal's answer reaches tmux with nothing on view's side to wait
/// on.
const REFRESH_WAIT: Duration = Duration::from_millis(50);

/// How long a paste through tmux may take before it answers nothing.
///
/// The bound covers two process starts, `refresh-client -l` and
/// `save-buffer -`, with [`REFRESH_WAIT`] between them on a loaded host. It
/// stays under the one second nvim's own OSC 52 provider waits for an answer
/// (see `READ_BUDGET` in the clipboard module), with room left for the RPC
/// hop and the provider's polling.
pub(crate) const PASTE_BUDGET: Duration = Duration::from_millis(600);

/// The format the probe asks tmux to expand for view's pane.
const PROBE_FORMAT: &str = "#{version}|#{pane_tty}";

/// The format the pictures read asks tmux to expand for view's pane: its
/// terminal and its `allow-passthrough`.
const PICTURES_PANE_FORMAT: &str = "#{pane_tty}|#{allow-passthrough}";

/// The format the pictures read asks tmux to expand for each client on its
/// server: the client's terminal device, then the name that terminal gave
/// itself, last since a name may hold any character.
const PICTURES_CLIENT_FORMAT: &str = "#{client_tty}|#{client_termtype}";

/// The most of tmux's answer to the pictures read that is kept, room for
/// the `show-messages -T` entries of more than a hundred clients. A client
/// whose entry falls past it is read as one tmux writes neither colour to.
pub(crate) const PICTURES_CAP: usize = 1 << 20;

/// What `show-messages -T` says tmux writes to one terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalColours {
    /// The terminal's device, such as `/dev/pts/4`.
    pub(crate) tty: String,
    /// Whether tmux writes a 24-bit foreground as it is: `setrgbf`, `Tc`
    /// or `RGB` in its entry.
    pub(crate) foreground: bool,
    /// Whether tmux writes the underline colour: `Setulc` in its entry.
    pub(crate) underline: bool,
}

/// `text` split at the first `Terminal N: ...` block of `show-messages -T`:
/// the lines ahead of it, and what each block says.
pub(crate) fn split_terminals(text: &str) -> (Vec<&str>, Vec<TerminalColours>) {
    let mut head = Vec::new();
    let mut terminals: Vec<TerminalColours> = Vec::new();
    for line in text.lines() {
        if let Some(block) = line.strip_prefix("Terminal ") {
            let tty = block
                .rfind(" for ")
                .map(|at| &block[at + 5..])
                .and_then(|rest| rest.rsplit_once(", flags=").map(|(tty, _)| tty))
                .unwrap_or_default();
            terminals.push(TerminalColours {
                tty: tty.to_owned(),
                foreground: false,
                underline: false,
            });
            continue;
        }
        let Some(terminal) = terminals.last_mut() else {
            head.push(line);
            continue;
        };
        let Some((name, value)) = line
            .trim_start()
            .split_once(": ")
            .and_then(|(_, rest)| rest.split_once(": "))
        else {
            continue;
        };
        let string = value.starts_with("(string)");
        let flag = value == "(flag) true";
        match name {
            "setrgbf" => terminal.foreground |= string,
            "Tc" | "RGB" => terminal.foreground |= flag,
            "Setulc" => terminal.underline |= string,
            _ => {}
        }
    }
    (head, terminals)
}

/// What tmux says about the client on `tty` whose terminal named itself
/// `termtype`, as `#{client_termtype}` expands, with the colours read from
/// `terminals`. A client with no terminal block passes neither colour.
pub(crate) fn client(termtype: &str, tty: &str, terminals: &[TerminalColours]) -> TmuxClient {
    let name = if termtype.trim().is_empty() {
        ClientName::Unnamed
    } else if view_tui::tiers::draws_placeholders(termtype) {
        ClientName::Draws
    } else {
        ClientName::Refused
    };
    let colours = terminals.iter().find(|t| !tty.is_empty() && t.tty == tty);
    TmuxClient {
        name,
        foreground: colours.is_some_and(|t| t.foreground),
        underline: colours.is_some_and(|t| t.underline),
    }
}

/// What tmux's answer to the pictures read says: the terminal of view's
/// pane and its `allow-passthrough` on the first line, a client on each
/// line after it, then `show-messages -T`. A view in a terminal other than
/// the pane reads as no client.
fn pictures_read(stdout: &str, own_tty: Option<&Path>) -> TmuxClients {
    let (head, terminals) = split_terminals(stdout);
    let mut lines = head.into_iter();
    let first = lines.next().unwrap_or_default();
    let (pane_tty, passthrough) = first.split_once('|').unwrap_or((first, ""));
    if !in_pane(pane_tty, own_tty) {
        return TmuxClients::default();
    }
    let clients = lines.filter(|line| !line.is_empty()).map(|line| {
        let (tty, termtype) = line.split_once('|').unwrap_or((line, ""));
        client(termtype, tty, &terminals)
    });
    TmuxClients::read(clients, passthrough.trim() == "all")
}

/// Whether view, in `own_tty`, runs in the pane tmux says runs on
/// `pane_tty`. A terminal view cannot name, or a pane tmux names no
/// terminal for, is taken to be the pane.
pub(crate) fn in_pane(pane_tty: &str, own_tty: Option<&Path>) -> bool {
    let pane_tty = pane_tty.trim();
    own_tty.is_none_or(|own| pane_tty.is_empty() || own == Path::new(pane_tty))
}

/// The tmux a copy goes through, the environment it runs with, the pane
/// view runs in, the terminal view itself runs in and how long a paste
/// waits on it.
#[derive(Clone)]
pub(crate) struct Tmux {
    program: PathBuf,
    env: Vec<(&'static str, OsString)>,
    pane: Option<OsString>,
    own_tty: Option<PathBuf>,
    read_budget: Duration,
}

/// Where a copy bound for the terminal goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// Through `tmux load-buffer -w`.
    Through,
    /// Through tmux, from a tmux whose version does not say whether it
    /// takes `-w`: the first copy finds out.
    Untested,
    /// To the terminal as the OSC 52 escape, for the rest of the session.
    Escape(Why),
}

/// Why copies go to the terminal as an escape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// `TMUX` is set and `TMUX_PANE` is not, so view cannot ask about its
    /// pane.
    NoPane,
    /// view runs in a terminal other than the tmux pane `TMUX_PANE` names,
    /// such as one started from a tmux pane that inherited `TMUX`.
    OtherTerminal,
    /// The tmux takes no `-w`.
    OlderTmux,
    /// No `tmux` on `PATH`.
    NotFound,
}

/// What the probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probed {
    Route(Route),
    /// tmux failed or gave no answer within [`PROBE_BOUND`]: nothing is
    /// known, and the next copy asks again.
    NoAnswer,
}

/// How a copy through tmux went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Copied {
    Taken,
    /// tmux refused `-w` as a flag it does not know.
    Refused,
    NotFound,
    /// tmux failed in some other way or gave no answer: this copy only.
    Failed,
}

/// Whether a tmux of `version`, as `#{version}` expands, takes
/// `load-buffer -w`. `None` where the version does not say.
///
/// `-w` came with tmux 3.2. `master` and `next-*` are builds of the
/// development tree, which has it. OpenBSD's base tmux writes
/// `openbsd-X.Y`: the flag was committed in September 2020, after OpenBSD
/// 6.7 and before 6.9, and whether 6.8 carries it is not known. An empty
/// version comes from a tmux older than 2.4, the first with `#{version}`.
pub(crate) fn takes_w(version: &str) -> Option<bool> {
    let version = version.trim();
    if version.is_empty() {
        return Some(false);
    }
    if version == "master" || version.starts_with("next-") {
        return Some(true);
    }
    if let Some(release) = version.strip_prefix("openbsd-") {
        return match numbers(release)? {
            (6, 8) => None,
            release => Some(release >= (6, 9)),
        };
    }
    Some(numbers(version)? >= (3, 2))
}

/// The major and minor number in `text`, read the way nvim's own provider
/// reads tmux's version: from its first number.
fn numbers(text: &str) -> Option<(u32, u32)> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let mut parts = text[start..]
        .split(|c: char| !c.is_ascii_digit())
        .map(|part| part.parse::<u32>().unwrap_or(0));
    Some((parts.next().unwrap_or(0), parts.next().unwrap_or(0)))
}

/// Where a copy goes from a tmux of `version` whose pane, when `pane_set`,
/// runs on `pane_tty`, for a view whose own terminal is `own_tty`.
///
/// A terminal view cannot name, or a pane tmux names no terminal for, is
/// taken to be the pane.
pub(crate) fn route(
    version: &str,
    pane_set: bool,
    pane_tty: &str,
    own_tty: Option<&Path>,
) -> Route {
    if !pane_set {
        return Route::Escape(Why::NoPane);
    }
    if !in_pane(pane_tty, own_tty) {
        return Route::Escape(Why::OtherTerminal);
    }
    match takes_w(version) {
        Some(true) => Route::Through,
        Some(false) => Route::Escape(Why::OlderTmux),
        None => Route::Untested,
    }
}

/// Whether `stderr` is tmux refusing a flag `load-buffer` does not know:
/// `command load-buffer: unknown flag -w` from tmux 3.3 and later, and the
/// usage line from older ones.
fn refused(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    text.contains("unknown flag -w") || text.trim_start().starts_with("usage: load-buffer")
}

impl Tmux {
    /// The `tmux` on `PATH`, when `TMUX` said at launch that view runs
    /// inside tmux, with `TMUX_PANE` and the terminal view runs in. `None`
    /// elsewhere, and off unix, where the loop has no waker to call when a
    /// copy has to go back to it as an escape.
    pub(crate) fn inside() -> Option<Self> {
        let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        if !cfg!(unix) || set("TMUX").is_none() {
            return None;
        }
        #[cfg(unix)]
        let own_tty = view_tui::input::terminal_name();
        #[cfg(not(unix))]
        let own_tty = None;
        Some(Self {
            program: PathBuf::from("tmux"),
            env: Vec::new(),
            pane: set("TMUX_PANE"),
            own_tty,
            read_budget: PASTE_BUDGET,
        })
    }

    /// The tmux at `program`, run with `env` added to view's environment,
    /// for a view in `pane` whose own terminal is `own_tty`, read within
    /// [`PASTE_BUDGET`].
    #[cfg(test)]
    pub(crate) fn at(
        program: PathBuf,
        env: Vec<(&'static str, OsString)>,
        pane: Option<&str>,
        own_tty: Option<&Path>,
    ) -> Self {
        Self {
            program,
            env,
            pane: pane.map(OsString::from),
            own_tty: own_tty.map(Path::to_path_buf),
            read_budget: PASTE_BUDGET,
        }
    }

    /// This tmux with its paste given `budget`.
    #[cfg(all(test, unix))]
    pub(crate) fn reading_within(self, budget: Duration) -> Self {
        Self {
            read_budget: budget,
            ..self
        }
    }

    fn command(&self, args: &[&std::ffi::OsStr]) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Asks tmux its version and the terminal of view's pane, in one call
    /// ended at [`PROBE_BOUND`], and decides the [`Route`] from them.
    pub(crate) fn probe(&self) -> Probed {
        let Some(pane) = &self.pane else {
            return Probed::Route(Route::Escape(Why::NoPane));
        };
        let command = self.command(&[
            "display-message".as_ref(),
            "-p".as_ref(),
            "-t".as_ref(),
            pane,
            PROBE_FORMAT.as_ref(),
        ]);
        let failure = match view_proc::output_within(command, PROBE_BOUND) {
            Ok(Some(output)) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                let first = text.lines().next().unwrap_or_default();
                let (version, pane_tty) = first.split_once('|').unwrap_or((first, ""));
                return Probed::Route(route(version, true, pane_tty, self.own_tty.as_deref()));
            }
            Ok(Some(output)) => format!("tmux display-message exited with {}", output.status),
            Ok(None) => format!("tmux display-message gave no answer in {PROBE_BOUND:?}"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Probed::Route(Route::Escape(Why::NotFound))
            }
            Err(err) => format!("tmux display-message could not run: {err}"),
        };
        crate::vlog::log("clipboard", &failure);
        Probed::NoAnswer
    }

    /// The one call the pictures read makes: the terminal and
    /// `allow-passthrough` of view's pane, every client on the server, and
    /// what tmux writes to each client's terminal.
    fn pictures_command(&self, pane: &std::ffi::OsStr) -> Command {
        self.command(&[
            "display-message".as_ref(),
            "-p".as_ref(),
            "-t".as_ref(),
            pane,
            PICTURES_PANE_FORMAT.as_ref(),
            ";".as_ref(),
            "list-clients".as_ref(),
            "-F".as_ref(),
            PICTURES_CLIENT_FORMAT.as_ref(),
            ";".as_ref(),
            "show-messages".as_ref(),
            "-T".as_ref(),
        ])
    }

    /// What tmux says about every terminal attached to its server, read in
    /// one call ended at [`PROBE_BOUND`] and kept to [`PICTURES_CAP`].
    /// `None` when tmux gave no answer.
    pub(crate) fn pictures(&self) -> Option<TmuxClients> {
        let Some(pane) = &self.pane else {
            return Some(TmuxClients::default());
        };
        let failure = match view_proc::output_within_capped(
            self.pictures_command(pane),
            PROBE_BOUND,
            PICTURES_CAP,
        ) {
            Ok(Some(output)) if output.status.success() => {
                return Some(pictures_read(
                    &String::from_utf8_lossy(&output.stdout),
                    self.own_tty.as_deref(),
                ))
            }
            Ok(Some(output)) => format!("tmux list-clients exited with {}", output.status),
            Ok(None) => format!("tmux list-clients gave no answer in {PROBE_BOUND:?}"),
            Err(err) => format!("tmux list-clients could not run: {err}"),
        };
        crate::vlog::log("pictures", &failure);
        None
    }

    /// Puts `text` in a tmux paste buffer and on the clipboard of the
    /// terminal tmux sends it to, the text on tmux's standard input and
    /// nowhere else.
    pub(crate) fn copy(&self, text: &str) -> Copied {
        let command = self.command(&["load-buffer".as_ref(), "-w".as_ref(), "-".as_ref()]);
        let (failure, copied) =
            match view_proc::output_within_feeding(command, text.as_bytes().to_vec(), COPY_BOUND) {
                Ok(Some(output)) if output.status.success() => return Copied::Taken,
                Ok(Some(output)) if refused(&output.stderr) => {
                    ("tmux load-buffer refused -w".to_owned(), Copied::Refused)
                }
                Ok(Some(output)) => (
                    format!("tmux load-buffer -w exited with {}", output.status),
                    Copied::Failed,
                ),
                Ok(None) => (
                    format!("tmux load-buffer -w gave no answer in {COPY_BOUND:?}"),
                    Copied::Failed,
                ),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    ("no tmux on PATH".to_owned(), Copied::NotFound)
                }
                Err(err) => (
                    format!("tmux load-buffer -w could not run: {err}"),
                    Copied::Failed,
                ),
            };
        crate::vlog::log("clipboard", &failure);
        copied
    }

    /// The text of tmux's newest paste buffer, read the way nvim's provider
    /// reads it: `refresh-client -l` asks the outer terminal for its
    /// clipboard, whose answer becomes tmux's newest buffer, and after
    /// [`REFRESH_WAIT`] `save-buffer -` writes that buffer. `refresh-client
    /// -l` came with tmux 2.9, older than any tmux a copy goes through.
    ///
    /// The read runs on a thread of its own and is given up at this tmux's
    /// read budget, the processes, the wait and the read of their output
    /// included; the thread is left to end at its processes' own bounds.
    /// The budget is [`PASTE_BUDGET`] everywhere outside a test. `None` when
    /// tmux holds no buffer or fails. A read the budget ends answers the
    /// empty string: what tmux holds may be newer than any copy of view's,
    /// so view's own copy would be a stale answer.
    pub(crate) fn paste_within_budget(&self) -> Option<String> {
        let budget = self.read_budget;
        let tmux = self.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        if view_proc::spawn_thread("view-clipboard-tmux-read", move || {
            let _ = tx.send(tmux.paste(budget));
        })
        .is_err()
        {
            crate::vlog::log("clipboard", "could not start a tmux read thread");
            return None;
        }
        match rx.recv_timeout(budget) {
            Ok(text) => text,
            Err(_) => {
                crate::vlog::log_with("clipboard", || {
                    format!("tmux read exceeded {budget:?}; answering nothing")
                });
                Some(String::new())
            }
        }
    }

    fn paste(&self, bound: Duration) -> Option<String> {
        let refresh = self.command(&["refresh-client".as_ref(), "-l".as_ref()]);
        let _ = view_proc::output_within(refresh, bound);
        let until = Instant::now() + REFRESH_WAIT;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if left.is_zero() {
                break;
            }
            std::thread::park_timeout(left);
        }
        let save = self.command(&["save-buffer".as_ref(), "-".as_ref()]);
        match view_proc::output_within(save, bound) {
            Ok(Some(output)) if output.status.success() => {
                Some(String::from_utf8_lossy(&output.stdout).into_owned())
            }
            _ => None,
        }
    }
}

/// The text `job` copies: view's own lines joined, or the decoded payload
/// of an escape nvim formed. `None` for an escape whose payload is not
/// base64; it goes to the terminal as it came.
pub(crate) fn job_text(job: &Osc52Job) -> Option<String> {
    match job {
        Osc52Job::Copy { lines, regtype, .. } => {
            Some(view_native::clipboard::lines_to_text(lines, *regtype))
        }
        Osc52Job::Passthrough(bytes) => {
            let body = bytes.strip_prefix(b"\x1b]52;")?;
            let body = body
                .strip_suffix(b"\x1b\\")
                .or_else(|| body.strip_suffix(b"\x07"))?;
            let payload = &body[body.iter().position(|&byte| byte == b';')? + 1..];
            let decoded = view_core::osc52::base64_decode(std::str::from_utf8(payload).ok()?)?;
            Some(String::from_utf8_lossy(&decoded).into_owned())
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use view_core::msg::RegisterType;

    #[test]
    fn a_copy_job_is_its_lines_and_an_escape_is_its_decoded_payload() {
        let copy = Osc52Job::Copy {
            register: '+',
            lines: vec!["a".to_owned(), "b".to_owned()],
            regtype: RegisterType::Linewise,
        };
        assert_eq!(job_text(&copy).as_deref(), Some("a\nb\n"));
        for escape in [&b"\x1b]52;c;aGk=\x1b\\"[..], b"\x1b]52;p;aGk=\x07"] {
            let job = Osc52Job::Passthrough(escape.to_vec());
            assert_eq!(job_text(&job).as_deref(), Some("hi"));
        }
        for broken in [&b"\x1b]52;c;a!k=\x07"[..], b"\x1b]52;c;aGk=", b"plain"] {
            assert_eq!(job_text(&Osc52Job::Passthrough(broken.to_vec())), None);
        }
    }

    /// Each version tmux writes, decided from what a tmux of that name
    /// takes.
    #[test]
    fn whether_a_tmux_takes_w_is_read_from_its_version() {
        for (version, takes) in [
            ("3.2", Some(true)),
            ("3.2a", Some(true)),
            ("3.7c", Some(true)),
            ("4.0", Some(true)),
            ("10.1", Some(true)),
            ("next-3.8", Some(true)),
            ("master", Some(true)),
            ("openbsd-7.6", Some(true)),
            ("openbsd-6.9", Some(true)),
            ("openbsd-6.8", None),
            ("openbsd-6.7", Some(false)),
            ("3.1c", Some(false)),
            ("3.1", Some(false)),
            ("2.9a", Some(false)),
            ("3", Some(false)),
            ("", Some(false)),
            ("unknown", None),
        ] {
            assert_eq!(takes_w(version), takes, "{version}");
        }
    }

    #[test]
    fn a_copy_goes_through_tmux_only_from_its_own_pane() {
        let own = Some(Path::new("/dev/pts/3"));
        assert_eq!(route("3.7c", true, "/dev/pts/3", own), Route::Through);
        assert_eq!(
            route("3.7c", true, "/dev/pts/9", own),
            Route::Escape(Why::OtherTerminal)
        );
        assert_eq!(
            route("3.7c", false, "/dev/pts/3", own),
            Route::Escape(Why::NoPane)
        );
        assert_eq!(route("3.7c", true, "/dev/pts/9", None), Route::Through);
        assert_eq!(route("3.7c", true, "", own), Route::Through);
        assert_eq!(
            route("3.1c", true, "/dev/pts/3", own),
            Route::Escape(Why::OlderTmux)
        );
        assert_eq!(
            route("openbsd-6.8", true, "/dev/pts/3", own),
            Route::Untested
        );
    }

    /// The answer a real tmux 3.7c server gave the pictures read, with
    /// three clients attached: `TERM=xterm-kitty` answering tmux's version
    /// question as kitty 0.45.0, `TERM=xterm-256color` with
    /// `COLORTERM=truecolor` answering as xterm, and `TERM=screen-256color`
    /// answering nothing, `COLORTERM` unset for both others.
    const CAPTURED: &str =
        include_str!("../../../../scripts/test-fixtures/tmux-terminals/pictures-read.txt");

    #[test]
    fn show_messages_says_which_colours_tmux_writes_each_terminal() {
        let (head, terminals) = split_terminals(CAPTURED);
        assert_eq!(head.len(), 4, "{head:?}");
        let read = |tty: &str| {
            let t = terminals.iter().find(|t| t.tty == tty).unwrap();
            (t.foreground, t.underline)
        };
        assert_eq!(terminals.len(), 3, "{terminals:?}");
        assert_eq!(read("/dev/pts/19"), (true, true), "xterm-kitty");
        assert_eq!(read("/dev/pts/21"), (true, false), "xterm-256color");
        assert_eq!(read("/dev/pts/22"), (false, false), "screen-256color");
    }

    #[test]
    fn the_captured_read_names_each_clients_failure() {
        let kitty = TmuxClient {
            name: ClientName::Draws,
            foreground: true,
            underline: true,
        };
        let (_, terminals) = split_terminals(CAPTURED);
        assert_eq!(client("kitty(0.45.0)", "/dev/pts/19", &terminals), kitty);
        assert_eq!(
            client("xterm(390)", "/dev/pts/21", &terminals),
            TmuxClient {
                underline: false,
                ..kitty
            }
        );
        assert_eq!(
            client("", "/dev/pts/22", &terminals),
            TmuxClient {
                name: ClientName::Unnamed,
                foreground: false,
                underline: false,
            }
        );
        // a client whose terminal block is missing passes neither colour
        assert_eq!(
            client("kitty(0.45.0)", "/dev/pts/99", &terminals),
            TmuxClient {
                foreground: false,
                underline: false,
                ..kitty
            }
        );
        let own = Some(Path::new("/dev/pts/15"));
        let read = pictures_read(CAPTURED, own);
        assert_eq!(read.count(), 3);
        assert_eq!(
            view_core::model::tmux_pictures(true, false, Some(read)),
            view_core::model::TmuxPictures::Unnamed
        );
        assert_eq!(
            client("WezTerm 20240203", "/dev/pts/19", &terminals).name,
            ClientName::Refused
        );
        // the same answer read from another terminal than the pane
        assert_eq!(
            pictures_read(CAPTURED, Some(Path::new("/dev/pts/9"))).count(),
            0
        );
    }

    #[test]
    fn pictures_draw_only_when_every_client_passes_by_name_and_colours() {
        let own = Some(Path::new("/dev/pts/3"));
        let kitty_block = "Terminal 0: xterm-kitty for /dev/pts/4, flags=0x30:\n \
                           210: setrgbf: (string) x\n 211: Setulc: (string) y\n";
        let verdict = |text: &str| {
            view_core::model::tmux_pictures(true, false, Some(pictures_read(text, own)))
        };
        assert_eq!(
            verdict(&format!(
                "/dev/pts/3|on\n/dev/pts/4|kitty(0.45.0)\n{kitty_block}"
            )),
            view_core::model::TmuxPictures::Drawn
        );
        // a name holding the separator is still one name
        assert_eq!(
            verdict(&format!(
                "/dev/pts/3|on\n/dev/pts/4|kitty|odd(1)\n{kitty_block}"
            )),
            view_core::model::TmuxPictures::Drawn
        );
        // tmux's `Tc` and `RGB` flags keep the foreground as `setrgbf` does
        for flag in [" 228: Tc: (flag) true", " 199: RGB: (flag) true"] {
            let block = format!(
                "Terminal 0: xterm for /dev/pts/4, flags=0x30:\n 211: Setulc: (string) y\n{flag}\n"
            );
            assert_eq!(
                verdict(&format!("/dev/pts/3|on\n/dev/pts/4|kitty(0.45.0)\n{block}")),
                view_core::model::TmuxPictures::Drawn,
                "{flag}"
            );
        }
        assert_eq!(
            verdict("/dev/pts/3|on\n"),
            view_core::model::TmuxPictures::NoClient
        );
        assert!(pictures_read("/dev/pts/3|all\n", own).passes_hidden);
    }

    #[test]
    fn the_pictures_read_is_one_call_for_the_pane_and_every_client() {
        let tmux = Tmux::at(PathBuf::from("tmux"), Vec::new(), Some("%3"), None);
        let command = tmux.pictures_command("%3".as_ref());
        let args: Vec<&std::ffi::OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "display-message",
                "-p",
                "-t",
                "%3",
                "#{pane_tty}|#{allow-passthrough}",
                ";",
                "list-clients",
                "-F",
                "#{client_tty}|#{client_termtype}",
                ";",
                "show-messages",
                "-T",
            ]
        );
        assert_eq!(command.get_program(), "tmux");
        let without_pane = Tmux::at(PathBuf::from("tmux"), Vec::new(), None, None);
        assert_eq!(without_pane.pictures().map(|r| r.count()), Some(0));
    }

    #[test]
    fn only_tmuxs_own_refusal_of_the_flag_is_read_as_one() {
        assert!(refused(b"command load-buffer: unknown flag -w\n"));
        assert!(refused(b"usage: load-buffer [-b buffer-name] path\n"));
        for other in [&b"lost server"[..], b"no server running on /tmp/x", b""] {
            assert!(!refused(other), "{other:?}");
        }
    }
}
