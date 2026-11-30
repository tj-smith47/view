//! The `window` verbs that act on the window holding the cursor, read off
//! the rects nvim's own window tree lays out: `new`, `zoom`, `fit` and
//! `flip`.

use crate::events::WinHandle;
use crate::grid::registry::{Pane, PaneKind};
use crate::model::Model;
use crate::msg::{Effect, RpcCall};
use crate::native::geometry::NativeSurface;
use crate::native::placement::{Frame, LayoutReport, WindowReport, Zoom, ZoomRecord};

/// Every window nvim's own window tree lays out, never a float or the
/// message area (both outside that tree): the ordinary buffer windows and
/// the windows view opened for its own surfaces (`PaneKind::Native`, such as
/// the tree, the agent panel or the picture viewer under `[ui] panes =
/// "tiles"`).
///
/// `zoom` reads this list, so it acts on a surface's window as on any other.
fn laid_out_panes(model: &Model) -> Vec<Pane> {
    model
        .engine
        .grids()
        .panes_in_z_order()
        .into_iter()
        // the global grid always sorts first in `panes_in_z_order` and
        // always carries `PaneKind::Window`, standing for the chrome under
        // every real window and owning no tile -- the desktop
        // chords and the `window` verbs both need `ext_multigrid` for the
        // rects they read regardless, so its absence here costs nothing a
        // session without multigrid could have used
        .filter(|pane| {
            pane.id != crate::grid::registry::GLOBAL_GRID
                && matches!(pane.kind, PaneKind::Window | PaneKind::Native { .. })
        })
        .collect()
}

/// The ordinary buffer windows among [`laid_out_panes`], without the
/// windows of view's own surfaces: `new`, `fit` and `flip` read rects off
/// this list, because a split, a fit or a flip means nothing on a surface's
/// scratch window, and a sidebar counted here makes `flip` treat a
/// sidebar-plus-one-buffer layout as the two-pane pair it answers to.
fn tiled_panes(model: &Model) -> Vec<Pane> {
    laid_out_panes(model)
        .into_iter()
        .filter(|pane| pane.kind == PaneKind::Window)
        .collect()
}

/// The focused tile's own rect, `None` while the cursor sits somewhere
/// [`tiled_panes`] does not cover (a float, the message area, a surface's
/// window).
fn focused_tile_rect(model: &Model) -> Option<(u16, u16, u16, u16)> {
    let grid = model.engine.grids().focused_window_grid()?;
    tiled_panes(model)
        .into_iter()
        .find(|pane| pane.id == grid)
        .map(|pane| pane.slot)
}

/// Each windowed surface whose window is one of `wins`. A surface on a
/// tabpage not shown is left out: nvim places its window only once that
/// tabpage is shown again.
fn surfaces_in(model: &Model, wins: &[u64]) -> Vec<NativeSurface> {
    NativeSurface::ALL
        .into_iter()
        .filter(|&surface| {
            model.surfaces.windowed(surface)
                && model
                    .engine
                    .grids()
                    .native_window(surface)
                    .is_some_and(|win| wins.contains(&win.0))
        })
        .collect()
}

/// Each windowed surface whose window is one of `wins` ([`surfaces_in`]),
/// its window and the cells its share of a grid of `extent` gives it.
fn share_sizes(
    model: &Model,
    wins: &[u64],
    extent: (u16, u16),
) -> Vec<(u64, Option<u16>, Option<u16>)> {
    surfaces_in(model, wins)
        .into_iter()
        .filter_map(|surface| {
            super::surfaces::share_size_in(
                model,
                surface,
                model.surfaces.layout(surface).size,
                extent,
            )
        })
        .collect()
}

/// Sets each window of `sizes` that stood in `record`'s layout before the
/// zoom back to the cells it stood at then, on the axes `sizes` gives it,
/// while the zoom stands on the screen it was made on: a fit or a config's
/// resize can leave a surface off its share, and the same keys with no
/// zoom leave it there.
fn stood_before(record: &ZoomRecord, sizes: &mut [(u64, Option<u16>, Option<u16>)]) {
    if record.screen != record.zoomed_on {
        return;
    }
    for (win, width, height) in sizes.iter_mut() {
        if let Some((w, h)) = size_in(&record.before, *win) {
            *width = width.map(|_| w);
            *height = height.map(|_| h);
        }
    }
}

/// Each windowed surface whose window is one of `wins` ([`surfaces_in`]),
/// its window and the cells its share gives it, as the press carries them.
fn press_sizes(model: &Model, wins: &[u64]) -> Vec<(u64, Option<u16>, Option<u16>)> {
    surfaces_in(model, wins)
        .into_iter()
        .filter_map(|surface| {
            super::surfaces::share_size(model, surface, model.surfaces.layout(surface).size)
        })
        .collect()
}

/// The windows among `wins` that view opened for its own surfaces.
fn surface_windows(model: &Model, wins: &[u64]) -> Vec<u64> {
    surfaces_in(model, wins)
        .into_iter()
        .filter_map(|surface| model.engine.grids().native_window(surface))
        .map(|win| win.0)
        .collect()
}

