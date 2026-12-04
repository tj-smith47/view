//! The media tile: opening it on an open's audio, the keys it answers, and
//! what the player says back.

use std::path::PathBuf;

use crate::model::{fit_pixels, LiveFrame, Model, OverlayKind, MAX_LIVE_PIXELS};
use crate::msg::{Effect, LoanOutcome, MediaCall, MediaCommand, RpcCall};
use crate::native::geometry::{NativeSurface, OverlayBox};
use crate::native::keys::canonical;
use crate::native::media_view::{MediaStatus, MediaViewState};
use crate::native::open::MediaMode;
use crate::native::submit_hold::Sequence;

/// What one media key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaAction {
    /// Hands the player a command.
    Command(MediaCommand),
    /// Stops playback and closes the tile.
    Close,
    /// Goes back to the previous window from a tile in a window of its own,
    /// and closes a floating one.
    Leave,
}

/// Every key the media tile answers, what it does, and how it reads in
/// `docs/keymaps.md`. [`media_key`] dispatches from it, matching each key
/// in every spelling nvim reads as that key (the space is `<Space>`, the
/// `<` is `<lt>`). The keys are mpv's own defaults, apart from `n` and `p`,
/// which step the list as the picture viewer's do, and `<Esc>`, which
/// leaves the tile as it leaves view's other surfaces.
pub(crate) const MEDIA_KEYS: &[(&str, MediaAction, &str)] = &[
    (
        " ",
        MediaAction::Command(MediaCommand::TogglePause),
        "pause, or play",
    ),
    (
        "<Left>",
        MediaAction::Command(MediaCommand::Seek { seconds: -5 }),
        "back 5 seconds",
    ),
    (
        "<Right>",
        MediaAction::Command(MediaCommand::Seek { seconds: 5 }),
        "forward 5 seconds",
    ),
    (
        "<Up>",
        MediaAction::Command(MediaCommand::Seek { seconds: 60 }),
        "forward a minute",
    ),
    (
        "<Down>",
        MediaAction::Command(MediaCommand::Seek { seconds: -60 }),
        "back a minute",
    ),
    (
        "9",
        MediaAction::Command(MediaCommand::Volume { percent: -2 }),
        "turn the volume down",
    ),
    (
        "0",
        MediaAction::Command(MediaCommand::Volume { percent: 2 }),
        "turn the volume up",
    ),
    (
        "m",
        MediaAction::Command(MediaCommand::ToggleMute),
        "mute, or unmute",
    ),
    (
        "n",
        MediaAction::Command(MediaCommand::Step { delta: 1 }),
        "play the next file",
    ),
    (
        ">",
        MediaAction::Command(MediaCommand::Step { delta: 1 }),
        "play the next file",
    ),
    (
        "p",
        MediaAction::Command(MediaCommand::Step { delta: -1 }),
        "play the previous file",
    ),
    (
        "<",
        MediaAction::Command(MediaCommand::Step { delta: -1 }),
        "play the previous file",
    ),
    ("q", MediaAction::Close, "stop and close the player"),
    (
        "<Esc>",
        MediaAction::Leave,
        "stop and close the player, or in a window of its own go back to the window you came from",
    ),
];

/// The most pixels a frame carries where the terminal reads it from a file
/// on this machine: 1280 by 720 worth, which bounds the bytes written per
/// frame on a large tile.
const FILE_MAX_PIXELS: u64 = 1280 * 720;

/// The frame rate a run is held to where the terminal reads each frame from
/// a file on this machine.
const FILE_FPS: u32 = 30;

/// The frame rate a run is held to where each frame is written inline or
/// drawn in half blocks, which the loop thread writes itself.
const INLINE_FPS: u32 = 12;

/// Opens the tile on `paths`, replacing one already open and stopping its
/// run, and starts a run playing them. In a window of its own the window
/// opens, or is entered when it stands already.
pub(super) fn open_media(model: &mut Model, paths: Vec<PathBuf>) -> Vec<Effect> {
    let Some(state) = MediaViewState::open(paths) else {
        return Vec::new();
    };
    let mut effects: Vec<Effect> = model
        .close_media_tile()
        .map(|old| stop(&old))
        .into_iter()
        .collect();
    if let Some(tree) = model.tree_mut() {
        tree.close_hover();
    }
    let generation = state.generation();
    let paths = state.paths().to_vec();
    let geometry = tile_box(model);
    let prompt_is_topmost = matches!(
        model.overlays().last().map(|overlay| &overlay.kind),
        Some(OverlayKind::Prompt(_))
    );
    if prompt_is_topmost {
        model.insert_overlay_beneath_top(geometry, OverlayKind::Media(state));
    } else {
        model.push_overlay(geometry, OverlayKind::Media(state));
    }
    let px = tile_px(model);
    if let Some(state) = media_mut(model) {
        let _ = state.note_px(px);
    }
    effects.push(Effect::Media(MediaCall::Start {
        generation,
        paths,
        px,
        fps: frame_cap(model),
    }));
    model.dirty = true;
    if model.surfaces.windowed(NativeSurface::Media) {
        effects.push(Effect::Rpc(super::surfaces::open_native_window(
            model,
            NativeSurface::Media,
            true,
        )));
    }
    effects
}

