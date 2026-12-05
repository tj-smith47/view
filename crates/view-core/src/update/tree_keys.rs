//! The keys the file tree answers, floating or in a window of its own.

use crate::model::Model;
use crate::msg::{Effect, OpenIn, RpcCall};
use crate::native::geometry::NativeSurface;
use crate::native::keys::{Action, Resolved};
use crate::native::open::OpenTarget;
use crate::native::tree::TreeState;

use super::list_keys::ListKey;
use super::path_to_wire;
use super::route::take_binding;
use super::surfaces::resize_windowed_tree;

/// Every key the tree answers itself, and what it does. `docs/keymaps.md`
/// carries the rendered table, and
/// `every_documented_tree_key_answers_a_real_keystroke` presses each.
/// `gg` is two `g` presses. Test-only: nothing in a running session reads
/// it.
#[cfg(test)]
pub(crate) const TREE_KEYS: &[(&str, &str)] = &[
    ("j", "select the next row"),
    ("<Down>", "select the next row"),
    ("k", "select the previous row"),
    ("<Up>", "select the previous row"),
    ("<C-d>", "select half a screen further down"),
    ("<C-u>", "select half a screen further up"),
    ("<PageDown>", "select a screen further down"),
    ("<PageUp>", "select a screen further up"),
    ("gg", "select the first row"),
    ("<Home>", "select the first row"),
    ("G", "select the last row"),
    ("<End>", "select the last row"),
    (
        "<CR>",
        "open the selected file, or open or close the selected directory; a floating tree closes as the file opens, and a windowed tree stays while the file opens in the window you came from",
    ),
    (
        "a",
        "ask for a name and create that file in the selected directory, beside the selected file, or at the tree's root when nothing is selected",
    ),
    ("r", "ask for a new name for the selected file"),
    ("d", "ask before deleting the selected file"),
    (
        "<Esc>",
        "close a floating tree; in a window of its own, go back to the window you came from",
    ),
];

/// Answers a `g` that [`key`] let a key sequence try first, once none
/// followed it: the first `g` of a `gg`.
pub(super) fn held_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    let tree = model.tree_mut().filter(|_| notation == "g")?;
    tree.arm_g();
    Some(Vec::new())
}

/// The rows a framed floating tree spends on its two borders, the title
/// standing in the top one.
///
/// Named here so a page key moves the selection by what the frame last
/// showed. This crate cannot depend on the one that paints it, so
/// `view_surface::overlay`'s `a_framed_tree_spends_two_rows_on_chrome`
/// holds the painter to this same two.
const TREE_CHROME_ROWS: u16 = 2;

/// The rows of listing the tree last showed: its window's height in a
/// window of its own, which draws no frame, and its framed box's interior
/// while it floats, less the footer a far tree keeps under its rows in
/// either placement.
fn shown_rows(model: &mut Model) -> usize {
    let footer = model.tree_mut().map_or(0, |tree| tree.footer_rows());
    let rows = if model.tree_is_windowed() {
        model
            .engine
            .grids()
            .native_window_size(NativeSurface::Tree)
            .map_or(0, |(_, height)| height)
    } else {
        model.focused_overlay().map_or(0, |overlay| {
            model
                .overlay_rect(overlay)
                .height
                .saturating_sub(TREE_CHROME_ROWS)
        })
    };
    usize::from(rows.saturating_sub(footer))
}