/// Whether the zoom `record` ended in `report` with only view's own
/// surface windows changed since the press: one or more of them closed,
/// and as many windows or fewer came, at least one, each a surface's,
/// while the zoomed window is still there and nvim still keeps the zoom.
/// nvim reports the layout before view places a window it opened, so a
/// surface whose open is still on its way counts for one window come.
fn surfaces_changed(model: &Model, record: &ZoomRecord, report: &LayoutReport) -> bool {
    let gone: Vec<u64> = record
        .before
        .iter()
        .map(|&(win, ..)| win)
        .filter(|&win| !report.windows.iter().any(|window| window.win == win))
        .collect();
    let came: Vec<u64> = report
        .windows
        .iter()
        .map(|window| window.win)
        .filter(|&win| size_in(&record.before, win).is_none())
        .collect();
    report.zoom == record.win.0
        && !came.is_empty()
        && came.len() <= gone.len()
        && !gone.contains(&record.win.0)
        && gone.iter().all(|win| record.surfaces.contains(win))
        && came.len()
            <= surface_windows(model, &came).len()
                + NativeSurface::ALL
                    .into_iter()
                    .filter(|&surface| model.surfaces.pending_open(surface))
                    .count()
}

/// The sizes the press that puts the zoom `record` back carries once a
/// surface window opened again in `report` ([`surfaces_changed`]): every
/// surface window at its share, a window nvim opened for a surface view
/// has not placed yet among them. That window is listed whatever its
/// size, since nvim reads a listed window that came as the one that went.
fn reopened_sizes(
    model: &Model,
    record: &ZoomRecord,
    report: &LayoutReport,
) -> Vec<(u64, Option<u16>, Option<u16>)> {
    let wins: Vec<u64> = report.windows.iter().map(|window| window.win).collect();
    let mut sizes = press_sizes(model, &wins);
    let unplaced: Vec<u64> = wins
        .into_iter()
        .filter(|&win| {
            size_in(&record.before, win).is_none() && !sizes.iter().any(|size| size.0 == win)
        })
        .collect();
    let opening: Vec<NativeSurface> = NativeSurface::ALL
        .into_iter()
        .filter(|&surface| model.surfaces.pending_open(surface))
        .collect();
    for &win in &unplaced {
        let (width, height) = match (unplaced.as_slice(), opening.as_slice()) {
            ([_], &[surface]) => super::surfaces::share_cells(
                model,
                surface,
                model.surfaces.layout(surface).size,
                model.engine.grids().global().size(),
            ),
            _ => (None, None),
        };
        sizes.push((win, width, height));
    }
    sizes
}

/// The call that ends a zoom nvim keeps on its current tabpage and that
/// ended outside the press, setting each windowed surface whose window is
/// one of `wins` back to its share of a grid of `extent`: every other
/// window is evened out around the surfaces, the way nvim's own `<C-w>=`
/// spreads a layout whose surfaces stand at their shares, and never goes
/// back to the size the zoom saved. A bare size request takes all the
/// cells from the window beside the surface. None when no such surface
/// has a window.
fn put_back_calls(model: &mut Model, wins: &[u64], extent: (u16, u16)) -> Vec<Effect> {
    let sizes = share_sizes(model, wins, extent);
    if sizes.is_empty() {
        return Vec::new();
    }
    vec![Effect::Rpc(RpcCall::EvenOutZoom {
        generation: model.surfaces.next_layout_generation(),
        sizes,
    })]
}

/// The call that ends a zoom whose window closed: the layout changed, so
/// nvim evens the windows out around each windowed surface on the tabpage
/// at its share, and a window that holds `winfixwidth` or `winfixheight`
/// goes back to the size the zoom saved, which evening out leaves alone.
fn put_back_after_close(model: &mut Model, report: &LayoutReport) -> Vec<Effect> {
    let wins: Vec<u64> = report.windows.iter().map(|window| window.win).collect();
    vec![Effect::Rpc(RpcCall::EvenOutZoom {
        generation: model.surfaces.next_layout_generation(),
        sizes: share_sizes(model, &wins, model.engine.grids().global().size()),
    })]
}

/// Whether a zoom the `window zoom` verb made and nvim shows squeezed
/// `surface`'s window: the window a terminal resize leaves alone, since the
/// second press scales the layout the zoom saved to the new screen.
pub(super) fn zoom_squeezes(model: &Model, surface: NativeSurface) -> bool {
    let Some(win) = model.engine.grids().native_window(surface) else {
        return false;
    };
    model.surfaces.zooms.iter().any(|record| {
        record.stage == Zoom::Shown
            && match (
                size_in(&record.before, win.0),
                size_in(&record.shown, win.0),
            ) {
                (Some(before), Some(shown)) => shown.0 < before.0 || shown.1 < before.1,
                _ => false,
            }
    })
}

/// Every tiled window in `report`, its columns and its rows.
fn sizes_in(report: &LayoutReport) -> Vec<(u64, u16, u16)> {
    report
        .windows
        .iter()
        .map(|window| (window.win, window.width, window.height))
        .collect()
}

