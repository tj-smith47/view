//! The tmux row: whether a copy in view reaches the clipboard of the
//! terminal tmux runs in.
//!
//! Inside tmux 3.2 or later a copy goes through tmux itself to the terminal
//! typed in last, and what the row reads is whether tmux knows that
//! terminal takes a copy. With an older tmux a copy is an escape tmux
//! passes on to every terminal only with `set-clipboard on`, and the row
//! reads that setting. Which applies is [`route`]'s answer, the one the
//! clipboard worker acts on.

use crate::clipboard::tmux::{route, Route, Why};

use super::super::facts::{printable_notice, TmuxAnswer, TmuxClient, TmuxFacts, TMUX_BOUND};
use super::{row, Row, Seen, Verdict};

/// The line that has tmux pass a copy on to its terminal.
pub(super) const CLIPBOARD_ON: &str = "tmux set -s set-clipboard on";

/// The line that shows tmux's clipboard setting.
pub(super) const CLIPBOARD_READ: &str = "tmux show -sv set-clipboard";

/// What the line under a row that changes a setting does.
const KEEP: &str = "The line below lets it through, and the same line without tmux in \
                    ~/.tmux.conf keeps it that way";

/// What a row that could not read the setting says.
const UNREAD: &str = "view could not read tmux's clipboard setting. The line below shows it";

/// What the row for a `tmux` missing from `PATH` says.
const NOT_FOUND: &str = "view copies through the tmux on PATH and found none, so a copy goes to \
                         the terminal as an escape that tmux passes on only with set-clipboard \
                         on. The line below, run where tmux is, shows that setting";

/// What the row for a view in a terminal other than its tmux pane says.
const OTHER_TERMINAL: &str = "TMUX names a tmux pane, and view runs in another terminal, such as \
                              one started from that pane. A copy goes to this terminal as an \
                              escape";

/// What the row for a `TMUX` with no `TMUX_PANE` beside it says.
const NO_PANE: &str = "view cannot tell which tmux pane it runs in, so a copy goes to the \
                       terminal as an escape that tmux passes on only with set-clipboard on. \
                       The line below shows that setting";

/// The stand-in a person replaces with their terminal's name, where the
/// name tmux gave is not one a shell takes as written.
const YOUR_TERM: &str = "<your TERM>";

/// The row `tmux` reads as.
pub(super) fn row_for(tmux: &TmuxFacts) -> Row {
    let unread = |value: String| {
        row(Verdict::Note, "tmux", value)
            .hinted(UNREAD)
            .run(CLIPBOARD_READ)
    };
    let (version, clipboard, pane_tty, receiver, clients) = match &tmux.answer {
        TmuxAnswer::NotFound => {
            return row(Verdict::Note, "tmux", "not on PATH")
                .hinted(NOT_FOUND)
                .run(CLIPBOARD_READ)
        }
        TmuxAnswer::NoAnswer => {
            return unread(format!("no answer in {} seconds", TMUX_BOUND.as_secs()))
        }
        TmuxAnswer::Failed(error) => {
            return unread(format!("could not be asked: {}", printable_notice(error)))
        }
        TmuxAnswer::Empty => return unread("tmux gave an empty answer".to_owned()),
        TmuxAnswer::Answered {
            version,
            clipboard,
            pane_tty,
            receiver,
            clients,
        } => (
            version.as_str(),
            clipboard.as_str(),
            pane_tty.as_str(),
            receiver.as_str(),
            clients,
        ),
    };
    let through = format!("a copy goes through tmux {}", printable_notice(version));
    match route(version, tmux.pane_set, pane_tty, tmux.own_tty.as_deref()) {
        Route::Through => return lacking_row(through, clients, Some(receiver)),
        Route::Untested => {
            return lacking_row(through, clients, Some(receiver)).seen(Seen::Predicted)
        }
        Route::Escape(Why::OtherTerminal) => {
            return row(Verdict::Note, "tmux", "this terminal is not the tmux pane")
                .hinted(OTHER_TERMINAL)
        }
        Route::Escape(Why::NoPane) => {
            return row(Verdict::Note, "tmux", "TMUX_PANE is not set")
                .hinted(NO_PANE)
                .run(CLIPBOARD_READ)
        }
        Route::Escape(Why::OlderTmux | Why::NotFound) => {}
    }
    let value = if version.is_empty() {
        format!("set-clipboard is {clipboard}")
    } else {
        format!(
            "tmux {}, set-clipboard is {clipboard}",
            printable_notice(version)
        )
    };
    match clipboard {
        "on" => lacking_row(value, clients, None),
        "external" | "off" => match (tmux.display_clipboard, tmux.over_ssh) {
            (Some(true), false) => row(Verdict::Note, "tmux", value)
                .hinted(format!(
                    "a copy in view goes to the clipboard of the display view reaches, and \
                     stops at tmux on its way to the terminal tmux runs in. {KEEP}"
                ))
                .run(CLIPBOARD_ON),
            (Some(true), true) => row(Verdict::Warn, "tmux", value)
                .hinted(
                    "a copy in view goes to the clipboard of the display DISPLAY names, and the \
                     terminal you are typing in gets none until the line below is run. The \
                     same line without tmux in ~/.tmux.conf keeps it that way",
                )
                .run(CLIPBOARD_ON),
            _ => row(Verdict::Warn, "tmux", value)
                .hinted(format!(
                    "a copy in view stops at tmux and never reaches the clipboard of the \
                     terminal tmux runs in. {KEEP}"
                ))
                .run(CLIPBOARD_ON),
        },
        other => unread(format!(
            "set-clipboard is {}, a value view does not know",
            printable_notice(other)
        )),
    }
}

