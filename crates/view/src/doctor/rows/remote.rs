//! The Remote section, the ssh client a remote session runs and whether the
//! host `--remote` names answers, and the Engine section of a report taken
//! for that host: its editor and the version it reports.

use view_core::config::Source;

use super::super::facts::{
    Chosen, Facts, FarAnswer, FarFacts, RemoteFacts, FAR_BOUND, PLAIN_BOUND,
};
use super::super::{Part, Row, Section, Seen, Verdict};
use super::{key, layer, layout_row, profile_row, row, tilde, version_row};
use crate::remote_guard::{CLIENT_FAILURE_CAUSES, SSH_CLIENT_FAILURE};
use crate::remote_target::local_word;

/// What the ssh row says when there is no client.
const NO_CLIENT: &str = "view --remote runs ssh to open a session on another machine. \
     Install the OpenSSH client (on Windows, the optional feature OpenSSH Client) and put \
     ssh on PATH";

/// Where Homebrew puts nvim on a Mac, the far machine a name on `PATH` most
/// often misses.
const HOMEBREW_NVIM: &str = "/opt/homebrew/bin/nvim";

/// The exit status a POSIX shell reports for a command a signal ended is
/// this plus the signal's number.
const SIGNALLED: i32 = 128;

/// The ssh client and, with `--remote`, the connection to the host.
pub(super) fn section(facts: &Facts, remote: &RemoteFacts) -> Section {
    let client = match &remote.found {
        Some(path) => row(Verdict::Ok, "ssh", tilde(path, facts.home.as_deref())),
        None => {
            let verdict = if remote.far.is_some() {
                Verdict::Problem
            } else {
                Verdict::Note
            };
            row(
                verdict,
                "ssh",
                format!("{} not found", remote.client.display()),
            )
            .hinted(NO_CLIENT)
        }
    };
    let mut rows = vec![client];
    rows.extend(remote.far.as_ref().and_then(connection_row));
    Section {
        title: Part::Remote.title().to_owned(),
        rows,
        note: None,
    }
}

/// How long each kind of session this build starts waits for the far side,
/// as a hint says it.
fn bounds() -> String {
    let plain = format!(
        "a session started with view --remote gives up after {} seconds",
        PLAIN_BOUND.as_secs()
    );
    if FAR_BOUND == PLAIN_BOUND {
        return plain;
    }
    format!(
        "{plain}, and one started with --detachable or --session after {} seconds",
        FAR_BOUND.as_secs()
    )
}

/// The connection to the host, or `None` where it was not asked.
fn connection_row(far: &FarFacts) -> Option<Row> {
    let host = &far.host;
    let by_hand = far.hand_connect.clone();
    Some(match far.answer.as_ref()? {
        FarAnswer::Version(_)
        | FarAnswer::NoVersion
        | FarAnswer::NoEditor
        | FarAnswer::Exited(_) => match far.took.filter(|took| *took > PLAIN_BOUND) {
            Some(took) => row(
                Verdict::Warn,
                "connection",
                format!("{host} answered after {} seconds", took.as_secs()),
            )
            .hinted(format!(
                "{}. See what holds the connection up by hand:",
                bounds()
            ))
            .run(by_hand),
            None => row(Verdict::Ok, "connection", format!("{host} answered")),
        },
        FarAnswer::Unreachable { detail } => {
            let said = detail
                .as_ref()
                .map(|line| {
                    // a line that ends its own sentence is not given a second
                    // full stop
                    let stop = if line.ends_with(['.', '!', '?']) {
                        ""
                    } else {
                        "."
                    };
                    format!("ssh said \"{line}\"{stop} ")
                })
                .unwrap_or_default();
            row(
                Verdict::Problem,
                "connection",
                format!("ssh could not connect to {host}"),
            )
            .hinted(format!(
                "{said}ssh exits {SSH_CLIENT_FAILURE} when it cannot connect, or cannot log in \
                 without asking a question. The usual causes, in the order they bite: \
                 {CLIENT_FAILURE_CAUSES}. Run it by hand, and it prints its own reason:"
            ))
            .run(by_hand)
        }
        FarAnswer::Silent => row(
            Verdict::Problem,
            "connection",
            format!(
                "no answer from {host} within {} seconds",
                FAR_BOUND.as_secs()
            ),
        )
        .hinted(format!(
            "{}. Check the host's name, the network and the port by hand:",
            bounds()
        ))
        .run(by_hand),
        FarAnswer::Failed(why) => row(Verdict::Problem, "connection", format!("ssh {why}"))
            .hinted("Run the same command by hand to see what it says:")
            .run(by_hand),
    })
}

