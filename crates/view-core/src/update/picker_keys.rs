//! The keys the focused picker answers: moving the selection, opening the
//! selected result, closing, and every character edited into the query.

use crate::model::{Model, OverlayKind};
use crate::msg::{Effect, OpenIn};
use crate::native::open::OpenTarget;
use crate::native::picker::Picked;

use super::list_keys::ListMove;
use super::open::{dispatch, open_chosen};

/// What one picker key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickerAction {
    Move(ListMove),
    Open(OpenIn),
    Erase,
    Close,
}

/// One result down, for the keys that share it.
const NEXT: PickerAction = PickerAction::Move(ListMove::Step(1));
/// One result up, for the keys that share it.
const PREVIOUS: PickerAction = PickerAction::Move(ListMove::Step(-1));

/// Every key the focused picker answers itself besides the characters it
/// types into the query, what it does, and how it reads in
/// `docs/keymaps.md`. [`picker_key`] dispatches from it, and
/// `every_documented_picker_key_answers_a_real_keystroke` presses each.
pub(crate) const PICKER_KEYS: &[(&str, PickerAction, &str)] = &[
    ("<Down>", NEXT, "select the next result"),
    ("<C-n>", NEXT, "select the next result"),
    ("<C-j>", NEXT, "select the next result"),
    ("<Up>", PREVIOUS, "select the previous result"),
    ("<C-p>", PREVIOUS, "select the previous result"),
    ("<C-k>", PREVIOUS, "select the previous result"),
    (
        "<PageDown>",
        PickerAction::Move(ListMove::Page(1)),
        "select a screen further down",
    ),
    (
        "<PageUp>",
        PickerAction::Move(ListMove::Page(-1)),
        "select a screen further up",
    ),
    (
        "<Home>",
        PickerAction::Move(ListMove::First),
        "select the first result",
    ),
    (
        "<End>",
        PickerAction::Move(ListMove::Last),
        "select the last result",
    ),
    (
        "<CR>",
        PickerAction::Open(OpenIn::Current),
        "open the selected result in the window you came from",
    ),
    (
        "<C-v>",
        PickerAction::Open(OpenIn::Vertical),
        "open the selected result in a vertical split",
    ),
    (
        "<C-x>",
        PickerAction::Open(OpenIn::Horizontal),
        "open the selected result in a horizontal split",
    ),
    (
        "<C-t>",
        PickerAction::Open(OpenIn::Tab),
        "open the selected result in a new tab",
    ),
    (
        "<BS>",
        PickerAction::Erase,
        "delete the last character of the query",
    ),
    ("<Esc>", PickerAction::Close, "close the picker"),
];

/// The preview pane's one line for audio or video, which only the player
/// shows, naming the key [`PICKER_KEYS`] opens a result with.
pub(super) fn media_preview() -> String {
    let open = PICKER_KEYS
        .iter()
        .find(|(_, action, _)| *action == PickerAction::Open(OpenIn::Current))
        .map_or("<CR>", |(key, ..)| *key);
    format!("{open} plays it")
}

/// Answers `notation` for the picker holding the focus. A key that is in
/// [`PICKER_KEYS`] does what the table says, a key that types a character
/// edits the query, and any other key does nothing.
pub(super) fn picker_key(model: &mut Model, notation: &str) -> Vec<Effect> {
    let action = PICKER_KEYS
        .iter()
        .find(|(key, ..)| *key == notation)
        .map(|(_, action, _)| *action);
    let rows = list_rows(model);
    let Some(OverlayKind::Picker(p)) = model.focused_overlay_mut().map(|ov| &mut ov.kind) else {
        return Vec::new();
    };
    match action {
        None if crate::native::keys::notation_char(notation).is_none() => Vec::new(),
        None | Some(PickerAction::Erase) => {
            let generation = p.edit_query(notation);
            super::picker_far::query(p, generation)
        }
        Some(PickerAction::Move(to)) => {
            if !p.move_selection(to.delta(rows)) {
                return Vec::new();
            }
            p.keep_in_view(rows);
            model.dirty = true;
            super::image::picker_preview(model)
        }
        Some(PickerAction::Close) => {
            let source = p.source().clone();
            model.pop_focused_overlay();
            model.dirty = true;
            // the matcher drops its session, so a scan of a large tree
            // stops walking once nothing reads it
            super::picker_far::close(&source)
        }
        Some(PickerAction::Open(how)) => {
            let Some(target) = p.selected_target() else {
                return Vec::new();
            };
            let source = p.source().clone();
            model.pop_focused_overlay();
            model.dirty = true;
            let mut effects = match target {
                Picked::File { path, line } => {
                    let path = path.into();
                    dispatch(model, vec![OpenTarget { path, line }], how)
                }
                buffer => open_chosen(model, buffer, how),
            };
            effects.extend(super::picker_far::close(&source));
            effects
        }
    }
}

/// How many result rows the focused picker's list shows: its frame less
/// the border on each side, the query line and the rule under it.
fn list_rows(model: &Model) -> usize {
    model.focused_overlay().map_or(0, |overlay| {
        usize::from(model.overlay_rect(overlay).height).saturating_sub(4)
    })
}

#[cfg(test)]
mod tests;