/// The row for a tmux that passes a copy on: ok, or a note naming each
/// client terminal tmux reports no `clipboard` feature for. A note, since
/// tmux also passes a copy on to a terminal whose terminfo entry has `Ms`.
///
/// A copy through tmux reaches one client, `receiver`, the one typed in
/// last: when tmux named it and it is among `clients`, only it is read.
/// Otherwise each client is, and the hint says which one a copy goes to.
/// With `set-clipboard on` (`receiver` is `None`) the escape reaches every
/// client.
fn lacking_row(value: String, clients: &[TmuxClient], receiver: Option<&str>) -> Row {
    let named_receiver =
        receiver.filter(|tty| !tty.is_empty() && clients.iter().any(|c| c.tty == *tty));
    let reached = clients
        .iter()
        .filter(|c| named_receiver.is_none_or(|tty| c.tty == tty));
    let mut lacking: Vec<&str> = Vec::new();
    for client in reached.filter(|c| c.takes_copy == Some(false)) {
        if !lacking.contains(&client.terminal.as_str()) {
            lacking.push(&client.terminal);
        }
    }
    if lacking.is_empty() {
        return row(Verdict::Ok, "tmux", value);
    }
    let named: Vec<String> = lacking.iter().map(|name| printable_notice(name)).collect();
    let named = match named.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    };
    let mut entries: Vec<&str> = Vec::new();
    for name in &lacking {
        let entry = if plain_name(name) { name } else { YOUR_TERM };
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    let features: String = entries
        .iter()
        .map(|name| format!(",{name}:clipboard"))
        .collect();
    let fill_in = if entries.contains(&YOUR_TERM) {
        format!(" Write the terminal's name in place of {YOUR_TERM}.")
    } else {
        String::new()
    };
    let which = if receiver.is_some() && named_receiver.is_none() {
        " A copy goes to the terminal typed in last."
    } else {
        ""
    };
    row(Verdict::Note, "tmux", value)
        .hinted(format!(
            "tmux did not report the clipboard feature for {named}, so a copy in view can stop \
             at tmux there.{which} Run the line below and attach to tmux again.{fill_in} The \
             same line without tmux in ~/.tmux.conf keeps it that way"
        ))
        .run(format!("tmux set -as terminal-features '{features}'"))
}

/// Whether `name` can stand in the pasted line as written: inside single
/// quotes and between the commas tmux splits the option on.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

#[cfg(test)]
mod tests {
    use super::super::super::facts::{Shows, State, TmuxClient, VariableFacts};
    use super::super::report;
    use super::super::tests::{labelled, sample, section, session_sample};
    use super::super::WHAT_TMUX_LEAVES_TO_A_SHELL;
    use super::*;