/// The pixels a run draws its frames at: the cells the tile's picture
/// stands in, at the pixels a cell of its terminal shows, held to what the
/// medium carries. `(0, 0)` while the tile is not on screen, which the run
/// answers by drawing nothing.
fn tile_px(model: &Model) -> (u32, u32) {
    live_px(model, NativeSurface::Media, |kind| {
        matches!(kind, OverlayKind::Media(_))
    })
}

/// The pixels a live picture in `surface`'s tile is drawn at, the tile's
/// overlay being the one `is_tile` picks: the cells its picture stands in,
/// at the pixels a cell of its terminal shows, held to what the medium
/// carries. `(0, 0)` while the tile is not on screen.
fn live_px(model: &Model, surface: NativeSurface, is_tile: fn(&OverlayKind) -> bool) -> (u32, u32) {
    cells_px(model, picture_cells(model, surface, is_tile))
}

/// The pixels `cells` columns and rows of a live picture show at, held to
/// what the medium carries, or `(0, 0)` for `None`.
pub(super) fn cells_px(model: &Model, cells: Option<(u32, u32)>) -> (u32, u32) {
    let Some((cols, rows)) = cells else {
        return (0, 0);
    };
    let cell = model.caps.picture_cell_px();
    let (width, height) = (cols * cell.0, rows * cell.1);
    if !model.caps.kitty_graphics {
        return (width, height);
    }
    let max = if model.caps.picture_files {
        FILE_MAX_PIXELS
    } else {
        MAX_LIVE_PIXELS
    };
    fit_pixels(width, height, max)
}

/// The cells a tile's picture stands in: its window's text area in a
/// window of its own, and a floating tile's box less its border and its
/// status row. `None` for a window not on screen.
fn picture_cells(
    model: &Model,
    surface: NativeSurface,
    is_tile: fn(&OverlayKind) -> bool,
) -> Option<(u32, u32)> {
    if model.surfaces.windowed(surface) {
        let (_, _, width, height) = model.engine.grids().native_pane_text(surface)?;
        return Some((u32::from(width), u32::from(height)));
    }
    let overlay = model
        .overlays()
        .iter()
        .find(|overlay| is_tile(&overlay.kind))?;
    let rect = model.overlay_rect(overlay);
    Some((
        u32::from(rect.width.saturating_sub(2)),
        u32::from(rect.height.saturating_sub(3)),
    ))
}

/// The most frames a second a run sends, by how a frame reaches the
/// terminal.
fn frame_cap(model: &Model) -> u32 {
    if model.caps.kitty_graphics && model.caps.picture_files {
        FILE_FPS
    } else {
        INLINE_FPS
    }
}

/// Tells the run the tile's size when it differs from the size the run was
/// last told: a window resized or placed, a ring move, a terminal resize.
pub(super) fn resize(model: &mut Model) -> Option<Effect> {
    media(model)?;
    let px = tile_px(model);
    let state = media_mut(model)?;
    state.note_px(px).then(|| {
        Effect::Media(MediaCall::Resize {
            generation: state.generation(),
            px,
        })
    })
}

/// The share of the terminal a floating tile covers.
fn tile_box(model: &Model) -> OverlayBox {
    let size = model.surfaces.layout(NativeSurface::Media).size;
    OverlayBox::new(size, size)
}

/// Takes a floating tile off the stack with its run still playing, for
/// [`restore_floating`] to put back.
pub(super) fn take_floating(model: &mut Model) -> Option<MediaViewState> {
    if model.surfaces.windowed(NativeSurface::Media) {
        return None;
    }
    model.close_media_tile()
}

/// Puts back on top of the stack a tile [`take_floating`] took.
pub(super) fn restore_floating(model: &mut Model, state: Option<MediaViewState>) {
    if let Some(state) = state {
        let geometry = tile_box(model);
        model.push_overlay(geometry, OverlayKind::Media(state));
        model.dirty = true;
    }
}

/// Answers `notation` for the tile holding the keyboard, in either
/// placement, or `None` for a key it does not answer.
///
/// In a window of its own, window commands are the picture viewer's (see
/// [`super::image::pane_chord`]). One of its keys that begins a key
/// sequence nvim maps waits for the keys after it, and comes back to
/// [`held_key`] when none follows: `<Space>` is pause here and the leader
/// in most configs.
pub(super) fn media_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    let windowed = model.surfaces.windowed(NativeSurface::Media);
    if windowed && notation != "<Esc>" {
        if let Some(effects) = super::image::pane_chord(model, NativeSurface::Media, notation) {
            return Some(effects);
        }
    }
    let action = action(notation)?;
    let typed = [notation.to_owned()];
    let user = super::route::passes_user_keys(model);
    if matches!(model.submit_hold.sequence(&typed, user), Sequence::Prefix) {
        return None;
    }
    Some(act(model, action, windowed))
}

