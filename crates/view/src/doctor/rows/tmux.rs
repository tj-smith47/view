//! The tmux row: whether a copy in view reaches the clipboard of the
//! terminal tmux runs in.
//!
//! Inside tmux 3.2 or later a copy goes through tmux itself to the terminal
//! typed in last, and what the row reads is whether tmux knows that
//! terminal takes a copy. With an older tmux a copy is an escape tmux
//! passes on to every terminal only with `set-clipboard on`, and the row
//! reads that setting. Which applies is [`route`]'s answer, the one the
//! clipboard worker acts on.
//!
//! The tmux pictures row reads [`view_core::model::tmux_pictures`], the
//! rule the editor draws pictures by.

use crate::clipboard::tmux::{in_pane, route, Route, Why};

use view_core::model::{TermCaps, TmuxClients, TmuxPictures};

use super::super::facts::{printable_notice, TmuxAnswer, TmuxClient, TmuxFacts, TMUX_BOUND};
use super::{row, Row, Seen, Verdict};

/// The line that has tmux pass a copy on to its terminal.
pub(super) const CLIPBOARD_ON: &str = "tmux set -s set-clipboard on";

/// The line that has tmux pass pictures on to its terminal.
pub(super) const PASSTHROUGH_ON: &str = "tmux set -g allow-passthrough on";

/// The line that lists the name each terminal showing the session gave.
const TERMTYPES: &str = "tmux list-clients -F '#{client_termtype}'";

/// The label of the pictures row.
const PICTURES: &str = "tmux pictures";

/// What the pictures row reads when pictures draw.
const DRAWN: &str = "pictures draw in this pane";

/// The line that has tmux tell view its window was hidden and shown again.
pub(super) const FOCUS_ON: &str = "tmux set -g focus-events on";

/// The label of the focus row.
const FOCUS: &str = "tmux focus";

/// What the line under the focus row does.
const FOCUS_KEEP: &str = "the line below turns the reports on, and the same line without tmux \
                          in ~/.tmux.conf keeps them on";

/// The line that shows tmux's clipboard setting.
pub(super) const CLIPBOARD_READ: &str = "tmux show -sv set-clipboard";

/// What the line under a row that changes a setting does.
const KEEP: &str = "the line below lets it through, and the same line without tmux in \
                    ~/.tmux.conf keeps it that way";

/// What a row that could not read the setting says.
const UNREAD: &str = "view could not read tmux's clipboard setting; the line below shows it";

/// What the row for a `tmux` missing from `PATH` says.
const NOT_FOUND: &str = "view copies through the tmux on PATH and found none, so a copy goes to \
                         the terminal as an escape that tmux passes on only with set-clipboard \
                         on; the line below, run where tmux is, shows that setting";

/// What the row for a view in a terminal other than its tmux pane says.
const OTHER_TERMINAL: &str = "TMUX names a tmux pane, and view runs in another terminal, such as \
                              one started from that pane, so a copy goes to this terminal as an \
                              escape";

