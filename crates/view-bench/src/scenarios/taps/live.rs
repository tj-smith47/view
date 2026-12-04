//! The live-tile rows: the input and output boundaries measured with a
//! video streaming into a tile beside the editor.
//!
//! A child module of [`super`] for the reason the AI rows are one: each row
//! is one of that module's samplers with a different preamble in front of
//! it, reached through `use super::*`.

use std::path::Path;
use std::time::Duration;

use super::*;
use crate::scenarios::live_tile;

/// The input row's boundary with a video playing in a tile: the same
/// preparation and the same `sample_input_path` as [`run_input_path`], so a
/// difference between the two rows is the tile and nothing else.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] for everything [`run_input_path`] does,
/// plus a tile that never showed a frame or stopped streaming partway.
pub fn run_live_tile_input(
    spec: &SpawnSpec,
    pipe: &TapPipe,
    protocol: &Protocol,
    settle_deadline: Duration,
    cwd: &Path,
) -> Result<TapsOutcome, BenchError> {
    live_row(
        spec,
        pipe,
        protocol,
        settle_deadline,
        cwd,
        sample_input_path,
    )
}

/// The output row's boundary under the same playing tile, for the same
/// reason as [`run_live_tile_input`].
///
/// # Errors
///
/// Returns [`BenchError::Desync`] for everything [`run_output_path`] does,
/// plus a tile that never showed a frame or stopped streaming partway.
pub fn run_live_tile_output(
    spec: &SpawnSpec,
    pipe: &TapPipe,
    protocol: &Protocol,
    settle_deadline: Duration,
    cwd: &Path,
) -> Result<TapsOutcome, BenchError> {
    live_row(
        spec,
        pipe,
        protocol,
        settle_deadline,
        cwd,
        sample_output_path,
    )
}

/// One live-tile row: prepare the session, open the tile, sample the
/// boundary `sample` measures, and confirm the picture is still changing
/// while the session is still up.
fn live_row(
    spec: &SpawnSpec,
    pipe: &TapPipe,
    protocol: &Protocol,
    settle_deadline: Duration,
    cwd: &Path,
    sample: fn(&mut BenchSession, &TapPipe, &Protocol) -> Result<TapsOutcome, BenchError>,
) -> Result<TapsOutcome, BenchError> {
    let mut session = prepare(spec, pipe, settle_deadline)?;
    let mut tile = live_tile::start(&mut session, cwd)?;
    // the tile's opening frames are not this row's subject
    let _ = pipe.drain();
    let outcome = sample(&mut session, pipe, protocol);
    let streaming = tile.still_streaming(&mut session);
    session.shutdown();
    let outcome = outcome?;
    streaming?;
    Ok(outcome)
}
