//! What `view doctor` asks tmux: whether the server view runs under passes a
//! copy and a picture on to the terminal attached to it.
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

/// The format tmux expands once: its version, the clipboard setting, the
/// terminal of view's pane, the terminal of the client a copy goes to, the
/// passthrough setting of view's pane, `focus-events` and the session of
/// view's pane.
const SERVER_FORMAT: &str = "#{version}|#{set-clipboard}|#{pane_tty}|#{client_tty}|\
                             #{allow-passthrough}|#{focus-events}|#{session_id}";

/// The format tmux expands for each client on the server: its device, its
/// terminal, the features tmux knows that terminal has, the session it
/// shows and the name the terminal gave itself, last since a name may hold
/// any character.
const CLIENT_FORMAT: &str =
    "#{client_tty}|#{client_termname}|#{client_termfeatures}|#{session_id}|#{client_termtype}";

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
        /// Each client on the server.
        clients: Vec<TmuxClient>,
        /// `allow-passthrough` for view's pane as tmux wrote it: `on`,
        /// `all` or `off`, empty from a tmux that does not know it.
        passthrough: String,
        /// `focus-events` as tmux wrote it: `on` or `off`.
        focus_events: String,
        /// The session of view's pane, as `#{session_id}` expands.
        session: String,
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
    /// The name the terminal gave itself, as tmux keeps it, empty where
    /// tmux knows none.
    pub(crate) termtype: String,
    /// The session the client shows, as `#{session_id}` expands.
    pub(crate) session: String,
    /// What that name and the colours tmux writes the terminal say about
    /// pictures.
    pub(crate) pictures: view_core::model::TmuxClient,
}

/// A client tmux names nothing about, for tests that read no pictures.
#[cfg(test)]
pub(crate) const NO_PICTURES: view_core::model::TmuxClient = view_core::model::TmuxClient {
    name: view_core::model::ClientName::Unnamed,
    foreground: false,
    underline: false,
};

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

/// `program`'s answer to the tmux read, ended at `bound` and kept to
/// [`crate::clipboard::tmux::PICTURES_CAP`]: the server's version and
/// settings, the terminal of `pane` and of the client a copy goes to, then
/// one line per client on the server, then what tmux writes to each
/// client's terminal, in one call.
fn ask(program: &Path, pane: Option<&std::ffi::OsStr>, bound: Duration) -> TmuxAnswer {
    let mut command = Command::new(program);
    command.args(["display-message", "-p"]);
    if let Some(pane) = pane {
        command.arg("-t").arg(pane);
    }
    command
        .args([SERVER_FORMAT, ";", "list-clients", "-F", CLIENT_FORMAT])
        .args([";", "show-messages", "-T"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    match view_proc::output_within_capped(command, bound, crate::clipboard::tmux::PICTURES_CAP) {
        Ok(Some(output)) if output.status.success() => parse(&output.stdout),
        Ok(Some(output)) => TmuxAnswer::Failed(output.status.to_string()),
        Ok(None) => TmuxAnswer::NoAnswer,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => TmuxAnswer::NotFound,
        Err(err) => TmuxAnswer::Failed(err.to_string()),
    }
}

/// The answer tmux wrote: the version, the settings and the two terminals
/// on the first line, a client on each line after it, then
/// `show-messages -T`.
fn parse(stdout: &[u8]) -> TmuxAnswer {
    let text = String::from_utf8_lossy(stdout);
    let (head, terminals) = crate::clipboard::tmux::split_terminals(&text);
    let mut lines = head.into_iter();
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
            let parts: Vec<&str> = line.splitn(5, '|').collect();
            let (tty, terminal, features, session, termtype) = match parts.as_slice() {
                [tty, terminal, features, session, termtype] => {
                    (*tty, *terminal, *features, *session, *termtype)
                }
                [tty, terminal, features] => (*tty, *terminal, *features, "", ""),
                [terminal, features] => ("", *terminal, *features, "", ""),
                _ => ("", line, "", "", ""),
            };
            TmuxClient {
                tty: tty.to_owned(),
                terminal: terminal.to_owned(),
                takes_copy: (!features.is_empty())
                    .then(|| features.split(',').any(|feature| feature == "clipboard")),
                termtype: termtype.to_owned(),
                session: session.to_owned(),
                pictures: crate::clipboard::tmux::client(termtype, tty, &terminals),
            }
        })
        .collect();
    TmuxAnswer::Answered {
        version: version.trim().to_owned(),
        clipboard: clipboard.trim_end().to_owned(),
        pane_tty: field(2).trim().to_owned(),
        receiver: field(3).trim().to_owned(),
        clients,
        passthrough: field(4).trim().to_owned(),
        // a flag option, which a format expands to 1 or 0
        focus_events: match field(5).trim() {
            "1" => "on".to_owned(),
            "0" => "off".to_owned(),
            other => other.to_owned(),
        },
        session: field(6).trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use view_core::model::ClientName;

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
                    termtype: String::new(),
                    session: String::new(),
                    pictures: crate::doctor::facts::NO_PICTURES,
                })
                .collect(),
            passthrough: String::new(),
            focus_events: String::new(),
            session: String::new(),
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
            termtype: String::new(),
            session: String::new(),
            pictures: crate::doctor::facts::NO_PICTURES,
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
                passthrough: String::new(),
                focus_events: String::new(),
                session: String::new(),
            }
        );
    }

    #[test]
    #[allow(clippy::panic)]
    fn focus_events_is_read_as_the_flag_tmux_expands_it_to() {
        for (flag, word) in [("1", "on"), ("0", "off")] {
            let line = format!("3.7c|external|/dev/pts/3|/dev/pts/4|on|{flag}|$0\n");
            let TmuxAnswer::Answered { focus_events, .. } = parse(line.as_bytes()) else {
                panic!("{line}");
            };
            assert_eq!(focus_events, word);
        }
    }

    #[test]
    #[allow(clippy::panic)]
    fn the_answer_names_the_settings_and_what_tmux_writes_each_client() {
        let answer = parse(
            b"3.7c|external|/dev/pts/3|/dev/pts/4|on|off|$0\n\
              /dev/pts/4|xterm-kitty|clipboard|$0|kitty(0.45.0)\n\
              /dev/pts/5|xterm-256color|clipboard|$1|WezTerm 2024|odd\n\
              Terminal 0: xterm-kitty for /dev/pts/4, flags=0x30:\n \
              210: setrgbf: (string) x\n 211: Setulc: (string) y\n\
              Terminal 1: xterm-256color for /dev/pts/5, flags=0x31:\n \
              199: RGB: [missing]\n 211: Setulc: [missing]\n",
        );
        let TmuxAnswer::Answered {
            passthrough,
            focus_events,
            session,
            clients,
            ..
        } = &answer
        else {
            panic!("{answer:?}");
        };
        assert_eq!(
            (
                passthrough.as_str(),
                focus_events.as_str(),
                session.as_str()
            ),
            ("on", "off", "$0")
        );
        let read: Vec<_> = clients
            .iter()
            .map(|c| (c.termtype.as_str(), c.session.as_str(), c.pictures))
            .collect();
        assert_eq!(
            read,
            [
                (
                    "kitty(0.45.0)",
                    "$0",
                    view_core::model::TmuxClient {
                        name: ClientName::Draws,
                        foreground: true,
                        underline: true,
                    }
                ),
                (
                    "WezTerm 2024|odd",
                    "$1",
                    view_core::model::TmuxClient {
                        name: ClientName::Refused,
                        foreground: false,
                        underline: false,
                    }
                ),
            ]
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
