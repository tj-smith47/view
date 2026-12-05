//! The report `view doctor` prints: sections of rows, each saying what was
//! found, how it stands and, where something is wrong, the line that fixes
//! it.

pub(crate) mod render;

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

    /// How many rows carry `verdict`.
    #[must_use]
    pub(crate) fn count(&self, verdict: Verdict) -> usize {
        self.rows()
            .filter(|row| row.verdict == Some(verdict))
            .count()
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
    use super::*;

    fn row(verdict: Option<Verdict>) -> Row {
        Row {
            label: "label".to_owned(),
            value: "value".to_owned(),
            source: None,
            hint: None,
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