/// What the row for a `TMUX` with no `TMUX_PANE` beside it says.
const NO_PANE: &str = "view cannot tell which tmux pane it runs in, so a copy goes to the \
                       terminal as an escape that tmux passes on only with set-clipboard on; \
                       the line below shows that setting";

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
            session,
            ..
        } => (
            version.as_str(),
            clipboard.as_str(),
            pane_tty.as_str(),
            receiver.as_str(),
            // a copy reaches the clients showing view's own session
            clients
                .iter()
                .filter(|c| session.is_empty() || c.session.is_empty() || c.session == *session)
                .cloned()
                .collect::<Vec<TmuxClient>>(),
        ),
    };
    let clients = clients.as_slice();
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
                     stops at tmux on its way to the terminal tmux runs in; {KEEP}"
                ))
                .run(CLIPBOARD_ON),
            (Some(true), true) => row(Verdict::Warn, "tmux", value)
                .hinted(
                    "a copy in view goes to the clipboard of the display DISPLAY names, and the \
                     terminal you are typing in gets none until the line below is run; the \
                     same line without tmux in ~/.tmux.conf keeps it that way",
                )
                .run(CLIPBOARD_ON),
            _ => row(Verdict::Warn, "tmux", value)
                .hinted(format!(
                    "a copy in view stops at tmux and never reaches the clipboard of the \
                     terminal tmux runs in; {KEEP}"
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
    let named = joined(&named);
    let (command, fill_in) = feature_line(&lacking, "clipboard");
    let which = if receiver.is_some() && named_receiver.is_none() {
        ", where a copy goes to the terminal typed in last"
    } else {
        ""
    };
    row(Verdict::Note, "tmux", value)
        .hinted(format!(
            "tmux did not report the clipboard feature for {named}, so a copy in view can stop \
             at tmux there{which}; run the line below and attach to tmux again{fill_in}, and \
             the same line without tmux in ~/.tmux.conf keeps it that way"
        ))
        .run(command)
}

/// The line that adds `feature` to tmux's `terminal-features` for each
/// terminal in `terminals`, as their `TERM` names them, and the sentence
/// that asks for the name where one cannot stand in the line as written.
fn feature_line(terminals: &[&str], feature: &str) -> (String, String) {
    let mut entries: Vec<&str> = Vec::new();
    for name in terminals {
        let entry = if plain_name(name) { name } else { YOUR_TERM };
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    let features: String = entries
        .iter()
        .map(|name| format!(",{name}:{feature}"))
        .collect();
    let fill_in = if entries.contains(&YOUR_TERM) {
        format!(" with the terminal's name in place of {YOUR_TERM}")
    } else {
        String::new()
    };
    (
        format!("tmux set -as terminal-features '{features}'"),
        fill_in,
    )
}

/// What tmux said about every terminal on its server, for a view in its
/// tmux pane whose tmux answered, as [`view_core::model::tmux_pictures`]
/// reads it.
pub(super) fn clients_read(tmux: &TmuxFacts) -> Option<TmuxClients> {
    let TmuxAnswer::Answered {
        pane_tty,
        clients,
        passthrough,
        ..
    } = &tmux.answer
    else {
        return None;
    };
    (tmux.pane_set && in_pane(pane_tty, tmux.own_tty.as_deref()))
        .then(|| TmuxClients::read(clients.iter().map(|c| c.pictures), passthrough == "all"))
}

/// The `tmux focus` row, for a view in its tmux pane whose tmux answered
/// that `focus-events` is off: what a view that is never told its window
/// came back misses, and the line that turns the reports on. The pictures
/// sentence is there when pictures draw in the pane, which `caps` and the
/// passthrough setting decide.
pub(super) fn focus_row(tmux: &TmuxFacts, caps: &TermCaps) -> Option<Row> {
    clients_read(tmux)?;
    let TmuxAnswer::Answered {
        passthrough,
        focus_events,
        ..
    } = &tmux.answer
    else {
        return None;
    };
    if focus_events != "off" {
        return None;
    }
    let drawn =
        matches!(passthrough.as_str(), "on" | "all") && caps.tmux_pictures() == TmuxPictures::Drawn;
    let pictures = match (drawn, passthrough.as_str()) {
        (false, _) => "",
        (true, "all") => {
            ", a picture in an idle view stays blank after the switch until view next writes \
             to the screen"
        }
        (true, _) => {
            ", a picture in an idle view stays blank after the switch until view next writes \
             to the screen, and a picture opened while the window is hidden never draws"
        }
    };
    Some(
        row(Verdict::Note, FOCUS, "focus-events is off")
            .hinted(format!(
                "tmux tells view nothing when you switch back to its window, so a file changed \
                 elsewhere is not read again on your return, the FocusGained and FocusLost \
                 autocommands never fire{pictures}; {FOCUS_KEEP}"
            ))
            .run(FOCUS_ON),
    )
}

/// The row `tmux pictures` reads as, for a view in its tmux pane whose tmux
/// answered: whether pictures draw inside this tmux, and when they do not,
/// why and the line that changes it. `caps` is what the terminal answered
/// through tmux, with [`clients_read`] in it.
pub(super) fn pictures_row(tmux: &TmuxFacts, caps: &TermCaps) -> Option<Row> {
    clients_read(tmux)?;
    let TmuxAnswer::Answered {
        clients,
        passthrough,
        ..
    } = &tmux.answer
    else {
        return None;
    };
    let note = |value: &str, hint: String| row(Verdict::Note, PICTURES, value).hinted(hint);
    match passthrough.as_str() {
        "on" | "all" => {}
        "off" => {
            return Some(
                note(
                    "allow-passthrough is off",
                    format!(
                        "tmux keeps pictures from the terminal it runs in, so view draws them \
                         in half blocks; {KEEP}"
                    ),
                )
                .run(PASSTHROUGH_ON),
            )
        }
        "" => {
            return Some(
                note(
                    "this tmux passes no pictures on",
                    "tmux passes pictures on to its terminal from version 3.3, so view draws \
                     them in half blocks; the line below shows the version"
                        .to_owned(),
                )
                .run("tmux -V"),
            )
        }
        other => {
            return Some(
                note(
                    &format!(
                        "allow-passthrough is {}, a value view does not know",
                        printable_notice(other)
                    ),
                    "view draws pictures in half blocks; the line below shows the setting"
                        .to_owned(),
                )
                .run("tmux show -wv allow-passthrough"),
            )
        }
    }
    let verdict = caps.tmux_pictures();
    let failing: Vec<&TmuxClient> = clients
        .iter()
        .filter(|c| c.pictures.fails(verdict))
        .collect();
    let names = |name: &dyn Fn(&TmuxClient) -> &str| {
        let mut names: Vec<String> = Vec::new();
        for client in &failing {
            let printed = printable_notice(name(client));
            if !names.contains(&printed) {
                names.push(printed);
            }
        }
        joined(&names)
    };
    let terms: Vec<&str> = failing.iter().map(|c| c.terminal.as_str()).collect();
    let feature = |what: &str, feature: &str| {
        let (command, fill_in) = feature_line(&terms, feature);
        note(
            "half blocks",
            format!(
                "tmux {what} {}, so view draws pictures in half blocks; run the line below and \
                 attach to tmux again{fill_in}, and the same line without tmux in ~/.tmux.conf \
                 keeps it that way",
                names(&|c| &c.terminal)
            ),
        )
        .run(command)
    };
    Some(match verdict {
        TmuxPictures::Drawn => row(Verdict::Ok, PICTURES, DRAWN),
        TmuxPictures::Unanswered => note(
            "half blocks",
            format!(
                "the terminal behind tmux gave no answer to view's pictures question, so view \
                 draws them in half blocks; a terminal that draws no pictures, a slow link to \
                 the terminal, or a window that is not shown each leave it unanswered, view \
                 doctor asks three times in the {} ms it waits, and a running view asks five \
                 times in its first two seconds, asks again after a focus gain or a resize, \
                 and draws pictures once an answer comes",
                view_tui::tiers::PROBE_HARD_CAP.as_millis()
            ),
        ),
        TmuxPictures::NoClient => note(
            "half blocks",
            "no terminal is attached to this tmux server, so view draws pictures in half \
             blocks"
                .to_owned(),
        ),
        TmuxPictures::Refused => note(
            "half blocks",
            format!(
                "the terminal {} draws no pictures in place inside tmux, and tmux sends what \
                 view draws to every terminal attached to it, so view draws them in half \
                 blocks; the line below names each terminal",
                names(&|c| &c.termtype)
            ),
        )
        .run(TERMTYPES),
        TmuxPictures::Unnamed => note(
            "half blocks",
            "tmux holds no name for a terminal attached to it, so view cannot tell it draws \
             pictures in place and draws them in half blocks; the line below names each \
             terminal"
                .to_owned(),
        )
        .run(TERMTYPES),
        TmuxPictures::NoForeground => feature(
            "writes 256 colours where a picture is named by a 24-bit colour, for",
            "RGB",
        ),
        TmuxPictures::NoUnderline => feature(
            "drops the underline colour a picture is placed by, for",
            "usstyle",
        ),
    })
}

/// `names` joined the way a sentence lists them.
fn joined(names: &[String]) -> String {
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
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
                    termtype: String::new(),
                    session: String::new(),
                    pictures: crate::doctor::facts::NO_PICTURES,
                })
                .collect(),
            passthrough: String::new(),
            focus_events: "on".to_owned(),
            session: String::new(),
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
        let mut facts = sample();
        facts.terminal.caps = answered_through();
        facts.terminal.tmux = Some(facts_for(TmuxAnswer::Answered {
            version: "3.7c".to_owned(),
            clipboard: "external".to_owned(),
            pane_tty: String::new(),
            receiver: String::new(),
            clients: vec![TmuxClient {
                tty: String::new(),
                terminal: KITTY.0.to_owned(),
                takes_copy: Some(true),
                termtype: KITTY.1.to_owned(),
                session: String::new(),
                pictures: KITTY.2,
            }],
            passthrough: "on".to_owned(),
            focus_events: "on".to_owned(),
            session: String::new(),
        }));
        let report = report(&facts, None);
        let pictures = labelled(section(&report, "Terminal"), "pictures and video");
        assert_eq!(pictures.value, "pixels", "{pictures:?}");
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
                    termtype: String::new(),
                    session: String::new(),
                    pictures: crate::doctor::facts::NO_PICTURES,
                })
                .collect(),
            passthrough: String::new(),
            focus_events: "on".to_owned(),
            session: String::new(),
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
            hint.contains(", where a copy goes to the terminal typed in last;"),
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

    /// A client by its `TERM`, the name it gave tmux and what tmux says
    /// about it.
    type Client = (&'static str, &'static str, view_core::model::TmuxClient);

    const PASSES: view_core::model::TmuxClient = view_core::model::TmuxClient {
        name: view_core::model::ClientName::Draws,
        foreground: true,
        underline: true,
    };

    const KITTY: Client = ("xterm-kitty", "kitty(0.45.0)", PASSES);

    fn client(client: Client) -> TmuxClient {
        TmuxClient {
            tty: String::new(),
            terminal: client.0.to_owned(),
            takes_copy: Some(true),
            termtype: client.1.to_owned(),
            session: String::new(),
            pictures: client.2,
        }
    }

    /// The facts of a view whose tmux answered with `passthrough`,
    /// `focus-events` at `focus` and `clients`, under `caps`.
    fn pictures_facts(
        passthrough: &str,
        focus: &str,
        clients: &[Client],
        caps: TermCaps,
    ) -> super::super::super::facts::Facts {
        let answer = TmuxAnswer::Answered {
            version: "3.7c".to_owned(),
            clipboard: "external".to_owned(),
            pane_tty: String::new(),
            receiver: String::new(),
            clients: clients.iter().copied().map(client).collect(),
            passthrough: passthrough.to_owned(),
            focus_events: focus.to_owned(),
            session: String::new(),
        };
        let mut facts = sample();
        facts.terminal.caps = caps;
        facts.terminal.tmux = Some(facts_for(answer));
        facts
    }

    /// The `tmux pictures` row for `passthrough` and `clients`, under
    /// `caps`, with focus-events on.
    fn pictures_of(passthrough: &str, clients: &[Client], caps: TermCaps) -> Row {
        let report = report(&pictures_facts(passthrough, "on", clients, caps), None);
        labelled(section(&report, "Terminal"), "tmux pictures").clone()
    }

    fn facts_for(answer: TmuxAnswer) -> TmuxFacts {
        facts(answer, None, false)
    }

    /// What the terminal answers through a tmux that lets the query by.
    fn answered_through() -> TermCaps {
        TermCaps::default().with_tmux(true, false)
    }

    #[test]
    fn pictures_inside_tmux_are_ok_with_no_hint_when_every_client_draws_them() {
        for passthrough in ["on", "all"] {
            let row = pictures_of(passthrough, &[KITTY, KITTY], answered_through());
            assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
            assert_eq!(row.value, "pictures draw in this pane");
            assert_eq!((row.hint, row.command), (None, None));
        }
        // the terminal's own answer stands in for one terminal's name
        let wezterm = (
            "xterm-256color",
            "WezTerm 20240203",
            view_core::model::TmuxClient {
                name: view_core::model::ClientName::Refused,
                ..PASSES
            },
        );
        let answered = TermCaps::default().with_tmux(true, true);
        let row = pictures_of("on", &[wezterm], answered);
        assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
        // and for no second one
        let row = pictures_of("on", &[KITTY, wezterm], answered);
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert!(row.hint.unwrap_or_default().contains("WezTerm 20240203"));
    }

    #[test]
    fn the_capability_row_says_the_answer_came_through_tmux_and_agrees_with_pixels() {
        let facts = pictures_facts("on", "on", &[KITTY], answered_through());
        let shown = report(&facts, None);
        let terminal = section(&shown, "Terminal");
        assert_eq!(
            labelled(terminal, "kitty_graphics").value,
            "true, answered through tmux"
        );
        assert_eq!(labelled(terminal, "pictures and video").value, "pixels");
        let refused = (
            "xterm-256color",
            "WezTerm 20240203",
            view_core::model::TmuxClient {
                name: view_core::model::ClientName::Refused,
                ..PASSES
            },
        );
        let facts = pictures_facts("on", "on", &[refused], answered_through());
        let shown = report(&facts, None);
        let terminal = section(&shown, "Terminal");
        assert_eq!(
            labelled(terminal, "kitty_graphics").value,
            "false, answered through tmux"
        );
        assert_eq!(
            labelled(terminal, "pictures and video").value,
            "half blocks"
        );
    }

    /// The `tmux focus` row of the report for `facts`.
    fn focus_of(facts: &super::super::super::facts::Facts) -> Row {
        let shown = report(facts, None);
        labelled(section(&shown, "Terminal"), "tmux focus").clone()
    }

    #[test]
    fn focus_events_off_is_a_note_naming_what_it_breaks_and_the_line() {
        for (passthrough, opened_hidden) in [("on", true), ("all", false)] {
            let facts = pictures_facts(passthrough, "off", &[KITTY], answered_through());
            let row = focus_of(&facts);
            assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
            assert_eq!(row.value, "focus-events is off");
            assert_eq!(row.command.as_deref(), Some("tmux set -g focus-events on"));
            let hint = row.hint.unwrap_or_default();
            assert!(hint.contains("file changed elsewhere"), "{hint}");
            assert!(hint.contains("FocusGained and FocusLost"), "{hint}");
            assert!(hint.contains("stays blank"), "{hint}");
            assert_eq!(hint.contains("never draws"), opened_hidden, "{hint}");
            let shown = report(&facts, None);
            let pictures = labelled(section(&shown, "Terminal"), "tmux pictures");
            assert_eq!(pictures.verdict, Some(Verdict::Ok), "{pictures:?}");
        }
    }

    /// The note does not wait for pictures: with them kept from the
    /// terminal it names the files and the autocommands and no picture.
    #[test]
    fn focus_events_off_is_noted_where_no_picture_draws() {
        for (passthrough, caps) in [("off", answered_through()), ("on", TermCaps::default())] {
            let facts = pictures_facts(passthrough, "off", &[KITTY], caps);
            let row = focus_of(&facts);
            assert_eq!(row.command.as_deref(), Some("tmux set -g focus-events on"));
            let hint = row.hint.unwrap_or_default();
            assert!(hint.contains("file changed elsewhere"), "{hint}");
            assert!(hint.contains("FocusGained and FocusLost"), "{hint}");
            assert!(!hint.contains("picture"), "{passthrough}: {hint}");
        }
    }

    /// tmux's own words never reach the row: any value but `off` leaves
    /// the row out, and nothing tmux said is printed.
    #[test]
    fn the_focus_row_is_there_for_off_alone() {
        for focus in ["on", "", "\u{1b}]52;c;AAAA\u{7}"] {
            let facts = pictures_facts("on", focus, &[KITTY], answered_through());
            let shown = report(&facts, None);
            let rows = section(&shown, "Terminal");
            assert!(
                rows.iter().all(|row| row.label != "tmux focus"),
                "{focus:?}"
            );
        }
    }

    #[test]
    fn passthrough_off_is_a_note_with_the_line_that_lets_pictures_through() {
        let row = pictures_of("off", &[KITTY], TermCaps::default());
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(row.value, "allow-passthrough is off");
        assert_eq!(
            row.command.as_deref(),
            Some("tmux set -g allow-passthrough on")
        );
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("half blocks"), "{hint}");
        assert!(hint.contains("~/.tmux.conf"), "{hint}");
    }

    #[test]
    fn an_unanswered_query_names_the_wait_and_what_leaves_it_unanswered() {
        let row = pictures_of("on", &[KITTY], TermCaps::default());
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("400 ms"), "{hint}");
        assert!(hint.contains("slow link"), "{hint}");
        assert!(hint.contains("asks again after a focus gain"), "{hint}");
    }

    #[test]
    fn a_terminal_that_draws_no_pictures_in_place_is_a_note_naming_it() {
        let wezterm = (
            "xterm-256color",
            "WezTerm 20240203",
            view_core::model::TmuxClient {
                name: view_core::model::ClientName::Refused,
                ..PASSES
            },
        );
        let row = pictures_of("on", &[KITTY, wezterm], answered_through());
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(row.value, "half blocks");
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("WezTerm 20240203"), "{hint}");
        assert!(!hint.contains("kitty"), "{hint}");
        assert_eq!(
            row.command.as_deref(),
            Some("tmux list-clients -F '#{client_termtype}'")
        );
        // a name tmux does not know is no pass either
        let unnamed = (
            "xterm-256color",
            "",
            view_core::model::TmuxClient {
                name: view_core::model::ClientName::Unnamed,
                ..PASSES
            },
        );
        let row = pictures_of("on", &[unnamed], answered_through());
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert!(row.hint.unwrap_or_default().contains("no name"));
        let row = pictures_of("on", &[], answered_through());
        assert!(row
            .hint
            .unwrap_or_default()
            .contains("no terminal is attached"));
    }

    #[test]
    fn a_dropped_colour_is_a_note_with_the_feature_line_for_it() {
        let screen = (
            "screen-256color",
            "",
            view_core::model::TmuxClient {
                name: view_core::model::ClientName::Draws,
                foreground: false,
                underline: false,
            },
        );
        // the foreground names the picture, so it is named first
        let row = pictures_of("on", &[KITTY, screen], answered_through());
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert_eq!(
            row.command.as_deref(),
            Some("tmux set -as terminal-features ',screen-256color:RGB'")
        );
        let hint = row.hint.unwrap_or_default();
        assert!(hint.contains("256 colours"), "{hint}");
        assert!(hint.contains("attach to tmux again"), "{hint}");
        let underline = (
            "xterm-256color",
            "xterm(390)",
            view_core::model::TmuxClient {
                underline: false,
                ..PASSES
            },
        );
        let row = pictures_of("on", &[underline], answered_through());
        assert_eq!(
            row.command.as_deref(),
            Some("tmux set -as terminal-features ',xterm-256color:usstyle'")
        );
        assert!(row.hint.unwrap_or_default().contains("underline colour"));
        let odd = ("it's", "kitty(0.45.0)", underline.2);
        let row = pictures_of("on", &[odd], answered_through());
        assert_eq!(
            row.command.as_deref(),
            Some("tmux set -as terminal-features ',<your TERM>:usstyle'")
        );
    }

    #[test]
    fn text_from_tmux_never_reaches_the_printed_report_raw() {
        let hostile = (
            "xterm-256color",
            "WezTerm\x1b]52;c;AAAA\x07",
            view_core::model::TmuxClient {
                name: view_core::model::ClientName::Refused,
                ..PASSES
            },
        );
        for (passthrough, client) in [("on", hostile), ("maybe\x1b[2J", KITTY)] {
            let facts = pictures_facts(passthrough, "on", &[client], answered_through());
            let printed = super::super::super::render::text(&report(&facts, None));
            assert!(printed.contains("tmux pictures"), "{printed}");
            assert!(
                !printed.chars().any(|c| c.is_control() && c != '\n'),
                "{printed:?}"
            );
        }
        let odd = pictures_of("maybe", &[KITTY], TermCaps::default());
        assert_eq!(
            odd.command.as_deref(),
            Some("tmux show -wv allow-passthrough")
        );
    }

    #[test]
    fn the_copy_row_reads_only_the_clients_of_views_own_session() {
        let mut other = client(("vt100", "", PASSES));
        other.takes_copy = Some(false);
        other.session = "$1".to_owned();
        let row = in_tmux(TmuxAnswer::Answered {
            version: "3.7c".to_owned(),
            clipboard: "external".to_owned(),
            pane_tty: String::new(),
            receiver: String::new(),
            clients: vec![other],
            passthrough: "on".to_owned(),
            focus_events: "on".to_owned(),
            session: "$0".to_owned(),
        });
        assert_eq!(row.verdict, Some(Verdict::Ok), "{row:?}");
    }

    #[test]
    fn a_tmux_that_knows_no_passthrough_is_a_note_with_its_version_line() {
        let row = pictures_of("", &[KITTY], TermCaps::default());
        assert_eq!(row.verdict, Some(Verdict::Note), "{row:?}");
        assert!(row.hint.unwrap_or_default().contains("3.3"));
        assert_eq!(row.command.as_deref(), Some("tmux -V"));
    }

    #[test]
    fn no_pictures_row_outside_the_pane_or_without_an_answer() {
        let mut facts = sample();
        let mut other = facts_for(TmuxAnswer::NoAnswer);
        facts.terminal.tmux = Some(other.clone());
        let report_rows = report(&facts, None);
        assert!(section(&report_rows, "Terminal")
            .iter()
            .all(|r| r.label != "tmux pictures"));
        other.answer = TmuxAnswer::Answered {
            version: "3.7c".to_owned(),
            clipboard: "external".to_owned(),
            pane_tty: "/dev/pts/9".to_owned(),
            receiver: String::new(),
            clients: Vec::new(),
            passthrough: "on".to_owned(),
            focus_events: "on".to_owned(),
            session: String::new(),
        };
        other.own_tty = Some("/dev/pts/3".into());
        facts.terminal.tmux = Some(other);
        let report_rows = report(&facts, None);
        assert!(section(&report_rows, "Terminal")
            .iter()
            .all(|r| r.label != "tmux pictures"));
    }
}