/// The columns and rows the tiled windows in `report` cover.
fn screen_of(report: &LayoutReport) -> (u32, u32) {
    report
        .windows
        .iter()
        .fold((0, 0), |(columns, rows), window| {
            (
                columns.max(span(window, true).1),
                rows.max(span(window, false).1),
            )
        })
}

/// The columns and rows `win` has in `sizes`.
fn size_in(sizes: &[(u64, u16, u16)], win: u64) -> Option<(u16, u16)> {
    sizes
        .iter()
        .find(|(id, ..)| *id == win)
        .map(|&(_, width, height)| (width, height))
}

/// The cells `window` covers on the screen nvim lays out, as `[from, to)`:
/// its columns (`across`) or its rows.
fn span(window: &WindowReport, across: bool) -> (u32, u32) {
    let (start, len) = if across {
        (window.col, window.width)
    } else {
        (window.row, window.height)
    };
    (u32::from(start), u32::from(start) + u32::from(len))
}

/// Whether `a` and `b` share a column (`across`) or a row.
fn overlap(a: &WindowReport, b: &WindowReport, across: bool) -> bool {
    let ((a_from, a_to), (b_from, b_to)) = (span(a, across), span(b, across));
    a_from < b_to && b_from < a_to
}

/// Whether `window` grew past where the zoom `record` left it, as
/// `(wider, taller)`: larger than in nvim's answer to the press. A window
/// the cursor has entered since may grow to `winwidth`/`winheight`, and a
/// window sharing a column with it (for width) or a row (for height) by as
/// much as the entered window grew: nvim grows the entered window's frame,
/// so the windows stacked with it widen beside it, and one spanning a row
/// of windows widens by the same columns. A window the answer did not list
/// grew on both.
fn grown(record: &ZoomRecord, report: &LayoutReport, window: &WindowReport) -> (bool, bool) {
    let Some(shown) = size_in(&record.shown, window.win) else {
        return (true, true);
    };
    let bound = |across: bool| {
        let pick = |size: (u16, u16)| if across { size.0 } else { size.1 };
        let own = pick(shown);
        report
            .windows
            .iter()
            .filter(|entered| {
                record.entered.contains(&entered.win) && overlap(entered, window, across)
            })
            .filter_map(|entered| {
                if entered.win == window.win {
                    return Some(pick(report.focus));
                }
                let was = pick(size_in(&record.shown, entered.win)?);
                let now = pick((entered.width, entered.height));
                Some(own.saturating_add(now.saturating_sub(was)))
            })
            .fold(own, u16::max)
    };
    (window.width > bound(true), window.height > bound(false))
}

/// Whether `window` is still where the zoom `record` left it ([`grown`] on
/// neither axis).
fn held(record: &ZoomRecord, report: &LayoutReport, window: &WindowReport) -> bool {
    grown(record, report, window) == (false, false)
}

/// Each window in `report` the press that made the zoom `record` made
/// smaller on an axis, and whether it stands at its minimum on every such
/// axis, as nvim leaves it when it fills the screen with the zoomed window
/// again after a terminal resize. A handler that evens the windows out on
/// the resize leaves them larger. The axes are the press's own: a screen
/// one row shorter for a moment, as the command line under `cmdheight=0`
/// leaves it while a command runs, shortens every window, and the windows
/// beside the zoom are not squeezed on their rows when it gives the row
/// back.
fn squeezed_to_minimum(record: &ZoomRecord, report: &LayoutReport) -> Vec<(u64, bool)> {
    report
        .windows
        .iter()
        .filter(|window| window.win != record.win.0)
        .filter_map(|window| {
            let &(_, narrower, shorter) = record
                .squeezed
                .iter()
                .find(|&&(win, ..)| win == window.win)?;
            Some((
                window.win,
                (!narrower || window.narrowest) && (!shorter || window.shortest),
            ))
        })
        .collect()
}

/// Whether window `win` of `report` grew since the zoom `record` was last
/// shown by no more, on each axis, than the cells of the windows that
/// closed since and the separator or status line each leaves: what nvim
/// hands the window beside a surface window that closes. A window closed
/// in a row hands its columns and one closed in a column its rows, as it
/// stood in `previous`; one `previous` does not place hands both. The cells
/// the tiled area gained since count too: view's top row leaving with the
/// surface grows the grid in the same report as the close.
fn handed_out(
    record: &ZoomRecord,
    previous: Option<&LayoutReport>,
    report: &LayoutReport,
    win: u64,
) -> bool {
    let gone: Vec<(u16, u16, (bool, bool))> = record
        .shown
        .iter()
        .filter(|&&(shown, ..)| !report.windows.iter().any(|window| window.win == shown))
        .map(|&(shown, width, height)| {
            let axes = previous
                .and_then(|previous| closes_across(previous, shown))
                .unwrap_or((true, true));
            (width, height, axes)
        })
        .collect();
    let screen = screen_of(report);
    let room = |across: bool| -> u32 {
        let gained = if across {
            screen.0.saturating_sub(record.screen.0)
        } else {
            screen.1.saturating_sub(record.screen.1)
        };
        gone.iter()
            .filter(|&&(.., (columns, rows))| if across { columns } else { rows })
            .map(|&(width, height, _)| u32::from(if across { width } else { height }) + 1)
            .sum::<u32>()
            + gained
    };
    let (Some(shown), Some(now)) = (
        size_in(&record.shown, win),
        report.windows.iter().find(|window| window.win == win),
    ) else {
        return false;
    };
    !gone.is_empty()
        && u32::from(now.width.saturating_sub(shown.0)) <= room(true)
        && u32::from(now.height.saturating_sub(shown.1)) <= room(false)
}

