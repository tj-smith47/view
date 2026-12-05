//! The report `view doctor` prints, read row by row, and what an install
//! run requires of it.

use std::path::Path;

/// One row of a doctor report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorRow {
    /// The title of the section the row sits in.
    pub section: String,
    /// `ok`, `note`, `warn` or `PROBLEM`.
    pub verdict: String,
    pub label: String,
    pub value: String,
    /// The columns after the value: where it came from, and whether it was
    /// seen or predicted.
    pub rest: Vec<String>,
}

const VERDICTS: [&str; 4] = ["ok", "note", "warn", "PROBLEM"];

/// The rows of a doctor report, each with the section it sits in. A row is
/// a line indented two spaces that opens with a verdict word, its columns
/// apart by two spaces or more; a section is a line with no indent.
#[must_use]
pub fn doctor_rows(report: &str) -> Vec<DoctorRow> {
    let mut section = String::new();
    let mut rows = Vec::new();
    for line in report.lines() {
        if !line.starts_with(' ') {
            section = line.trim().to_owned();
            continue;
        }
        let Some(body) = line.strip_prefix("  ") else {
            continue;
        };
        let columns: Vec<&str> = body
            .split("  ")
            .map(str::trim)
            .filter(|column| !column.is_empty())
            .collect();
        let [verdict, label, rest @ ..] = columns.as_slice() else {
            continue;
        };
        if !VERDICTS.contains(verdict) || body.starts_with(' ') {
            continue;
        }
        rows.push(DoctorRow {
            section: section.clone(),
            verdict: (*verdict).to_owned(),
            label: (*label).to_owned(),
            value: rest
                .first()
                .map_or_else(String::new, |value| (*value).to_owned()),
            rest: rest
                .iter()
                .skip(1)
                .map(|column| (*column).to_owned())
                .collect(),
        });
    }
    rows
}

fn find_row<'a>(rows: &'a [DoctorRow], section: &str, label: &str) -> Option<&'a DoctorRow> {
    rows.iter()
        .find(|row| row.section == section && row.label == label)
}