/// `view doctor` for the host `far` names, with its flags and `then` after
/// them.
fn doctor_line(far: &FarFacts, then: &str) -> String {
    format!(
        "view doctor --remote {}{} {then}",
        local_word(&far.host),
        far.flags
    )
}

/// The far editor, the version it reports against the pin, the profile a
/// layer names for it and the layout a session would attach with.
pub(super) fn engine(facts: &Facts, far: &FarFacts) -> Section {
    let host = &far.host;
    let chosen_by = match far.chosen {
        Chosen::Named(source) => layer("engine.nvim_bin", source),
        Chosen::Bundled | Chosen::Path => "PATH".to_owned(),
    };
    let on_host = format!("{} on {host}", far.editor);
    let not_asked = |why: String| {
        row(Verdict::Note, "editor", format!("{on_host} not asked"))
            .hinted(why)
            .run(doctor_line(far, "remote"))
    };
    let mut rows = Vec::new();
    match &far.answer {
        Some(FarAnswer::Version(version)) => {
            rows.push(row(Verdict::Ok, "editor", on_host.clone()).from(chosen_by));
            rows.push(version_row(far.chosen, &Ok(*version), &far.editor));
        }
        Some(FarAnswer::NoVersion) => {
            rows.push(row(Verdict::Ok, "editor", on_host.clone()).from(chosen_by));
            rows.push(
                row(Verdict::Problem, "version", "named no version")
                    .hinted("See what it prints there:")
                    .run(far.hand_editor.clone()),
            );
        }
        Some(FarAnswer::NoEditor) => rows.push(missing(far).from(chosen_by)),
        Some(FarAnswer::Exited(code)) => {
            let ended = match code.checked_sub(SIGNALLED).filter(|signal| *signal > 0) {
                Some(signal) => format!("{on_host} was ended by signal {signal}"),
                None => format!("{on_host} ran and exited with {code}"),
            };
            rows.push(
                row(Verdict::Problem, "editor", ended)
                    .from(chosen_by)
                    .hinted(format!(
                        "{host} answered and its editor failed. See what it says there:"
                    ))
                    .run(far.hand_editor.clone()),
            );
        }
        Some(FarAnswer::Unreachable { .. } | FarAnswer::Silent | FarAnswer::Failed(_)) => {
            rows.push(not_asked(format!(
                "the connection to {host} failed, so its editor was not asked. The Remote \
                 section says why:"
            )));
        }
        // the Engine section is only ever reported with the host asked, so
        // an unasked host is one no client was found to ask
        None => rows.push(not_asked(format!(
            "this machine has no ssh client to ask {host} with. The Remote section says \
             what to install:"
        ))),
    }
    // the far editor runs under the far machine's own `NVIM_APPNAME` unless
    // a layer named one, which is sent along
    if let Some(profile) = key(facts, "engine.appname").filter(|p| p.source != Source::Derived) {
        rows.push(profile_row(profile, None));
    }
    rows.extend(layout_row(facts));
    Section {
        title: Part::Engine.title().to_owned(),
        rows,
        note: None,
    }
}

/// The Media section of a report taken for another machine, where a
/// session plays nothing.
pub(super) fn media(far: &FarFacts) -> Section {
    let row = row(
        Verdict::Ok,
        "media",
        format!("off in a remote session: the files are on {}", far.host),
    )
    .seen(Seen::Predicted);
    Section {
        title: Part::Media.title().to_owned(),
        rows: vec![row],
        note: None,
    }
}