/// Whether window `win` of `report` stands in a row, and whether in a
/// column: the axes its close hands cells on, which is the frame the report
/// names for it. `None` for a window alone on its tabpage, which nvim's
/// `winlayout()` holds in no frame.
fn closes_across(report: &LayoutReport, win: u64) -> Option<(bool, bool)> {
    match report
        .windows
        .iter()
        .find(|window| window.win == win)?
        .frame?
    {
        Frame::Row => Some((true, false)),
        Frame::Column => Some((false, true)),
    }
}

/// Whether the zoom `record` still stands in `report`: nvim still keeps it,
/// its window is still on the tabpage beside another tiled window, and
/// every other window is where the zoom left it.
fn zoom_stands(record: &ZoomRecord, report: &LayoutReport) -> bool {
    report.zoom == record.win.0
        && report
            .windows
            .iter()
            .any(|window| window.win == record.win.0)
        && report
            .windows
            .iter()
            .any(|window| window.win != record.win.0)
        && report
            .windows
            .iter()
            .filter(|window| window.win != record.win.0)
            .all(|window| held(record, report, window))
}

/// Whether `filled` takes every column (`across`) or every row of the
/// tabpage it can: some window lies beside it on that axis, and each one
/// that does sits at its minimum on that axis. A window above or below it
/// shares its columns, and one beside it its rows, so neither is read. A
/// window beside it at its minimum on the other axis alone leaves it short
/// of filling.
fn fills(report: &LayoutReport, filled: &WindowReport, across: bool) -> bool {
    let mut beside = report
        .windows
        .iter()
        .filter(|window| !overlap(filled, window, across))
        .peekable();
    beside.peek().is_some()
        && beside.all(|window| {
            if across {
                window.narrowest
            } else {
                window.shortest
            }
        })
}

/// Whether the person zoomed another window by hand over the zoom
/// `record`: its window is still on the tabpage, and another window fills
/// the tabpage ([`fills`]) on each axis some window grew on. A `<C-w>|`
/// zooms on width alone, so the windows stacked with the one it widens
/// keep their rows, in a nested layout as in a flat one.
fn zoomed_elsewhere(record: &ZoomRecord, report: &LayoutReport) -> bool {
    if !report
        .windows
        .iter()
        .any(|window| window.win == record.win.0)
    {
        return false;
    }
    // a window opened since the zoom is a split's, which fills the zoomed
    // window's cells by no hand of the person's
    let other = |window: &&WindowReport| {
        window.win != record.win.0 && size_in(&record.shown, window.win).is_some()
    };
    let (wider, taller) = report
        .windows
        .iter()
        .filter(other)
        .map(|window| grown(record, report, window))
        .fold((false, false), |(w, h), (gw, gh)| (w || gw, h || gh));
    (wider || taller)
        && report.windows.iter().filter(other).any(|filled| {
            (!wider || fills(report, filled, true)) && (!taller || fills(report, filled, false))
        })
}

/// Whether `report` carries every window the zoom `record` laid out and
/// one window more: a split made while the zoom stood.
fn split_since(record: &ZoomRecord, report: &LayoutReport) -> bool {
    let came = report
        .windows
        .iter()
        .filter(|window| size_in(&record.shown, window.win).is_none())
        .count();
    came == 1
        && record
            .shown
            .iter()
            .all(|&(win, ..)| report.windows.iter().any(|window| window.win == win))
}

/// The windows in `report` the zoom `record` made smaller and that are
/// still where it left them.
fn squeezed_by(record: &ZoomRecord, report: &LayoutReport) -> Vec<u64> {
    report
        .windows
        .iter()
        .filter(|window| {
            let shrank = match (
                size_in(&record.before, window.win),
                size_in(&record.shown, window.win),
            ) {
                (Some(before), Some(shown)) => shown.0 < before.0 || shown.1 < before.1,
                _ => false,
            };
            window.win != record.win.0 && shrank && held(record, report, window)
        })
        .map(|window| window.win)
        .collect()
}

