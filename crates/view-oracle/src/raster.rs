//! Pure `Surface` + `Grid` -> text conversion, with no `view-tui` (and so no
//! crossterm/ratatui) dependency: the oracle's Msg-level and engine-attached
//! drivers script against plain strings, not terminal cells, and
//! `scripts/audit-deps.sh`'s crossterm/ratatui reach checks would fail the
//! moment this crate took a normal dependency on `view-tui` to reuse its
//! real painter instead.
//!
//! Not a pixel-accurate reproduction of `view-tui`'s own rendering:
//! styling is compared at the model layer (`attr_rows` resolves each
//! cell's `hl_id` through the `HlTable` -- see the `attr` module's
//! coverage-boundary note -- never through `view-tui`'s painted output),
//! and no clipping subtleties exist beyond what `view_surface::render`
//! already clamped. The oracle only needs enough fidelity for test
//! scripts to assert on buffer content, cursor position, highlight
//! identity, and which overlay is showing, layered in the same z-order
//! `view_surface::render` builds.

use std::borrow::Cow;

use view_core::grid::Grid;
use view_core::hl::HlTable;
use view_core::model::TermCaps;
use view_surface::overlay::BorderSet;
use view_surface::{Layer, LayerKind, Rect, Surface};

use crate::attr::{row_fingerprint, ResolvedAttr};

/// Renders `surface` to a plain-text screen dump: one newline-joined row per
/// canvas line, each row the concatenation of the canvas's cells (short
/// overlay text is left-aligned and space-padded, never truncated mid-run).
/// Built on [`screen_rows`]; kept as a separate entry point since most
/// callers (test assertions, printed diagnostics) want one string, not a
/// `Vec`.
#[must_use]
pub fn screen_text(surface: &Surface, grid: &Grid, caps: TermCaps) -> String {
    screen_rows(surface, grid, caps).join("\n")
}

/// Renders `surface` to one `String` per canvas row, in row order --
/// [`screen_text`]'s per-row split, exposed directly so a row index (e.g.
/// from [`crate::masked_rows`]) lines up with an element index without a
/// caller having to re-split a joined string back apart. The canvas size is
/// the union of every layer's rect (`row + height`, `col + width`) rather
/// than a caller-supplied width/height, so this stays a pure function of
/// `surface` and `grid` alone. Later layers (`surface.layers`'
/// z-ascending order, the same order [`view_surface::render`] builds) paint
/// over earlier ones, matching the real terminal painter's stacking.
///
/// A canvas column holds a whole grid cell's text, not one `char`, so a row
/// is as many *cells* wide as the canvas and only as many chars wide as its
/// content needs. That is what nvim's wire actually carries: a double-width
/// grapheme arrives as one cell holding the glyph plus a cell whose text is
/// empty for the column it covers, and a grapheme cluster arrives as several
/// chars in one cell. Concatenating a char per column instead would shift
/// every glyph after a wide one and give the row a different length from the
/// reference side's [`crate::ReferenceSession::screen_rows`], which
/// concatenates the same cells -- turning any wide glyph into a divergence,
/// and padding the two back to equal width would instead hide a real one.
///
/// `caps` is only ever spent on a toast's own border: every other layer
/// either carries its charset already resolved into `Layer::borders`
/// (`Layer::new` derives it from the caps the layer was built with) or
/// draws no frame at all. A toast is neither -- `LayerKind::Toast` is not a
/// native overlay (`LayerKind::is_native_overlay`), so `Layer::borders` is
/// always `None` for one, and `view-tui`'s own composite loop instead
/// recomputes `BorderSet::for_caps(model.caps)` fresh every frame
/// (`crates/view-tui/src/paint.rs`'s `composite_layers`), with no
/// per-layer field. This raster has no `Model` to read that from,
/// so its caller passes the same caps the `Surface` was built under.
#[must_use]
pub fn screen_rows(surface: &Surface, grid: &Grid, caps: TermCaps) -> Vec<String> {
    let (width, height) = canvas_size(surface);
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mut canvas = vec![vec![Cow::Borrowed(" "); usize::from(width)]; usize::from(height)];
    let offset = chrome_offset(surface);
    for layer in &surface.layers {
        paint_layer(&mut canvas, layer, grid, offset, caps);
    }
    canvas.into_iter().map(|row| row.concat()).collect()
}