/// The problem row for a far editor the host has no program by.
fn missing(far: &FarFacts) -> Row {
    let named = match far.chosen {
        Chosen::Named(_) => "the editor you named is not there. ",
        Chosen::Bundled | Chosen::Path => "",
    };
    row(
        Verdict::Problem,
        "editor",
        format!("{} not found on {}", far.editor, far.host),
    )
    .hinted(format!(
        "{named}ssh runs it in a shell that does not read your shell profile, so a PATH set \
         there is not seen. Name the editor by its full path, as on a Mac with Homebrew:"
    ))
    .run(doctor_line(far, &format!("--nvim-bin {HOMEBREW_NVIM}")))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::PathBuf;

    use view_core::config::Source;

    use super::super::super::facts::{
        Chosen, EngineVersion, FarAnswer, FarFacts, RemoteFacts, ENGINE_PIN, FAR_BOUND, PLAIN_BOUND,
    };
    use super::super::super::render::text;
    use super::super::super::{exit_code, Part, Row, Verdict};
    use super::super::report;
    use super::super::tests::sample;
    use crate::remote_guard::CLIENT_FAILURE_CAUSES;

    const CONNECT: &str = "ssh -T -o BatchMode=yes -p 2222 ada@mbp true";
    const EDITOR: &str = "ssh -T -o BatchMode=yes -p 2222 ada@mbp 'env -- nvim --version'";

    fn far(answer: Option<FarAnswer>) -> FarFacts {
        FarFacts {
            host: "ada@mbp".to_owned(),
            flags: " --ssh-port 2222".to_owned(),
            hand_connect: CONNECT.to_owned(),
            hand_editor: EDITOR.to_owned(),
            hidden: false,
            editor: "nvim".to_owned(),
            chosen: Chosen::Path,
            took: answer
                .is_some()
                .then_some(std::time::Duration::from_millis(80)),
            answer,
        }
    }

    fn pinned() -> EngineVersion {
        let pin = ENGINE_PIN.trim().trim_start_matches('v');
        let mut parts = pin.split('.').map(|part| part.parse().unwrap());
        EngineVersion {
            major: parts.next().unwrap(),
            minor: parts.next().unwrap(),
            patch: parts.next(),
            prerelease: false,
        }
    }

    /// [`sample`] with `--remote ada@mbp` whose host gave `answer`, and the
    /// ssh client `found` on this machine.
    fn remote(answer: Option<FarAnswer>, found: bool) -> super::super::Facts {
        let mut facts = sample();
        facts.engine = None;
        facts.media = None;
        facts.remote = Some(RemoteFacts {
            client: PathBuf::from("ssh"),
            found: found.then(|| PathBuf::from("/usr/bin/ssh")),
            far: Some(far(answer)),
        });
        facts
    }

    fn rows(facts: &super::super::Facts, part: Part) -> Vec<Row> {
        report(facts, Some(part))
            .sections
            .into_iter()
            .flat_map(|section| section.rows)
            .collect()
    }

    fn labelled<'a>(rows: &'a [Row], label: &str) -> &'a Row {
        rows.iter()
            .find(|row| row.label == label)
            .unwrap_or_else(|| panic!("no {label} row in {rows:?}"))
    }

    /// Every row that is not ok carries a hint, and every ok row none.
    fn hinted_as_the_report_hints(rows: &[Row]) {
        for row in rows {
            assert_eq!(
                row.hint.is_some(),
                row.verdict.is_some_and(|verdict| verdict != Verdict::Ok),
                "{row:?}"
            );
        }
    }

    #[test]
    fn without_remote_a_missing_ssh_client_is_a_note() {
        let mut facts = sample();
        facts.remote = Some(RemoteFacts {
            client: PathBuf::from("ssh"),
            found: None,
            far: None,
        });
        let rows = rows(&facts, Part::Remote);
        let ssh = labelled(&rows, "ssh");
        assert_eq!(ssh.verdict, Some(Verdict::Note));
        assert_eq!(ssh.value, "ssh not found");
        assert!(ssh.hint.as_ref().unwrap().contains("OpenSSH"), "{ssh:?}");
        assert_eq!(rows.len(), 1, "{rows:?}");
    }

    #[test]
    fn with_remote_a_missing_ssh_client_is_a_problem() {
        let facts = remote(None, false);
        let remote_rows = rows(&facts, Part::Remote);
        assert_eq!(
            labelled(&remote_rows, "ssh").verdict,
            Some(Verdict::Problem)
        );
        let editor = rows(&facts, Part::Engine);
        let editor = labelled(&editor, "editor");
        assert_eq!(editor.verdict, Some(Verdict::Note));
        assert!(
            editor.hint.as_ref().unwrap().contains("no ssh client"),
            "{editor:?}"
        );
        assert_eq!(
            editor.command.as_deref(),
            Some("view doctor --remote ada@mbp --ssh-port 2222 remote")
        );
        assert_eq!(exit_code(&report(&facts, None)), 1);
        assert_eq!(problems(&facts), 1);
    }

    #[test]
    fn a_found_client_is_ok_and_names_its_file() {
        let rows = rows(&sample(), Part::Remote);
        let ssh = labelled(&rows, "ssh");
        assert_eq!(
            (ssh.verdict, ssh.value.as_str()),
            (Some(Verdict::Ok), "/usr/bin/ssh")
        );
    }

    #[test]
    fn a_host_that_answers_with_the_pin_is_ok_everywhere() {
        let facts = remote(Some(FarAnswer::Version(pinned())), true);
        let remote_rows = rows(&facts, Part::Remote);
        let connection = labelled(&remote_rows, "connection");
        assert_eq!(connection.verdict, Some(Verdict::Ok));
        assert_eq!(connection.value, "ada@mbp answered");
        let engine = rows(&facts, Part::Engine);
        let editor = labelled(&engine, "editor");
        assert_eq!(
            (editor.value.as_str(), editor.source.as_deref()),
            ("nvim on ada@mbp", Some("PATH"))
        );
        let version = labelled(&engine, "version");
        assert_eq!(version.verdict, Some(Verdict::Ok));
        assert!(version.value.starts_with(ENGINE_PIN.trim()), "{version:?}");
        hinted_as_the_report_hints(&remote_rows);
        hinted_as_the_report_hints(&engine);
        assert_eq!(exit_code(&report(&facts, None)), 0);
    }

    #[test]
    fn a_far_editor_of_another_version_is_compared_the_way_this_machines_is() {
        let older = EngineVersion {
            major: 0,
            minor: 10,
            patch: Some(4),
            prerelease: false,
        };
        let newer = EngineVersion {
            major: 0,
            minor: 13,
            patch: Some(0),
            prerelease: true,
        };
        for (version, chosen, verdict) in [
            (older, Chosen::Path, Verdict::Warn),
            (newer, Chosen::Path, Verdict::Warn),
            (older, Chosen::Named(Source::Flag), Verdict::Note),
        ] {
            let mut facts = remote(Some(FarAnswer::Version(version)), true);
            if let Some(far) = facts.remote.as_mut().and_then(|r| r.far.as_mut()) {
                far.chosen = chosen;
            }
            let engine = rows(&facts, Part::Engine);
            let row = labelled(&engine, "version");
            assert_eq!(row.verdict, Some(verdict), "{row:?}");
            assert_eq!(row.value, version.to_string());
            assert!(
                row.hint.as_ref().unwrap().contains(ENGINE_PIN.trim()),
                "{row:?}"
            );
            hinted_as_the_report_hints(&engine);
        }
    }

    #[test]
    fn a_far_editor_not_found_names_nvim_bin_and_the_shell_profile_gap() {
        let facts = remote(Some(FarAnswer::NoEditor), true);
        let engine = rows(&facts, Part::Engine);
        let editor = labelled(&engine, "editor");
        assert_eq!(editor.verdict, Some(Verdict::Problem));
        assert_eq!(editor.value, "nvim not found on ada@mbp");
        let hint = editor.hint.as_ref().unwrap();
        assert!(hint.contains("does not read your shell profile"), "{hint}");
        assert_eq!(
            editor.command.as_deref(),
            Some(
                "view doctor --remote ada@mbp --ssh-port 2222 --nvim-bin \
                 /opt/homebrew/bin/nvim"
            )
        );
        assert!(
            engine.iter().all(|row| row.label != "version"),
            "{engine:?}"
        );
        let remote_rows = rows(&facts, Part::Remote);
        assert_eq!(
            labelled(&remote_rows, "connection").verdict,
            Some(Verdict::Ok)
        );
    }

    /// How many rows of the whole report are problems.
    fn problems(facts: &super::super::Facts) -> usize {
        report(facts, None)
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .filter(|row| row.verdict == Some(Verdict::Problem))
            .count()
    }

    #[test]
    fn a_client_that_cannot_connect_quotes_its_reason_and_names_every_cause() {
        let detail = "ada@mbp: Permission denied (publickey).";
        let facts = remote(
            Some(FarAnswer::Unreachable {
                detail: Some(detail.to_owned()),
            }),
            true,
        );
        let remote_rows = rows(&facts, Part::Remote);
        let connection = labelled(&remote_rows, "connection");
        assert_eq!(connection.verdict, Some(Verdict::Problem));
        assert_eq!(connection.value, "ssh could not connect to ada@mbp");
        let hint = connection.hint.as_ref().unwrap();
        assert!(
            hint.starts_with(&format!("ssh said \"{detail}\" ssh exits")),
            "{hint}"
        );
        assert!(hint.contains(CLIENT_FAILURE_CAUSES), "{hint}");
        assert!(hint.contains("known_hosts"), "{hint}");
        assert_eq!(connection.command.as_deref(), Some(CONNECT));
        let none = remote(Some(FarAnswer::Unreachable { detail: None }), true);
        let none = rows(&none, Part::Remote);
        assert!(
            !labelled(&none, "connection")
                .hint
                .as_ref()
                .unwrap()
                .contains("ssh said"),
            "{none:?}"
        );
    }

    /// One cause is one problem: a connection that failed leaves the
    /// editor a note pointing at the Remote section.
    #[test]
    fn a_failed_connection_is_one_problem_and_the_editor_a_note() {
        for answer in [
            FarAnswer::Unreachable { detail: None },
            FarAnswer::Silent,
            FarAnswer::Failed("could not be started: denied".to_owned()),
        ] {
            let facts = remote(Some(answer.clone()), true);
            let engine = rows(&facts, Part::Engine);
            let editor = labelled(&engine, "editor");
            assert_eq!(editor.verdict, Some(Verdict::Note), "{answer:?}");
            assert_eq!(editor.value, "nvim on ada@mbp not asked");
            assert!(
                editor
                    .hint
                    .as_ref()
                    .unwrap()
                    .contains("The Remote section says why"),
                "{editor:?}"
            );
            assert_eq!(
                editor.command.as_deref(),
                Some("view doctor --remote ada@mbp --ssh-port 2222 remote")
            );
            assert_eq!(problems(&facts), 1, "{answer:?}");
        }
    }

    /// A far command that ran and failed is the host answering: the
    /// connection is ok and the editor is the problem, with the line that
    /// shows what it says.
    #[test]
    fn an_editor_that_ran_and_failed_is_the_problem_and_the_connection_is_ok() {
        for (code, said) in [
            (126, "nvim on ada@mbp ran and exited with 126"),
            (1, "nvim on ada@mbp ran and exited with 1"),
            (139, "nvim on ada@mbp was ended by signal 11"),
        ] {
            let facts = remote(Some(FarAnswer::Exited(code)), true);
            let remote_rows = rows(&facts, Part::Remote);
            assert_eq!(
                labelled(&remote_rows, "connection").verdict,
                Some(Verdict::Ok)
            );
            let engine = rows(&facts, Part::Engine);
            let editor = labelled(&engine, "editor");
            assert_eq!(editor.verdict, Some(Verdict::Problem), "{code}");
            assert_eq!(editor.value, said);
            assert_eq!(editor.command.as_deref(), Some(EDITOR));
            hinted_as_the_report_hints(&engine);
            assert_eq!(problems(&facts), 1);
        }
    }

    #[test]
    fn an_answer_slower_than_a_plain_session_waits_is_a_warning() {
        let mut facts = remote(Some(FarAnswer::Version(pinned())), true);
        if let Some(far) = facts.remote.as_mut().and_then(|r| r.far.as_mut()) {
            far.took = Some(PLAIN_BOUND + std::time::Duration::from_secs(2));
        }
        let remote_rows = rows(&facts, Part::Remote);
        let connection = labelled(&remote_rows, "connection");
        assert_eq!(connection.verdict, Some(Verdict::Warn));
        assert_eq!(
            connection.value,
            format!(
                "ada@mbp answered after {} seconds",
                PLAIN_BOUND.as_secs() + 2
            )
        );
        let hint = connection.hint.as_ref().unwrap();
        assert!(
            hint.contains(&format!(
                "view --remote gives up after {} seconds",
                PLAIN_BOUND.as_secs()
            )),
            "{hint}"
        );
        assert_eq!(connection.command.as_deref(), Some(CONNECT));
    }

    #[test]
    fn a_host_that_never_answers_states_the_bound() {
        let facts = remote(Some(FarAnswer::Silent), true);
        let remote_rows = rows(&facts, Part::Remote);
        let connection = labelled(&remote_rows, "connection");
        assert_eq!(connection.verdict, Some(Verdict::Problem));
        assert_eq!(
            connection.value,
            format!(
                "no answer from ada@mbp within {} seconds",
                FAR_BOUND.as_secs()
            )
        );
        let hint = connection.hint.as_ref().unwrap();
        assert!(
            hint.contains(&format!(
                "view --remote gives up after {} seconds",
                PLAIN_BOUND.as_secs()
            )),
            "{hint}"
        );
        // a build that starts no detachable session names none
        let detachable = format!(
            "--detachable or --session after {} seconds",
            FAR_BOUND.as_secs()
        );
        assert_eq!(
            hint.contains(&detachable),
            FAR_BOUND > PLAIN_BOUND,
            "{hint}"
        );
        assert_eq!(connection.command.as_deref(), Some(CONNECT));
    }

    #[test]
    fn an_editor_that_names_no_version_or_a_failed_run_is_a_problem() {
        let facts = remote(Some(FarAnswer::NoVersion), true);
        let engine = rows(&facts, Part::Engine);
        let version = labelled(&engine, "version");
        assert_eq!(version.verdict, Some(Verdict::Problem));
        assert_eq!(version.command.as_deref(), Some(EDITOR));
        let facts = remote(
            Some(FarAnswer::Failed("could not be started: denied".to_owned())),
            true,
        );
        let remote_rows = rows(&facts, Part::Remote);
        let connection = labelled(&remote_rows, "connection");
        assert_eq!(connection.verdict, Some(Verdict::Problem));
        assert_eq!(connection.value, "ssh could not be started: denied");
        assert_eq!(connection.command.as_deref(), Some(CONNECT));
        hinted_as_the_report_hints(&remote_rows);
        hinted_as_the_report_hints(&engine);
    }

    #[test]
    fn a_report_for_another_machine_keeps_this_machines_sections_and_names_the_host() {
        let facts = remote(Some(FarAnswer::Version(pinned())), true);
        let report = report(&facts, None);
        let titles: Vec<&str> = report.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Config",
                "Engine",
                "Terminal",
                "Features",
                "AI",
                "Media",
                "Browser",
                "Remote",
                "Variables",
                "Try"
            ]
        );
        let printed = text(&report);
        assert_eq!(
            printed
                .matches("off in a remote session: the files are on ada@mbp")
                .count(),
            2,
            "{printed}"
        );
        assert!(
            printed.contains("view --clean --remote ada@mbp --ssh-port 2222"),
            "{printed}"
        );
        assert!(!printed.contains("your config without view"), "{printed}");
    }

    /// Every word of a printed command is one the shell reads back as
    /// written, the host and a `--nvim-bin` from the command line among
    /// them, and the Try lines keep that `--nvim-bin`.
    #[test]
    fn every_printed_command_quotes_the_host_and_keeps_a_named_editor() {
        let mut facts = remote(Some(FarAnswer::NoEditor), true);
        if let Some(far) = facts.remote.as_mut().and_then(|r| r.far.as_mut()) {
            far.host = "ada@[::1]".to_owned();
            far.editor = "/opt/my nvim".to_owned();
            far.chosen = Chosen::Named(Source::Flag);
        }
        let engine = rows(&facts, Part::Engine);
        assert_eq!(
            labelled(&engine, "editor").command.as_deref(),
            Some("view doctor --remote 'ada@[::1]' --ssh-port 2222 --nvim-bin /opt/homebrew/bin/nvim")
        );
        let printed = text(&report(&facts, None));
        for line in [
            "view --clean --remote 'ada@[::1]' --ssh-port 2222 --nvim-bin '/opt/my nvim'\n",
            "view --single-grid --remote 'ada@[::1]' --ssh-port 2222 --nvim-bin '/opt/my nvim'\n",
        ] {
            assert!(printed.contains(line), "{printed}");
        }
    }
}