/// Reads nvim's report of its current tabpage's layout: where each zoom
/// the `window zoom` verb made on that tabpage stands, the calls that
/// follow from it, and a size the person gave one of view's surfaces in
/// nvim ([`adopt_hand_sizes`]). A report older than a zoom's last press
/// leaves that zoom as it is.
///
/// The first report answering a press that zoomed shows the zoom when nvim
/// keeps one, around the window nvim zoomed: nvim's current window, which a
/// window switch view had not drawn when the press was made leaves another
/// than the one the press read. That report drops the record when the press
/// evened the windows out instead, and a zoom around a window view has not
/// laid out is dropped in nvim as well, unless that window may be one view
/// is opening for a surface ([`opening`]): that zoom is shown once the
/// window is placed ([`follow_zooms`]). The report answering a press that
/// puts the layout back drops the record. A zoom shown stands while nvim
/// keeps it, its window is on the tabpage beside another tiled window and
/// every other window stays no larger than the zoom left it ([`grown`]).
/// nvim reports it gone at a `<C-w>=` it reads, which can move nothing. A
/// report that still carries the zoom over the same windows, with every
/// window the zoom squeezed still at its minimum, is where the zoom stands
/// from then on, whatever the size of the screen: nvim fills a screen of
/// another size with the zoomed window again, and a global status line or
/// a winbar raises a squeezed window's minimum. A config that evens the
/// tabpage out on a resize ends the zoom.
///
/// A zoom that ends outside the verb (the person's own `<C-w>=`, a resize
/// by hand, a split, or a resize the config evened out, at once or from a
/// scheduled callback) puts each surface it squeezed and that is still
/// squeezed back at its share, and evens the windows around it out
/// ([`put_back_calls`]). A split that ends it, with every window the zoom
/// laid out still there ([`split_since`]), puts back every surface the zoom
/// squeezed, since the split's own evening out can leave a surface at no
/// minimum, and is put back on a tabpage with no surface as well. Closing
/// the zoomed window evens out every window left, with every surface on the
/// tabpage at its share. When the person
/// zoomed another window by hand, on width, on height or on both, or no
/// surface is left squeezed, the zoom's saved layout is only dropped in
/// nvim. A zoom over the one tiled window left, as `:only` leaves it, has
/// no window beside it to put back, so it ends that way too.
///
/// A surface window closing while the zoom stands leaves it standing while
/// every window it squeezed is still at its minimum, whatever the columns
/// or rows the closed window handed the others, or grew by no more than
/// those cells ([`handed_out`]). A zoom that ends when a surface
/// window that closed since opens again, with no other window changed
/// ([`surfaces_changed`]), is put back as the second press puts it back,
/// the window the surface opened again in standing for the one it closed.
pub(super) fn on_layout(model: &mut Model, report: &LayoutReport) -> Vec<Effect> {
    model.surfaces.note_report(report.generation);
    let previous = model.surfaces.last_report.replace(report.clone());
    let mut calls = Vec::new();
    let mut kept = Vec::new();
    let mut ended = false;
    for mut record in std::mem::take(&mut model.surfaces.zooms) {
        if record.generation > report.generation || record.tab.is_some_and(|tab| tab != report.tab)
        {
            kept.push(record);
            continue;
        }
        match record.stage {
            // nvim reports the layout before view places a window it
            // opened, so a zoom around a surface's new window waits for
            // that window's placement
            Zoom::Asked if report.zoom != 0 => {
                if answered(model, &mut record, report) || opening(model, report.zoom) {
                    kept.push(record);
                } else {
                    ended = true;
                    calls.push(Effect::Rpc(RpcCall::ForgetZoom { win: report.zoom }));
                }
            }
            Zoom::Asked | Zoom::Restoring => ended = true,
            Zoom::Shown => {
                // nvim fills a screen of another size with the zoomed window
                // again, and a global status line or a winbar raises the
                // minimum a squeezed window stands at, so a layout with every
                // squeezed window still at its minimum is where the zoom
                // stands from then on
                if report.zoom == record.win.0
                    && report.windows.len() > 1
                    && report
                        .windows
                        .iter()
                        .any(|window| window.win == record.win.0)
                    && report
                        .windows
                        .iter()
                        .all(|window| size_in(&record.shown, window.win).is_some())
                    && record.shown.iter().all(|&(win, ..)| {
                        record.surfaces.contains(&win)
                            || report.windows.iter().any(|window| window.win == win)
                    })
                    && squeezed_to_minimum(&record, report)
                        .iter()
                        .all(|&(win, least)| {
                            least || handed_out(&record, previous.as_ref(), report, win)
                        })
                {
                    record.shown = sizes_in(report);
                    record.screen = screen_of(report);
                    kept.push(record);
                    continue;
                }
                if report.current != record.win.0
                    && size_in(&record.shown, report.current).is_some()
                    && !record.entered.contains(&report.current)
                {
                    record.entered.push(report.current);
                }
                if zoom_stands(&record, report) {
                    kept.push(record);
                    continue;
                }
                ended = true;
                if surfaces_changed(model, &record, report) {
                    let sizes = reopened_sizes(model, &record, report);
                    let generation = model.surfaces.next_layout_generation();
                    calls.push(Effect::Rpc(RpcCall::ZoomWindow {
                        generation,
                        restore: true,
                        sizes,
                    }));
                    kept.push(ZoomRecord {
                        stage: Zoom::Restoring,
                        generation,
                        ..record
                    });
                    continue;
                }
                let closed = !report
                    .windows
                    .iter()
                    .any(|window| window.win == record.win.0);
                let split = split_since(&record, report);
                let put_back = if closed {
                    put_back_after_close(model, report)
                } else if !split && zoomed_elsewhere(&record, report) {
                    Vec::new()
                } else if screen_of(report) != record.screen {
                    // every window is larger than the zoom left it on a
                    // screen of another size, so a surface still squeezed
                    // is one still at its minimum; the report comes before
                    // nvim redraws the grid at that size, so the share is
                    // taken of the size view asked for
                    let squeezed: Vec<u64> = squeezed_to_minimum(&record, report)
                        .into_iter()
                        .filter_map(|(win, least)| least.then_some(win))
                        .collect();
                    put_back_calls(model, &squeezed, model.grid_target())
                } else {
                    // a split's own evening out can give a surface the zoom
                    // squeezed its cells, and nvim's split of the layout
                    // before the zoom lays it out all the same
                    let squeezed = if split {
                        record.surfaces.clone()
                    } else {
                        squeezed_by(&record, report)
                    };
                    let mut put_back =
                        put_back_calls(model, &squeezed, model.engine.grids().global().size());
                    // the press puts back a split with no surface to size
                    // all the same
                    if split && put_back.is_empty() {
                        put_back.push(Effect::Rpc(RpcCall::EvenOutZoom {
                            generation: model.surfaces.next_layout_generation(),
                            sizes: Vec::new(),
                        }));
                    }
                    for effect in &mut put_back {
                        if let Effect::Rpc(RpcCall::EvenOutZoom { sizes, .. }) = effect {
                            stood_before(&record, sizes);
                        }
                    }
                    put_back
                };
                if put_back.is_empty() {
                    calls.push(Effect::Rpc(RpcCall::ForgetZoom { win: record.win.0 }));
                }
                calls.extend(put_back);
                // `[ui] fit_active` skips a window entered while the zoom
                // stands, so a window the action ending it entered is
                // fitted once the zoom is gone, as its entry with no zoom
                // was
                if model.fit_active
                    && previous
                        .as_ref()
                        .is_some_and(|before| before.current != report.current)
                {
                    calls.push(Effect::Rpc(RpcCall::FitEntered {
                        inset_cols: model.look.inset().1,
                    }));
                }
            }
        }
    }
    model.surfaces.zooms = kept;
    let standing = model
        .surfaces
        .zooms
        .iter()
        .any(|record| !record.tab.is_some_and(|tab| tab != report.tab));
    let entered = previous.as_ref().is_some_and(|seen| seen.tab != report.tab);
    if let Some(previous) = previous.filter(|_| !ended && !standing) {
        adopt_hand_sizes(model, &previous, report);
    }
    let reshared = super::resize::reshare_shown(model, report);
    if entered && !super::resize::spreads(&reshared) {
        let (width, height) = model.engine.grids().global().size();
        calls.push(Effect::Rpc(RpcCall::ForgetResize { width, height }));
    }
    calls.extend(reshared);
    calls
}