fn same_file(shown: &str, expected: &Path) -> bool {
    let shown = Path::new(shown);
    shown == expected
        || matches!(
            (shown.canonicalize(), expected.canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
}

/// Holds the Engine section's editor row to the bundled editor, read from
/// the bundle.
fn check_editor(rows: &[DoctorRow], engine: &Path) -> Result<(), String> {
    let editor = find_row(rows, "Engine", "editor")
        .ok_or_else(|| "the report has no editor row in its Engine section".to_owned())?;
    if editor.verdict == "PROBLEM"
        || !same_file(&editor.value, engine)
        || !editor.rest.iter().any(|column| column == "bundled")
    {
        return Err(format!(
            "the Engine section's editor row reads {:?} ({}), where the bundled editor is {}",
            editor.value,
            editor.rest.join(", "),
            engine.display()
        ));
    }
    Ok(())
}

/// Reads the report `view doctor` printed and exited `code` with: the
/// editor is the bundled one at the pin, the adapter is the bundled one
/// when the bundle carries it, and no row the bundle answers for is a
/// problem. Problems the host answers for (a missing player, no node) are
/// named on the line and pass.
///
/// # Errors
///
/// What the report says that a working bundle does not.
pub fn check_doctor(
    report: &str,
    code: i32,
    engine: &Path,
    pin: &str,
    adapter_staged: bool,
) -> Result<String, String> {
    let rows = doctor_rows(report);
    check_editor(&rows, engine)?;
    let version = find_row(&rows, "Engine", "version")
        .ok_or_else(|| "the report has no version row in its Engine section".to_owned())?;
    if !version
        .value
        .starts_with(&format!("{pin}, the version this release is tested with"))
    {
        return Err(format!(
            "the Engine section's version row reads {:?}, where the pin is {pin}",
            version.value
        ));
    }
    let adapter = if adapter_staged {
        let row = find_row(&rows, "AI", "adapter")
            .ok_or_else(|| "the report has no adapter row in its AI section".to_owned())?;
        if !row.value.contains("bundled with this install") {
            return Err(format!(
                "the bundle carries an adapter and the AI section's adapter row reads {:?}",
                row.value
            ));
        }
        "bundled with this install"
    } else {
        "none staged"
    };
    let bundles_own = |row: &&DoctorRow| {
        matches!(row.section.as_str(), "Config" | "Engine")
            || (row.section == "AI" && row.label == "adapter")
    };
    let problems: Vec<String> = rows
        .iter()
        .filter(|row| row.verdict == "PROBLEM")
        .filter(bundles_own)
        .map(|row| format!("{}: {} ({})", row.section, row.label, row.value))
        .collect();
    if !problems.is_empty() {
        return Err(format!(
            "a problem in a row the bundle answers for: {}",
            problems.join("; ")
        ));
    }
    let summary = report
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    Ok(format!(
        "doctor: exit {code}; editor {}, bundled, at {pin}; adapter {adapter}; the report \
         ends {summary:?}, and no problem it names is the bundle's own",
        engine.display()
    ))
}

/// Reads `view doctor engine` run with `decoy` first on `PATH`: the doctor
/// saw the decoy and the editor stays the bundled one.
///
/// # Errors
///
/// A report whose editor is the decoy, or one that never saw it.
pub fn check_decoy(report: &str, engine: &Path, decoy: &Path) -> Result<String, String> {
    let rows = doctor_rows(report);
    check_editor(&rows, engine)?;
    let seen = find_row(&rows, "Engine", "nvim on PATH").is_some_and(|row| {
        row.value
            .strip_suffix(", not used")
            .is_some_and(|shown| same_file(shown, decoy))
    });
    if !seen {
        return Err(format!(
            "the report names no decoy at {} on PATH, so nothing outranked it",
            decoy.display()
        ));
    }
    Ok(format!(
        "decoy: an nvim at {} first on PATH is seen and not used; the editor stays {}",
        decoy.display(),
        engine.display()
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    const PIN: &str = "v0.12.4";
    const BUNDLED: &str = "/i/view-v0.1.0-x86_64-unknown-linux-gnu/libexec/view/nvim";

    /// `view doctor` on a bundle staged with the pinned engine and the
    /// adapter, run with a home and a PATH holding nothing else.
    const WORKING: &str = "view 0.0.1 doctor

Config
  ok       file                   ~/.config/view/view.toml (not there)
  ok       keys.desktop_modifier  alt (no kitty keyboard protocol)  default  predicted

Engine
  ok       editor   /i/view-v0.1.0-x86_64-unknown-linux-gnu/libexec/view/nvim  bundled
  ok       version  v0.12.4, the version this release is tested with
  ok       profile  nvim (NVIM_APPNAME is unset)

AI
  ok       agent     claude-code  default
  note     adapter   claude-agent-acp 0.81.2, bundled with this install
           view installs its packages with npm the first time the agent panel
  PROBLEM  node      not found
  ok       protocol  view speaks ACP version 1

Browser
  warn     browser  will not be started  default

1 warning (Browser: browser), 1 problem (AI: node)
";

    /// The same bundle with `libexec/view/nvim` removed.
    const NO_ENGINE: &str = "view 0.0.1 doctor

Engine
  PROBLEM  editor   nvim not found  PATH
           no editor ships beside view and there is no nvim on PATH. Install
           Neovim v0.12.4 and put it on PATH, or name an editor with --nvim-bin
  ok       profile  nvim (NVIM_APPNAME is unset)
  ok       layout   multigrid       default  predicted

0 warnings, 1 problem (Engine: editor)
";

    /// `view doctor engine` with the decoy first on PATH and the bundled
    /// editor removed.
    const DECOY_RUNS: &str = "view 0.0.1 doctor

Engine
  ok       editor   /s/decoy/nvim  PATH
  ok       version  v0.12.4, the version this release is tested with

0 warnings, 0 problems
";

    /// `view doctor engine` with the decoy first on PATH and the bundled
    /// editor in place.
    const DECOY_OUTRANKED: &str = "view 0.0.1 doctor

Engine
  ok       editor        /i/view-v0.1.0-x86_64-unknown-linux-gnu/libexec/view/nvim  bundled
  ok       version       v0.12.4, the version this release is tested with
  note     nvim on PATH  /s/decoy/nvim, not used
             view --nvim-bin /s/decoy/nvim

0 warnings, 0 problems
";

    #[test]
    fn a_doctor_row_carries_its_section_and_columns() {
        let rows = doctor_rows(WORKING);
        let editor = find_row(&rows, "Engine", "editor").expect("the editor row");
        assert_eq!(editor.verdict, "ok");
        assert_eq!(editor.value, BUNDLED);
        assert_eq!(editor.rest, ["bundled"]);
        let node = find_row(&rows, "AI", "node").expect("the node row");
        assert_eq!(node.verdict, "PROBLEM");
        assert!(find_row(&rows, "Engine", "node").is_none());
    }

    #[test]
    fn a_working_bundle_passes_the_doctor_step_with_the_hosts_own_problems_named() {
        let line = check_doctor(WORKING, 1, Path::new(BUNDLED), PIN, true).unwrap();
        assert!(line.starts_with("doctor: exit 1"), "{line}");
        assert!(line.contains(BUNDLED), "{line}");
        assert!(line.contains("bundled with this install"), "{line}");
        assert!(line.contains("AI: node"), "{line}");
    }

    #[test]
    fn a_bundle_without_its_engine_fails_at_the_doctor_step_by_name() {
        let err = check_doctor(NO_ENGINE, 1, Path::new(BUNDLED), PIN, false).unwrap_err();
        assert!(err.contains("editor"), "{err}");
        assert!(err.contains("nvim not found"), "{err}");
        assert!(err.contains(BUNDLED), "{err}");
    }

    #[test]
    fn an_editor_at_another_version_fails_the_doctor_step() {
        let report = WORKING.replace("v0.12.4, the version", "v0.11.0, the version");
        let err = check_doctor(&report, 1, Path::new(BUNDLED), PIN, true).unwrap_err();
        assert!(err.contains("v0.11.0"), "{err}");
    }

    #[test]
    fn an_adapter_the_bundle_carries_and_does_not_use_fails_the_doctor_step() {
        let report = WORKING.replace("bundled with this install", "fetched on first use");
        let err = check_doctor(&report, 1, Path::new(BUNDLED), PIN, true).unwrap_err();
        assert!(err.contains("fetched on first use"), "{err}");
        assert!(check_doctor(&report, 1, Path::new(BUNDLED), PIN, false).is_ok());
    }

    #[test]
    fn a_decoy_nvim_ahead_on_path_is_not_the_engine_the_bundle_runs() {
        let decoy = Path::new("/s/decoy/nvim");
        let line = check_decoy(DECOY_OUTRANKED, Path::new(BUNDLED), decoy).unwrap();
        assert!(line.starts_with("decoy: "), "{line}");
        assert!(line.contains("/s/decoy/nvim"), "{line}");
        let err = check_decoy(DECOY_RUNS, Path::new(BUNDLED), decoy).unwrap_err();
        assert!(err.contains("/s/decoy/nvim"), "{err}");
        let unseen = DECOY_OUTRANKED.replace("nvim on PATH", "something else");
        let err = check_decoy(&unseen, Path::new(BUNDLED), decoy).unwrap_err();
        assert!(err.contains("decoy"), "{err}");
    }
}
