//! The tmux row: whether a copy in view reaches the clipboard of the
//! terminals tmux runs in.

use super::super::facts::{printable_notice, TmuxAnswer, TmuxClient, TmuxFacts, TMUX_BOUND};
use super::{row, Row, Verdict};

/// The line that has tmux pass a copy on to its terminal.
pub(super) const CLIPBOARD_ON: &str = "tmux set -s set-clipboard on";

/// The line that shows tmux's clipboard setting.
pub(super) const CLIPBOARD_READ: &str = "tmux show -sv set-clipboard";

/// What the line under a row that changes a setting does.
const KEEP: &str = "The line below lets it through, and the same line without tmux in \
                    ~/.tmux.conf keeps it that way";

/// What a row that could not read the setting says.
const UNREAD: &str = "view could not read tmux's clipboard setting. The line below shows it";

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
    let (clipboard, clients) = match &tmux.answer {
        TmuxAnswer::NotFound => return unread("not on PATH".to_owned()),
        TmuxAnswer::NoAnswer => {
            return unread(format!("no answer in {} seconds", TMUX_BOUND.as_secs()))
        }
        TmuxAnswer::Failed(error) => {
            return unread(format!("could not be asked: {}", printable_notice(error)))
        }
        TmuxAnswer::Empty => return unread("tmux gave an empty answer".to_owned()),
        TmuxAnswer::Answered { clipboard, clients } => (clipboard.as_str(), clients),
    };
    let value = format!("set-clipboard is {clipboard}");
    match clipboard {
        "on" => lacking_row(value, clients),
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

/// The row for `set-clipboard on`: ok, or a note naming each client
/// terminal tmux reports no `clipboard` feature for. A note, since tmux
/// also passes a copy on to a terminal whose terminfo entry has `Ms`.
fn lacking_row(value: String, clients: &[TmuxClient]) -> Row {
    let mut lacking: Vec<&str> = Vec::new();
    for client in clients.iter().filter(|c| c.takes_copy == Some(false)) {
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
    row(Verdict::Note, "tmux", value)
        .hinted(format!(
            "tmux did not report the clipboard feature for {named}, so a copy in view can stop \
             at tmux there. Run the line below and attach to tmux again.{fill_in} The same line \
             without tmux in ~/.tmux.conf keeps it that way"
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

    fn row_of(tmux: TmuxFacts) -> Row {
        let mut facts = sample();
        facts.terminal.tmux = Some(tmux);
        let report = report(&facts, None);
        labelled(section(&report, "Terminal"), "tmux").clone()
    }

    /// The row for `answer` on a host where no display's clipboard opens.
    fn in_tmux(answer: TmuxAnswer) -> Row {
        row_of(TmuxFacts {
            answer,
            display_clipboard: None,
            over_ssh: false,
        })
    }

    /// The row for tmux at `setting` with one client that takes a copy.
    fn keeping(setting: &str, display_clipboard: bool, over_ssh: bool) -> Row {
        row_of(TmuxFacts {
            answer: answered(setting, &[("xterm-256color", Some(true))]),
            display_clipboard: Some(display_clipboard),
            over_ssh,
        })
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
            (TmuxAnswer::NotFound, "not on PATH"),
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
