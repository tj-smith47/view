//! Resizing by mouse and by keyboard: the resizes a dragged border asks
//! for, the resize mode's keys, and the one path a sidebar's new share
//! takes to the screen.

use crate::grid::registry::BorderAxis;
use crate::model::{BorderGrip, Focus, Model, MouseCapture, OverlayKind, ResizeMode, Resized};
use crate::msg::{Effect, MouseInput, RpcCall};
use crate::native::geometry::{clamp_panel_width, NativeSurface, PANEL_WIDTH_STEP_PCT};
use crate::native::placement::LayoutReport;

/// The share of the grid one resize-mode step moves a window by, in
/// percent.
const WINDOW_STEP_PCT: u32 = 5;

/// The largest count resize mode keeps, so a held digit cannot overflow it.
const MAX_COUNT: u32 = 9999;

/// Answers one event of a border drag: a `drag` whose whole-cell distance
/// from the press changed resizes, and every other event does nothing.
pub(super) fn drag(model: &mut Model, input: &MouseInput, grip: BorderGrip) -> Vec<Effect> {
    if input.action != "drag" {
        return Vec::new();
    }
    let at = match grip.axis {
        BorderAxis::Columns => input.col,
        BorderAxis::Rows => input.row,
    };
    let delta = i32::from(at) - i32::from(grip.pressed_at);
    let Some(size) = grip.size_at(delta) else {
        return Vec::new();
    };
    model.capture_mouse(MouseCapture::Border(BorderGrip {
        moved: delta,
        ..grip
    }));
    match grip.resized {
        Resized::Window(win) => vec![Effect::Rpc(RpcCall::SetWindowSize {
            win: win.0,
            width: (grip.axis == BorderAxis::Columns).then_some(size),
            height: (grip.axis == BorderAxis::Rows).then_some(size),
            generation: model.surfaces.next_layout_generation(),
        })],
        Resized::Sidebar(surface) => set_sidebar_share(model, surface, size),
    }
}

/// Sets `surface`'s share to `pct`, clamped to the sidebar range, and
/// resizes its window when it has one.
pub(super) fn set_sidebar_share(
    model: &mut Model,
    surface: NativeSurface,
    pct: u16,
) -> Vec<Effect> {
    match surface {
        NativeSurface::Tree => {
            if !model.set_tree_width(pct) {
                return Vec::new();
            }
            model.dirty = true;
            super::surfaces::resize_windowed_tree(model)
        }
        NativeSurface::Agent => {
            if !model.set_ai_panel_width(pct) {
                return Vec::new();
            }
            model.dirty = true;
            super::surfaces::resize_windowed_agent(model)
        }
        NativeSurface::Notifications
        | NativeSurface::Image
        | NativeSurface::Media
        | NativeSurface::Browser => super::surfaces::resize_windowed_share(model, surface, pct),
        NativeSurface::Palette => Vec::new(),
    }
}