/// Every key the file tree answers, whether it is floating over the buffer
/// or sitting in a window of its own.
///
/// Shared by both placements so a key cannot mean one thing in a float and
/// another in a tile. The payload of the overlay match that reaches it here
/// is discarded deliberately: every branch below reaches the tree through
/// `model.tree_mut()` fresh instead, since a bound `&mut TreeState` would
/// keep `model` borrowed across the `pop_focused_overlay` and `close_tree`
/// calls the `<CR>` and `<Esc>` arms need.
pub(super) fn key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    // A windowed tree's own `<C-w>` chord is held the same way the
    // notification stream's is (see `notifications_pane_key`): the prefix
    // waits here after arming, so a follower this build resolves as its own
    // resize never leaves nvim mid-chord.
    let armed_before = model.tree_is_windowed() && model.pending_chord.as_deref() == Some("<C-w>");
    // taken before anything answers the key, so every key spends a `g`
    let g_armed = model.tree_mut().is_some_and(TreeState::take_g);
    // Ahead of the tree's own keys and resolved through the one
    // shared set, so neither sidebar can drift onto a key the
    // other does not answer (see [`take_binding`]).
    match take_binding(model, notation) {
        Some(Resolved::Act(Action::Resize(direction))) => {
            if !model.resize_tree(direction.widens()) {
                return Some(Vec::new());
            }
            model.dirty = true;
            return Some(resize_windowed_tree(model));
        }
        Some(Resolved::Act(Action::ResizeMode)) => return Some(super::resize::enter(model)),
        // The composer's line break is the agent panel's alone,
        // and the tree answers it the way it answers any key no
        // binding of its own names.
        Some(Resolved::Act(Action::ComposerNewline)) => {}
        // The chord's first key waits here, moving no selection and
        // closing no sidebar; the follower that completes nothing falls
        // straight through to the arms below on its own next pass. A
        // follower that re-arms an already-armed prefix is nvim's own
        // doubled `<C-w>` (next window): the resolver re-arms
        // `pending_chord` for muscle memory, but this pane owns no share
        // for either tap to step, so the pair is unarmed and forwarded as
        // nvim's own chord.
        Some(Resolved::Pending) if armed_before => {
            return Some(super::hand_off::window_command(model, notation));
        }
        Some(Resolved::Pending) => return Some(Vec::new()),
        None => {}
    }
    if armed_before {
        return Some(super::hand_off::window_command(model, notation));
    }
    match super::list_keys::plain(notation, g_armed) {
        Some(ListKey::Move(to)) => {
            let delta = to.delta(shown_rows(model));
            return Some(super::image::tree_step(model, delta));
        }
        // a `g` beginning a key sequence waits for it first, and comes
        // back to `held_key` when none follows
        Some(ListKey::ArmG) if super::route::begins_a_sequence(model, notation) => return None,
        Some(ListKey::ArmG) => {
            if let Some(tree) = model.tree_mut() {
                tree.arm_g();
            }
            return Some(Vec::new());
        }
        None => {}
    }
    Some(match notation {
        // leaving a windowed tree is leaving its window, and the tile
        // stands: nvim's own layout is what put it there, and a key that
        // dissolved a window the user split for themselves would be view
        // undoing a window command
        "<Esc>" if model.tree_is_windowed() => {
            vec![Effect::Rpc(RpcCall::FocusPreviousWindow)]
        }
        "<Esc>" => {
            model.pop_focused_overlay();
            model.dirty = true;
            vec![Effect::TreeClose]
        }
        // a directory toggles in place; a leaf's path is
        // opened through RPC, since nvim owns the buffer
        // this creates. A floating sidebar closes on the
        // same keypress, matching a picker selection's own
        // close-on-open behavior, and a windowed one stays,
        // the way a tiled sidebar does everywhere else
        "<CR>" => {
            let to_open = model.tree_mut().and_then(|t| {
                let entry = t.selected_entry()?;
                if entry.is_dir {
                    if let Some(idx) = t.view().selected {
                        t.toggle_expand(idx);
                    }
                    None
                } else {
                    t.selected_path()
                }
            });
            model.dirty = true;
            let Some(path) = to_open else {
                return Some(Vec::new());
            };
            if !model.tree_is_windowed() {
                model.pop_focused_overlay();
            }
            let target = OpenTarget { path, line: None };
            super::open::dispatch(model, vec![target], OpenIn::Current)
        }
        // opens the blocked-engine Prompt overlay through
        // the entry's own RpcCall (`vim.fn.input` primed
        // with a `kind = "confirm"` `nvim_echo`, see
        // `RpcCall::TreeCreatePrompt`'s doc), with no local
        // input state of its own: the reply routes back as
        // `Msg::TreeCreatePromptReply` and resolves the
        // actual file write from there, once nvim has
        // answered. Any selection, including none at all
        // (an empty tree), can create -- `TreeCreatePromptReply`
        // resolves the target directory from whatever is
        // selected at reply time (see its arm below), since
        // nothing about the tree's selection can move while
        // this prompt holds focus.
        "a" => {
            let Some(t) = model.tree_mut() else {
                return Some(Vec::new());
            };
            let generation = t.generation();
            vec![Effect::Rpc(RpcCall::TreeCreatePrompt { generation })]
        }
        // renaming a directory has no backing effect --
        // `RpcCall::RenameFile` and the `Effect::Tree*File`
        // pair are file-only by their own doc contracts --
        // so a directory selection is a silent no-op here:
        // a prompt's answer would have nothing to act on.
        "r" => {
            let Some(t) = model.tree_mut() else {
                return Some(Vec::new());
            };
            let Some(entry) = t.selected_entry() else {
                return Some(Vec::new());
            };
            if entry.is_dir {
                return Some(Vec::new());
            }
            let current_name = entry
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Some(old_path) = t.selected_path() else {
                return Some(Vec::new());
            };
            let generation = t.generation();
            vec![Effect::Rpc(RpcCall::TreeRenamePrompt {
                generation,
                old_path: path_to_wire(&old_path),
                current_name,
            })]
        }
        // same file-only restriction as "r", for the same
        // reason.
        "d" => {
            let Some(t) = model.tree_mut() else {
                return Some(Vec::new());
            };
            let Some(entry) = t.selected_entry() else {
                return Some(Vec::new());
            };
            if entry.is_dir {
                return Some(Vec::new());
            }
            let Some(path) = t.selected_path() else {
                return Some(Vec::new());
            };
            let generation = t.generation();
            vec![Effect::Rpc(RpcCall::TreeDeleteConfirm {
                generation,
                path: path_to_wire(&path),
            })]
        }
        _ => return None,
    })
}