    /// tmux's answer from a tmux that does not say its version, which view
    /// reads as one older than 3.2.
    fn answered(clipboard: &str, clients: &[(&str, Option<bool>)]) -> TmuxAnswer {
        answered_by("", clipboard, clients)
    }

    fn answered_by(version: &str, clipboard: &str, clients: &[(&str, Option<bool>)]) -> TmuxAnswer {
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

    /// The facts for `answer` from a view in its tmux pane.
    fn facts(answer: TmuxAnswer, display_clipboard: Option<bool>, over_ssh: bool) -> TmuxFacts {
        TmuxFacts {
            answer,
            display_clipboard,
            over_ssh,
            pane_set: true,
            own_tty: None,
        }
    }

    fn row_of(tmux: TmuxFacts) -> Row {
        let mut facts = sample();
        facts.terminal.tmux = Some(tmux);
        let report = report(&facts, None);
        labelled(section(&report, "Terminal"), "tmux").clone()
    }

    /// The row for `answer` on a host where no display's clipboard opens.
    fn in_tmux(answer: TmuxAnswer) -> Row {
        row_of(facts(answer, None, false))
    }

    /// The row for tmux at `setting` with one client that takes a copy.
    fn keeping(setting: &str, display_clipboard: bool, over_ssh: bool) -> Row {
        row_of(facts(
            answered(setting, &[("xterm-256color", Some(true))]),
            Some(display_clipboard),
            over_ssh,
        ))
    }

    #[test]
    fn no_tmux_row_outside_tmux() {
        let report = report(&sample(), None);
        assert!(
            section(&report, "Terminal")
                .iter()
                .all(|r| r.label != "tmux"),
            "{report:#?}"
        );
    }

    #[test]
    fn with_no_clipboard_a_copy_kept_by_tmux_is_a_warning_with_the_line_that_fixes_it() {
        for setting in ["external", "off"] {
            for over_ssh in [false, true] {
                let row = keeping(setting, false, over_ssh);
                assert_eq!(row.verdict, Some(Verdict::Warn), "{row:?}");
                assert_eq!(row.value, format!("set-clipboard is {setting}"));
                assert_eq!(row.command.as_deref(), Some(CLIPBOARD_ON));
                let hint = row.hint.unwrap_or_default();
                assert!(hint.contains("never reaches"), "{hint}");
                assert!(hint.contains("~/.tmux.conf"), "{hint}");
            }
        }
    }

    #[test]
    fn with_the_displays_clipboard_and_no_ssh_a_copy_kept_by_tmux_is_a_note() {
        let row = keeping("external", true, false);
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(row.command.as_deref(), Some(CLIPBOARD_ON));
        let hint = row.hint.unwrap_or_default();
        assert!(
            hint.contains("the clipboard of the display view reaches"),
            "{hint}"
        );
        assert!(!hint.contains("this machine"), "{hint}");
    }

    #[test]
    fn over_ssh_a_clipboard_that_opens_still_leaves_the_typing_terminal_without_a_copy() {
        let row = keeping("external", true, true);
        assert_eq!(row.verdict, Some(Verdict::Warn), "{row:?}");
        assert_eq!(row.command.as_deref(), Some(CLIPBOARD_ON));
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("the display DISPLAY names"), "{hint}");
        assert!(hint.contains("the terminal you are typing in"), "{hint}");
    }

    #[test]
    fn tmux_passing_a_copy_on_is_ok_with_no_hint() {
        for clients in [
            vec![("xterm-256color", Some(true))],
            vec![("xterm-256color", None)],
            vec![],
        ] {
            let row = in_tmux(answered("on", &clients));
            assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
            assert_eq!(row.value, "set-clipboard is on");
            assert_eq!((row.hint, row.command), (None, None));
        }
    }