/// Sizes each windowed sidebar again from its share of the grid nvim has
/// just laid its windows in, for the sidebars whose axis changed from
/// `before`, the grid's size ahead of the resize. nvim keeps a sidebar's
/// window at its cells across a terminal resize, so a sidebar sized once
/// kept them on every later size. The cells a sidebar takes back or gives
/// up are shared over every other window on its row or column as
/// [`RpcCall::SpreadWindowSize`] shares them: by count where they stand as
/// nvim's `<C-w>=` lays them out, and in proportion to their sizes
/// otherwise. A sidebar a zoom the `window zoom` verb made squeezes stays
/// squeezed, so the zoom stands. A sidebar on a tabpage nvim is not
/// showing is sized once nvim reports that tabpage ([`reshare_shown`]):
/// nvim lays a hidden tabpage out at the new size only when it is entered.
/// A sidebar whose open is unanswered has no window view knows of, and is
/// sized once the answer and its placement are both in
/// ([`reshare_opened`]).
pub(super) fn reshare_windowed_sidebars(model: &mut Model, before: (u16, u16)) -> Vec<Effect> {
    let after = model.engine.grids().global().size();
    let mut sized: Vec<crate::native::geometry::Anchor> = Vec::new();
    let mut effects = Vec::new();
    for surface in [
        NativeSurface::Tree,
        NativeSurface::Agent,
        NativeSurface::Notifications,
        NativeSurface::Image,
        NativeSurface::Media,
        NativeSurface::Browser,
    ] {
        let layout = model.surfaces.layout(surface);
        let vertical = crate::msg::WinSplit::for_anchor(layout.anchor).is_vertical();
        let (from, to) = if vertical {
            (before.0, after.0)
        } else {
            (before.1, after.1)
        };
        // sidebars stacked on one edge share one column or row, which one
        // request sizes
        if !model.surfaces.windowed(surface)
            || from == to
            || sized.contains(&layout.anchor)
            || super::window_verbs::zoom_squeezes(model, surface)
        {
            continue;
        }
        let grids = model.engine.grids();
        let window = grids.native_window(surface);
        if window.is_some_and(|win| grids.window_slot(win).is_none())
            || window.is_none() && model.surfaces.pending_open(surface)
        {
            if !model.surfaces.reshare.contains(&surface) {
                model.surfaces.reshare.push(surface);
            }
            continue;
        }
        if let Some(call) = super::surfaces::window_size_call(model, surface, layout.size, true) {
            sized.push(layout.anchor);
            effects.push(call);
        }
    }
    effects
}

/// Whether a windowed surface set aside by a terminal resize still has its
/// open unanswered. The note nvim took of the sizes ahead of that resize is
/// kept until then ([`reshare_opened`]).
pub(super) fn awaits_open(model: &Model) -> bool {
    model
        .surfaces
        .reshare
        .iter()
        .any(|&surface| model.surfaces.pending_open(surface))
}

/// Sizes `surface` from its share once its open, which a terminal resize
/// found unanswered, is answered with a window nvim shows, where that
/// window stands off its share. An open that ends with no window sizes
/// nothing. Where no call follows, the note nvim took of the sizes ahead of
/// the resize is dropped, as it is for a resize no spread follows. A window
/// on a hidden tabpage waits for [`reshare_shown`].
pub(super) fn reshare_opened(model: &mut Model, surface: NativeSurface) -> Vec<Effect> {
    if !model.surfaces.reshare.contains(&surface) {
        return Vec::new();
    }
    let grids = model.engine.grids();
    let window = grids.native_window(surface);
    let slot = window.and_then(|win| grids.window_slot(win));
    if window.is_some() && slot.is_none() {
        return Vec::new();
    }
    model.surfaces.reshare.retain(|&waiting| waiting != surface);
    let mut effects = Vec::new();
    if let Some((_, _, width, height)) = slot {
        let size = model.surfaces.layout(surface).size;
        let grid = model.engine.grids().global().size();
        let (columns, rows) = super::surfaces::share_cells(model, surface, size, grid);
        let off = columns.is_some_and(|cells| cells != width)
            || rows.is_some_and(|cells| cells != height);
        if off
            && model.surfaces.windowed(surface)
            && !super::window_verbs::zoom_squeezes(model, surface)
        {
            effects.extend(super::surfaces::window_size_call(
                model, surface, size, true,
            ));
        }
    }
    if !spreads(&effects) && !awaits_open(model) {
        let (width, height) = model.engine.grids().global().size();
        effects.push(Effect::Rpc(RpcCall::ForgetResize { width, height }));
    }
    effects
}

/// Retires `surface`'s open in flight for a close or a retile that moved
/// the surface on first, and ends a terminal resize's wait on that open
/// ([`reshare_opened`]). The window's claim is released first, so the
/// note nvim took ahead of the resize is dropped where no other open is
/// awaited.
pub(super) fn retire_open(model: &mut Model, surface: NativeSurface) -> Vec<Effect> {
    model.surfaces.cancel_pending_open(surface);
    reshare_opened(model, surface)
}