/// One canvas row: a cell's worth of text per column. Borrowed from the grid
/// (or from the blank prefill) wherever nothing has to be built, so a screen
/// dump allocates only for the overlay text it splits into chars.
type Canvas<'a> = [Vec<Cow<'a, str>>];

/// Renders each canvas row's per-cell highlight identity to one string,
/// row-indexed to line up cell-for-cell with [`screen_rows`]: the attr-parity
/// counterpart of the text dump, so [`crate::compare`] can diff a
/// `crate::attr::ResolvedAttr` fingerprint per cell alongside the glyph.
/// Only the `EngineGrid` layer contributes -- overlay layers
/// (cmdline/messages/tabline/popupmenu) carry no grid `hl_id` of their own and
/// their rows are excluded by [`crate::masked_rows`] anyway -- so every other
/// canvas row renders empty, holding its index slot the same way
/// [`crate::ReferenceSession::screen_rows`]'s chrome placeholders do. Each
/// cell's `hl_id` is resolved through `hl` into the semantic attributes it
/// stands for (never the raw per-session id: see `crate::attr`'s docs).
#[must_use]
pub fn attr_rows(surface: &Surface, grid: &Grid, hl: &HlTable) -> Vec<String> {
    let (width, height) = canvas_size(surface);
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mut rows = vec![String::new(); usize::from(height)];
    for layer in &surface.layers {
        if matches!(layer.kind, LayerKind::EngineGrid) {
            attr_grid(&mut rows, layer, grid, hl);
        }
    }
    rows
}

/// Renders one grid's own cells to one `String` per grid row, with no
/// [`Surface`] and so no compositing at all: the form a per-grid comparison
/// needs under `ext_multigrid`, where each window's text lives in a grid of
/// its own and the picture on screen is a thing view's compositor builds
/// rather than a thing nvim sent.
///
/// A cell's whole text per column, for the reason [`screen_rows`] states.
#[must_use]
pub fn grid_rows(grid: &Grid) -> Vec<String> {
    let (_, height) = grid.size();
    (0..height).map(|row| grid.row_text(row)).collect()
}

/// The attr-parity counterpart of [`grid_rows`]: one
/// `crate::attr::ResolvedAttr` fingerprint string per grid row, resolving
/// each cell's `hl_id` through `hl` exactly as [`attr_rows`] does for the
/// composited canvas.
#[must_use]
pub fn grid_attr_rows(grid: &Grid, hl: &HlTable) -> Vec<String> {
    let (width, height) = grid.size();
    (0..height)
        .map(|r| {
            row_fingerprint((0..width).map(|c| {
                grid.cell(r, c)
                    .map_or(ResolvedAttr::DEFAULT, |cell| resolve_attr(hl, cell.hl_id))
            }))
        })
        .collect()
}

/// Writes the `EngineGrid` layer's per-cell attr fingerprints into `rows` at
/// the same canvas offset [`paint_grid`] paints the grid's text into, so the
/// attr row for a grid line and its glyph row share a canvas index.
fn attr_grid(rows: &mut [String], layer: &Layer, grid: &Grid, hl: &HlTable) {
    let (grid_w, grid_h) = grid.size();
    for r in 0..grid_h.min(layer.rect.height) {
        let canvas_row = layer.rect.row.saturating_add(r);
        let Some(slot) = rows.get_mut(usize::from(canvas_row)) else {
            continue;
        };
        *slot = row_fingerprint((0..grid_w).map(|c| {
            grid.cell(r, c)
                .map_or(ResolvedAttr::DEFAULT, |cell| resolve_attr(hl, cell.hl_id))
        }));
    }
}

/// Resolves one grid cell's `hl_id` through `hl` into its
/// [`ResolvedAttr`], falling back to [`ResolvedAttr::DEFAULT`] for `hl_id` 0
/// and for any id not yet defined -- the same fallback the reference side
/// applies, so an undefined id can never itself be a divergence.
fn resolve_attr(hl: &HlTable, hl_id: u64) -> ResolvedAttr {
    hl.attr(hl_id).map_or(ResolvedAttr::DEFAULT, Into::into)
}