/// Takes the cells each windowed surface stands at in `report` as its
/// share where only it and the windows beside it moved since `previous`,
/// along its own axis: what a `:vertical resize`, a dragged separator or a
/// plugin's resize of that window does. A window opened or closed in
/// between gives no share, and nor do cells no window beside it gave up,
/// which is what a screen of another size hands out. No share is taken
/// where the surface or a window beside it is at its minimum in either
/// report: a `<C-w>|` in the window beside it, or in the surface itself,
/// squeezes the other there, which is a zoom by hand, and the cursor
/// entering the squeezed window widens it to `winwidth`, which ends no
/// such zoom. The surface comes back at the share it had. Nor is a share
/// taken where the surface stands wider than the widest share view's own
/// border grip and resize keys reach: only an nvim command puts it there,
/// and a small resize from a maximised surface is still that layout. Nor
/// is one taken from the cells a terminal resize's spread came to, which
/// are the room the row or column had. The cells answer a size view asked
/// for once nvim has reported running it.
fn adopt_hand_sizes(model: &mut Model, previous: &LayoutReport, report: &LayoutReport) {
    let ids = |layout: &LayoutReport| {
        let mut ids: Vec<u64> = layout.windows.iter().map(|window| window.win).collect();
        ids.sort_unstable();
        ids
    };
    if previous.tab != report.tab || ids(previous) != ids(report) {
        return;
    }
    let (columns, rows) = model.engine.grids().global().size();
    for surface in NativeSurface::ALL {
        let Some(win) = model.engine.grids().native_window(surface) else {
            continue;
        };
        let Some(now) = report.windows.iter().find(|window| window.win == win.0) else {
            continue;
        };
        if !model.surfaces.windowed(surface) {
            continue;
        }
        let across =
            crate::msg::WinSplit::for_anchor(model.surfaces.layout(surface).anchor).is_vertical();
        let cells = |window: &WindowReport| if across { window.width } else { window.height };
        let moved = |window: &WindowReport| {
            previous
                .windows
                .iter()
                .find(|was| was.win == window.win)
                .map_or(0, |was| i32::from(cells(window)) - i32::from(cells(was)))
        };
        let spread = model.surfaces.placed_at(surface, cells(now));
        let grew = moved(now);
        let least = |window: &WindowReport| {
            if across {
                window.narrowest
            } else {
                window.shortest
            }
        };
        let squeezed = |layout: &LayoutReport| {
            let own = layout.windows.iter().find(|window| window.win == win.0);
            own.is_some_and(|own| {
                layout.windows.iter().any(|window| {
                    (window.win == win.0 || !overlap(own, window, across)) && least(window)
                })
            })
        };
        let widest = crate::native::geometry::share(
            if across { columns } else { rows },
            crate::native::geometry::MAX_PANEL_WIDTH_PCT,
        );
        if spread || grew == 0 || cells(now) > widest || squeezed(previous) || squeezed(report) {
            continue;
        }
        let others: Vec<i32> = report
            .windows
            .iter()
            .filter(|window| window.win != win.0)
            .map(moved)
            .collect();
        if others.contains(&-grew) && others.iter().all(|&d| d == 0 || d == grew || d == -grew) {
            super::resize::keep_size_set_in_nvim(
                model,
                surface,
                cells(now),
                if across { columns } else { rows },
            );
        }
    }
}