/// Whether `effects` carries a [`RpcCall::SpreadWindowSize`], the call
/// that reads the note nvim keeps of the sizes ahead of a resize.
pub(super) fn spreads(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Rpc(RpcCall::SpreadWindowSize { .. })))
}

/// Sizes from its share each surface a terminal resize found on a hidden
/// tabpage, at the first layout nvim reports with its window in it, where
/// the window stands off its share. The cells are shared over every other
/// window on its row or column as [`RpcCall::SpreadWindowSize`] shares
/// them, from their sizes before the resize: by count where they stood as
/// nvim's `<C-w>=` lays them out, and in proportion to those sizes
/// otherwise.
pub(super) fn reshare_shown(model: &mut Model, report: &LayoutReport) -> Vec<Effect> {
    let mut effects = Vec::new();
    for surface in std::mem::take(&mut model.surfaces.reshare) {
        let Some(win) = model.engine.grids().native_window(surface) else {
            // an unanswered open is sized once its window is known
            if model.surfaces.pending_open(surface) {
                model.surfaces.reshare.push(surface);
            }
            continue;
        };
        let Some(now) = report.windows.iter().find(|window| window.win == win.0) else {
            model.surfaces.reshare.push(surface);
            continue;
        };
        let size = model.surfaces.layout(surface).size;
        let Some((_, width, height)) = super::surfaces::share_size(model, surface, size) else {
            continue;
        };
        let off = width.is_some_and(|cells| cells != now.width)
            || height.is_some_and(|cells| cells != now.height);
        if !off
            || !model.surfaces.windowed(surface)
            || super::window_verbs::zoom_squeezes(model, surface)
        {
            continue;
        }
        effects.extend(super::surfaces::window_size_call(
            model, surface, size, true,
        ));
    }
    effects
}

/// Takes `cells`, where `surface`'s window stands along its axis, as its
/// share of `extent`, the grid's size along that axis, where they are not
/// the cells its share gives. A size view asked for and has not seen
/// answered yet is skipped.
pub(super) fn keep_size_set_in_nvim(
    model: &mut Model,
    surface: NativeSurface,
    cells: u16,
    extent: u16,
) {
    let layout = model.surfaces.layout(surface);
    if extent == 0
        || surface == NativeSurface::Palette
        || model.surfaces.awaits_size(surface)
        || cells == crate::native::geometry::share(extent, layout.size).max(1)
    {
        return;
    }
    let pct = pct_for_cells(cells, extent);
    match surface {
        NativeSurface::Tree => {
            model.set_tree_width(pct);
        }
        NativeSurface::Agent => {
            model.set_ai_panel_width(pct);
        }
        NativeSurface::Notifications
        | NativeSurface::Palette
        | NativeSurface::Image
        | NativeSurface::Media
        | NativeSurface::Browser => {}
    }
    model.surfaces.set_layout(
        surface,
        crate::native::geometry::SurfaceLayout::new(layout.placement, layout.anchor, pct),
    );
    super::surfaces::sync_stacked_siblings(model, surface, layout.anchor, pct);
}

/// The percent of `extent` stored for a sidebar nvim sized to `cells`: the
/// smallest whose share is `cells`, or, where one percent of `extent` is
/// more than one cell and none is, the largest whose share stays under it.
/// A width outside the sidebar's percent range is stored at the nearer
/// bound, so one narrower than the narrowest share reopens wider than nvim
/// left it.
fn pct_for_cells(cells: u16, extent: u16) -> u16 {
    let smallest = (u32::from(cells) * 100).div_ceil(u32::from(extent));
    let smallest = u16::try_from(smallest).unwrap_or(u16::MAX);
    let pct = if crate::native::geometry::share(extent, smallest) == cells {
        smallest
    } else {
        smallest.saturating_sub(1)
    };
    clamp_panel_width(i64::from(pct))
}

