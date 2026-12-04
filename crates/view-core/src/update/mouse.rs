//! Where one terminal mouse event goes: the overlay under the pointer, the
//! grid whose pane covers the cell, or nowhere at all.
//!
//! Two translations happen here and nowhere else, because this is the only
//! place that holds both halves. The terminal's row becomes an engine row
//! by dropping the chrome rows view reserved above the grid, and the engine
//! position becomes a grid and a position inside it by asking the pane
//! registry what the pointer visually hit. Under `ext_multigrid` the two
//! are inseparable: the same `(row, col)` names a different cell in every
//! window, so a screen coordinate sent with the wrong grid lands in the
//! wrong buffer rather than nowhere.

use crate::grid::registry::{BorderAxis, GridId};
use crate::model::{Focus, Model, MouseCapture};
use crate::msg::{Effect, MouseInput, OpenIn, RpcCall};
use crate::native::picker::Picked;
use crate::native::pill::{PillNames, PillView};

/// Routes one mouse event to the surface that owns it.
///
/// A press claims the gesture, and the `drag`s and the `release` that
/// follow go wherever the press went, however far the pointer travels.
/// Routing every event by its own position instead would truncate any drag
/// crossing an overlay edge or a window separator: the engine would see a
/// press with no release and stay stuck mid-selection, or a release for a
/// press it never saw. `wheel` and `move` carry no gesture, so they always
/// route by position and leave an in-flight capture alone.
pub(super) fn route(model: &mut Model, input: MouseInput) -> Vec<Effect> {
    // ahead of the grid and behind the overlays: an overlay that reaches
    // row 0 owns its own presses, and the pill owns what is left of the row
    if input.action == "press" && model.overlay_at(input.row, input.col).is_none() {
        if let Some(call) = pill_press(model, &input) {
            return match call {
                // from a window of view's own the buffer opens where the
                // picker's Enter would open it, which never puts it in a
                // sidebar, a quickfix list or a `winfixbuf` window
                RpcCall::SelectBuffer { buf } if matches!(model.focus(), Focus::Pane(_)) => {
                    let target = Picked::Buffer { handle: buf };
                    super::open::open_chosen(model, target, OpenIn::Current)
                }
                call => vec![Effect::Rpc(call)],
            };
        }
    }
    if let Some(effects) = super::browser::mouse(model, &input) {
        return effects;
    }
    let owner = match input.action.as_str() {
        "press" => {
            // a refused press claims no gesture, whose grid id could name
            // one of the replacement's grids once the hold is gone
            let owner = position_owner(model, &input).filter(
                |owner| !matches!(owner, MouseCapture::Engine(grid) if refused(model, *grid)),
            );
            if let Some(owner) = owner {
                model.capture_mouse(owner);
            }
            owner
        }
        "drag" | "release" => {
            // a gesture whose press was never seen (input started mid-drag)
            // has no owner to honor, so it falls back to position
            let owner = model
                .mouse_capture()
                .or_else(|| position_owner(model, &input));
            if input.action == "release" {
                model.release_mouse();
            }
            owner
        }
        _ => position_owner(model, &input),
    };
    match owner {
        // no overlay carries a mouse handler, so an overlay (or the
        // palette, which paints through the same cmdline arm, outside the
        // overlay stack) claiming the event is the whole of that
        // routing; nothing claiming it at all is a cell view's own chrome
        // owns and the engine has no window under
        None | Some(MouseCapture::Overlay(_) | MouseCapture::Palette) => Vec::new(),
        Some(MouseCapture::Engine(grid)) => effect(model, input, grid),
        Some(MouseCapture::Border(grip)) => super::resize::drag(model, &input, grip),
    }
}