fn canvas_size(surface: &Surface) -> (u16, u16) {
    let mut width = 0u16;
    let mut height = 0u16;
    for layer in &surface.layers {
        width = width.max(layer.rect.col.saturating_add(layer.rect.width));
        height = height.max(layer.rect.row.saturating_add(layer.rect.height));
    }
    (width, height)
}

/// Writes `text` into `canvas` starting at `(row, col)`, one `char` per
/// cell, silently stopping at the canvas edge rather than wrapping or
/// panicking: every caller here already derived `canvas`'s size from the
/// same layers it is about to paint, but a defensive bound keeps this total
/// even if a future overlay's content legitimately overflows its own rect.
///
/// A char per cell rather than a cell's worth of text per cell, because an
/// overlay's text arrives as a string with no cell structure of its own,
/// unlike the grid (see [`paint_grid`]). Every overlay row is masked out of
/// the parity comparison, so the two sides never have to agree on how one is
/// split.
fn paint_text(canvas: &mut Canvas<'_>, row: u16, col: u16, text: &str) {
    let Some(row_cells) = canvas.get_mut(usize::from(row)) else {
        return;
    };
    for (c, ch) in (usize::from(col)..).zip(text.chars()) {
        let Some(slot) = row_cells.get_mut(c) else {
            break;
        };
        *slot = Cow::Owned(ch.to_string());
    }
}

fn joined_content(content: &[(u64, String)]) -> String {
    content.iter().map(|(_, text)| text.as_str()).collect()
}

/// The terminal row the engine grid's own row 0 sits on, read off the layer
/// that is placed there rather than from a `Model` this pure function never
/// sees. Zero when no engine grid layer is present, which is a surface with
/// no grid-space content to offset in the first place.
fn chrome_offset(surface: &Surface) -> u16 {
    surface
        .layers
        .iter()
        .find(|layer| matches!(layer.kind, LayerKind::EngineGrid))
        .map_or(0, |layer| layer.rect.row)
}

/// Writes one layer into `canvas`. `offset` is frame context rather than
/// layer state -- where the engine grid's row 0 sits, which only the
/// grid-space arms need -- and it is resolved once per frame by the caller
/// because computing it per arm would re-scan the layer list. A second such
/// parameter belongs in a frame-context struct instead of beside this one.
fn paint_layer<'a>(
    canvas: &mut Canvas<'a>,
    layer: &Layer,
    grid: &'a Grid,
    offset: u16,
    caps: TermCaps,
) {
    match &layer.kind {
        LayerKind::EngineGrid => paint_grid(canvas, layer, grid),
        // painted here, and identically to `view-tui`'s own arm, because a
        // raster that skipped what the user is looking at would let the
        // differential battery pass on frames the terminal shows differently
        LayerKind::Speculated(cells) => {
            for cell in cells {
                paint_text(
                    canvas,
                    cell.row.saturating_add(offset),
                    cell.col,
                    cell.glyph.encode_utf8(&mut [0u8; 4]),
                );
            }
        }
        // the startup shell's whole output is a statusline bar of spaces on
        // the bottom row: styling with no text, and so nothing a plain-text
        // raster can represent
        LayerKind::Shell => {}
        LayerKind::Pill(view) => paint_pill(canvas, layer, view),
        LayerKind::Cmdline(state) => paint_cmdline(canvas, layer, state),
        LayerKind::Toast { lines, paused, .. } => paint_toast(canvas, layer, lines, *paused, caps),
        LayerKind::Popupmenu(state) => paint_popupmenu(canvas, layer, state),
        // a picture is colour alone, so its text is the half block every
        // cell of it is drawn with
        LayerKind::Image(_) | LayerKind::Live(_) => {
            let row_text = "\u{2580}".repeat(usize::from(layer.rect.width));
            for row in 0..layer.rect.height {
                paint_text(
                    canvas,
                    layer.rect.row.saturating_add(row),
                    layer.rect.col,
                    &row_text,
                );
            }
        }
        LayerKind::Picker(_)
        | LayerKind::Tree(_)
        | LayerKind::Statusline(_)
        | LayerKind::Prompt(_)
        | LayerKind::Palette(_)
        | LayerKind::Stream(_)
        | LayerKind::Ai(_) => paint_native_overlay(canvas, layer),
        // LayerKind is #[non_exhaustive]: a future variant paints nothing
        // here until this raster gains explicit support for it, rather
        // than failing to compile against it
        _ => {}
    }
}