/// Notes the cells a placement of `grid`'s window reports, which answer a
/// size view asked for.
pub(super) fn note_sidebar_placed(model: &mut Model, grid: crate::grid::registry::GridId) {
    let Some(surface) = model.engine.grids().native_surface(grid) else {
        return;
    };
    let vertical =
        crate::msg::WinSplit::for_anchor(model.surfaces.layout(surface).anchor).is_vertical();
    let slot = model
        .engine
        .grids()
        .native_window(surface)
        .and_then(|win| model.engine.grids().window_slot(win));
    let Some((_, _, width, height)) = slot else {
        return;
    };
    let cells = if vertical { width } else { height };
    let _ = model.surfaces.placed_at(surface, cells);
}

/// What resize mode resizes from where the keyboard is: `Some(None)` for
/// nvim's current window, the sidebar for a focused one, and `None` where
/// the keyboard is in anything else.
fn target(model: &Model) -> Option<Option<NativeSurface>> {
    match model.focus() {
        Focus::Engine => Some(None),
        Focus::Pane(
            surface @ (NativeSurface::Tree
            | NativeSurface::Agent
            | NativeSurface::Notifications
            | NativeSurface::Image
            | NativeSurface::Media
            | NativeSurface::Browser),
        ) => Some(Some(surface)),
        Focus::Native(_) => match model.focused_overlay().map(|overlay| &overlay.kind) {
            Some(OverlayKind::Tree(_)) => Some(Some(NativeSurface::Tree)),
            Some(OverlayKind::Ai) => Some(Some(NativeSurface::Agent)),
            _ => None,
        },
        _ => None,
    }
}

/// Enters resize mode on whatever holds the keyboard, when that is a
/// window or a sidebar.
pub(super) fn enter(model: &mut Model) -> Vec<Effect> {
    if let Some(sidebar) = target(model) {
        model.set_resize_mode(Some(ResizeMode { sidebar, count: 0 }));
    }
    Vec::new()
}

/// Answers `notation` while resize mode holds the keyboard, or `None` when
/// the mode is off or the key left it, and the key goes on to its usual
/// handling.
pub(super) fn key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    let mode = model.resize_mode()?;
    // focus that moved with no key of the mode's own (a click, a surface
    // closing) takes the mode's target with it
    if target(model) != Some(mode.sidebar) {
        model.set_resize_mode(None);
        return None;
    }
    let digit = notation
        .parse::<u32>()
        .ok()
        .filter(|&d| notation.len() == 1 && (d != 0 || mode.count != 0));
    if let Some(digit) = digit {
        let count = mode.count.saturating_mul(10).saturating_add(digit);
        model.set_resize_mode(Some(ResizeMode {
            count: count.min(MAX_COUNT),
            ..mode
        }));
        return Some(Vec::new());
    }
    let (axis, grow) = match notation {
        "h" | "<Left>" => (BorderAxis::Columns, false),
        "l" | "<Right>" => (BorderAxis::Columns, true),
        "j" | "<Down>" => (BorderAxis::Rows, false),
        "k" | "<Up>" => (BorderAxis::Rows, true),
        "=" => {
            model.set_resize_mode(Some(ResizeMode { count: 0, ..mode }));
            return Some(vec![input("<C-w>=")]);
        }
        "<Esc>" | "<CR>" | "q" => {
            model.set_resize_mode(None);
            return Some(Vec::new());
        }
        _ => {
            model.set_resize_mode(None);
            return None;
        }
    };
    model.set_resize_mode(Some(ResizeMode { count: 0, ..mode }));
    let steps = mode.count.max(1);
    Some(match mode.sidebar {
        None => window_step(model, axis, grow, steps),
        Some(surface) if model.sidebar_axis(surface) == axis => {
            step_sidebar(model, surface, grow, steps)
        }
        Some(_) => Vec::new(),
    })
}

