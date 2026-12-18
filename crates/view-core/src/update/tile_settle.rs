//! Paint held while a tile that draws pictures or frames settles in nvim.
//!
//! nvim draws a frame view has no use for on each side of such a tile. An
//! edit of a picture or a video shows the window with the edited buffer,
//! empty since view takes the file, until a callback nvim queued puts the
//! window's own buffer back. A tile view closes leaves its window standing
//! bare until nvim has run the close, and then the code beside it at its
//! old width until nvim answers the resize view asks for. Paint waits out
//! both, so the frame after `:e` is the tile and the frame after a close is
//! the editor laid out without it.
//!
//! One hold stands at a time, ended by nvim's own redraw and at
//! [`TILE_SETTLE_BOUND`] from its start at the latest, so an open or a
//! close nvim never answers paints what nvim shows. Nothing paints while it
//! stands. The engine-wedge banner and an error message end it.

use std::time::Duration;

use crate::events::WinHandle;
use crate::grid::registry::GridId;
use crate::model::Model;
use crate::msg::{Effect, RpcCall};
use crate::native::geometry::NativeSurface;

/// The longest paint waits for nvim to settle a tile.
pub(crate) const TILE_SETTLE_BOUND: Duration = Duration::from_millis(250);

impl Model {
    /// Whether paint waits for nvim to settle a tile: a close view asked
    /// for that nvim has not run, the resize it leads to, or an edit nvim
    /// handed over whose window has not yet shown its own buffer again.
    #[must_use]
    pub fn holds_tile_paint(&self) -> bool {
        let settle = &self.engine.grids().settle;
        !settle.closing.is_empty() || !settle.resizing.is_empty() || settle.handed_over.is_some()
    }
}

/// Holds paint from an edit nvim handed over until the window it was made
/// in shows its own buffer again and a tile it opened in a window of its
/// own is placed.
pub(super) fn hold_handed_over(model: &mut Model) -> Vec<Effect> {
    let effects = arm(model);
    model.engine.grids_mut().settle.handed_over = Some(false);
    effects
}

/// Notes nvim's word that the window an edit was handed over from shows its
/// own buffer again. The redraw that shows it comes next.
pub(super) fn open_settled(model: &mut Model) -> Vec<Effect> {
    if let Some(settled) = model.engine.grids_mut().settle.handed_over.as_mut() {
        *settled = true;
    }
    Vec::new()
}

/// Notes that view asked nvim to close `win`, the window of a tile that
/// draws pictures or frames. The hold starts at the end of the message.
pub(super) fn note_close(model: &mut Model, win: WinHandle) {
    model.engine.grids_mut().settle.asked.push(win);
}

/// Notes nvim's word that it ran the close of `win`, whatever it did. The
/// flush after it ends that close's part of the hold.
pub(super) fn close_ran(model: &mut Model, win: WinHandle) -> Vec<Effect> {
    for (closing, ran) in &mut model.engine.grids_mut().settle.closing {
        if *closing == win {
            *ran = true;
        }
    }
    Vec::new()
}

/// Notes a flush, read at the end of the message it came in.
pub(super) fn note_flush(model: &mut Model) {
    model.engine.grids_mut().settle.flushed = true;
}

/// Notes the size nvim announced for `grid`.
pub(super) fn note_grid_resize(model: &mut Model, grid: GridId) {
    model
        .engine
        .grids_mut()
        .settle
        .resizing
        .retain(|resizing| *resizing != grid);
}

/// Folds the message just applied, and the `effects` it owes, into the
/// hold: starts it for the closes asked of windows still on screen, holds
/// it for the grids a standing close leads view to resize, ends what a
/// flush settled, and ends it outright under the engine-wedge banner or an
/// error message.
pub(super) fn note_update(model: &mut Model, effects: &mut Vec<Effect>) {
    let asked: Vec<WinHandle> = std::mem::take(&mut model.engine.grids_mut().settle.asked)
        .into_iter()
        .filter(|win| model.engine.grids().window_slot(*win).is_some())
        .collect();
    if !asked.is_empty() {
        effects.extend(arm(model));
        let settle = &mut model.engine.grids_mut().settle;
        settle
            .closing
            .extend(asked.into_iter().map(|win| (win, false)));
    }
    note_resizes(model, effects);
    if std::mem::take(&mut model.engine.grids_mut().settle.flushed) {
        let placed = tiles_placed(model);
        let grids = model.engine.grids_mut();
        let standing: Vec<(WinHandle, bool)> = grids
            .settle
            .closing
            .iter()
            .copied()
            .filter(|(win, ran)| !ran && grids.window_slot(*win).is_some())
            .collect();
        grids.settle.closing = standing;
        if grids.settle.handed_over == Some(true) && placed {
            grids.settle.handed_over = None;
        }
    }
    if model.holds_tile_paint() && (model.supervision.wedge().is_some() || errored(model)) {
        release(model);
    }
}

/// Paints again once the bound carrying `generation` has passed with the
/// hold it bounds still standing.
pub(super) fn expired(model: &mut Model, generation: u64) -> Vec<Effect> {
    if model.engine.grids().settle.generation == generation && model.holds_tile_paint() {
        release(model);
    }
    Vec::new()
}

/// Holds the hold for each grid among `effects` asked for a size it does
/// not have while a close stands: the code beside a closed tile is drawn at
/// its new width only once nvim answers.
fn note_resizes(model: &mut Model, effects: &[Effect]) {
    if model.engine.grids().settle.closing.is_empty() {
        return;
    }
    let grids = model.engine.grids_mut();
    for effect in effects {
        let Effect::Rpc(RpcCall::TryResizeGrid {
            grid,
            width,
            height,
        }) = effect
        else {
            continue;
        };
        let differs = grids
            .grid(*grid)
            .is_some_and(|held| *width > 0 && *height > 0 && held.size() != (*width, *height));
        if differs && !grids.settle.resizing.contains(grid) {
            grids.settle.resizing.push(*grid);
        }
    }
}

/// Whether an error message came in under the hold.
fn errored(model: &Model) -> bool {
    model
        .engine
        .messages
        .error_since(model.engine.grids().settle.messages_from)
}

/// Ends the hold and owes a frame.
fn release(model: &mut Model) {
    let settle = &mut model.engine.grids_mut().settle;
    settle.closing.clear();
    settle.resizing.clear();
    settle.handed_over = None;
    model.dirty = true;
}

/// Whether every tile open in a window of its own has that window placed.
fn tiles_placed(model: &Model) -> bool {
    [
        (NativeSurface::Image, super::image::viewer(model).is_some()),
        (NativeSurface::Media, super::media::media(model).is_some()),
    ]
    .into_iter()
    .all(|(surface, open)| {
        !open
            || !model.surfaces.windowed(surface)
            || (model.engine.grids().native_window(surface).is_some()
                && !model.surfaces.pending_open(surface))
    })
}

/// Starts the bound, unless a hold already stands: its bound runs from the
/// first hold's start.
fn arm(model: &mut Model) -> Vec<Effect> {
    if model.holds_tile_paint() {
        return Vec::new();
    }
    let from = model.engine.messages.next_number();
    let settle = &mut model.engine.grids_mut().settle;
    settle.generation = settle.generation.wrapping_add(1);
    settle.messages_from = from;
    vec![Effect::ScheduleTileSettle {
        after: TILE_SETTLE_BOUND,
        generation: settle.generation,
    }]
}

#[cfg(test)]
pub(crate) mod tests;