/// Writes a framed native overlay's rows into `canvas`.
///
/// The rows themselves come from `view_surface::overlay::layer_rows`, the same
/// layout pass the terminal painter blits, so this raster reproduces a
/// native overlay exactly rather than approximating it the way the
/// tabline/cmdline arms above approximate nvim's own chrome. That is what
/// makes a screen dump of one usable as a golden: a border glyph, a title,
/// a scroll window, or a selection marker that changed in the layout shows
/// up here without this module being taught about it.
///
/// A layer with no border charset is not a framed overlay at all and paints
/// nothing, matching what the layout pass itself returns for one.
fn paint_native_overlay(canvas: &mut Canvas<'_>, layer: &Layer) {
    let rows = view_surface::overlay::layer_rows(layer);
    for (r, line) in rows.lines.iter().enumerate() {
        let Ok(r) = u16::try_from(r) else { break };
        paint_text(
            canvas,
            layer.rect.row.saturating_add(r),
            layer.rect.col,
            &view_surface::overlay::line_text(line),
        );
    }
}

/// Writes the grid's cells into `canvas` one cell per column, so a canvas
/// column and a grid column are the same thing and the row concatenates to
/// exactly what the reference side's `row_text` concatenates.
fn paint_grid<'a>(canvas: &mut Canvas<'a>, layer: &Layer, grid: &'a Grid) {
    let (grid_w, grid_h) = grid.size();
    for r in 0..grid_h.min(layer.rect.height) {
        let Some(row_cells) = canvas.get_mut(usize::from(layer.rect.row.saturating_add(r))) else {
            continue;
        };
        for c in 0..grid_w {
            let Some(slot) = row_cells.get_mut(usize::from(layer.rect.col.saturating_add(c)))
            else {
                break;
            };
            if let Some(cell) = grid.cell(r, c) {
                *slot = Cow::Borrowed(cell.text.as_str());
            }
        }
    }
}

/// Writes the pill's row: the host pill at the left edge, the name pills
/// where [`view_core::native::pill::PillView::row_slots`] placed them, and
/// the agent pill at the right, each with its two end cells.
///
/// The placement is the painter's own answer, so the columns a golden shows
/// are the columns a session draws into.
fn paint_pill(canvas: &mut Canvas<'_>, layer: &Layer, view: &view_core::native::pill::PillView) {
    use view_core::native::pill::edge_cells;

    let (row, at) = (layer.rect.row, layer.rect.col);
    let (left, right) = view.caps.ends();
    blank_row(canvas, row, at, layer.rect.width);
    let mut pill = |col: u16, cells: u16, text: &str| {
        if cells == 0 {
            return;
        }
        paint_text(canvas, row, at + col, left);
        paint_text(canvas, row, at + col + 2, text);
        paint_text(canvas, row, at + col + cells - 1, right);
    };
    pill(view.host_col(), edge_cells(&view.host), &view.host);
    for slot in view.row_slots() {
        // the entry the slot names, never the one beside it in the list: a
        // row too narrow for every name is a window into the list, and its
        // first slot is not its first entry
        let Some(entry) = view.entries.get(slot.entry) else {
            continue;
        };
        pill(slot.col, slot.cells, &entry.label);
    }
    pill(view.agent_col(), edge_cells(view.agent), view.agent);
}

fn paint_cmdline(canvas: &mut Canvas<'_>, layer: &Layer, state: &view_core::model::CmdlineState) {
    // claims the full row before writing content: without this, cells
    // beyond the prompt+content's length still show whatever the grid layer
    // beneath painted at this row (e.g. a statusline), since `paint_text`
    // only overwrites as many cells as `text` occupies
    blank_row(canvas, layer.rect.row, layer.rect.col, layer.rect.width);
    let text = format!(
        "{}{}{}",
        state.firstc,
        state.prompt,
        joined_content(&state.content)
    );
    paint_text(canvas, layer.rect.row, layer.rect.col, &text);
}

