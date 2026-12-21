//! The inner size each window grid owes nvim, and the request owed again
//! after nvim refuses one.

use super::{GridId, GridRegistry};
use crate::model::Look;

impl GridRegistry {
    /// The inner request `grid` owes, or `None` when nothing has changed
    /// since the last request this registry answered for it under this
    /// `look` and this top margin.
    ///
    /// Keyed on the part of the slot no docked float covers, the look and
    /// the top margin, since the slot alone is not enough: a gaps flip
    /// changes what every window owes while leaving slots whose neighbours
    /// absorb the ring change exactly where they were, and a slot-only key
    /// would drop the re-send that flip exists to make.
    ///
    /// A window with no placement, or one hidden by a tab switch, owes
    /// nothing and records nothing: nvim refuses a request for a window
    /// outside the current tab page, and the placement that shows it asks.
    ///
    /// Every `nvim_ui_try_resize_grid` costs a full redraw of the window it
    /// names, so the guard is what keeps an attach from relaying out a
    /// screen nvim has already drawn.
    #[must_use]
    pub fn pending_inner_request(&mut self, grid: GridId, look: Look) -> Option<(u16, u16)> {
        let entry = self.slots.iter_mut().find(|slot| slot.id == grid)?;
        if entry.placed.as_ref().is_none_or(|placed| placed.hidden) {
            return None;
        }
        let window = entry.window.as_mut()?;
        let key = (window.shown, look, window.margin_top);
        if window.requested == Some(key) {
            return None;
        }
        window.requested = Some(key);
        window.retried = false;
        let (_, _, width, height) = window.shown;
        let request = look.inner_request((width, height), window.margin_top);
        // a window a docked float covers part of asks for the part it is
        // shown in even where it carries no frame, since nvim otherwise
        // lays its text out under the float
        if request == (0, 0) && window.shown != window.slot {
            return Some((width, height.saturating_sub(window.margin_top)));
        }
        Some(request)
    }

    /// The request `grid` owes once nvim has refused the one asking for
    /// `size`, or `None` when it owes none now.
    ///
    /// The window asks once more while it is shown. A refusal of that
    /// second request leaves the window owing one, which the next
    /// placement event sends, so two refusals in a row never become a
    /// loop. A refusal of a request since replaced by one of another size
    /// changes nothing, since the newer request has its own answer coming.
    #[must_use]
    pub fn refused_inner_request(
        &mut self,
        grid: GridId,
        look: Look,
        size: (u16, u16),
    ) -> Option<(u16, u16)> {
        let window = self.window_mut(grid)?;
        let (standing, retried) = (window.requested.take(), window.retried);
        let again = self.pending_inner_request(grid, look);
        let window = self.window_mut(grid)?;
        if again.is_some_and(|ask| ask != size) {
            window.requested = standing;
            window.retried = retried;
            return None;
        }
        if retried {
            window.requested = None;
            return None;
        }
        window.retried = true;
        again
    }

    fn window_mut(&mut self, grid: GridId) -> Option<&mut super::Window> {
        self.slots
            .iter_mut()
            .find(|slot| slot.id == grid)?
            .window
            .as_mut()
    }
}