/// Shows the zoom `record` a press made around the window nvim zoomed in
/// `report`, its first answer: nvim's current window, which after a window
/// switch view had not drawn when the press was made is another than the
/// one the press read. Answers false, with `record` left as it was, when
/// view has laid out no pane for that window.
fn answered(model: &Model, record: &mut ZoomRecord, report: &LayoutReport) -> bool {
    let zoomed = WinHandle(report.zoom);
    let Some(grid) = laid_out_panes(model)
        .into_iter()
        .map(|pane| pane.id)
        .find(|&grid| model.engine.grids().window_handle(grid) == Some(zoomed))
    else {
        return false;
    };
    record.win = zoomed;
    record.grid = grid;
    record.tab = Some(report.tab);
    record.shown = sizes_in(report);
    record.squeezed = record
        .shown
        .iter()
        .filter_map(|&(win, width, height)| {
            let (was_width, was_height) = size_in(&record.before, win)?;
            let (narrower, shorter) = (width < was_width, height < was_height);
            (narrower || shorter).then_some((win, narrower, shorter))
        })
        .collect();
    record.screen = screen_of(report);
    record.zoomed_on = record.screen;
    record.stage = Zoom::Shown;
    true
}

/// Whether `win` may be a window view is opening for one of its surfaces
/// and has not placed yet: a surface's open is on its way, or `win` is a
/// surface's window.
fn opening(model: &Model, win: u64) -> bool {
    NativeSurface::ALL.into_iter().any(|surface| {
        model.surfaces.pending_open(surface)
            || model.engine.grids().native_window(surface) == Some(WinHandle(win))
    })
}

/// Drops, at a flush, each zoom the `window zoom` verb made whose window
/// nvim has destroyed (its tabpage closed, or the window closed while
/// another tabpage was shown), and its saved layout with it. A zoom nvim
/// answered around a surface's window view had not placed yet is shown
/// once that window is placed, and dropped in nvim as well once no such
/// window is on its way.
pub(super) fn follow_zooms(model: &mut Model) -> Vec<Effect> {
    if model.surfaces.zooms.is_empty() {
        return Vec::new();
    }
    let mut calls = Vec::new();
    let mut kept = Vec::new();
    for mut record in std::mem::take(&mut model.surfaces.zooms) {
        if model.engine.grids().grid(record.grid).is_none() {
            calls.push(Effect::Rpc(RpcCall::ForgetZoom { win: record.win.0 }));
            continue;
        }
        let waiting = model.surfaces.last_report.as_ref().filter(|report| {
            record.stage == Zoom::Asked
                && report.zoom != 0
                && record.generation <= report.generation
                && record.tab.is_none_or(|tab| tab == report.tab)
        });
        let Some(report) = waiting.cloned() else {
            kept.push(record);
            continue;
        };
        if answered(model, &mut record, &report) || opening(model, report.zoom) {
            kept.push(record);
        } else {
            calls.push(Effect::Rpc(RpcCall::ForgetZoom { win: report.zoom }));
        }
    }
    model.surfaces.zooms = kept;
    calls
}

/// The notice a `window` verb raises when it has nothing to act on: no
/// tiled pane holds the cursor, or (`flip`) the layout is not the
/// two-pane shape the verb answers to.
pub(super) fn no_target_notice(model: &mut Model, verb: &str) -> Vec<Effect> {
    model.dirty = true;
    model
        .engine
        .record_native_notice(format!("view: window {verb} has nothing to act on"), false)
}

