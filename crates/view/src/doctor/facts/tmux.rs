//! What `view doctor` asks tmux: whether the server view runs under passes a
//! copy on to the terminal attached to it.
//!
//! Inside tmux 3.2 or later view copies through `tmux load-buffer -w`, which
//! reaches the terminal typed in last, when tmux knows it takes a copy,
//! whatever `set-clipboard` says. An older tmux takes the copy as an OSC 52
//! escape, which tmux passes on only with `set-clipboard on`. Which of the
//! two applies is [`crate::clipboard::tmux::route`]'s answer, the one the
//! clipboard worker acts on.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long tmux is given to answer, and the display's clipboard to open.
pub(crate) const TMUX_BOUND: Duration = Duration::from_secs(2);

/// The format tmux expands once: its version, the setting, the terminal of
/// view's pane and the terminal of the client a copy goes to.
const SERVER_FORMAT: &str = "#{version}|#{set-clipboard}|#{pane_tty}|#{client_tty}";

/// The format tmux expands for each client showing the session: its
/// device, its terminal and the features tmux knows that terminal has.
const CLIENT_FORMAT: &str = "#{client_tty}|#{client_termname}|#{client_termfeatures}";

/// What tmux answered about passing a copy on, beside where else a copy in
/// view goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TmuxFacts {
    /// tmux's answer.
    pub(crate) answer: TmuxAnswer,
    /// Whether a clipboard of the display view reaches opens, or `None`
    /// where the row does not need it: tmux passes a copy on, or was not
    /// read.
    pub(crate) display_clipboard: Option<bool>,
    /// Whether this process runs in an ssh login, where the display view
    /// reaches can be another machine's or none at all.
    pub(crate) over_ssh: bool,
    /// Whether `TMUX_PANE` names the pane this process runs in.
    pub(crate) pane_set: bool,
    /// The terminal this process runs in, `None` where none of its standard
    /// descriptors is one.
    pub(crate) own_tty: Option<PathBuf>,
}

/// How the read of tmux's clipboard setting went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TmuxAnswer {
    /// tmux answered.
    Answered {
        /// tmux's version as it wrote it, such as `3.7c`, or empty from a
        /// tmux that does not know the `version` format.
        version: String,
        /// `set-clipboard` as tmux wrote it: `on`, `external` or `off`, or
        /// the first line of the answer when it is none of them.
        clipboard: String,
        /// The terminal of the pane view runs in, empty where tmux named
        /// none.
        pane_tty: String,
        /// The terminal of the client a copy through tmux goes to, the one
        /// typed in last, empty where tmux named none.
        receiver: String,
        /// Each client showing the session, none for a detached one.
        clients: Vec<TmuxClient>,
    },
    /// tmux exited with success and wrote nothing.
    Empty,
    /// No `tmux` on `PATH`.
    NotFound,
    /// tmux gave no answer within [`TMUX_BOUND`].
    NoAnswer,
    /// tmux exited with a failure, or could not be started, as it was
    /// reported.
    Failed(String),
}

/// One client tmux listed for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TmuxClient {
    /// The client's device, such as `/dev/pts/4`, empty where tmux named
    /// none.
    pub(crate) tty: String,
    /// The client's terminal, as its `TERM` named it.
    pub(crate) terminal: String,
    /// Whether tmux reports the `clipboard` feature for that terminal, or
    /// `None` where tmux reports no features at all, as tmux before 3.2
    /// does.
    pub(crate) takes_copy: Option<bool>,
}

/// tmux's clipboard setting, read through `var`, the environment, only
/// when `TMUX` says this process runs inside tmux.
pub(crate) fn tmux(var: &dyn Fn(&str) -> Option<OsString>) -> Option<TmuxFacts> {
    let set = |value: Option<OsString>| value.is_some_and(|value| !value.is_empty());
    if !set(var("TMUX")) {
        return None;
    }
    let pane = var("TMUX_PANE").filter(|pane| !pane.is_empty());
    let answer = ask(Path::new("tmux"), pane.as_deref(), TMUX_BOUND);
    let keeps_copy = matches!(
        &answer,
        TmuxAnswer::Answered { version, clipboard, .. }
            if crate::clipboard::tmux::takes_w(version) == Some(false)
                && (clipboard == "external" || clipboard == "off")
    );
    let display_clipboard =
        keeps_copy.then(|| opens_within(|| crate::clipboard::open_system().is_some(), TMUX_BOUND));
    let over_ssh = view_native::config::profile::over_ssh(&|name| {
        var(name).map(|value| value.to_string_lossy().into_owned())
    })
    .is_some();
    #[cfg(unix)]
    let own_tty = view_tui::input::terminal_name();
    #[cfg(not(unix))]
    let own_tty = None;
    Some(TmuxFacts {
        answer,
        display_clipboard,
        over_ssh,
        pane_set: pane.is_some(),
        own_tty,
    })
}

/// What `open` answered, or `false` when it has not answered by `bound`. A
/// display server that accepts the connection and never answers holds the
/// open, so it runs on a thread of its own that is left behind at the
/// bound.
fn opens_within(open: impl FnOnce() -> bool + Send + 'static, bound: Duration) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    if view_proc::spawn_thread("view-doctor-clipboard", move || {
        let _ = tx.send(open());
    })
    .is_err()
    {
        return false;
    }
    rx.recv_timeout(bound).unwrap_or(false)
}

