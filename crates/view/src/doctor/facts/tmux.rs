//! What `view doctor` asks tmux: whether the server view runs under passes a
//! copy on to the terminals attached to it.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long tmux is given to answer, and the display's clipboard to open.
pub(crate) const TMUX_BOUND: Duration = Duration::from_secs(2);

/// The format tmux expands for each client showing the session: its
/// terminal and the features tmux knows that terminal has.
const CLIENT_FORMAT: &str = "#{client_termname}|#{client_termfeatures}";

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
}

/// How the read of tmux's clipboard setting went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TmuxAnswer {
    /// tmux answered.
    Answered {
        /// `set-clipboard` as tmux wrote it: `on`, `external` or `off`, or
        /// the first line of the answer when it is none of them.
        clipboard: String,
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
        TmuxAnswer::Answered { clipboard, .. } if clipboard == "external" || clipboard == "off"
    );
    let display_clipboard =
        keeps_copy.then(|| opens_within(|| crate::clipboard::open_system().is_some(), TMUX_BOUND));
    let over_ssh = view_native::config::profile::over_ssh(&|name| {
        var(name).map(|value| value.to_string_lossy().into_owned())
    })
    .is_some();
    Some(TmuxFacts {
        answer,
        display_clipboard,
        over_ssh,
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

/// `program`'s answer to the clipboard read, ended at `bound`: the server's
/// `set-clipboard`, then one line per client showing the session `pane`
/// belongs to, in one call. Without a pane, every client of the server.
fn ask(program: &Path, pane: Option<&std::ffi::OsStr>, bound: Duration) -> TmuxAnswer {
    let mut command = Command::new(program);
    command.args([
        "display-message",
        "-p",
        "#{set-clipboard}",
        ";",
        "list-clients",
    ]);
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

/// The answer tmux wrote: the setting on the first line, a client on each
/// line after it.
fn parse(stdout: &[u8]) -> TmuxAnswer {
    let text = String::from_utf8_lossy(stdout);
    let mut lines = text.lines();
    let Some(clipboard) = lines.next().filter(|line| !line.trim().is_empty()) else {
        return TmuxAnswer::Empty;
    };
    let clients = lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (terminal, features) = line.split_once('|').unwrap_or((line, ""));
            TmuxClient {
                terminal: terminal.to_owned(),
                takes_copy: (!features.is_empty())
                    .then(|| features.split(',').any(|feature| feature == "clipboard")),
            }
        })
        .collect();
    TmuxAnswer::Answered {
        clipboard: clipboard.trim_end().to_owned(),
        clients,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answered(clipboard: &str, clients: &[(&str, Option<bool>)]) -> TmuxAnswer {
        TmuxAnswer::Answered {
            clipboard: clipboard.to_owned(),
            clients: clients
                .iter()
                .map(|(terminal, takes_copy)| TmuxClient {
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
                b"external\nxterm-256color|bpaste,ccolour,clipboard,cstyle,focus,RGB,title\n\
                  vt100|bpaste,focus,RGB,title\n"
            ),
            answered(
                "external",
                &[("xterm-256color", Some(true)), ("vt100", Some(false))]
            )
        );
        assert_eq!(parse(b"off\n"), answered("off", &[]));
    }

    #[test]
    fn a_tmux_that_reports_no_features_leaves_the_terminal_unknown() {
        assert_eq!(
            parse(b"on\nxterm-256color|\n"),
            answered("on", &[("xterm-256color", None)])
        );
    }

    #[test]
    fn an_empty_answer_is_its_own_answer() {
        assert_eq!(parse(b""), TmuxAnswer::Empty);
        assert_eq!(parse(b"\n"), TmuxAnswer::Empty);
    }

    #[test]
    fn an_unknown_setting_is_kept_as_written() {
        assert_eq!(parse(b"maybe\n"), answered("maybe", &[]));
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