/// `Msg::FeatureInvoke { feature: "window", verb: "new" }`: splits the
/// focused tile along its longer side -- a wide tile beside itself
/// (`<C-w>v`), a tall one below (`<C-w>s`) -- read off the rect
/// [`GridRegistry`](crate::grid::registry::GridRegistry) already holds, so
/// this costs no round trip to ask nvim which way its own window already
/// is.
pub(crate) fn window_new(model: &mut Model) -> Vec<Effect> {
    let Some((_, _, width, height)) = focused_tile_rect(model) else {
        return no_target_notice(model, "new");
    };
    let notation = if width >= height { "<C-w>v" } else { "<C-w>s" };
    vec![Effect::Rpc(RpcCall::Input {
        notation: notation.to_string(),
    })]
}

/// `Msg::FeatureInvoke { feature: "window", verb: "zoom" }`: a press on a
/// tabpage whose zoom the verb made and nvim answered gets its layout back,
/// from whichever window holds the cursor, and any other press makes the
/// window holding the cursor fill the tiled area, a surface's window
/// included. nvim saves the layout at the zoom and restores it at the
/// second press, every window on the tabpage at the size it had. When a
/// window was opened, closed or moved on the tabpage since the zoom, or
/// the zoom moves nothing because the layout is already zoomed, the press
/// evens the windows out instead, with every window view opened for one of
/// its own surfaces set back to its share. A press while the zoom or its
/// restore is still on its way sends nothing.
pub(crate) fn window_zoom(model: &mut Model) -> Vec<Effect> {
    let Some(cursor) = model.engine.grids().focused_window_grid() else {
        return no_target_notice(model, "zoom");
    };
    let panes = laid_out_panes(model);
    let Some(win) = model
        .engine
        .grids()
        .window_handle(cursor)
        .filter(|_| panes.iter().any(|pane| pane.id == cursor))
    else {
        return no_target_notice(model, "zoom");
    };
    let zooms = &mut model.surfaces.zooms;
    let own = zooms
        .iter()
        .position(|record| panes.iter().any(|pane| pane.id == record.grid))
        .map(|at| zooms.remove(at));
    if let Some(record) = own.as_ref().filter(|record| record.stage != Zoom::Shown) {
        zooms.push(record.clone());
        return Vec::new();
    }
    let before: Vec<(u64, u16, u16)> = panes
        .iter()
        .filter_map(|pane| {
            let win = model.engine.grids().window_handle(pane.id)?;
            Some((win.0, pane.slot.2, pane.slot.3))
        })
        .collect();
    let wins: Vec<u64> = before.iter().map(|&(win, ..)| win).collect();
    let mut sizes = press_sizes(model, &wins);
    if let Some(record) = own.as_ref() {
        stood_before(record, &mut sizes);
    }
    let surfaces = surface_windows(model, &wins);
    let generation = model.surfaces.next_layout_generation();
    let restore = own.is_some();
    let record = match own {
        Some(record) => ZoomRecord {
            stage: Zoom::Restoring,
            generation,
            ..record
        },
        None => ZoomRecord {
            grid: cursor,
            win,
            stage: Zoom::Asked,
            tab: None,
            generation,
            before,
            shown: Vec::new(),
            entered: Vec::new(),
            squeezed: Vec::new(),
            screen: (0, 0),
            zoomed_on: (0, 0),
            surfaces,
        },
    };
    model.surfaces.zooms.push(record);
    vec![Effect::Rpc(RpcCall::ZoomWindow {
        generation,
        restore,
        sizes,
    })]
}

/// `Msg::FeatureInvoke { feature: "window", verb: "fit" }`: sizes the
/// focused tile to the longest line it shows. nvim measures and resizes
/// ([`RpcCall::FitWindow`]), because a line wider than the window reaches
/// view already wrapped. No zoom is read or cleared here: a fit grows the
/// windows a zoom squeezed, nvim's report of that ends the zoom, and the
/// next zoom press zooms again.
pub(crate) fn window_fit(model: &mut Model) -> Vec<Effect> {
    if focused_tile_rect(model).is_none() {
        return no_target_notice(model, "fit");
    }
    vec![Effect::Rpc(RpcCall::FitWindow {
        inset_cols: model.look.inset().1,
    })]
}

/// `Msg::FeatureInvoke { feature: "window", verb: "flip" }`: turns a
/// side-by-side pair into a stacked one and back, read off the two tiled
/// panes' own rects -- sharing a row is side by side, sharing a column is
/// stacked. `<C-w>t` first so the move always runs from the same one of
/// the pair regardless of which tile is focused. Answers with
/// [`no_target_notice`] for any layout other than exactly two tiled panes,
/// since neither spelling below means anything for one window or four.
pub(crate) fn window_flip(model: &mut Model) -> Vec<Effect> {
    let panes = tiled_panes(model);
    let [a, b] = panes.as_slice() else {
        return no_target_notice(model, "flip");
    };
    let side_by_side = a.slot.0 == b.slot.0;
    let notation = if side_by_side {
        "<C-w>t<C-w>K"
    } else {
        "<C-w>t<C-w>H"
    };
    vec![Effect::Rpc(RpcCall::Input {
        notation: notation.to_string(),
    })]
}
