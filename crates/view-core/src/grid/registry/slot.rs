//! Where a window grid sits inside the slot nvim gave it, and the slot
//! closed short of the floats docked over it.

use super::Dock;
use crate::model::Look;

/// Where a window grid's cell `(0, 0)` sits inside the slot nvim gave it.
///
/// A slot too small to frame is drawn bare, so its grid fills the slot and
/// sits at its origin, which is also what gapless tiles and `"nvim"` mode
/// answer.
pub(super) fn inner_origin(look: Look, slot: (u16, u16, u16, u16), margin_top: u16) -> (u16, u16) {
    let (row, col, width, height) = slot;
    if look.inner_request((width, height), margin_top) == (0, 0) {
        return (row, col);
    }
    let (rows, cols) = look.inset();
    (row.saturating_add(rows), col.saturating_add(cols))
}

/// `slot` closed short of every dock that covers part of it: a float
/// docked right ends it before its column, one docked left starts it past
/// its column. A slot a float covers whole, or not at all, is left as it
/// stands.
pub(crate) fn closed(slot: (u16, u16, u16, u16), docks: &[Dock]) -> (u16, u16, u16, u16) {
    let (row, mut col, mut width, height) = slot;
    for dock in docks {
        let rows =
            row < dock.row.saturating_add(dock.height) && dock.row < row.saturating_add(height);
        let end = col.saturating_add(width);
        if !rows {
            continue;
        }
        if dock.right && col < dock.col && end > dock.col {
            width = dock.col.saturating_sub(col);
        } else if !dock.right && col <= dock.col && end > dock.col.saturating_add(1) {
            col = dock.col.saturating_add(1);
            width = end.saturating_sub(col);
        }
    }
    (row, col, width, height)
}

/// The rows and columns of the ring a grid whose cell `(0, 0)` sits at
/// `origin` inside `slot` leaves around it, as `(rows, cols)` counted on
/// both sides together.
fn ring(slot: (u16, u16, u16, u16), origin: (u16, u16)) -> (u16, u16) {
    (
        origin.0.saturating_sub(slot.0).saturating_mul(2),
        origin.1.saturating_sub(slot.1).saturating_mul(2),
    )
}

/// [`Pane::text`](super::Pane::text) for a grid of `size` whose cell
/// `(0, 0)` sits at `origin` inside `slot`: the grid cut to the slot less its
/// ring.
pub(super) fn text(
    slot: (u16, u16, u16, u16),
    origin: (u16, u16),
    size: (u16, u16),
) -> (u16, u16, u16, u16) {
    let (ring_rows, ring_cols) = ring(slot, origin);
    (
        origin.0,
        origin.1,
        size.0.min(slot.2.saturating_sub(ring_cols)),
        size.1.min(slot.3.saturating_sub(ring_rows)),
    )
}

/// [`Pane::filled`](super::Pane::filled) for a window grid of `size` whose
/// cell `(0, 0)` sits at `origin` inside `slot`: the slot cut down to the grid
/// plus the same ring on the far sides as the origin leaves on the near ones.
pub(super) fn filled(
    slot: (u16, u16, u16, u16),
    origin: (u16, u16),
    size: (u16, u16),
) -> (u16, u16, u16, u16) {
    let (row, col, width, height) = slot;
    let (ring_rows, ring_cols) = ring(slot, origin);
    (
        row,
        col,
        width.min(size.0.saturating_add(ring_cols)),
        height.min(size.1.saturating_add(ring_rows)),
    )
}
