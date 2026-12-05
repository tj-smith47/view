//! The movement keys every native selection list answers: the file tree,
//! the key log, the message history and the list of agents, which take no
//! typed text, and the picker, whose letters belong to its query.
//!
//! One reading of the keys, so a person's `j` or `<PageDown>` moves the
//! selection the same way in every list. Each list applies the move through
//! its own selection, at its own page size.

use crate::model::{Model, OverlayKind};

/// Spends the pending `g` of every list, for a key that goes past the
/// lists' own keys to nvim, or a keyboard that has left them: a `g` armed
/// before either is no first half of a `gg` typed after it.
pub(super) fn spend_pending_g(model: &mut Model) {
    for overlay in model.overlays_mut() {
        match &mut overlay.kind {
            OverlayKind::Tree(tree) => {
                tree.take_g();
            }
            OverlayKind::MessageHistory(history) => {
                history.take_g();
            }
            OverlayKind::KeyLog(view) => {
                view.take_g();
            }
            _ => {}
        }
    }
    model.fleet_mut().take_g();
}

/// How far one key moves a list's selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListMove {
    /// One row down (`1`) or up (`-1`).
    Step(isize),
    /// Half the rows the list shows, down (`1`) or up (`-1`).
    HalfPage(isize),
    /// All the rows the list shows, down (`1`) or up (`-1`).
    Page(isize),
    /// The first row.
    First,
    /// The last row.
    Last,
}

impl ListMove {
    /// The rows this moves the selection by, for a list showing `shown`
    /// rows. A page is at least one row, so a list squeezed to nothing
    /// still moves. The ends are the furthest move there is, which every
    /// list's selection clamps to its first or last row.
    #[must_use]
    pub(crate) fn delta(self, shown: usize) -> isize {
        let page = |rows: usize| isize::try_from(rows).unwrap_or(isize::MAX).max(1);
        match self {
            Self::Step(sign) => sign,
            Self::HalfPage(sign) => sign.saturating_mul(page(shown.div_ceil(2))),
            Self::Page(sign) => sign.saturating_mul(page(shown)),
            Self::First => isize::MIN,
            Self::Last => isize::MAX,
        }
    }
}

/// What one key does to a list with no typed query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListKey {
    /// Moves the selection.
    Move(ListMove),
    /// The first `g` of a `gg`, which the list holds on its own state until
    /// the next key arrives.
    ArmG,
}

/// The movement `notation` names in a list with no typed query, `None` for
/// a key that moves nothing. `g_armed` says whether the key before it was
/// the first `g` of a `gg`; the list takes that flag off its own state for
/// every key, so any other key spends it.
#[must_use]
pub(crate) fn plain(notation: &str, g_armed: bool) -> Option<ListKey> {
    let to = match notation {
        "j" | "<Down>" => ListMove::Step(1),
        "k" | "<Up>" => ListMove::Step(-1),
        "<C-d>" => ListMove::HalfPage(1),
        "<C-u>" => ListMove::HalfPage(-1),
        "<PageDown>" => ListMove::Page(1),
        "<PageUp>" => ListMove::Page(-1),
        "g" if g_armed => ListMove::First,
        "g" => return Some(ListKey::ArmG),
        "<Home>" => ListMove::First,
        "G" | "<End>" => ListMove::Last,
        _ => return None,
    };
    Some(ListKey::Move(to))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_g_waits_for_its_second_press() {
        assert_eq!(plain("g", false), Some(ListKey::ArmG));
        assert_eq!(plain("g", true), Some(ListKey::Move(ListMove::First)));
        assert_eq!(plain("x", true), None);
    }

    #[test]
    fn a_page_is_never_less_than_one_row() {
        assert_eq!(ListMove::HalfPage(1).delta(0), 1);
        assert_eq!(ListMove::Page(-1).delta(0), -1);
        assert_eq!(ListMove::HalfPage(-1).delta(21), -11);
        assert_eq!(ListMove::Page(1).delta(21), 21);
    }
}