/// Overwrites `width` cells of `row` starting at `col` with spaces, the
/// row-claim primitive [`paint_cmdline`] uses to blank the row before
/// writing its own content.
fn blank_row(canvas: &mut Canvas<'_>, row: u16, col: u16, width: u16) {
    let Some(row_cells) = canvas.get_mut(usize::from(row)) else {
        return;
    };
    let len = row_cells.len();
    let start = usize::from(col).min(len);
    let end = usize::from(col.saturating_add(width)).min(len);
    for slot in &mut row_cells[start..end] {
        *slot = Cow::Borrowed(" ");
    }
}

/// `lines` is already the exact visible set `Messages::visible_toasts_in`
/// selected for this one notice -- one physical line per row, in display
/// order -- so this only has to blank each row (mirroring the real
/// painter's own toast-box clear; without it a row's cells past a shorter
/// line's text would keep showing whatever an earlier layer painted there),
/// frame it, and write each line into the framed interior.
///
/// `layer.rect` already carries the frame: `view-surface`'s `toast_box`
/// grows the box by two cells on each axis before this ever runs, the same
/// contract `view-tui`'s `paint_toast` doc comment states for its own
/// `area`. So the border is drawn on `layer.rect`'s own edge and content
/// lands one cell inside it, mirroring `inset_by_one` in
/// `crates/view-tui/src/paint/toast.rs`.
fn paint_toast(
    canvas: &mut Canvas<'_>,
    layer: &Layer,
    lines: &[Vec<view_core::native::views::Span>],
    paused: bool,
    caps: TermCaps,
) {
    for r in 0..layer.rect.height {
        blank_row(canvas, layer.rect.row + r, layer.rect.col, layer.rect.width);
    }
    paint_toast_border(canvas, layer.rect, BorderSet::for_caps(caps), paused);
    let inner = inset_by_one(layer.rect);
    for (i, spans) in lines.iter().enumerate() {
        let Ok(r) = u16::try_from(i) else { break };
        if r >= inner.height {
            break;
        }
        paint_text(
            canvas,
            inner.row.saturating_add(r),
            inner.col,
            &view_surface::overlay::line_text(spans),
        );
    }
}

/// `rect` shrunk by one cell on every edge: the interior a one-cell frame
/// leaves for content. Mirrors `inset_by_one` in
/// `crates/view-tui/src/paint/toast.rs`, which this raster has no
/// dependency on (see this module's own doc comment on why it does not
/// reuse `view-tui`'s painters).
fn inset_by_one(rect: Rect) -> Rect {
    Rect::new(
        rect.row.saturating_add(1),
        rect.col.saturating_add(1),
        rect.width.saturating_sub(2),
        rect.height.saturating_sub(2),
    )
}

/// Draws `borders` on all four edges of `rect`, mirroring
/// `paint_toast_border` in `crates/view-tui/src/paint/toast.rs`: the four
/// corners, the two runs between them, and (when `paused` and the box is
/// wide enough to spare a cell for it) the pause mark one cell in from the
/// top-right corner.
///
/// A toast's border charset is not carried on `Layer::borders` -- see
/// [`screen_rows`]'s doc comment -- so this takes `borders` already
/// resolved, the same shape `view-tui`'s own function takes it in.
///
/// A degenerate rect narrower or shorter than 2 cells has no distinct edge
/// cells to draw and paints nothing, matching the real painter's guard.
fn paint_toast_border(canvas: &mut Canvas<'_>, rect: Rect, borders: BorderSet, paused: bool) {
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let last_col = rect.width - 1;
    let mark = (paused && rect.width >= 3).then_some(last_col - 1);
    let last_row = rect.height - 1;
    for col in 0..rect.width {
        let (top, bottom) = match col {
            0 => (borders.top_left, borders.bottom_left),
            c if c == last_col => (borders.top_right, borders.bottom_right),
            c if mark == Some(c) => (borders.pause, borders.horizontal),
            _ => (borders.horizontal, borders.horizontal),
        };
        paint_char(canvas, rect.row, rect.col + col, top);
        paint_char(canvas, rect.row + last_row, rect.col + col, bottom);
    }
    for row in 1..last_row {
        paint_char(canvas, rect.row + row, rect.col, borders.vertical);
        paint_char(
            canvas,
            rect.row + row,
            rect.col + last_col,
            borders.vertical,
        );
    }
}