/// Steps `surface`'s share `steps` notches wider or narrower, clamped to
/// the sidebar range, with the share stored and the window resized once.
pub(super) fn step_sidebar(
    model: &mut Model,
    surface: NativeSurface,
    grow: bool,
    steps: u32,
) -> Vec<Effect> {
    let step = i64::from(PANEL_WIDTH_STEP_PCT) * i64::from(steps);
    let share = i64::from(model.sidebar_share(surface));
    let pct = clamp_panel_width(if grow { share + step } else { share - step });
    set_sidebar_share(model, surface, pct)
}

/// nvim's own resize command for its current window, `steps` steps of
/// [`WINDOW_STEP_PCT`] of the grid along `axis`, one cell at least.
fn window_step(model: &Model, axis: BorderAxis, grow: bool, steps: u32) -> Vec<Effect> {
    let (columns, rows) = model.engine.grids().global().size();
    let dimension = match axis {
        BorderAxis::Columns => columns,
        BorderAxis::Rows => rows,
    };
    let cells = (u32::from(dimension) * WINDOW_STEP_PCT / 100).max(1) * steps;
    let command = match (axis, grow) {
        (BorderAxis::Columns, true) => "<C-w>>",
        (BorderAxis::Columns, false) => "<C-w><lt>",
        (BorderAxis::Rows, true) => "<C-w>+",
        (BorderAxis::Rows, false) => "<C-w>-",
    };
    vec![input(&format!("{cells}{command}"))]
}

fn input(notation: &str) -> Effect {
    Effect::Rpc(RpcCall::Input {
        notation: notation.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::pct_for_cells;
    use crate::native::geometry::{share, MAX_PANEL_WIDTH_PCT, MIN_PANEL_WIDTH_PCT};

    /// A sidebar nvim sized reopens at the cells nvim gave it, at every
    /// extent from 80 to 300 and every width from 15 to 70 percent. Past
    /// 100 cells one percent is more than one cell, so some widths no
    /// percent reproduces; those reopen at the widest share under them, and
    /// no such width exists at 100 cells or fewer. A width outside the
    /// range reopens at the nearer bound's share.
    #[test]
    fn a_width_set_in_nvim_reopens_at_the_same_cells() {
        let percents = MIN_PANEL_WIDTH_PCT..=MAX_PANEL_WIDTH_PCT;
        for extent in 80..=300 {
            let reachable: Vec<u16> = percents.clone().map(|p| share(extent, p)).collect();
            let skips = reachable
                .windows(2)
                .any(|pair| matches!(pair, [a, b] if b - a > 1));
            if extent <= 100 {
                assert!(!skips, "one percent of {extent} skips a cell");
            }
            let narrowest = share(extent, MIN_PANEL_WIDTH_PCT);
            let widest = share(extent, MAX_PANEL_WIDTH_PCT);
            for cells in 1..narrowest {
                let pct = pct_for_cells(cells, extent);
                assert_eq!(pct, MIN_PANEL_WIDTH_PCT, "{cells} cells of {extent}");
            }
            for cells in widest + 1..=extent {
                let pct = pct_for_cells(cells, extent);
                assert_eq!(pct, MAX_PANEL_WIDTH_PCT, "{cells} cells of {extent}");
            }
            for cells in narrowest..=widest {
                let pct = pct_for_cells(cells, extent);
                let reopened = share(extent, pct);
                if let Some(at) = reachable.iter().position(|&c| c == cells) {
                    assert_eq!(
                        (reopened, pct),
                        (cells, MIN_PANEL_WIDTH_PCT + u16::try_from(at).unwrap_or(0)),
                        "{cells} cells of {extent}: the smallest percent giving them"
                    );
                } else {
                    let nearest = reachable.iter().filter(|&&c| c < cells).max();
                    assert!(skips, "{cells} of {extent} has no percent");
                    assert_eq!(Some(&reopened), nearest, "{cells} cells of {extent}");
                }
            }
        }
    }
}
