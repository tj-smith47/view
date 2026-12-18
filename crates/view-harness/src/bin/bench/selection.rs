//! The cells a run measures, chosen and checked before anything is
//! measured, and the line that says which class the run is under.

use anyhow::{bail, Context as _, Result};
use clap::parser::ValueSource;
use view_harness::baselines::CellId;

use super::{
    class_block, require_named_bins_reach_their_rows, skip_announcements, Cli, DIAGNOSTIC_MATRIX,
    MATRIX,
};

/// The cells `cli` selects, and the cells `--all` skips because
/// `platform_block` says this host cannot run their scenario.
///
/// # Errors
///
/// Refuses what cannot run as given: a cell no matrix names, a record, gate
/// or campaign of a diagnostic cell, a named cell this host or this class
/// cannot run, and a named binary no selected row reads.
pub(super) fn select_cells(
    cli: &Cli,
    platform_block: impl Fn(&str) -> Option<&'static str>,
    under_gha: bool,
) -> Result<(Vec<CellId>, Vec<CellId>)> {
    let mut skipped: Vec<CellId> = Vec::new();
    let cells: Vec<CellId> = if cli.all {
        let mut selected = Vec::new();
        for &(scenario, fixture) in MATRIX {
            let blocked = platform_block(scenario)
                .map(ToOwned::to_owned)
                .or_else(|| class_block(scenario, &cli.class));
            if let Some(reason) = blocked {
                for line in skip_announcements(scenario, fixture, &reason, under_gha) {
                    println!("{line}");
                }
                skipped.push(CellId::new(scenario, fixture));
            } else {
                selected.push(CellId::new(scenario, fixture));
            }
        }
        selected
    } else {
        let scenario = cli
            .scenario
            .clone()
            .context("--scenario is required unless --all is given")?;
        let fixture = cli
            .fixture
            .clone()
            .context("--fixture is required unless --all is given")?;
        let cell_named = |cells: &[(&str, &str)]| {
            cells
                .iter()
                .any(|(s, f)| *s == scenario.as_str() && *f == fixture.as_str())
        };
        if !cell_named(MATRIX) && !cell_named(DIAGNOSTIC_MATRIX) {
            bail!(
                "no matrix cell {scenario}/{fixture}; cells: {}",
                MATRIX
                    .iter()
                    .chain(DIAGNOSTIC_MATRIX)
                    .map(|(s, f)| format!("{s}/{f}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if cell_named(DIAGNOSTIC_MATRIX) && (cli.record || cli.gate || cli.campaign.is_some()) {
            bail!(
                "{scenario}/{fixture} is a report-only diagnostic cell: it decomposes another \
                 row and holds no bar of its own, so it can be neither recorded nor gated, \
                 and a campaign over it would propose a seat for a bar that does not exist"
            );
        }
        if let Some(reason) = platform_block(&scenario) {
            bail!("{scenario}/{fixture} cannot run on this platform: {reason}");
        }
        // named by hand rather than by --all, so this is a refusal rather
        // than a skip: a run that asked for one cell and silently measured
        // nothing reports success having done no work
        if cli.record || cli.gate || cli.campaign.is_some() {
            if let Some(reason) = class_block(&scenario, &cli.class) {
                bail!("{scenario}/{fixture} cannot be recorded or gated on this class: {reason}");
            }
        }
        vec![CellId { scenario, fixture }]
    };

    // a binary the selected rows would never have read is a run whose
    // numbers describe a different build
    require_named_bins_reach_their_rows(cli, &cells)?;
    Ok((cells, skipped))
}

/// The line every measuring run prints and a record repeats: the class and
/// where it came from, `source` being where clap found the value and `env`
/// what the `CLASS` environment variable holds.
pub(super) fn class_line(class: &str, source: Option<ValueSource>, env: Option<&str>) -> String {
    if source == Some(ValueSource::EnvVariable) {
        return format!("class {class} (from CLASS)");
    }
    match env.filter(|env| !env.is_empty() && *env != class) {
        Some(env) => format!("class {class} (from --class, which overrode CLASS={env})"),
        None => format!("class {class} (from --class)"),
    }
}