/// `program`'s answer to the clipboard read, ended at `bound`: the
/// server's version and `set-clipboard`, the terminal of `pane` and of the
/// client a copy goes to, then one line per client showing the session
/// `pane` belongs to, in one call. Without a pane, every client of the
/// server.
fn ask(program: &Path, pane: Option<&std::ffi::OsStr>, bound: Duration) -> TmuxAnswer {
    let mut command = Command::new(program);
    command.args(["display-message", "-p"]);
    if let Some(pane) = pane {
        command.arg("-t").arg(pane);
    }
    command.args([SERVER_FORMAT, ";", "list-clients"]);
    if let Some(pane) = pane {
        command.arg("-t").arg(pane);
    }
    command
        .args(["-F", CLIENT_FORMAT])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    match view_proc::output_within(command, bound) {
        Ok(Some(output)) if output.status.success() => parse(&output.stdout),
        Ok(Some(output)) => TmuxAnswer::Failed(output.status.to_string()),
        Ok(None) => TmuxAnswer::NoAnswer,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => TmuxAnswer::NotFound,
        Err(err) => TmuxAnswer::Failed(err.to_string()),
    }
}

/// The answer tmux wrote: the version, the setting and the two terminals on
/// the first line, a client on each line after it.
fn parse(stdout: &[u8]) -> TmuxAnswer {
    let text = String::from_utf8_lossy(stdout);
    let mut lines = text.lines();
    let Some(first) = lines.next().filter(|line| !line.trim().is_empty()) else {
        return TmuxAnswer::Empty;
    };
    let fields: Vec<&str> = first.split('|').collect();
    let field = |at: usize| fields.get(at).copied().unwrap_or_default();
    let (version, clipboard) = match fields.len() {
        1 => ("", first),
        _ => (field(0), field(1)),
    };
    let clients = lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            let parts: Vec<&str> = line.splitn(3, '|').collect();
            let (tty, terminal, features) = match parts.as_slice() {
                [tty, terminal, features] => (*tty, *terminal, *features),
                [terminal, features] => ("", *terminal, *features),
                _ => ("", line, ""),
            };
            TmuxClient {
                tty: tty.to_owned(),
                terminal: terminal.to_owned(),
                takes_copy: (!features.is_empty())
                    .then(|| features.split(',').any(|feature| feature == "clipboard")),
            }
        })
        .collect();
    TmuxAnswer::Answered {
        version: version.trim().to_owned(),
        clipboard: clipboard.trim_end().to_owned(),
        pane_tty: field(2).trim().to_owned(),
        receiver: field(3).trim().to_owned(),
        clients,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answered(version: &str, clipboard: &str, clients: &[(&str, Option<bool>)]) -> TmuxAnswer {
        TmuxAnswer::Answered {
            version: version.to_owned(),
            clipboard: clipboard.to_owned(),
            pane_tty: String::new(),
            receiver: String::new(),
            clients: clients
                .iter()
                .map(|(terminal, takes_copy)| TmuxClient {
                    tty: String::new(),
                    terminal: (*terminal).to_owned(),
                    takes_copy: *takes_copy,
                })
                .collect(),
        }
    }

    #[test]
    fn the_answer_names_the_setting_and_each_client_with_whether_it_takes_a_copy() {
        assert_eq!(
            parse(
                b"3.7c|external\nxterm-256color|bpaste,ccolour,clipboard,cstyle,focus,RGB,title\n\
                  vt100|bpaste,focus,RGB,title\n"
            ),
            answered(
                "3.7c",
                "external",
                &[("xterm-256color", Some(true)), ("vt100", Some(false))]
            )
        );
        assert_eq!(parse(b"off\n"), answered("", "off", &[]));
        assert_eq!(parse(b"|on\n"), answered("", "on", &[]));
    }

    #[test]
    fn a_tmux_that_reports_no_features_leaves_the_terminal_unknown() {
        assert_eq!(
            parse(b"2.9|on\nxterm-256color|\n"),
            answered("2.9", "on", &[("xterm-256color", None)])
        );
    }

    #[test]
    fn an_empty_answer_is_its_own_answer() {
        assert_eq!(parse(b""), TmuxAnswer::Empty);
        assert_eq!(parse(b"\n"), TmuxAnswer::Empty);
    }

    #[test]
    fn an_unknown_setting_is_kept_as_written() {
        assert_eq!(parse(b"3.7c|maybe\n"), answered("3.7c", "maybe", &[]));
    }

    #[test]
    fn the_answer_names_the_pane_and_the_client_a_copy_goes_to() {
        let client = |tty: &str, terminal: &str, takes_copy| TmuxClient {
            tty: tty.to_owned(),
            terminal: terminal.to_owned(),
            takes_copy,
        };
        assert_eq!(
            parse(
                b"3.7c|external|/dev/pts/3|/dev/pts/4\n/dev/pts/4|xterm-256color|clipboard\n\
                  /dev/pts/5|vt100|focus\n"
            ),
            TmuxAnswer::Answered {
                version: "3.7c".to_owned(),
                clipboard: "external".to_owned(),
                pane_tty: "/dev/pts/3".to_owned(),
                receiver: "/dev/pts/4".to_owned(),
                clients: vec![
                    client("/dev/pts/4", "xterm-256color", Some(true)),
                    client("/dev/pts/5", "vt100", Some(false)),
                ],
            }
        );
    }

    #[test]
    fn outside_tmux_nothing_is_asked() {
        assert_eq!(tmux(&|_| None), None);
        assert_eq!(tmux(&|name| (name == "TMUX").then(OsString::new)), None);
    }

    #[test]
    fn a_clipboard_open_that_never_answers_counts_as_none() {
        let (_hold, never) = std::sync::mpsc::channel::<()>();
        assert!(!opens_within(
            move || never.recv().is_ok(),
            Duration::from_millis(50)
        ));
        assert!(opens_within(|| true, Duration::from_secs(5)));
        assert!(!opens_within(|| false, Duration::from_secs(5)));
    }
}
