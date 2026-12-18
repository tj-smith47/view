//! The report `view doctor` prints: sections of rows, each saying what was
//! found, how it stands and, where something is wrong, the line that fixes
//! it.

mod cli;
pub(crate) mod facts;
pub(crate) mod render;
pub(crate) mod rows;

#[cfg(test)]
pub(crate) use cli::{parse, part};
pub(crate) use cli::{print_caps, report_on, take_word};

/// A section the report can be narrowed to with one word after `doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// The config file and every key.
    Config,
    /// The editor view runs.
    Engine,
    /// What the terminal can do.
    Terminal,
    /// The native features and what they take over.
    Features,
    /// The agent, the runtime it needs and the protocol view speaks.
    Ai,
    /// The media player and the sound outputs it tries.
    Media,
    /// The browser the browser tile drives.
    Browser,
    /// The ssh client, and the machine `--remote` names.
    Remote,
    /// The environment variables view reads.
    Variables,
}

impl Part {
    /// Every section, in the order the report prints them.
    pub(crate) const ALL: [Self; 9] = [
        Self::Config,
        Self::Engine,
        Self::Terminal,
        Self::Features,
        Self::Ai,
        Self::Media,
        Self::Browser,
        Self::Remote,
        Self::Variables,
    ];

    /// The word that names the section.
    pub(crate) const fn word(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Engine => "engine",
            Self::Terminal => "terminal",
            Self::Features => "features",
            Self::Ai => "ai",
            Self::Media => "media",
            Self::Browser => "browser",
            Self::Remote => "remote",
            Self::Variables => "variables",
        }
    }

    /// The section's title in the report.
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Config => "Config",
            Self::Engine => "Engine",
            Self::Terminal => "Terminal",
            Self::Features => "Features",
            Self::Ai => "AI",
            Self::Media => "Media",
            Self::Browser => "Browser",
            Self::Remote => "Remote",
            Self::Variables => "Variables",
        }
    }
}

/// How a row stands, from fine to broken. The order is the severity, so the
/// worst row of a report is its maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Verdict {
    /// As it should be.
    Ok,
    /// Worth knowing, and nothing to fix.
    Note,
    /// Works, and something is likely to go wrong.
    Warn,
    /// Something view needs is missing or broken.
    Problem,
}

/// Whether a row reports what was asked of the machine or what a session
/// would decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Read from the machine or the running session.
    Observed,
    /// Worked out from the config and the machine, for a session that has
    /// not started.
    Predicted,
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    /// What the row is about.
    pub(crate) label: String,
    /// What was found.
    pub(crate) value: String,
    /// Where the value came from, such as the config layer that set it.
    pub(crate) source: Option<String>,
    /// The line that fixes or explains the row, printed under it.
    pub(crate) hint: Option<String>,
    /// A command to paste, printed whole on a line of its own under the
    /// hint.
    pub(crate) command: Option<String>,
    /// How the row stands, or `None` for a suggestion that carries no
    /// verdict.
    pub(crate) verdict: Option<Verdict>,
    /// Whether the value was seen or predicted.
    pub(crate) seen: Seen,
}

/// A titled group of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Section {
    /// The section's title.
    pub(crate) title: String,
    /// Its rows, in the order they print.
    pub(crate) rows: Vec<Row>,
    /// A line about the section as a whole, printed under its last row.
    pub(crate) note: Option<String>,
}

/// Everything a doctor run found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    /// The first line of the report.
    pub(crate) title: String,
    /// The sections, in the order they print.
    pub(crate) sections: Vec<Section>,
}

impl Report {
    /// Every row of every section, in print order.
    pub(crate) fn rows(&self) -> impl Iterator<Item = &Row> {
        self.sections.iter().flat_map(|section| &section.rows)
    }

    /// The most severe verdict any row carries, or `None` when no row
    /// carries one.
    #[must_use]
    pub(crate) fn worst(&self) -> Option<Verdict> {
        self.rows().filter_map(|row| row.verdict).max()
    }
}

/// The status a doctor run exits with: `1` when any row is a problem, and
/// `0` otherwise, a warning included.
#[must_use]
pub(crate) fn exit_code(report: &Report) -> i32 {
    i32::from(report.worst() == Some(Verdict::Problem))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn row(verdict: Option<Verdict>) -> Row {
        Row {
            label: "label".to_owned(),
            value: "value".to_owned(),
            source: None,
            hint: None,
            command: None,
            verdict,
            seen: Seen::Observed,
        }
    }

    fn report(verdicts: &[Option<Verdict>]) -> Report {
        Report {
            title: "view doctor".to_owned(),
            sections: vec![Section {
                title: "Config".to_owned(),
                rows: verdicts.iter().copied().map(row).collect(),
                note: None,
            }],
        }
    }

    #[test]
    fn the_doctor_page_names_every_section() {
        let page = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/doctor.md"),
        )
        .unwrap();
        for part in Part::ALL {
            assert!(
                page.contains(&format!("| `{}` |", part.word())),
                "{part:?} is missing from the section table"
            );
            assert!(
                page.contains(&format!("\n## {}\n", part.title())),
                "{part:?} has no heading"
            );
        }
    }

    #[test]
    fn the_editor_command_answers_every_section_the_shell_command_takes() {
        assert_eq!(
            view_core::native::mappings::DOCTOR_SECTIONS,
            Part::ALL.map(Part::word)
        );
    }

    #[test]
    fn the_exit_status_is_one_only_when_a_row_is_a_problem() {
        assert_eq!(exit_code(&report(&[])), 0);
        assert_eq!(exit_code(&report(&[None])), 0);
        assert_eq!(exit_code(&report(&[Some(Verdict::Ok)])), 0);
        assert_eq!(exit_code(&report(&[Some(Verdict::Note)])), 0);
        assert_eq!(
            exit_code(&report(&[Some(Verdict::Ok), Some(Verdict::Warn), None])),
            0
        );
        assert_eq!(
            exit_code(&report(&[Some(Verdict::Problem), Some(Verdict::Ok)])),
            1
        );
        assert_eq!(
            report(&[Some(Verdict::Warn), Some(Verdict::Note)]).worst(),
            Some(Verdict::Warn)
        );
        assert_eq!(report(&[None]).worst(), None);
    }
}
