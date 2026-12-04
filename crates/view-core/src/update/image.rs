//! The picture viewer: opening it on an open's pictures, taking their
//! decodes, and the keys it answers.

use std::path::PathBuf;
use std::sync::Arc;

use crate::model::{Focus, Model, OverlayKind};
use crate::msg::{Effect, ImageUse, RpcCall};
use crate::native::geometry::{NativeSurface, OverlayBox};
use crate::native::image_view::ImageViewState;
use crate::native::keys::{Action, Resolved};
use crate::native::open::OpenKind;
use crate::native::picker::Source;

use super::open::open_kind;
use super::picker_keys::media_preview;
use super::route::take_binding;
use super::surfaces::{open_native_window, picker_preview_request, resize_windowed_step};

/// What one viewer key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageAction {
    Step(isize),
    Close,
    Leave,
}

/// Every key the viewer answers, what it does, and how it reads in
/// `docs/keymaps.md`. [`viewer_key`] dispatches from it.
pub(crate) const IMAGE_VIEW_KEYS: &[(&str, ImageAction, &str)] = &[
    ("n", ImageAction::Step(1), "show the next picture"),
    ("p", ImageAction::Step(-1), "show the previous picture"),
    ("q", ImageAction::Close, "close the viewer"),
    (
        "<Esc>",
        ImageAction::Leave,
        "close the viewer, or in a window of its own go back to the window you came from",
    ),
];

/// Opens the viewer on `paths`, replacing one already open, and asks for
/// the first picture's decode. In a window of its own the window opens, or
/// is entered when it stands already.
pub(super) fn open_viewer(model: &mut Model, paths: Vec<PathBuf>) -> Vec<Effect> {
    let Some(state) = ImageViewState::open(paths) else {
        return Vec::new();
    };
    let decode = decode(&state);
    model.close_image_viewer();
    if let Some(tree) = model.tree_mut() {
        tree.close_hover();
    }
    let size = model.surfaces.layout(NativeSurface::Image).size;
    let geometry = OverlayBox::new(size, size);
    let prompt_is_topmost = matches!(
        model.overlays().last().map(|overlay| &overlay.kind),
        Some(OverlayKind::Prompt(_))
    );
    if prompt_is_topmost {
        model.insert_overlay_beneath_top(geometry, OverlayKind::Image(state));
    } else {
        model.push_overlay(geometry, OverlayKind::Image(state));
    }
    model.dirty = true;
    let mut effects = vec![decode];
    if model.surfaces.windowed(NativeSurface::Image) {
        effects.push(Effect::Rpc(open_native_window(
            model,
            NativeSurface::Image,
            true,
        )));
    }
    effects
}

/// Takes a decode for whatever asked for it, when it answers the picture
/// that place still shows.
pub(super) fn decoded(
    model: &mut Model,
    generation: u64,
    purpose: ImageUse,
    image: Result<Arc<crate::model::DecodedImage>, String>,
) -> Vec<Effect> {
    match purpose {
        ImageUse::Viewer => {
            if viewer_mut(model).is_some_and(|viewer| viewer.decoded(generation, image)) {
                model.dirty = true;
            }
        }
        ImageUse::PickerPreview => {
            let Some(picker) = model.picker_mut() else {
                return Vec::new();
            };
            if generation != picker.preview_generation() {
                return Vec::new();
            }
            match image {
                Ok(image) => {
                    picker.apply_preview_image(generation, image);
                }
                Err(error) => picker.apply_preview(generation, vec![error]),
            }
            model.dirty = true;
        }
        // a picture that cannot be decoded is not previewed; opening it
        // says why
        ImageUse::TreeHover => {
            let shown = image.is_ok_and(|image| {
                model
                    .tree_mut()
                    .is_some_and(|tree| tree.show_hover(generation, image))
            });
            model.dirty |= shown;
        }
    }
    Vec::new()
}

/// Moves the tree's selection by `delta` rows, and arms its picture
/// preview when the move reached a new row that is a picture and the
/// preview is not off. A move held at the first or last row arms nothing,
/// so a held key there asks for no second decode.
pub(super) fn tree_step(model: &mut Model, delta: isize) -> Vec<Effect> {
    model.dirty = true;
    let after = model.open.tree_hover;
    let Some(tree) = model.tree_mut() else {
        return Vec::new();
    };
    if !tree.move_selection(delta) || after.is_zero() {
        return Vec::new();
    }
    let (generation, path) = (tree.hover_generation(), tree.selected_path());
    if !path.is_some_and(|path| open_kind(model, &path) == OpenKind::Image) {
        return Vec::new();
    }
    vec![Effect::ScheduleTreeHover { after, generation }]
}

/// Previews the tree's selection once it has rested for the configured
/// time, when it is still a picture: the selection's row can hold another
/// file by now, after a rescan.
pub(super) fn tree_hover_due(model: &mut Model, generation: u64) -> Vec<Effect> {
    if !tree_holds_keyboard(model) {
        return Vec::new();
    }
    let path = match model.tree_mut() {
        Some(tree) if tree.hover_generation() == generation => tree.selected_path(),
        _ => None,
    };
    let Some(path) = path.filter(|path| open_kind(model, path) == OpenKind::Image) else {
        return Vec::new();
    };
    vec![Effect::DecodeImage {
        generation,
        path,
        purpose: ImageUse::TreeHover,
    }]
}