    #[test]
    fn a_terminal_tmux_reports_no_clipboard_feature_for_is_a_note_naming_each() {
        let row = in_tmux(answered(
            "on",
            &[
                ("xterm-256color", Some(true)),
                ("vt100", Some(false)),
                ("st-256color", Some(false)),
            ],
        ));
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(
            row.command.as_deref(),
            Some("tmux set -as terminal-features ',vt100:clipboard,st-256color:clipboard'")
        );
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("vt100 and st-256color"), "{hint}");
        assert!(!hint.contains("xterm-256color"), "{hint}");
        assert!(hint.contains("did not report"), "{hint}");
        assert!(hint.contains("attach to tmux again"), "{hint}");
    }

    #[test]
    fn a_terminal_name_a_shell_would_read_is_left_for_the_person_to_write() {
        for name in ["it's", "a,b"] {
            let row = in_tmux(answered("on", &[(name, Some(false))]));
            assert_eq!(
                row.command.as_deref(),
                Some("tmux set -as terminal-features ',<your TERM>:clipboard'"),
                "{name}"
            );
            let hint = row.hint.unwrap_or_default();
            assert!(hint.contains("<your TERM>"), "{hint}");
        }
    }

    #[test]
    fn each_read_that_failed_is_a_note_that_says_which_with_the_line_that_shows_it() {
        for (answer, value) in [
            (TmuxAnswer::NoAnswer, "no answer in 2 seconds"),
            (
                TmuxAnswer::Failed("exit status: 1".to_owned()),
                "could not be asked: exit status: 1",
            ),
            (TmuxAnswer::Empty, "tmux gave an empty answer"),
            (
                answered("maybe", &[]),
                "set-clipboard is maybe, a value view does not know",
            ),
        ] {
            let row = in_tmux(answer);
            assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
            assert_eq!(row.value, value);
            assert_eq!(row.command.as_deref(), Some(CLIPBOARD_READ), "{row:?}");
            let hint = row.hint.unwrap_or_default();
            assert!(hint.contains("could not read"), "{hint}");
        }
    }

    #[test]
    fn a_copy_through_tmux_is_ok_with_no_hint_whatever_set_clipboard_says() {
        for version in ["3.2", "3.7c", "next-3.8"] {
            for setting in ["on", "external", "off"] {
                let row = row_of(facts(
                    answered_by(version, setting, &[("xterm-256color", Some(true))]),
                    None,
                    true,
                ));
                assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
                assert_eq!(row.value, format!("a copy goes through tmux {version}"));
                assert_eq!((row.hint, row.command), (None, None));
            }
        }
    }

    #[test]
    fn a_copy_through_tmux_to_a_terminal_without_the_clipboard_feature_is_a_note() {
        let row = in_tmux(answered_by("3.7c", "external", &[("vt100", Some(false))]));
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(row.value, "a copy goes through tmux 3.7c");
        assert_eq!(
            row.command.as_deref(),
            Some("tmux set -as terminal-features ',vt100:clipboard'")
        );
    }

    /// tmux's answer with the two terminals and each client's device.
    fn answered_with(
        version: &str,
        pane_tty: &str,
        receiver: &str,
        clients: &[(&str, &str, Option<bool>)],
    ) -> TmuxAnswer {
        TmuxAnswer::Answered {
            version: version.to_owned(),
            clipboard: "external".to_owned(),
            pane_tty: pane_tty.to_owned(),
            receiver: receiver.to_owned(),
            clients: clients
                .iter()
                .map(|(tty, terminal, takes_copy)| TmuxClient {
                    tty: (*tty).to_owned(),
                    terminal: (*terminal).to_owned(),
                    takes_copy: *takes_copy,
                })
                .collect(),
        }
    }

    /// A copy through tmux reaches the client typed in last, so only that
    /// client's terminal is read when tmux names it.
    #[test]
    fn a_copy_through_tmux_reads_only_the_terminal_it_goes_to() {
        let clients = [
            ("/dev/pts/4", "xterm-256color", Some(true)),
            ("/dev/pts/5", "vt100", Some(false)),
        ];
        let row = in_tmux(answered_with("3.7c", "/dev/pts/3", "/dev/pts/4", &clients));
        assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
        let row = in_tmux(answered_with("3.7c", "/dev/pts/3", "/dev/pts/5", &clients));
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("for vt100,"), "{hint}");
        assert!(!hint.contains("typed in last"), "{hint}");
    }

    #[test]
    fn with_no_client_named_each_is_read_and_the_hint_says_which_gets_a_copy() {
        let clients = [
            ("", "xterm-256color", Some(true)),
            ("", "vt100", Some(false)),
        ];
        let row = in_tmux(answered_with("3.7c", "", "", &clients));
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("vt100"), "{hint}");
        assert!(
            hint.contains("A copy goes to the terminal typed in last."),
            "{hint}"
        );
    }

    /// A version the rule cannot decide is decided by the first copy, so
    /// the row is a prediction.
    #[test]
    fn a_tmux_whose_version_does_not_say_is_a_predicted_copy_through_it() {
        let row = in_tmux(answered_by("openbsd-6.8", "external", &[]));
        assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
        assert_eq!(row.value, "a copy goes through tmux openbsd-6.8");
        assert_eq!(row.seen, Seen::Predicted);
        for version in ["master", "openbsd-7.6"] {
            let row = in_tmux(answered_by(version, "external", &[]));
            assert_eq!(row.seen, Seen::Observed, "{version}");
            assert_eq!(row.value, format!("a copy goes through tmux {version}"));
        }
        let row = in_tmux(answered_by("openbsd-6.7", "on", &[]));
        assert_eq!(row.value, "tmux openbsd-6.7, set-clipboard is on");
    }

    #[test]
    fn a_view_in_a_terminal_other_than_its_tmux_pane_is_a_note_that_copies_go_as_an_escape() {
        let mut tmux = facts(answered_with("3.7c", "/dev/pts/3", "", &[]), None, false);
        tmux.own_tty = Some("/dev/pts/9".into());
        let row = row_of(tmux.clone());
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(row.value, "this terminal is not the tmux pane");
        assert!(row.hint.unwrap_or_default().contains("as an escape"));
        tmux.own_tty = Some("/dev/pts/3".into());
        assert_eq!(row_of(tmux).verdict, Some(Verdict::Ok));
    }

    #[test]
    fn with_no_tmux_pane_named_the_row_says_copies_go_as_an_escape() {
        let mut tmux = facts(answered_by("3.7c", "on", &[]), None, false);
        tmux.pane_set = false;
        let row = row_of(tmux);
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(row.value, "TMUX_PANE is not set");
        assert_eq!(row.command.as_deref(), Some(CLIPBOARD_READ));
    }

    #[test]
    fn a_tmux_older_than_3_2_names_its_version_beside_the_setting_it_needs() {
        let row = in_tmux(answered_by("3.1c", "on", &[("xterm-256color", Some(true))]));
        assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
        assert_eq!(row.value, "tmux 3.1c, set-clipboard is on");
        let row = row_of(facts(
            answered_by("3.1c", "external", &[("xterm-256color", Some(true))]),
            Some(false),
            false,
        ));
        assert_eq!(row.verdict, Some(Verdict::Warn), "{row:?}");
        assert_eq!(row.value, "tmux 3.1c, set-clipboard is external");
        assert_eq!(row.command.as_deref(), Some(CLIPBOARD_ON));
    }

    #[test]
    fn a_tmux_missing_from_path_is_a_note_that_a_copy_goes_as_an_escape() {
        let row = in_tmux(TmuxAnswer::NotFound);
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(row.value, "not on PATH");
        assert_eq!(row.command.as_deref(), Some(CLIPBOARD_READ));
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("found none"), "{hint}");
        assert!(hint.contains("escape"), "{hint}");
    }

    #[test]
    fn an_unknown_answer_prints_without_a_credential() {
        let row = in_tmux(answered("https://ada:s3cret@host/", &[]));
        assert!(!row.value.contains("s3cret"), "{row:?}");
    }

    #[test]
    fn a_session_in_tmux_leaves_the_clipboard_setting_to_a_shell() {
        let before = report(&session_sample(), None);
        let try_rows = section(&before, "Try");
        assert!(
            try_rows
                .iter()
                .all(|r| r.label != WHAT_TMUX_LEAVES_TO_A_SHELL),
            "{try_rows:#?}"
        );
        let mut facts = session_sample();
        facts.variables.push(VariableFacts {
            name: "TMUX".to_owned(),
            shows: Shows::SetOnly,
            everyday: false,
            state: State::Set,
        });
        let report = report(&facts, None);
        assert!(section(&report, "Terminal")
            .iter()
            .all(|r| r.label != "tmux"));
        let shell = labelled(section(&report, "Try"), WHAT_TMUX_LEAVES_TO_A_SHELL);
        assert_eq!(shell.command.as_deref(), Some("view doctor terminal"));
    }
}