/// Which surface the pointer is over: the topmost overlay covering the
/// cell, the palette's own rect while a cmdline is open, the grid whose
/// pane covers it, the border a press landed on, or nothing at all.
///
/// A press on a sidebar float's inner edge, or on a cell between two
/// windows, grips that border ([`Model::sidebar_edge`],
/// [`Model::border_grip`]); any other event there, and a corner where
/// borders meet, answers nothing. So does a row the pill reserved, where a
/// press is already answered by [`pill_press`] before this runs. A `drag`
/// or `release` crossing either never reaches this function, because the
/// press it belongs to already named an owner.
fn position_owner(model: &Model, input: &MouseInput) -> Option<MouseCapture> {
    let press = input.action == "press";
    if let Some(id) = model.overlay_at(input.row, input.col) {
        if let Some(grip) = press
            .then(|| model.sidebar_edge(input.row, input.col))
            .flatten()
        {
            return Some(MouseCapture::Border(grip));
        }
        return Some(MouseCapture::Overlay(id));
    }
    // the palette carries no `OverlayId` (see `MouseCapture::Palette`'s
    // doc), so its own rect is tested by hand, past `overlay_at`: a press
    // inside it must never reach the buffer window the band paints over,
    // the same way a press on any other overlay never reaches the grid
    // under it
    if model.engine.cmdline.is_some()
        && model.palette_enabled
        && model.palette_rect().contains(input.row, input.col)
    {
        return Some(MouseCapture::Palette);
    }
    let offset = model.look.grid_offset();
    let row = input
        .row
        .checked_sub(model.chrome_rows())?
        .checked_sub(offset)?;
    let col = input.col.checked_sub(offset)?;
    let grids = model.engine.painted_grids();
    if let Some((grid, _, _)) = grids.hit_test(col, row) {
        return Some(MouseCapture::Engine(grid));
    }
    if !press {
        return None;
    }
    let border = grids.border_between(col, row)?;
    let pressed_at = match border.axis {
        BorderAxis::Columns => input.col,
        BorderAxis::Rows => input.row,
    };
    model
        .border_grip(border, pressed_at)
        .map(MouseCapture::Border)
}

/// The switch a press on one of the pill's names asks for, or `None` for
/// a press anywhere else.
///
/// Laid out through [`PillView::row_slots`], on the terminal's own width
/// the view carries, which is the one layout the painter spends too, so
/// the name under the pointer is the name that was drawn there.
/// No gesture is claimed: the pill has nothing to drag, and a press that
/// switched tabpage has already done the whole of what it means.
///
/// Under either look. `chrome_rows()` decides whether the row exists at
/// all -- under `panes = "nvim"` it follows nvim's own `showtabline`
/// threshold -- and when it exists it is the pill, laid out the one way.
fn pill_press(model: &Model, input: &MouseInput) -> Option<RpcCall> {
    if input.row != 0 || model.chrome_rows() == 0 {
        return None;
    }
    let pill = PillView::from_model(model);
    let id = pill.hit(input.col)?;
    Some(match pill.names {
        PillNames::Tabs => RpcCall::SelectTab { tab: id },
        PillNames::Buffers => RpcCall::SelectBuffer { buf: id },
    })
}

/// Whether an event for `grid` has no engine grid to reach: a held dead
/// frame's grid ids can name the replacement's grids, and a held slot's
/// stand-in has no grid in the engine at all.
fn refused(model: &Model, grid: GridId) -> bool {
    model.engine.holds_the_frame() || model.engine.grids().grid(grid).is_none()
}

/// Maps one mouse event already routed to `grid` into the
/// `RpcCall::InputMouse` that delivers it there.
///
/// Clamped into the grid rather than hit-tested again: this event may be
/// the `release` of a gesture that has since wandered onto a separator or
/// up into the tabline, and while the pointer is inside the grid the clamp
/// is the same translation the hit test made.
fn effect(model: &Model, input: MouseInput, grid: GridId) -> Vec<Effect> {
    if refused(model, grid) {
        return Vec::new();
    }
    let offset = model.look.grid_offset();
    let row = input
        .row
        .saturating_sub(model.chrome_rows())
        .saturating_sub(offset);
    let Some((col, row)) =
        model
            .engine
            .painted_grids()
            .clamp_into(grid, input.col.saturating_sub(offset), row)
    else {
        return Vec::new();
    };
    vec![Effect::Rpc(RpcCall::InputMouse {
        button: input.button,
        action: input.action,
        modifier: input.modifier,
        grid,
        row,
        col,
    })]
}