/// Closes the tree's picture preview once the tree no longer holds the
/// keyboard. The preview stands in the tree's place in the stack, so a
/// surface opened above the tree would cover it, and keys gone back to
/// nvim leave it previewing a selection nobody is moving.
pub(super) fn close_unheld_hover(model: &mut Model) {
    let shown = model
        .overlays()
        .iter()
        .any(|overlay| matches!(&overlay.kind, OverlayKind::Tree(tree) if tree.hover().is_some()));
    if !shown || tree_holds_keyboard(model) {
        return;
    }
    if let Some(tree) = model.tree_mut() {
        tree.close_hover();
        model.dirty = true;
    }
}

/// Whether the tree holds the keyboard, in either placement.
fn tree_holds_keyboard(model: &Model) -> bool {
    match model.focus() {
        Focus::Pane(NativeSurface::Tree) => true,
        Focus::Native(_) => matches!(
            model.focused_overlay().map(|overlay| &overlay.kind),
            Some(OverlayKind::Tree(_))
        ),
        _ => false,
    }
}

/// What the picker's preview pane owes its selection: a picture's decode,
/// a line saying media plays, or the text read [`picker_preview_request`]
/// asks for. A Buffers result always reads as text, since `<CR>` switches to
/// that buffer in nvim whatever its name.
pub(super) fn picker_preview(model: &mut Model) -> Vec<Effect> {
    let selected = model.picker_mut().and_then(|picker| match picker.source() {
        Source::Buffers => None,
        _ => picker.selected_path().map(PathBuf::from),
    });
    let kind = selected.map(|path| open_kind(model, &path));
    let Some(picker) = model.picker_mut() else {
        return Vec::new();
    };
    match kind {
        Some(OpenKind::Image) => picker
            .refresh_preview()
            .map(|(generation, path)| Effect::DecodeImage {
                generation,
                path: PathBuf::from(path),
                purpose: ImageUse::PickerPreview,
            })
            .into_iter()
            .collect(),
        Some(OpenKind::Media) => {
            if let Some((generation, _)) = picker.refresh_preview() {
                picker.apply_preview(generation, vec![media_preview()]);
            }
            Vec::new()
        }
        _ => picker_preview_request(picker),
    }
}

/// Answers `notation` for the viewer holding the keyboard, in either
/// placement, or `None` for a key it does not answer.
///
/// In a window of its own, window commands go the way [`pane_chord`]
/// sends them.
pub(super) fn viewer_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    let windowed = model.surfaces.windowed(NativeSurface::Image);
    if windowed && notation != "<Esc>" {
        if let Some(effects) = pane_chord(model, NativeSurface::Image, notation) {
            return Some(effects);
        }
    }
    let action = IMAGE_VIEW_KEYS
        .iter()
        .find(|(key, ..)| *key == notation)
        .map(|&(_, action, _)| action)?;
    Some(match action {
        ImageAction::Step(delta) => {
            let Some(viewer) = viewer_mut(model) else {
                return Some(Vec::new());
            };
            if !viewer.step(delta) {
                return Some(Vec::new());
            }
            let effects = vec![decode(viewer)];
            model.dirty = true;
            effects
        }
        ImageAction::Leave if windowed => vec![Effect::Rpc(RpcCall::FocusPreviousWindow)],
        ImageAction::Close | ImageAction::Leave => close_viewer(model),
    })
}

/// What `notation` does as part of a window command typed in `surface`'s
/// own window, or `None` for a key that is no part of one: a `<C-w>`
/// prefix waits, its follower goes to nvim with it, and view's own resize
/// chord resizes the window, as in the tree's.
pub(super) fn pane_chord(
    model: &mut Model,
    surface: NativeSurface,
    notation: &str,
) -> Option<Vec<Effect>> {
    let armed_before = model.pending_chord.as_deref() == Some("<C-w>");
    match take_binding(model, notation) {
        Some(Resolved::Act(Action::Resize(direction))) => {
            Some(resize_windowed_step(model, surface, direction.widens()))
        }
        Some(Resolved::Act(Action::ResizeMode)) => Some(super::resize::enter(model)),
        Some(Resolved::Pending) if !armed_before => Some(Vec::new()),
        _ if armed_before => Some(super::hand_off::window_command(model, notation)),
        _ => None,
    }
}

/// Closes the viewer, and the window it sits in when it has one.
pub(super) fn close_viewer(model: &mut Model) -> Vec<Effect> {
    let win = model.engine.grids().native_window(NativeSurface::Image);
    if let Some(win) = win {
        model.engine.grids_mut().release_native_window(win);
    }
    if model.surfaces.pending_open(NativeSurface::Image) {
        // an open still in flight would claim a window this close no
        // longer wants (see `close_windowed_tree`)
        model.surfaces.cancel_pending_open(NativeSurface::Image);
    }
    model.close_image_viewer();
    model.dirty = true;
    win.map(|win| Effect::Rpc(RpcCall::CloseNativeWindow { win: win.0 }))
        .into_iter()
        .collect()
}

/// The open viewer's state, wherever it sits in the stack.
pub(super) fn viewer(model: &Model) -> Option<&ImageViewState> {
    model
        .overlays()
        .iter()
        .find_map(|overlay| match &overlay.kind {
            OverlayKind::Image(state) => Some(state),
            _ => None,
        })
}

fn viewer_mut(model: &mut Model) -> Option<&mut ImageViewState> {
    model
        .overlays_mut()
        .iter_mut()
        .find_map(|overlay| match &mut overlay.kind {
            OverlayKind::Image(state) => Some(state),
            _ => None,
        })
}

fn decode(state: &ImageViewState) -> Effect {
    Effect::DecodeImage {
        generation: state.generation(),
        path: state.path().to_path_buf(),
        purpose: ImageUse::Viewer,
    }
}

#[cfg(test)]
mod tests;
