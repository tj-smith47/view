//! The Variables section: the environment variables view reads, with the
//! value of each one that carries no credential, and each `VIEW_` name set
//! that nothing reads.

use std::path::Path;

use super::super::facts::{Facts, Shows, State};
use super::super::{Part, Section, Verdict};
use super::{row, tilde};

/// What a set variable that view's own tests read says to do.
const INTERNAL_HINT: &str =
    "view sets this for a process it starts, or its own tests and benchmarks read it; unset it";

/// Every variable view reads when `every`, and otherwise the ones this
/// process carries that a person's setup gave view: a variable every login
/// carries is left out unless `named` says a problem row elsewhere names
/// it. A variable view's own tests read is listed only when it is set.
pub(super) fn section(facts: &Facts, every: bool, named: &dyn Fn(&str) -> bool) -> Section {
    let home = facts.home.as_deref();
    let separator = if cfg!(windows) { ";" } else { ":" };
    let mut rows = Vec::new();
    for variable in &facts.variables {
        if let State::Unread(nearest) = &variable.state {
            let hint = match nearest {
                Some(name) => format!("rename it to {name}, or unset it"),
                None => "unset it".to_owned(),
            };
            rows.push(row(Verdict::Warn, variable.name.clone(), "read by nothing").hinted(hint));
            continue;
        }
        let set = variable.state != State::Unset;
        let internal = variable.shows == Shows::Internal;
        let everyday = variable.everyday && !named(&variable.name);
        if !set && (internal || !every) || (!every && everyday) {
            continue;
        }
        let value = match &variable.state {
            State::Unset => "not set".to_owned(),
            State::Set => "set".to_owned(),
            // the home directory itself is what every `~` stands for
            State::Value(value) if variable.name == "HOME" => value.clone(),
            State::Value(value) => tilde(Path::new(value), home),
            State::Dirs(dirs) => dirs
                .iter()
                .map(|dir| tilde(Path::new(dir), home))
                .collect::<Vec<_>>()
                .join(match variable.shows {
                    // written back with the separator the reader split it on
                    Shows::TerminfoDirs => ":",
                    _ => separator,
                }),
            State::Unread(_) => continue,
        };
        rows.push(if internal {
            row(Verdict::Note, variable.name.clone(), value).hinted(INTERNAL_HINT)
        } else {
            row(Verdict::Ok, variable.name.clone(), value)
        });
    }
    let note = (!every).then(|| {
        if rows.is_empty() {
            "none of the variables your setup gives view is set: view doctor variables lists every \
             variable view reads"
                .to_owned()
        } else {
            "view doctor variables lists every variable view reads".to_owned()
        }
    });
    Section {
        title: Part::Variables.title().to_owned(),
        rows,
        note,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::super::super::facts::{Shows, State, VariableFacts};
    use super::super::super::Verdict;
    use super::super::tests::{labelled, sample, section};
    use super::super::{after_tilde, report, Part};

    fn variable(name: &str, shows: Shows, everyday: bool, state: State) -> VariableFacts {
        VariableFacts {
            name: name.to_owned(),
            shows,
            everyday,
            state,
        }
    }

    fn with_variables() -> super::Facts {
        let mut facts = sample();
        facts.variables = vec![
            variable(
                "HOME",
                Shows::Value,
                true,
                State::Value("/home/ada".to_owned()),
            ),
            variable(
                "PATH",
                Shows::Dirs,
                true,
                State::Dirs(vec!["/home/ada/bin".to_owned(), "/usr/bin".to_owned()]),
            ),
            variable("TERM", Shows::Value, true, State::Unset),
            variable(
                "XDG_CONFIG_HOME",
                Shows::Value,
                false,
                State::Value("/home/ada/.config".to_owned()),
            ),
            variable("VIEW_AI_AGENT", Shows::SetOnly, false, State::Set),
            variable("VIEW_BENCH_TAP_FD", Shows::Internal, false, State::Unset),
            variable("VIEW_REMOTE_ROOT", Shows::Internal, false, State::Set),
        ];
        facts
    }

    fn labels(rows: &[super::super::super::Row]) -> Vec<&str> {
        rows.iter().map(|row| row.label.as_str()).collect()
    }

    #[test]
    fn the_short_report_lists_the_set_variables_a_setup_gave_view() {
        let report = report(&with_variables(), None);
        let rows = section(&report, "Variables");
        assert_eq!(
            labels(rows),
            ["XDG_CONFIG_HOME", "VIEW_AI_AGENT", "VIEW_REMOTE_ROOT"]
        );
        assert_eq!(
            labelled(rows, "XDG_CONFIG_HOME").value,
            after_tilde(".config", cfg!(windows))
        );
        assert_eq!(labelled(rows, "VIEW_AI_AGENT").value, "set");
        let internal = labelled(rows, "VIEW_REMOTE_ROOT");
        assert_eq!(internal.verdict, Some(Verdict::Note));
        assert!(internal.hint.is_some());
    }

    #[test]
    fn an_everyday_variable_a_problem_row_names_joins_the_short_report() {
        let mut facts = with_variables();
        if let Some(agent) = facts.agent.as_mut() {
            agent.runtime.node = None;
        }
        let report = report(&facts, None);
        let rows = section(&report, "Variables");
        assert_eq!(
            labels(rows),
            [
                "PATH",
                "XDG_CONFIG_HOME",
                "VIEW_AI_AGENT",
                "VIEW_REMOTE_ROOT"
            ]
        );
    }

    #[test]
    fn the_terminfo_row_joins_its_folders_with_a_colon_on_every_platform() {
        let mut facts = with_variables();
        facts.variables.push(variable(
            "TERMINFO_DIRS",
            Shows::TerminfoDirs,
            false,
            State::Dirs(vec!["C".to_owned(), r"\a;D".to_owned(), r"\b".to_owned()]),
        ));
        let report = report(&facts, None);
        let rows = section(&report, "Variables");
        assert_eq!(labelled(rows, "TERMINFO_DIRS").value, r"C:\a;D:\b");
    }

    #[test]
    fn view_doctor_variables_lists_every_variable_but_the_internal_ones_unset() {
        let report = report(&with_variables(), Some(Part::Variables));
        assert_eq!(report.sections.len(), 1);
        let rows = section(&report, "Variables");
        assert_eq!(
            labels(rows),
            [
                "HOME",
                "PATH",
                "TERM",
                "XDG_CONFIG_HOME",
                "VIEW_AI_AGENT",
                "VIEW_REMOTE_ROOT"
            ]
        );
        assert_eq!(labelled(rows, "HOME").value, "/home/ada");
        let separator = if cfg!(windows) { ";" } else { ":" };
        assert_eq!(
            labelled(rows, "PATH").value,
            format!("{}{separator}/usr/bin", after_tilde("bin", cfg!(windows)))
        );
        assert_eq!(labelled(rows, "TERM").value, "not set");
        assert_eq!(report.sections[0].note, None);
    }

    /// A `VIEW_` name nothing reads is a warning in the short report and the
    /// long one, naming the real name nearest to it.
    #[test]
    fn a_view_variable_nothing_reads_is_a_warning_with_the_nearest_name() {
        let mut facts = with_variables();
        facts.variables.push(variable(
            "VIEW_KEYS_DESKTOP_FOCUS_LEFT",
            Shows::SetOnly,
            false,
            State::Unread(Some("VIEW_KEYS_DESKTOP_WINDOW_FOCUS_LEFT".to_owned())),
        ));
        facts.variables.push(variable(
            "VIEW_ZZZ",
            Shows::SetOnly,
            false,
            State::Unread(None),
        ));
        for part in [None, Some(Part::Variables)] {
            let report = report(&facts, part);
            let rows = section(&report, "Variables");
            let moved = labelled(rows, "VIEW_KEYS_DESKTOP_FOCUS_LEFT");
            assert_eq!(moved.verdict, Some(Verdict::Warn));
            assert_eq!(moved.value, "read by nothing");
            assert_eq!(
                moved.hint.as_deref(),
                Some("rename it to VIEW_KEYS_DESKTOP_WINDOW_FOCUS_LEFT, or unset it")
            );
            let unknown = labelled(rows, "VIEW_ZZZ");
            assert_eq!(unknown.verdict, Some(Verdict::Warn));
            assert_eq!(unknown.hint.as_deref(), Some("unset it"));
        }
    }

    #[test]
    fn no_variable_set_says_so_in_the_short_report() {
        let mut facts = sample();
        facts.variables = vec![variable("TERM", Shows::Value, true, State::Unset)];
        let report = report(&facts, None);
        let variables = report
            .sections
            .iter()
            .find(|section| section.title == "Variables")
            .unwrap();
        assert!(variables.rows.is_empty());
        assert!(
            variables
                .note
                .as_deref()
                .unwrap()
                .starts_with("none of the variables"),
            "{variables:?}"
        );
    }
}