/// Writes one border glyph into `canvas`, the single-char counterpart of
/// [`paint_text`] a frame's own corner/run cells are drawn with.
fn paint_char(canvas: &mut Canvas<'_>, row: u16, col: u16, ch: char) {
    let Some(row_cells) = canvas.get_mut(usize::from(row)) else {
        return;
    };
    let Some(slot) = row_cells.get_mut(usize::from(col)) else {
        return;
    };
    *slot = Cow::Owned(ch.to_string());
}

fn paint_popupmenu(
    canvas: &mut Canvas<'_>,
    layer: &Layer,
    state: &view_core::model::PopupmenuState,
) {
    for (i, item) in state.items.iter().enumerate() {
        let Ok(r) = u16::try_from(i) else { break };
        paint_text(
            canvas,
            layer.rect.row.saturating_add(r),
            layer.rect.col,
            &item.display_text(),
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use view_core::events::UiEvent;
    use view_core::grid::registry::GLOBAL_GRID;
    use view_core::grid::GridOp;
    use view_core::model::Model;
    use view_core::msg::Msg;
    use view_core::update::update;

    fn model_with_grid(width: u16, height: u16) -> Model {
        let mut model = Model::new();
        // the row the tab line reserves is the attach's, so a model that
        // never recorded one leaves it to nvim
        model.attach_surfaces(view_core::native::ext::ALL_MULTIGRID.to_vec());
        model.engine.apply_grid(GridOp::Resize { width, height });
        model
    }

    fn apply(model: &mut Model, ev: UiEvent) {
        let _ = update(model, Msg::Redraw(vec![ev]));
    }

    /// The raster's mirror of `view-tui`'s own speculated arm: a pending
    /// prediction reaches the same canvas cell the painter puts it in,
    /// engine-grid coordinates offset past the reserved chrome row. A raster
    /// that painted nothing here would let the differential battery pass on
    /// frames whose terminals differ.
    #[test]
    fn a_pending_prediction_rasters_at_the_engine_cell_it_names() {
        let mut model = model_with_grid(5, 2);
        apply(
            &mut model,
            UiEvent::TablineUpdate {
                current: view_core::events::TabHandle(1),
                tabs: vec![
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(1),
                        name: "one".into(),
                    },
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(2),
                        name: "two".into(),
                    },
                ],
            },
        );
        assert_eq!(model.chrome_rows(), 1, "the fixture must reserve a row");
        let stamp = view_core::native::speculate::SpecStamp::new(std::time::Duration::ZERO);
        assert!(model
            .speculate
            .predict("insert", GLOBAL_GRID, 'z', (1, 3), stamp)
            .is_some());
        let surface = view_surface::render(&model);

        let rows = screen_rows(&surface, model.engine.grid(), model.caps);

        assert_eq!(
            rows[2].chars().nth(3),
            Some('z'),
            "grid row 1 rasters on canvas row 2 behind one chrome row: {rows:?}"
        );
    }

    #[test]
    fn plain_grid_renders_row_text_joined_by_newlines() {
        let mut model = model_with_grid(5, 2);
        model.engine.apply_grid(GridOp::PutLine {
            row: 0,
            col_start: 0,
            cells: vec![("h".into(), 0, 1), ("i".into(), 0, 1)],
        });
        let surface = view_surface::render(&model);

        let text = screen_text(&surface, model.engine.grid(), model.caps);

        assert_eq!(text, "hi   \n     ");
    }

    /// A double-width glyph arrives from nvim as one cell holding it plus a
    /// cell whose text is empty for the column it covers, so a canvas column
    /// must hold a cell's text rather than a `char`. Getting this wrong is
    /// invisible on ASCII and shifts every glyph after the first wide one,
    /// which the reference side (concatenating the same cells) would then
    /// report as a divergence on content that actually matches.
    ///
    /// Disconfirm: writing the row's concatenated text one char per canvas
    /// column instead makes this render `"a界b  "`, five chars with `b` at
    /// column 2 rather than the four the cells hold.
    #[test]
    fn a_wide_glyphs_covered_column_contributes_no_char_to_its_row() {
        let mut model = model_with_grid(5, 1);
        model.engine.apply_grid(GridOp::PutLine {
            row: 0,
            col_start: 0,
            // exactly what the wire carries: glyph, then the covered
            // column's empty cell
            cells: vec![
                ("a".into(), 0, 1),
                ("界".into(), 0, 1),
                (String::new(), 0, 1),
                ("b".into(), 0, 1),
            ],
        });
        let surface = view_surface::render(&model);

        assert_eq!(
            screen_text(&surface, model.engine.grid(), model.caps),
            "a界b "
        );
    }

    #[test]
    fn empty_grid_renders_empty_string() {
        let model = Model::new();
        let surface = view_surface::render(&model);
        assert_eq!(screen_text(&surface, model.engine.grid(), model.caps), "");
    }

    #[test]
    fn cmdline_overlay_paints_over_the_bottom_row() {
        let mut model = model_with_grid(20, 3);
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "wq".to_string())],
                pos: 2,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );
        let surface = view_surface::render(&model);

        let text = screen_text(&surface, model.engine.grid(), model.caps);

        let last_row = text.lines().next_back().unwrap();
        assert!(
            last_row.starts_with(":wq"),
            "expected cmdline text at start of bottom row, got {last_row:?}"
        );
    }

    /// While the cmdline is active, it must own the full bottom row: no
    /// glyph from whatever the grid painted at that row (a statusline, in
    /// this reproduction of the reported bug) may survive past the
    /// cmdline's own prompt+content text. Disconfirm: without the blank-row
    /// claim in `paint_cmdline`, the tail of the row still reads the grid's
    /// `NvimTree_1 [-] ... COMMAND ...`-shaped text instead of spaces.
    #[test]
    fn cmdline_overlay_claims_the_full_bottom_row() {
        let mut model = model_with_grid(20, 3);
        model.engine.apply_grid(GridOp::PutLine {
            row: 2,
            col_start: 0,
            cells: "NvimTree_1 [-] COMMAND"
                .chars()
                .map(|c| (c.to_string(), 0, 1))
                .collect(),
        });
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "wq".to_string())],
                pos: 2,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );
        let surface = view_surface::render(&model);

        let text = screen_text(&surface, model.engine.grid(), model.caps);

        let last_row = text.lines().next_back().unwrap();
        assert_eq!(
            last_row, ":wq                 ",
            "cmdline overlay must blank the whole row, not just where it wrote text"
        );
    }

    #[test]
    fn messages_overlay_paints_entry_text() {
        let mut model = model_with_grid(20, 5);
        // past the startup window, where a foreign message is parked rather
        // than stacked (`view_core::native::toast::StartupHold`): this is a
        // test about where a toast paints, not about when one is shown
        let _ = model
            .engine
            .messages
            .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, "hi".to_string())],
                replace_last: false,
            },
        );
        let surface = view_surface::render(&model);

        let text = screen_text(&surface, model.engine.grid(), model.caps);

        // every toast is framed (see `paint_toast`'s own doc comment), so
        // the message text sits one cell inside the border's own vertical
        // glyph on both sides, in from the row's raw end
        let vertical = BorderSet::for_caps(model.caps).vertical;
        let framed = format!("{vertical}hi{vertical}");
        assert!(
            text.lines().any(|l| l.trim_end().ends_with(&framed)),
            "expected a framed row ending in the message text; screen:\n{text}"
        );
    }

    /// The reference raster's shell arm and `view-tui`'s `paint_shell` must
    /// agree on what the pre-attach frame carries, or the two sides
    /// disagree about a frame neither can currently be compared on. The
    /// painter's whole output is a styled bottom row, which a plain-text
    /// raster has nothing to say about.
    ///
    /// Disconfirm: rastering any text for the shell layer leaves a
    /// non-blank row here, and a differential run would then charge nvim
    /// with a difference view's own pre-attach chrome invented.
    #[test]
    fn the_startup_shell_rasters_no_text_at_all() {
        let mut model = Model::with_term_size(40, 5);
        model.chrome_painted = false;
        let surface = view_surface::render(&model);

        let rows = screen_rows(&surface, model.engine.grid(), model.caps);

        assert_eq!(
            rows.len(),
            5,
            "the shell layer sizes the canvas to the terminal even with no grid; rows:\n{rows:#?}"
        );
        assert!(
            rows.iter().all(|row| row.trim().is_empty()),
            "the startup shell is a styled bar and an empty grid: the painter writes no text \
             anywhere; rows:\n{rows:#?}"
        );
    }
}