/// Answers one of the tile's keys that [`media_key`] let a key sequence
/// try first, once no sequence followed it.
pub(super) fn held_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    let action = action(notation)?;
    let windowed = model.surfaces.windowed(NativeSurface::Media);
    Some(act(model, action, windowed))
}

/// The action [`MEDIA_KEYS`] gives `notation`.
fn action(notation: &str) -> Option<MediaAction> {
    let typed = canonical(notation);
    MEDIA_KEYS
        .iter()
        .find(|(key, ..)| canonical(key) == typed)
        .map(|&(_, action, _)| action)
}

fn act(model: &mut Model, action: MediaAction, windowed: bool) -> Vec<Effect> {
    match action {
        MediaAction::Command(cmd) => media(model)
            .map(|state| {
                Effect::Media(MediaCall::Command {
                    generation: state.generation(),
                    cmd,
                })
            })
            .into_iter()
            .collect(),
        MediaAction::Leave if windowed => vec![Effect::Rpc(RpcCall::FocusPreviousWindow)],
        MediaAction::Close | MediaAction::Leave => close_media(model),
    }
}

/// Closes the tile, and the window it sits in when it has one, and stops
/// its run.
pub(super) fn close_media(model: &mut Model) -> Vec<Effect> {
    let close = release_window(model);
    let mut effects = close_media_state(model);
    effects.extend(close);
    effects
}

/// Drops the tile's state wherever it sits in the stack, and stops its run.
pub(super) fn close_media_state(model: &mut Model) -> Vec<Effect> {
    model.dirty = true;
    model
        .close_media_tile()
        .map(|state| stop(&state))
        .into_iter()
        .collect()
}

/// Gives up the tile's window and retires an open still in flight,
/// answering the close the window owes nvim.
fn release_window(model: &mut Model) -> Option<Effect> {
    let win = model.engine.grids().native_window(NativeSurface::Media);
    if let Some(win) = win {
        model.engine.grids_mut().release_native_window(win);
    }
    if model.surfaces.pending_open(NativeSurface::Media) {
        // an open still in flight would claim a window this close no
        // longer wants (see `close_windowed_tree`)
        model.surfaces.cancel_pending_open(NativeSurface::Media);
    }
    win.map(|win| Effect::Rpc(RpcCall::CloseNativeWindow { win: win.0 }))
}

fn stop(state: &MediaViewState) -> Effect {
    Effect::Media(MediaCall::Stop {
        generation: state.generation(),
    })
}

/// Takes the player's report on its run, when the run is the tile's.
pub(super) fn status(model: &mut Model, generation: u64, status: MediaStatus) -> Vec<Effect> {
    if media_mut(model).is_some_and(|state| state.take_status(generation, status)) {
        model.dirty = true;
    }
    Vec::new()
}

/// Takes a picture the player drew, when the run is the tile's.
pub(super) fn frame(model: &mut Model, generation: u64, frame: LiveFrame) -> Vec<Effect> {
    if media_mut(model).is_some_and(|state| state.take_frame(generation, frame)) {
        model.dirty = true;
    }
    Vec::new()
}

/// Closes the tile once its run is over, with a notice when the player
/// could not start or failed. The run is already over, so nothing is
/// stopped. A tile whose library cannot be used is off for the session, and
/// its run's paths go to the full-screen player.
pub(super) fn ended(model: &mut Model, generation: u64, outcome: LoanOutcome) -> Vec<Effect> {
    if media(model).map(MediaViewState::generation) != Some(generation) {
        return Vec::new();
    }
    let mut effects: Vec<Effect> = release_window(model).into_iter().collect();
    let closed = model.close_media_tile();
    model.dirty = true;
    if let LoanOutcome::PaneUnavailable(why) = outcome {
        model.media_pane_available = false;
        if model.open.media_mode == MediaMode::Pane {
            effects.extend(super::open::pane_unavailable(model, Some(&why)));
        }
        if let Some(state) = closed {
            effects.push(super::open::lend_media(model, state.paths().to_vec()));
        }
        return effects;
    }
    if let Some(notice) = super::open::loan_notice(outcome) {
        effects.extend(model.engine.record_native_notice(notice, false));
    }
    effects
}

/// The open tile's state, wherever it sits in the stack.
pub(super) fn media(model: &Model) -> Option<&MediaViewState> {
    model
        .overlays()
        .iter()
        .find_map(|overlay| match &overlay.kind {
            OverlayKind::Media(state) => Some(state),
            _ => None,
        })
}

fn media_mut(model: &mut Model) -> Option<&mut MediaViewState> {
    model
        .overlays_mut()
        .iter_mut()
        .find_map(|overlay| match &mut overlay.kind {
            OverlayKind::Media(state) => Some(state),
            _ => None,
        })
}

#[cfg(test)]
mod tests;
