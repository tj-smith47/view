#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use view_core::events::{FloatAnchor, GridCell, UiEvent, WinHandle};
use view_core::grid::registry::GridId;
use view_core::hl::HlAttr;
use view_core::model::{Model, WindowStatus};
use view_core::msg::Msg;
use view_core::native::statusline::SegmentUpdate;
use view_core::update::update;
use view_surface::Surface;

use crate::paint::{composite_into, Damage, Shadow};

/// The `:vsplit` the wire capture records, scaled to a canvas a dump can be
/// read at: grid 1 is the whole screen, the two window grids are 9 and 10
/// columns wide, and column 9 is the one neither of them occupies.
///
/// Event order follows `docs/multigrid-wire-capture.md`'s own vsplit cycle
/// -- `win_pos [2]`, then both `grid_resize`, then `win_pos [4]` -- so the
/// fixture also exercises the tolerance that cycle demands: a window placed
/// before the grid behind it has a size.
const LEFT: u64 = 4;
const RIGHT: u64 = 2;
const SEPARATOR_COL: u16 = 9;
/// The highlight nvim paints its own separator column with, and the one a
/// colorscheme gives view's `WinSeparator`. Distinct on purpose: the frame
/// showing view's is what proves the overpaint, since both sides draw a
/// glyph in the same cell.
const ENGINE_SEPARATOR_HL: u64 = 12;
const VIEW_SEPARATOR_HL: u64 = 13;
const ENGINE_SEPARATOR_FG: u32 = 0x0011_2233;
const VIEW_SEPARATOR_FG: u32 = 0x00CC_DDEE;
/// The highlight a colorscheme gives `WarningMsg` in the wedge scenes.
const WARNING_HL: u64 = 41;
const WARNING_FG: u32 = 0x00F9_E2AF;
/// A fixture terminal whose box-glyph probe came back saying it accounts
/// for a box-drawing glyph as one cell, and one whose did not: the bit the
/// separator charset is keyed on, named rather than spelled at a call site.
const DRAWS_BOX_GLYPHS: bool = true;
const NO_BOX_GLYPHS: bool = false;
const WIDTH: u16 = 20;
const HEIGHT: u16 = 6;

fn drive(model: &mut Model, events: Vec<UiEvent>) {
    let _ = update(model, Msg::Redraw(events));
}

fn line(grid: u64, row: u64, text: &str, hl_id: u64) -> UiEvent {
    UiEvent::GridLine {
        grid,
        row,
        col_start: 0,
        cells: text
            .chars()
            .map(|ch| GridCell {
                text: ch.to_string(),
                hl_id,
                repeat: 1,
            })
            .collect(),
    }
}

fn vsplit() -> Model {
    let mut model = Model::new();
    model.term_width = WIDTH;
    model.term_height = HEIGHT;
    model.caps = model.caps.with_unicode_boxes(DRAWS_BOX_GLYPHS);
    // nobody stands at `vim.notify`, so no float waits for its text
    let _ = update(&mut model, Msg::NotifySinkRead { foreign: false });
    let mut events = vec![
        UiEvent::GridResize {
            grid: 1,
            width: u64::from(WIDTH),
            height: u64::from(HEIGHT),
        },
        attr(ENGINE_SEPARATOR_HL, ENGINE_SEPARATOR_FG),
        attr(VIEW_SEPARATOR_HL, VIEW_SEPARATOR_FG),
        UiEvent::HlGroupSet {
            name: "WinSeparator".to_string(),
            hl_id: VIEW_SEPARATOR_HL,
        },
        UiEvent::WinPos {
            grid: RIGHT,
            win: WinHandle(1000),
            startrow: 0,
            startcol: u64::from(SEPARATOR_COL) + 1,
            width: 10,
            height: 5,
        },
        UiEvent::GridResize {
            grid: LEFT,
            width: u64::from(SEPARATOR_COL),
            height: 5,
        },
        UiEvent::GridResize {
            grid: RIGHT,
            width: 10,
            height: 5,
        },
        UiEvent::WinPos {
            grid: LEFT,
            win: WinHandle(1001),
            startrow: 0,
            startcol: 0,
            width: u64::from(SEPARATOR_COL),
            height: 5,
        },
    ];
    // grid 1 keeps carrying the separator column under multigrid (the
    // capture's `grid_line [1, 0, 40, [["|", 12]]]`, one cell per window
    // row), so every assertion below is about which of the two glyphs
    // survives rather than about an empty cell
    events.extend((0..5).map(|row| UiEvent::GridLine {
        grid: 1,
        row,
        col_start: u64::from(SEPARATOR_COL),
        cells: vec![GridCell {
            text: "\u{2502}".to_string(),
            hl_id: ENGINE_SEPARATOR_HL,
            repeat: 1,
        }],
    }));
    events.extend([
        line(LEFT, 0, "left", 0),
        line(RIGHT, 0, "right", 0),
        UiEvent::GridCursorGoto {
            grid: LEFT,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ]);
    drive(&mut model, events);
    model
}

fn attr(hl_id: u64, fg: u32) -> UiEvent {
    UiEvent::HlAttrDefine {
        id: hl_id,
        fg: Some(fg),
        bg: None,
        bold: false,
        italic: false,
        underline: false,
        reverse: false,
    }
}

fn rgb(color: u32) -> Option<ratatui::style::Color> {
    Some(ratatui::style::Color::Rgb(
        (color >> 16) as u8,
        (color >> 8) as u8,
        color as u8,
    ))
}

/// Composites `model` into a fresh buffer, the whole frame at once.
fn frame(model: &Model) -> Buffer {
    let surface = view_surface::render(model);
    let backend = TestBackend::new(WIDTH, HEIGHT);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| composite_into(f.buffer_mut(), model, &surface, &Damage::full()))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn row_text(buf: &Buffer, row: u16) -> String {
    (0..buf.area.width)
        .map(|col| buf[(col, row)].symbol())
        .collect()
}

/// A row read one cell at a time, for an assertion about which cell a
/// glyph stands in -- which [`row_text`] cannot answer, since a cell whose
/// symbol is a grapheme cluster contributes more than one character to it.
fn row_cells(buf: &Buffer, row: u16) -> Vec<String> {
    (0..buf.area.width)
        .map(|col| buf[(col, row)].symbol().to_string())
        .collect()
}

/// Every cell of the column between the two windows carries view's own
/// separator -- its glyph and its style, over the one nvim painted into
/// grid 1 underneath -- and neither window's text is displaced by it.
#[test]
fn two_windows_paint_with_one_separator_column() {
    let buf = frame(&vsplit());
    assert!(
        row_text(&buf, 0).starts_with("left"),
        "the left pane's text did not reach its own box: {:?}",
        row_text(&buf, 0)
    );
    let after_separator: String = row_text(&buf, 0)
        .chars()
        .skip(usize::from(SEPARATOR_COL) + 1)
        .collect();
    assert_eq!(
        after_separator, "right     ",
        "the right pane paints at its own origin, not the layer's"
    );
    for row in 0..5 {
        assert_eq!(
            buf[(SEPARATOR_COL, row)].symbol(),
            "\u{2502}",
            "row {row} of the column between the two windows carries no separator"
        );
        assert_eq!(
            buf[(SEPARATOR_COL, row)].style().fg,
            rgb(VIEW_SEPARATOR_FG),
            "row {row} kept the engine's own separator style, so nothing was overpainted"
        );
    }
}

/// A terminal whose box-glyph probe never came back draws the separator in
/// ASCII, the same one-cell degrade every other view frame takes -- and the
/// cell underneath holds nvim's `|`, so the ASCII glyph landing there is
/// the overpaint proving itself.
#[test]
fn a_terminal_without_box_glyphs_separates_in_ascii() {
    let mut model = vsplit();
    model.caps = model.caps.with_unicode_boxes(NO_BOX_GLYPHS);
    let buf = frame(&model);
    assert_eq!(buf[(SEPARATOR_COL, 0)].symbol(), "|");
    assert_eq!(buf[(SEPARATOR_COL, 0)].style().fg, rgb(VIEW_SEPARATOR_FG));
}

/// The window the cursor is not in takes `NormalNC` where its cells carry
/// no highlight of their own, and the window the cursor is in does not.
#[test]
fn the_active_pane_is_distinguishable_from_the_inactive_one() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::HlAttrDefine {
                id: 7,
                fg: Some(0x0033_3333),
                bg: Some(0x0011_1111),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::HlGroupSet {
                name: "NormalNC".to_string(),
                hl_id: 7,
            },
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    let active = buf[(0, 0)].style();
    let inactive = buf[(SEPARATOR_COL + 1, 0)].style();
    assert_ne!(
        active, inactive,
        "a colorscheme that dims non-current windows reached neither pane"
    );
    assert_eq!(
        inactive.fg,
        Some(ratatui::style::Color::Rgb(0x33, 0x33, 0x33)),
        "the pane the cursor is not in did not resolve through NormalNC"
    );
}

/// A cell of the inactive pane with a background of its own, the row
/// `cursorline` lights in every window, keeps that background where
/// `NormalNC` sets a different one, and the unhighlighted cell beside it
/// takes `NormalNC`'s.
#[test]
fn an_inactive_pane_keeps_a_cells_own_background_under_normal_nc() {
    const NC_BG: u32 = 0x0011_1111;
    const LIT_BG: u32 = 0x0044_475A;
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::HlAttrDefine {
                id: 7,
                fg: Some(0x0033_3333),
                bg: Some(NC_BG),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::HlGroupSet {
                name: "NormalNC".to_string(),
                hl_id: 7,
            },
            UiEvent::HlAttrDefine {
                id: 8,
                fg: None,
                bg: Some(LIT_BG),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            line(RIGHT, 1, "lit", 8),
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    assert_eq!(
        buf[(SEPARATOR_COL + 1, 1)].style().bg,
        rgb(LIT_BG),
        "the inactive pane's lit cell lost its own background"
    );
    assert_eq!(
        buf[(SEPARATOR_COL + 1, 0)].style().bg,
        rgb(NC_BG),
        "the inactive pane's plain cell did not take NormalNC's background"
    );
}

/// A pure focus move -- `GridCursorGoto` onto the other window, no cell of
/// either grid touched -- flips which pane's cells resolve through
/// `NormalNC` in [`super::pane_theme`], but carries no `GridDamage` row and
/// opens no overlay: the registry's `cursor` field moves without marking
/// anything dirty. A damage-clipped composite built from `GridDamage` and
/// overlay rows alone therefore skips both panes and leaves the frame
/// before the move standing.
#[test]
fn a_focus_move_with_no_text_change_repaints_both_panes_dimming() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::HlAttrDefine {
                id: 7,
                fg: Some(0x0033_3333),
                bg: Some(0x0011_1111),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::HlGroupSet {
                name: "NormalNC".to_string(),
                hl_id: 7,
            },
            UiEvent::Flush,
        ],
    );

    let area = ratatui::layout::Rect::new(0, 0, WIDTH, HEIGHT);
    let mut shadow = Shadow::new();
    shadow.resize(area);
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    let _ = model.take_paint_damage();
    shadow.compose(&model, &surface, &Damage::full());
    shadow.commit();

    // a settled frame first: `Shadow::compose` unions this frame's damage
    // with the one before it, so a first paint straight into the cursor
    // move would still union against its own full damage and never exercise
    // the clip this bug is in. One unrelated row redraw carries the shadow
    // to the steady state a real session reaches after its first paint.
    drive(
        &mut model,
        vec![line(LEFT, 4, "settled", 0), UiEvent::Flush],
    );
    let grid_damage = model.take_paint_damage();
    let surface = view_surface::render(&model);
    let overlay_damage = shadow.overlay_damage(&surface);
    let damage = Damage::from_frame(&grid_damage, model.chrome_rows(), &overlay_damage, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();

    // left holds the cursor going in (`vsplit`'s own setup); move it right
    drive(
        &mut model,
        vec![
            UiEvent::GridCursorGoto {
                grid: RIGHT,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ],
    );
    let grid_damage = model.take_paint_damage();
    let surface = view_surface::render(&model);
    let overlay_damage = shadow.overlay_damage(&surface);
    let damage = Damage::from_frame(&grid_damage, model.chrome_rows(), &overlay_damage, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();

    assert_eq!(
        shadow.front(),
        &frame(&model),
        "a focus move with no cell change left a stale dim/undim color \
         behind in the clipped composite"
    );
}

/// nvim's own message area (`msg_set_pos`) is never the cursor's grid, but
/// it is not an inactive window either: its unstyled cells must resolve
/// through `Normal`, not `NormalNC`, the same exemption the global grid
/// gets.
#[test]
fn the_message_area_is_never_dimmed_like_an_inactive_window() {
    let mut model = vsplit();
    const MESSAGE_GRID: u64 = 6;
    drive(
        &mut model,
        vec![
            UiEvent::HlAttrDefine {
                id: 7,
                fg: Some(0x0033_3333),
                bg: None,
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::HlGroupSet {
                name: "NormalNC".to_string(),
                hl_id: 7,
            },
            UiEvent::GridResize {
                grid: MESSAGE_GRID,
                width: u64::from(WIDTH),
                height: 1,
            },
            UiEvent::MsgSetPos {
                grid: MESSAGE_GRID,
                row: 5,
                scrolled: false,
                sep_char: " ".to_string(),
                zindex: 200,
                compindex: 0,
            },
            line(MESSAGE_GRID, 0, "recovered", 0),
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    assert!(
        row_text(&buf, 5).starts_with("recovered"),
        "the message grid's text never reached the row `msg_set_pos` named: {:?}",
        row_text(&buf, 5)
    );
    assert_ne!(
        buf[(0, 5)].style().fg,
        Some(ratatui::style::Color::Rgb(0x33, 0x33, 0x33)),
        "the message area resolved through NormalNC, as if it were an \
         inactive window"
    );
}

/// Closing one of two side-by-side windows leaves no trace of the column
/// that separated them: the survivor grows over it, and the cell nvim
/// painted its own separator into is a cell of the survivor's own text
/// from that frame on.
///
/// nvim leaves that cell standing in grid 1 under `ext_multigrid` -- it
/// sends no `grid_line` clearing it, because the window grid growing over
/// it is what covers it -- so a compositor that stops short of it shows a
/// one-column band in the old separator's colours down the whole height of
/// the screen, which is what a `:q` on a side-by-side layout looked like.
#[test]
fn closing_one_of_two_windows_leaves_no_separator_column_behind() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::WinClose { grid: RIGHT },
            UiEvent::GridDestroy { grid: RIGHT },
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1001),
                startrow: 0,
                startcol: 0,
                width: u64::from(WIDTH),
                height: 5,
            },
            UiEvent::GridResize {
                grid: LEFT,
                width: u64::from(WIDTH),
                height: 5,
            },
            UiEvent::GridLine {
                grid: LEFT,
                row: 0,
                col_start: 0,
                cells: vec![GridCell {
                    text: " ".to_string(),
                    hl_id: 0,
                    repeat: u64::from(WIDTH),
                }],
            },
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    let plain = buf[(0, 0)].style();
    for row in 0..5 {
        assert_eq!(
            buf[(SEPARATOR_COL, row)].symbol(),
            " ",
            "row {row} still carries a separator glyph between windows that \
             no longer face each other"
        );
        assert_eq!(
            buf[(SEPARATOR_COL, row)].style(),
            plain,
            "row {row} of the old separator column kept a style of its own \
             while the rest of the row is the survivor's"
        );
    }
}

/// A float paints over the windows it overlaps, whatever order nvim named
/// the grids in.
#[test]
fn a_float_paints_above_the_windows_it_overlaps() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 7,
                width: 4,
                height: 1,
            },
            UiEvent::WinFloatPos {
                grid: 7,
                win: WinHandle(1004),
                anchor: FloatAnchor::NorthWest,
                anchor_grid: 1,
                zindex: 50,
                compindex: 1,
                screen_row: 0,
                screen_col: 0,
            },
            line(7, 0, "flt!", 0),
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    assert!(
        row_text(&buf, 0).starts_with("flt!"),
        "the float did not paint over the window under it: {:?}",
        row_text(&buf, 0)
    );
}

/// A float view is holding off the screen while it classifies what opened
/// it paints no cell: the window under it is what the user sees, exactly as
/// if the plugin had never opened one.
///
/// Disconfirm: dropping the withheld filter from the pane walk puts the
/// float's own text back on row 0 here.
#[test]
fn a_withheld_float_paints_nothing() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 7,
                width: 4,
                height: 1,
            },
            UiEvent::WinFloatPos {
                grid: 7,
                win: WinHandle(1004),
                anchor: FloatAnchor::NorthWest,
                anchor_grid: 1,
                zindex: 50,
                compindex: 1,
                screen_row: 0,
                screen_col: 0,
            },
            line(7, 0, "flt!", 0),
            UiEvent::Flush,
        ],
    );
    assert!(
        row_text(&frame(&model), 0).starts_with("flt!"),
        "the fixture's float has to reach the frame for the withholding to \
         be what takes it off"
    );
    assert!(model.engine.withhold_float(GridId(7), true));
    let row = row_text(&frame(&model), 0);
    assert!(
        !row.contains("flt!"),
        "a withheld float painted its cells: {row:?}"
    );
    assert!(model.engine.withhold_float(GridId(7), false));
    assert!(
        row_text(&frame(&model), 0).starts_with("flt!"),
        "and the release puts it back"
    );
}

/// The separator column is a cell of the global grid, so a float over it
/// wins the same way a float over a window's text does. The overpaint that
/// draws view's own glyph there used to run after every pane, which put
/// nvim's chrome column back on top of the float's text.
///
/// Disconfirm: painting the separators after the float layer again leaves
/// the separator glyph mid-word here.
#[test]
fn a_float_paints_above_the_separator_column() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 7,
                width: 10,
                height: 1,
            },
            UiEvent::WinFloatPos {
                grid: 7,
                win: WinHandle(1004),
                anchor: FloatAnchor::NorthWest,
                anchor_grid: 1,
                zindex: 50,
                compindex: 1,
                screen_row: 1,
                screen_col: u64::from(SEPARATOR_COL) - 4,
            },
            line(7, 0, "overlapped", 0),
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    let row = row_text(&buf, 1);
    let start = usize::from(SEPARATOR_COL) - 4;
    assert_eq!(
        &row[start..start + 10],
        "overlapped",
        "the separator column overpainted the float that covers it: {row:?}"
    );
}

/// `win_hide` takes a pane off screen without destroying its grid, so the
/// cells it still holds must not reach the frame -- and with nothing across
/// the column any more, view stops overpainting it and grid 1's own cell
/// shows through untouched.
#[test]
fn a_hidden_pane_paints_nothing() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![UiEvent::WinHide { grid: RIGHT }, UiEvent::Flush],
    );
    let buf = frame(&model);
    assert!(
        !row_text(&buf, 0).contains("right"),
        "a hidden pane's cells still painted: {:?}",
        row_text(&buf, 0)
    );
    assert_eq!(
        buf[(SEPARATOR_COL, 0)].style().fg,
        rgb(ENGINE_SEPARATOR_FG),
        "view drew its own separator beside a window that is no longer on screen"
    );
}

/// The remedy the float-claimant detector applies is `nvim_win_hide`, which
/// reaches this frontend as `win_hide` for the float's own grid. The pane
/// compositor must honour it: a float that claimed a view-owned surface is
/// hidden precisely so view's own surface shows, and painting it anyway
/// from its grid would hand the surface back.
#[test]
fn a_claimed_float_still_resolves_under_multigrid() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 9,
                width: 6,
                height: 1,
            },
            UiEvent::WinFloatPos {
                grid: 9,
                win: WinHandle(1009),
                anchor: FloatAnchor::NorthWest,
                anchor_grid: 1,
                zindex: 200,
                compindex: 1,
                screen_row: 0,
                screen_col: 0,
            },
            line(9, 0, "claim!", 0),
            UiEvent::Flush,
        ],
    );
    assert!(
        row_text(&frame(&model), 0).starts_with("claim!"),
        "the fixture float never painted, so hiding it proves nothing"
    );
    drive(
        &mut model,
        vec![UiEvent::WinHide { grid: 9 }, UiEvent::Flush],
    );
    assert!(
        row_text(&frame(&model), 0).starts_with("left"),
        "a hidden claimant float kept painting from its own grid"
    );
}

/// The picker, tree and agent panel are view's own surfaces and outrank
/// every engine grid, a float included: a plugin float painting over the
/// agent panel is the regression this pins.
#[test]
fn view_overlays_stay_above_every_pane() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 7,
                width: 6,
                height: 1,
            },
            UiEvent::WinFloatPos {
                grid: 7,
                win: WinHandle(1004),
                anchor: FloatAnchor::NorthWest,
                anchor_grid: 1,
                zindex: 200,
                compindex: 1,
                screen_row: 0,
                screen_col: 0,
            },
            line(7, 0, "plugin", 0),
            UiEvent::Flush,
        ],
    );
    let surface = view_surface::render(&model);
    let mut layers = surface.layers.clone();
    layers.push(view_surface::Layer::new(
        view_surface::Rect::new(0, 0, WIDTH, 3),
        view_surface::LayerKind::Ai(view_core::native::views::AiPanelView::new("AI Agent")),
        model.caps,
    ));
    let panel = Surface::from_layers(layers);

    let backend = TestBackend::new(WIDTH, HEIGHT);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| composite_into(f.buffer_mut(), &model, &panel, &Damage::full()))
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    assert!(
        !row_text(&buf, 0).contains("plugin"),
        "a plugin float painted over view's own panel: {:?}",
        row_text(&buf, 0)
    );
}

/// Damage is per pane, not per screen: a window redrawing one of its own
/// rows must not repaint the rows of the window beside it.
#[test]
fn a_panes_redraw_damages_its_own_rows_alone() {
    let mut model = vsplit();
    let _ = model.take_paint_damage();
    drive(&mut model, vec![line(RIGHT, 2, "x", 0), UiEvent::Flush]);
    let damage = model.take_paint_damage();
    assert!(!damage.full, "one pane's line redrew the whole frame");
    assert_eq!(
        damage.rows,
        vec![2],
        "a pane's row must reach the frame in screen coordinates"
    );

    // both panes redrawing the same screen row is the ordinary case for a
    // vsplit, and every consumer of this list scans it linearly
    drive(
        &mut model,
        vec![
            line(LEFT, 2, "y", 0),
            line(RIGHT, 2, "z", 0),
            UiEvent::Flush,
        ],
    );
    assert_eq!(
        model.take_paint_damage().rows,
        vec![2],
        "two panes redrawing one screen row reported it twice"
    );
}

/// One window spanning the screen above its status row and the command
/// line, with stale text in grid 1 under the window's rows.
fn one_window() -> Model {
    let mut model = Model::new();
    model.term_width = WIDTH;
    model.term_height = HEIGHT;
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 1,
                width: u64::from(WIDTH),
                height: u64::from(HEIGHT),
            },
            UiEvent::GridResize {
                grid: LEFT,
                width: u64::from(WIDTH),
                height: 4,
            },
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1001),
                startrow: 0,
                startcol: 0,
                width: u64::from(WIDTH),
                height: 4,
            },
            line(1, 0, "stale under the window", 0),
            line(1, 4, "status", 0),
            line(1, 5, ":cmdline", 0),
            line(LEFT, 0, "text", 0),
            UiEvent::GridCursorGoto {
                grid: LEFT,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ],
    );
    model
}

/// The global grid paints only the rows a window's text does not span
/// from edge to edge: under one full-width window that is its status row
/// and the command line, and under a vsplit every row, since the
/// separator column is grid 1's on each of them.
///
/// Disconfirm: returning `damage` unchanged names rows 0 to 3 as well; a
/// covered test that ignores the right edge drops the vsplit's rows.
#[test]
fn the_global_grid_skips_the_rows_one_window_covers() {
    let area = ratatui::layout::Rect::new(0, 0, WIDTH, HEIGHT);
    let uncovered = |model: &Model| {
        let registry = model.engine.painted_grids();
        let panes = registry.panes_in_z_order();
        let mut out = Damage::default();
        super::uncovered_global_damage(registry, &panes, area, &Damage::full(), &mut out);
        assert!(!out.full);
        out.rows
    };
    let model = one_window();
    assert_eq!(uncovered(&model), vec![4, 5]);
    let buf = frame(&model);
    assert!(
        row_text(&buf, 0).starts_with("text "),
        "{:?}",
        row_text(&buf, 0)
    );
    assert!(!row_text(&buf, 0).contains("stale"));
    assert!(row_text(&buf, 4).starts_with("status"));
    assert!(row_text(&buf, 5).starts_with(":cmdline"));
    assert_eq!(uncovered(&vsplit()), (0..HEIGHT).collect::<Vec<_>>());
}

/// A window that moves names no cell at all, and the box it vacated belongs
/// to whatever was underneath it.
#[test]
fn a_window_that_moves_repaints_the_frame_it_left() {
    let mut model = vsplit();
    let _ = model.take_paint_damage();
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: RIGHT,
                win: WinHandle(1000),
                startrow: 1,
                startcol: u64::from(SEPARATOR_COL) + 1,
                width: 10,
                height: 5,
            },
            UiEvent::Flush,
        ],
    );
    assert!(
        model.take_paint_damage().full,
        "a window moved and the rows it vacated were never repainted"
    );
}

/// A pane whose rows start below the top of the screen offsets its own
/// damage: reporting grid-local rows would repaint the wrong ones.
#[test]
fn a_lower_panes_damage_is_offset_by_where_its_box_sits() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: RIGHT,
                win: WinHandle(1000),
                startrow: 3,
                startcol: u64::from(SEPARATOR_COL) + 1,
                width: 10,
                height: 2,
            },
            UiEvent::Flush,
        ],
    );
    let _ = model.take_paint_damage();
    drive(&mut model, vec![line(RIGHT, 1, "x", 0), UiEvent::Flush]);
    let damage = model.take_paint_damage();
    assert_eq!(damage.rows, vec![4], "the pane's origin was not applied");
}

/// Nothing about a single-grid session changes: one pane, at the origin, no
/// separator anywhere on the frame.
#[test]
fn a_single_grid_session_paints_one_pane_and_no_chrome() {
    let mut model = Model::new();
    model.term_width = WIDTH;
    model.term_height = HEIGHT;
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 1,
                width: u64::from(WIDTH),
                height: u64::from(HEIGHT),
            },
            line(1, 0, "one grid, no panes", 0),
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    assert_eq!(row_text(&buf, 0), "one grid, no panes  ");
    for row in 0..HEIGHT {
        assert_eq!(
            buf[(SEPARATOR_COL, row)].symbol(),
            " ",
            "a single-grid session grew chrome between windows it has none of"
        );
    }
}

/// A window's right edge is a separator only where a second window sits
/// across it. `:split` inside the left half is the shape that parts the
/// two: the rows of each half face the right-hand window, and the row
/// between them is the upper window's statusline, which nvim paints into
/// the global grid and view must leave alone.
#[test]
fn a_split_separates_only_the_rows_a_window_faces() {
    let mut model = vsplit();
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: LEFT,
                width: u64::from(SEPARATOR_COL),
                height: 2,
            },
            UiEvent::GridResize {
                grid: 5,
                width: u64::from(SEPARATOR_COL),
                height: 2,
            },
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1001),
                startrow: 0,
                startcol: 0,
                width: u64::from(SEPARATOR_COL),
                height: 2,
            },
            UiEvent::WinPos {
                grid: 5,
                win: WinHandle(1002),
                startrow: 3,
                startcol: 0,
                width: u64::from(SEPARATOR_COL),
                height: 2,
            },
            UiEvent::Flush,
        ],
    );
    let buf = frame(&model);
    for row in [0, 1, 3, 4] {
        assert_eq!(
            buf[(SEPARATOR_COL, row)].style().fg,
            rgb(VIEW_SEPARATOR_FG),
            "row {row} faces the right-hand window and kept the engine's separator"
        );
    }
    assert_eq!(
        buf[(SEPARATOR_COL, 2)].style().fg,
        rgb(ENGINE_SEPARATOR_FG),
        "view drew over the statusline row the engine owns"
    );
}

/// The env var that rewrites a golden instead of asserting against it,
/// spelled as `view-oracle`'s overlay goldens spell it so one command
/// regenerates every committed dump in the tree.
const UPDATE: &str = "VIEW_UPDATE_GOLDENS";

/// The `:vsplit` frame as one terminal of the named capability answers
/// draws it, rendered through the real painter rather than a second
/// rasterizer.
///
/// Glyphs alone would not pin this feature: nvim paints its own `\u{2502}`
/// into the same column, so a dump of text only reads identically whether
/// view overpainted it or left it alone -- the separator paint could be
/// deleted and two of the three goldens would still pass. The `fg` block is
/// what closes that: one letter per cell for its resolved foreground, with
/// the colors themselves in a legend, so which side owns the column is on
/// the face of the committed file.
fn dump(sync: bool, truecolor: bool, kitty: bool, unicode_boxes: bool) -> String {
    let mut model = vsplit();
    model.caps = view_core::model::TermCaps::from_probe(sync, truecolor, kitty)
        .with_unicode_boxes(unicode_boxes);
    screen_dump(&frame(&model))
}

/// The same picture for a tiled scene, composited at the fixture's own
/// terminal size.
fn tiles_dump(tier: (&str, bool, bool, bool, bool), mut tiles: Tiles) -> String {
    let (_, sync, truecolor, kitty, unicode_boxes) = tier;
    tiles.model.caps = view_core::model::TermCaps::from_probe(sync, truecolor, kitty)
        .with_unicode_boxes(unicode_boxes);
    screen_dump(&tiled_frame(&tiles.model))
}

fn screen_dump(buf: &Buffer) -> String {
    let mut out: Vec<String> = (0..buf.area.height).map(|row| row_text(buf, row)).collect();
    out.push("--- fg ---".to_string());
    // Saturating on Z: b'A' + index overflows u8 at index 191, well before the
    // try_from fallback could fire, so the cap has to come before the add.
    fn legend_letter(index: usize) -> char {
        char::from(b'A' + u8::try_from(index.min(25)).unwrap_or(25))
    }
    let mut legend: Vec<ratatui::style::Color> = Vec::new();
    for row in 0..buf.area.height {
        out.push(
            (0..buf.area.width)
                .map(|col| match buf[(col, row)].style().fg {
                    None => '.',
                    Some(color) => {
                        let seen = legend.iter().position(|c| *c == color).unwrap_or_else(|| {
                            legend.push(color);
                            legend.len() - 1
                        });
                        legend_letter(seen)
                    }
                })
                .collect(),
        );
    }
    for (index, color) in legend.iter().enumerate() {
        out.push(format!("{} = {color:?}", legend_letter(index)));
    }
    out.join("\n")
}

/// The goldens one test checks. Each check asserts `actual` against the
/// committed golden `name`; under [`UPDATE`] it writes the golden instead,
/// and the guard fails the test once when it goes out of scope, naming
/// every file the test wrote. A run that rewrote goldens and passed would
/// let an exported variable turn every golden check into a write.
#[derive(Default)]
struct Goldens {
    written: std::cell::RefCell<Vec<std::path::PathBuf>>,
}

impl Goldens {
    fn check(&self, name: &str, actual: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("goldens")
            .join(format!("{name}.txt"));
        if std::env::var_os(UPDATE).is_some() {
            std::fs::create_dir_all(path.parent().expect("a golden has a directory")).unwrap();
            std::fs::write(&path, format!("{actual}\n")).unwrap();
            self.written.borrow_mut().push(path);
            return;
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!(
                "golden {} is missing ({err}); regenerate with {UPDATE}=1 and read it before committing",
                path.display()
            )
        });
        assert_eq!(
            actual,
            expected.trim_end_matches('\n'),
            "golden {} diverged",
            path.display()
        );
    }
}

impl Drop for Goldens {
    fn drop(&mut self) {
        let written = self.written.get_mut();
        if written.is_empty() || std::thread::panicking() {
            return;
        }
        let names = written
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        panic!(
            "{UPDATE} is set, so {} golden(s) were written: {names}; read them, then run again \
             without {UPDATE}",
            written.len()
        );
    }
}

/// The committed picture of two windows and the column view draws between
/// them, one per tier. Deleting the separator paint fails all three, which
/// is what makes them a check on the feature rather than on the fixture.
/// A tile's own gap ring is cleared, and not the cell beyond the slot
/// alone.
///
/// nvim paints the separator column into grid 1 for as long as two windows
/// face each other there, and when one closes it leaves the glyph standing
/// in the cells the surviving window's smaller grid does not cover. Nothing
/// later repaints them, `:redraw!` included, so a `\u{2502}` sat under the
/// bottom frame of a 263x88 session for the rest of its life.
#[test]
fn a_glyph_left_in_a_tiles_gap_row_is_cleared() {
    let tiles = tiled(true);
    let (row, col, width, height) = tiles.slots[0];
    let mut model = tiles.model;
    let gap_row = u64::from(row + height - 1);
    drive(
        &mut model,
        vec![
            UiEvent::GridLine {
                grid: 1,
                row: gap_row,
                col_start: u64::from(col + 1),
                cells: vec![GridCell {
                    text: "\u{2502}".to_string(),
                    hl_id: VIEW_SEPARATOR_HL,
                    repeat: u64::from(width - 2),
                }],
            },
            UiEvent::Flush,
        ],
    );
    let buf = tiled_frame(&model);
    let offset = model.look.grid_offset();
    let painted = row_text(&buf, row + height - 1 + offset);
    assert!(
        !painted.contains('\u{2502}'),
        "the gap row under a tile kept a separator: {painted:?}"
    );
}

/// nvim writes the mode message and the answer to every prompt into the
/// row it keeps at the grid's foot, which is the row under the slot when
/// the window has no status row of its own.
#[test]
fn the_command_line_under_the_lowest_tile_keeps_its_text() {
    let (grid_width, grid_height) = outer_grid(true, TILED_HEIGHT);
    let slots = vec![(0, 0, grid_width, grid_height - 1)];
    let mut model = tiled_model(true, TILED_HEIGHT, &slots);
    with_nvims_message_area(&mut model);
    drive(
        &mut model,
        vec![
            line(1, u64::from(grid_height - 1), "-- INSERT --", 0),
            UiEvent::Flush,
        ],
    );
    let buf = tiled_frame(&model);
    let offset = model.look.grid_offset();
    let message = row_text(&buf, grid_height - 1 + offset);
    assert!(
        message.contains("-- INSERT --"),
        "the command line lost nvim's message: {message:?}"
    );
}

/// The status row nvim paints under a window is what the frame replaces,
/// so it is cleared wherever another row stands between it and the
/// command line.
#[test]
fn a_status_row_under_a_tile_is_cleared() {
    // `laststatus = 2` gives every window one, and the upper right tile of
    // this layout has another window under its own
    let tiles = tiled_nested(true);
    let (row, col, width, height) = tiles.slots[1];
    let mut model = tiles.model;
    drive(
        &mut model,
        vec![
            UiEvent::GridLine {
                grid: 1,
                row: u64::from(row + height),
                col_start: u64::from(col),
                cells: vec![GridCell {
                    text: "\u{2500}".to_string(),
                    hl_id: VIEW_SEPARATOR_HL,
                    repeat: u64::from(width),
                }],
            },
            UiEvent::Flush,
        ],
    );
    let buf = tiled_frame(&model);
    let offset = model.look.grid_offset();
    let status = row_text(&buf, row + height + offset);
    assert!(
        !status.contains('\u{2500}'),
        "the status row under a tile kept nvim's own line: {status:?}"
    );
}

/// A session that owns the command line keeps no row for it, so the
/// bottom window's status row is the grid's last row and is cleared like
/// any other. It shipped uncleared: the clear stopped one row short
/// whatever the attach was, and a real session left nvim's status line
/// standing under every tile.
///
/// Disconfirm: bounding the clear at the grid's height less one paints the
/// line straight back.
#[test]
fn the_status_row_on_the_grids_last_row_is_cleared() {
    let tiles = tiled(true);
    let (row, _, width, height) = tiles.slots[0];
    let (_, grid_height) = outer_grid(true, TILED_HEIGHT);
    assert_eq!(
        row + height,
        grid_height - 1,
        "the fixture no longer puts a status row on the grid's last row"
    );
    let mut model = tiles.model;
    drive(
        &mut model,
        vec![
            UiEvent::GridLine {
                grid: 1,
                row: u64::from(row + height),
                col_start: 0,
                cells: vec![GridCell {
                    text: "\u{2500}".to_string(),
                    hl_id: 0,
                    repeat: u64::from(width),
                }],
            },
            UiEvent::Flush,
        ],
    );
    let buf = tiled_frame(&model);
    let offset = model.look.grid_offset();
    let status = row_text(&buf, row + height + offset);
    assert!(
        !status.contains('\u{2500}'),
        "the grid's last row kept nvim's own status line: {status:?}"
    );
}

/// One layout that leaves a gapped tile's slot too small for a frame, on
/// the 80x24 fixture terminal.
struct SubMinimum {
    name: &'static str,
    slots: Vec<Slot>,
    /// The slot the cursor is in.
    active: usize,
    /// Whether the agent panel is docked right over the last slot.
    docked: bool,
}

/// The layouts that leave a gapped tile's slot too small for a frame.
fn sub_minimum_layouts() -> Vec<SubMinimum> {
    let (width, height) = outer_grid(true, TILED_HEIGHT);
    let rows = height - 1;
    let gutter = agent_gutter((TILED_WIDTH, TILED_HEIGHT));
    let layout = |name, slots, active, docked| SubMinimum {
        name,
        slots,
        active,
        docked,
    };
    vec![
        // a zoom or `<C-w>|`: a sidebar and a neighbour squeezed to one
        // column on either side of the window that fills the screen
        layout(
            "zoomed",
            vec![
                (0, 0, 1, rows),
                (0, 2, width - 4, rows),
                (0, width - 1, 1, rows),
            ],
            1,
            false,
        ),
        // `<C-w>_`: the window above squeezed to one row
        layout(
            "squeezed-rows",
            vec![(0, 0, width, 1), (2, 0, width, rows - 2)],
            1,
            false,
        ),
        // a sidebar left two columns wide beside a window evened out
        layout(
            "narrow-sidebar",
            vec![(0, 0, 2, rows), (0, 3, width - 3, rows)],
            1,
            false,
        ),
        // a terminal so small no slot fits a frame: the cursor's own
        // window keeps its text
        layout("tiny", vec![(0, 0, 2, rows), (0, 3, 2, rows)], 0, false),
        // the agent panel docked right leaves the last tile one or two
        // columns short of its gutter: a slot wide enough for a frame,
        // closed too narrow for one
        layout(
            "docked-one",
            vec![
                (0, 0, gutter - 2, rows),
                (0, gutter - 1, width - gutter + 1, rows),
            ],
            0,
            true,
        ),
        layout(
            "docked-two",
            vec![
                (0, 0, gutter - 3, rows),
                (0, gutter - 2, width - gutter + 2, rows),
            ],
            0,
            true,
        ),
    ]
}

/// Whether slot `index` of a [`tiled_model`] has a frame drawn around it:
/// a slot big enough for one, which no docked float closes too narrow.
fn boxed(model: &Model, slots: &[Slot], index: usize) -> bool {
    let (_, _, width, height) = slots[index];
    model.look.frames((width, height), 0)
        && model
            .engine
            .painted_grids()
            .panes_in_z_order()
            .into_iter()
            .find(|pane| pane.id == GridId(LEFT + index as u64))
            .is_some_and(|pane| model.tile_box(&pane).is_some())
}

/// The cells, as `(col, row)` on the screen, of the quiet line a slot
/// with no frame and no cursor draws outside a zoom: down its first column
/// where it is too narrow for a frame, along its first row where it is
/// only too short.
fn sliver_line(model: &Model, slot: Slot) -> Vec<(u16, u16)> {
    let (row, col, width, height) = slot;
    let offset = model.look.grid_offset();
    if width < view_core::model::MIN_FRAMED_SLOT.0 || model.look.frames((width, height), 0) {
        (row..row + height)
            .map(|r| (col + offset, r + offset))
            .collect()
    } else {
        (col..col + width)
            .map(|c| (c + offset, row + offset))
            .collect()
    }
}

/// `layout`'s model with nvim's own cells drawn where view must cover
/// them: a `~` fill in every window with no frame, its separator column
/// right of every slot and a `<` status row under it.
fn sub_minimum_model(layout: &SubMinimum) -> Model {
    let slots = &layout.slots;
    let mut model = tiled_model(true, TILED_HEIGHT, slots);
    if layout.docked {
        open_surface(
            &mut model,
            view_core::native::geometry::NativeSurface::Agent,
            view_core::native::geometry::SurfacePlacement::Overlay,
            view_core::native::geometry::Anchor::Right,
            None,
        );
    }
    let (grid_width, grid_height) = outer_grid(true, TILED_HEIGHT);
    let mut events = Vec::new();
    for (index, &(row, col, width, height)) in slots.iter().enumerate() {
        let grid = LEFT + index as u64;
        if !boxed(&model, slots, index) {
            let inner = model.look.inner_request((width, height), 0);
            let (fill_width, fill_height) = if inner == (0, 0) {
                (width, height)
            } else {
                inner
            };
            for r in 0..fill_height {
                events.push(line(grid, u64::from(r), &"~".repeat(fill_width.into()), 0));
            }
        }
        if col + width < grid_width {
            for r in row..row + height {
                events.push(UiEvent::GridLine {
                    grid: 1,
                    row: u64::from(r),
                    col_start: u64::from(col + width),
                    cells: vec![GridCell {
                        text: "│".to_string(),
                        hl_id: ENGINE_SEPARATOR_HL,
                        repeat: 1,
                    }],
                });
            }
        }
        if row + height < grid_height {
            events.push(UiEvent::GridLine {
                grid: 1,
                row: u64::from(row + height),
                col_start: u64::from(col),
                cells: vec![GridCell {
                    text: "<".to_string(),
                    hl_id: ENGINE_SEPARATOR_HL,
                    repeat: u64::from(width),
                }],
            });
        }
    }
    events.push(UiEvent::GridCursorGoto {
        grid: LEFT + layout.active as u64,
        row: 0,
        col: 0,
    });
    events.push(UiEvent::Flush);
    drive(&mut model, events);
    model
}

/// Fails naming the first of nvim's cells that reached the screen outside
/// every frame, and checks the quiet line of each slot with no frame and
/// no cursor: drawn in the frame colour when `lined`, absent when not.
fn assert_sub_minimum_screen(model: &Model, layout: &SubMinimum, lined: bool, what: &str) {
    let (name, slots, active) = (layout.name, &layout.slots, layout.active);
    let buf = tiled_frame(model);
    let offset = model.look.grid_offset();
    let inside = |index: usize, x: u16, y: u16| {
        let (row, col, width, height) = slots[index];
        (col + offset..col + offset + width).contains(&x)
            && (row + offset..row + offset + height).contains(&y)
    };
    let lines: Vec<(u16, u16)> = (0..slots.len())
        .filter(|&index| index != active && !boxed(model, slots, index))
        .flat_map(|index| sliver_line(model, slots[index]))
        .collect();
    // the docked panel's own cells, its border among them, from its gutter
    // to the screen's right edge
    let float_from = model
        .overlays()
        .last()
        .filter(|_| layout.docked)
        .and_then(|open| model.overlay_gutter(open))
        .map_or(buf.area.width, |gutter| gutter.col);
    for y in 0..buf.area.height {
        for x in 0..float_from {
            let symbol = buf[(x, y)].symbol();
            let framed_tile =
                (0..slots.len()).any(|index| boxed(model, slots, index) && inside(index, x, y));
            let active_text = symbol == "~" && inside(active, x, y);
            let quiet_line = lined && lines.contains(&(x, y));
            assert!(
                framed_tile || active_text || quiet_line || !["~", "<", "│"].contains(&symbol),
                "{name} {what}: nvim's {symbol:?} reached ({x}, {y}) outside every frame"
            );
        }
    }
    for &(x, y) in &lines {
        let cell = &buf[(x, y)];
        if lined {
            assert!(
                ["│", "─"].contains(&cell.symbol()) && cell.style().fg == rgb(VIEW_SEPARATOR_FG),
                "{name} {what}: no quiet line at ({x}, {y}): {cell:?}"
            );
        } else {
            assert_eq!(
                cell.symbol(),
                " ",
                "{name} {what}: a line at ({x}, {y}) beside a zoom"
            );
        }
    }
    let (row, col, width, height) = slots[active];
    if !boxed(model, slots, active) {
        assert_eq!(
            buf[(col + offset, row + offset)].symbol(),
            "~",
            "{name} {what}: the cursor's own window keeps its text"
        );
    } else if !layout.docked {
        let origin = view_surface::grid_origin(model);
        let pane = model
            .engine
            .painted_grids()
            .panes_in_z_order()
            .into_iter()
            .find(|pane| pane.id == GridId(LEFT + active as u64))
            .expect("the framed tile is placed");
        let text = TILE_TEXT[active.min(TILE_TEXT.len() - 1)];
        assert_eq!(
            buf[(origin.1 + pane.origin.1, origin.0 + pane.origin.0)].symbol(),
            &text[..1],
            "{name} {what}: the framed tile's text at {width}x{height}"
        );
    }
}

/// A slot too small to frame shows none of nvim's own cells: its window
/// text, the separator column beside it and the status row under it are
/// all the background the tiles sit on. The window the cursor is in keeps
/// its text, so what is typed there stays visible, and every other such
/// window shows as a quiet line in the frame colour, so no window is open
/// and unseen. It shipped showing the squeezed windows bare: a `~` column,
/// nvim's separator and a `<` statusline mark in each bottom corner of a
/// zoomed screen.
#[test]
fn a_slot_too_small_to_frame_shows_none_of_nvims_cells() {
    for layout in sub_minimum_layouts() {
        let model = sub_minimum_model(&layout);
        assert_sub_minimum_screen(&model, &layout, true, "outside a zoom");
    }
}

/// From the press of the `window zoom` verb until nvim puts the layout
/// back, the windows too narrow for a frame show nothing at all, and the
/// zoom starting or ending repaints the whole frame, since no window need
/// move with it. A layout nvim answers with no zoom kept shows each
/// one's quiet line again.
#[test]
fn the_windows_a_zoom_squeezes_show_no_line_while_it_stands() {
    use view_core::msg::{Effect, RpcCall};
    use view_core::native::placement::{LayoutReport, WindowReport};
    let layouts = sub_minimum_layouts();
    let layout = layouts
        .iter()
        .find(|layout| layout.name == "zoomed")
        .expect("the zoomed layout");
    let mut model = sub_minimum_model(layout);
    let press = |model: &mut Model| {
        let effects = update(
            model,
            Msg::FeatureInvoke {
                generation: None,
                feature: "window".to_string(),
                verb: "zoom".to_string(),
            },
        );
        effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Rpc(RpcCall::ZoomWindow { generation, .. }) => Some(*generation),
                _ => None,
            })
            .expect("the press asks nvim for a zoom")
    };
    let report = |generation: u64, zoom: u64| LayoutReport {
        tab: 1,
        generation,
        zoom,
        current: 1001,
        focus: (20, 1),
        windows: layout
            .slots
            .iter()
            .enumerate()
            .map(|(index, &(row, col, width, height))| WindowReport {
                win: 1000 + index as u64,
                width,
                height,
                row,
                col,
                narrowest: width <= 1,
                shortest: height <= 1,
                frame: None,
            })
            .collect(),
    };
    let _ = model.take_paint_damage();
    let generation = press(&mut model);
    assert!(
        model.take_paint_damage().full,
        "the press repaints the whole frame"
    );
    assert_sub_minimum_screen(&model, layout, false, "asked");
    let _ = update(&mut model, Msg::LayoutReported(report(generation, 1001)));
    assert_eq!(model.surfaces.zoom_windows(), [1001], "the zoom stands");
    assert_sub_minimum_screen(&model, layout, false, "zoomed");
    let generation = press(&mut model);
    assert_sub_minimum_screen(&model, layout, false, "asked back");
    let _ = model.take_paint_damage();
    model.dirty = false;
    let _ = update(&mut model, Msg::LayoutReported(report(generation, 0)));
    assert!(
        model.dirty,
        "a zoom ending on a report no flush follows asks for a frame"
    );
    assert!(
        model.take_paint_damage().full,
        "a zoom ending with no window moved repaints the whole frame"
    );
    assert!(model.surfaces.zoom_windows().is_empty(), "the zoom ended");
    assert_sub_minimum_screen(&model, layout, true, "put back");
}

/// The grid a float's own text arrives in, and the box it draws around
/// itself: an LSP hover or a completion menu wider than the window it
/// opened from paints its border into its own grid.
const TILED_FLOAT: u64 = 9;
const FLOAT_LINES: [&str; 3] = [
    "┌──── hover ─────┐",
    "│ across the gap │",
    "└────────────────┘",
];
/// The float's top-left cell, in the outer grid's own coordinates: far
/// enough left that the box crosses the gap band between the two tiles and
/// the frame column on each side of it.
const FLOAT_AT: (u16, u16) = (5, 30);

/// The gapped split with a float opened over the gap between the tiles.
fn tiled_float(gaps: bool) -> Tiles {
    let mut tiles = tiled(gaps);
    // nobody stands at `vim.notify`, so the hover waits for no text read
    let _ = update(&mut tiles.model, Msg::NotifySinkRead { foreign: false });
    let width = u64::try_from(FLOAT_LINES[0].chars().count()).unwrap_or(0);
    let mut events = vec![
        UiEvent::GridResize {
            grid: TILED_FLOAT,
            width,
            height: 3,
        },
        UiEvent::WinFloatPos {
            grid: TILED_FLOAT,
            win: WinHandle(1009),
            anchor: FloatAnchor::NorthWest,
            anchor_grid: 1,
            zindex: 50,
            compindex: 1,
            screen_row: u64::from(FLOAT_AT.0),
            screen_col: u64::from(FLOAT_AT.1),
        },
    ];
    for (row, text) in FLOAT_LINES.iter().enumerate() {
        events.push(line(TILED_FLOAT, row as u64, text, 0));
    }
    events.push(UiEvent::Flush);
    drive(&mut tiles.model, events);
    tiles
}

/// A float wide enough to cross the gap band keeps every cell of its own
/// box: the frames are painted where the separators are, under everything
/// that floats, so nothing draws through it.
///
/// Disconfirm: painting the frames after the whole pane list again puts the
/// gap's blank band and two frame columns through the float's rows.
#[test]
fn a_float_over_a_gap_keeps_its_border() {
    let tiles = tiled_float(true);
    let buf = tiled_frame(&tiles.model);
    let offset = tiles.model.look.grid_offset();
    for (index, text) in FLOAT_LINES.iter().enumerate() {
        let row = row_text(
            &buf,
            FLOAT_AT.0 + offset + u16::try_from(index).unwrap_or(0),
        );
        let start = usize::from(FLOAT_AT.1 + offset);
        let painted: String = row.chars().skip(start).take(text.chars().count()).collect();
        assert_eq!(
            &painted, text,
            "the frames were drawn through the float's own row {index}: {row:?}"
        );
    }
}

/// The row nvim keeps for its command line carries no run of the gapless
/// lattice: a line drawn there would sit on the mode message and the
/// answer to every prompt.
#[test]
fn the_gapless_lattice_stops_above_the_command_line() {
    let (_, grid_height) = outer_grid(false, TILED_HEIGHT);
    let tiles = tiled(false);
    let mut model = tiles.model;
    with_nvims_message_area(&mut model);
    drive(
        &mut model,
        vec![
            line(1, u64::from(grid_height - 1), "-- INSERT --", 0),
            UiEvent::Flush,
        ],
    );
    let buf = tiled_frame(&model);
    let offset = model.look.grid_offset();
    let command_line = row_text(&buf, grid_height - 1 + offset);
    assert!(
        command_line.contains("-- INSERT --"),
        "the lattice drew through nvim's command line: {command_line:?}"
    );
    assert!(
        !command_line.contains(['│', '─', '┴', '┼']),
        "the lattice left an edge on the command line: {command_line:?}"
    );
}

/// Records an attach carrying the tab line and gives the pill two names to
/// draw, which is the shape a tiles session runs in: the derived default
/// turns the row on and the tabpages are what it names.
fn with_the_pill(model: &mut Model) {
    let mut surfaces = view_core::native::ext::shipped_multigrid();
    surfaces.push(view_core::native::ext::Ext::Tabline);
    model.attach_surfaces(surfaces);
    drive(
        model,
        vec![UiEvent::TablineUpdate {
            current: view_core::events::TabHandle(1),
            tabs: vec![
                view_core::events::TabEntry {
                    tab: view_core::events::TabHandle(1),
                    name: "work".into(),
                },
                view_core::events::TabEntry {
                    tab: view_core::events::TabHandle(2),
                    name: "docs".into(),
                },
            ],
        }],
    );
}

/// The pill keeps row 0 to itself. Every horizontal run of the lattice
/// moves down a row once the row is reserved, so no frame edge is drawn
/// over a name a click has to land on.
#[test]
fn the_lattice_sits_under_the_pills_row() {
    let mut tiles = tiled(true);
    assert_eq!(
        tiles.model.chrome_rows(),
        0,
        "the fixture starts with the tab line left to nvim"
    );
    let (_, bare) = frame_lines(&tiled_frame(&tiles.model));
    with_the_pill(&mut tiles.model);
    assert_eq!(tiles.model.chrome_rows(), 1, "the pill reserves its row");
    let buf = tiled_frame(&tiles.model);
    let (_, under) = frame_lines(&buf);
    let moved: Vec<u16> = bare.iter().map(|row| row + 1).collect();
    assert_eq!(
        under.first().copied(),
        moved.first().copied(),
        "the lattice did not move under the pill: {under:?} against {moved:?}"
    );
    let pill = row_text(&buf, 0);
    assert!(
        pill.contains("work") && pill.contains("docs"),
        "the reserved row carries no names: {pill:?}"
    );
    assert!(
        !pill.contains(['\u{2502}', '\u{2500}', '\u{252c}', '\u{253c}']),
        "the lattice drew an edge through the pill's row: {pill:?}"
    );
}

/// The three committed tiers, as the name a golden carries and the four
/// capability probes that make it.
const TIERS: [(&str, bool, bool, bool, bool); 3] = [
    ("full", true, true, true, DRAWS_BOX_GLYPHS),
    ("standard", false, true, false, DRAWS_BOX_GLYPHS),
    ("basic", false, false, false, NO_BOX_GLYPHS),
];

#[test]
fn full_vsplit() {
    let goldens = Goldens::default();
    goldens.check("full-vsplit", &dump(true, true, true, DRAWS_BOX_GLYPHS));
}

#[test]
fn standard_vsplit() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-vsplit",
        &dump(false, true, false, DRAWS_BOX_GLYPHS),
    );
}

#[test]
fn basic_vsplit() {
    let goldens = Goldens::default();
    goldens.check("basic-vsplit", &dump(false, false, false, NO_BOX_GLYPHS));
}

/// The two crossings no file is committed for: the separator charset reads
/// the box-glyph probe and nothing else, so a 16-color terminal that draws
/// box glyphs is separated like any other and a truecolor one that cannot
/// falls to ASCII. Re-point the charset at the tier and both rows fail.
#[test]
fn a_terminals_tier_never_reaches_its_separator() {
    assert_eq!(
        dump(false, false, false, DRAWS_BOX_GLYPHS),
        dump(true, true, true, DRAWS_BOX_GLYPHS),
        "a 16-color terminal that draws box glyphs is separated like any other"
    );
    assert_eq!(
        dump(true, true, true, NO_BOX_GLYPHS),
        dump(false, false, false, NO_BOX_GLYPHS),
        "a terminal that cannot draw box glyphs is separated in ASCII, whatever its colors"
    );
}

/// The chrome groups the compositor resolves through must be groups nvim
/// broadcasts, or they can only ever hold their fallback. Asserted here
/// too, from the consumer's side, because the pin in `view-core` walks the
/// declared groups rather than the ones something paints with.
#[test]
fn the_pane_chrome_groups_resolve_from_the_live_table() {
    let mut table = view_core::hl::HlTable::new();
    table.define_attr(
        3,
        HlAttr {
            fg: Some(0x00AB_CDEF),
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        },
    );
    table.set_group("WinSeparator".to_string(), 3);
    let theme = view_core::theme::Theme::from_hl(&table);
    assert_eq!(
        theme.chrome(view_core::theme::ChromeGroup::WinSeparator).fg,
        Some(0x00AB_CDEF),
        "a colorscheme's own separator color never reached the theme"
    );
}

/// A tiled `:vsplit` on a canvas wide enough to carry frames: grid 1 is the
/// terminal less the ring, two windows sit side by side with nvim's
/// separator column between them, and each window's grid is the inner size
/// the look asked nvim for.
const TILED_WIDTH: u16 = 80;
const TILED_HEIGHT: u16 = 24;
const ACCENT_FG: u32 = 0x0089_B4FA;
/// One word per window, so a golden names which tile each rect holds.
const TILE_TEXT: [&str; 3] = ["left", "right", "under"];

struct Tiles {
    /// The slot nvim gave each window, as `(row, col, width, height)`.
    slots: Vec<(u16, u16, u16, u16)>,
    model: Model,
}

fn tiled(gaps: bool) -> Tiles {
    tiled_at(gaps, (TILED_WIDTH, TILED_HEIGHT), 0)
}

/// [`tiled`] on a terminal of `size` with `chrome_rows` of pill above the
/// lattice.
fn tiled_at(gaps: bool, size: (u16, u16), chrome_rows: u16) -> Tiles {
    let (grid_width, grid_height) = outer_grid_at(gaps, size, chrome_rows);
    // tiles hold nvim at `laststatus = 2` whatever `[native] statusline`
    // says, so every window has a status row of its own under it, and a
    // session owning the command line keeps no row for it
    let window_height = grid_height - 1;
    let left_width = (grid_width - 1) / 2;
    let right_col = left_width + 1;
    let slots = vec![
        (0, 0, left_width, window_height),
        (0, right_col, grid_width - right_col, window_height),
    ];
    Tiles {
        model: tiled_model_at(gaps, size, chrome_rows, &slots),
        slots,
    }
}

/// A `:split` on a terminal of `size`: two windows stacked, each with its
/// own status row under it.
fn stacked_at(gaps: bool, size: (u16, u16), chrome_rows: u16) -> Tiles {
    let (grid_width, grid_height) = outer_grid_at(gaps, size, chrome_rows);
    let top_height = (grid_height - 2).div_ceil(2);
    let slots = vec![
        (0, 0, grid_width, top_height),
        (top_height + 1, 0, grid_width, grid_height - 2 - top_height),
    ];
    Tiles {
        model: tiled_model_at(gaps, size, chrome_rows, &slots),
        slots,
    }
}

/// The same vsplit with the right-hand column split again, so a frame meets
/// three neighbours and the lattice has an interior crossing.
fn tiled_nested(gaps: bool) -> Tiles {
    nested_at(gaps, (TILED_WIDTH, TILED_HEIGHT))
}

/// [`tiled_nested`] on a terminal of `size`.
fn nested_at(gaps: bool, size: (u16, u16)) -> Tiles {
    let (grid_width, grid_height) = outer_grid_at(gaps, size, 0);
    let left_width = (grid_width - 1) / 2;
    let right_col = left_width + 1;
    let right_width = grid_width - right_col;
    // every window keeps a status row under the `laststatus = 2` hold, so
    // the right column spends two of its rows on them where the left
    // spends one
    let top_height = (grid_height - 2).div_ceil(2);
    let slots = vec![
        (0, 0, left_width, grid_height - 1),
        (0, right_col, right_width, top_height),
        (
            top_height + 1,
            right_col,
            right_width,
            grid_height - 2 - top_height,
        ),
    ];
    Tiles {
        model: tiled_model_at(gaps, size, 0, &slots),
        slots,
    }
}

/// The vsplit after `window fit` on the left tile: its one short line fits
/// to `winwidth`'s floor of 20 text columns, the frame's columns on both
/// sides added to the slot, and the right tile takes the rest.
fn tiled_fitted(gaps: bool) -> Tiles {
    let (grid_width, grid_height) = outer_grid(gaps, TILED_HEIGHT);
    let inset = view_core::model::Look::new(view_core::model::Panes::Tiles, gaps)
        .inset()
        .1;
    let left_width = 20 + 2 * inset;
    let right_col = left_width + 1;
    let slots = vec![
        (0, 0, left_width, grid_height - 1),
        (0, right_col, grid_width - right_col, grid_height - 1),
    ];
    Tiles {
        model: tiled_model(gaps, TILED_HEIGHT, &slots),
        slots,
    }
}

/// The size of grid 1 under a look, which is the terminal less the ring the
/// look spends on its outer frame.
fn outer_grid(gaps: bool, height: u16) -> (u16, u16) {
    outer_grid_at(gaps, (TILED_WIDTH, height), 0)
}

fn outer_grid_at(gaps: bool, size: (u16, u16), chrome_rows: u16) -> (u16, u16) {
    let look = view_core::model::Look::new(view_core::model::Panes::Tiles, gaps);
    view_core::model::grid_target_for(size, chrome_rows, false, look.ring())
}

/// Hands the message area back to nvim, which is the session nvim keeps a
/// command-line row of its own at the grid's foot for: an attach carrying
/// `ext_messages` has nvim zero `cmdheight` whatever else it carries.
///
/// The tab line stays with nvim here for [`tiled_model`]'s reason: the row
/// the pill takes is a separate question from the row nvim's command line
/// keeps.
fn with_nvims_message_area(model: &mut Model) {
    model.attach_surfaces(without(&[view_core::native::ext::Ext::Messages]));
}

/// Every attach the `[native]` switches can produce, each once and with
/// the multigrid option the tiles run under. The tab line is left out: the
/// row the pill takes is [`tiled_model`]'s separate question, and a walk
/// that wants it adds it.
fn attach_shapes() -> Vec<Vec<view_core::native::ext::Ext>> {
    use view_core::native::ext::{attached_under, switch_sets, Ext};
    let mut shapes: Vec<Vec<Ext>> = Vec::new();
    for on in switch_sets() {
        let mut shape = attached_under(|id| on.contains(&id));
        shape.retain(|ext| *ext != Ext::Tabline);
        shape.push(Ext::Multigrid);
        if !shapes.contains(&shape) {
            shapes.push(shape);
        }
    }
    shapes
}

/// Where view draws the message area nvim keeps no command-line row, so
/// the grid's last row is the lowest window's status row, which the frames
/// replace whatever the palette switch says. Where nvim keeps the messages
/// the row is its command line and keeps its text.
#[test]
fn the_grids_last_row_is_nvims_only_where_it_keeps_the_messages() {
    const STATUS: &str = "NvimTree_1 [-] 1:1 NORMAL";
    for gaps in [true, false] {
        for shape in attach_shapes() {
            let keeps = !shape.contains(&view_core::native::ext::Ext::Messages);
            let (grid_width, grid_height) = outer_grid(gaps, TILED_HEIGHT);
            let slots = vec![(0, 0, grid_width, grid_height - 1 - u16::from(keeps))];
            let mut model = tiled_model(gaps, TILED_HEIGHT, &slots);
            model.attach_surfaces(shape.clone());
            drive(
                &mut model,
                vec![
                    line(1, u64::from(grid_height - 1), STATUS, 0),
                    UiEvent::Flush,
                ],
            );
            let buf = tiled_frame(&model);
            let last = row_text(&buf, grid_height - 1 + model.look.grid_offset());
            let label = format!("gaps={gaps} attached={shape:?}");
            assert_eq!(
                last.contains(STATUS),
                keeps,
                "{label}: the grid's last row reads {last:?}"
            );
            if !keeps && !gaps {
                assert!(
                    last.contains('─'),
                    "{label}: the lowest frame's bottom edge is missing: {last:?}"
                );
            }
        }
    }
}

/// The shipped attach less `dropped`, which is what a `[native]` switch
/// turned off leaves.
fn without(dropped: &[view_core::native::ext::Ext]) -> Vec<view_core::native::ext::Ext> {
    view_core::native::ext::shipped_multigrid()
        .into_iter()
        .filter(|ext| !dropped.contains(ext))
        .collect()
}

fn tiled_model(gaps: bool, height: u16, slots: &[(u16, u16, u16, u16)]) -> Model {
    tiled_model_at(gaps, (TILED_WIDTH, height), 0, slots)
}

/// [`tiled_model`] on a terminal of `size`, its grid 1 sized for
/// `chrome_rows` of pill; the caller attaches the tab line that fills them.
fn tiled_model_at(
    gaps: bool,
    size: (u16, u16),
    chrome_rows: u16,
    slots: &[(u16, u16, u16, u16)],
) -> Model {
    let (grid_width, grid_height) = outer_grid_at(gaps, size, chrome_rows);
    let look = view_core::model::Look::new(view_core::model::Panes::Tiles, gaps);
    let mut model = Model::new().with_look(look);
    model.term_width = size.0;
    model.term_height = size.1;
    model.statusline_enabled = true;
    // the shipped attach: view owns the message area, so nvim keeps
    // `cmdheight` at 0 and the grid's last row is a window's status row.
    // The tab line is left with nvim, which is what
    // keeps the lattice at the top of the screen: the row the pill takes is
    // `the_lattice_sits_under_the_pills_row`'s question, and every slot here
    // would otherwise be one row lower for a reason that has nothing to do
    // with frames
    model.attach_surfaces(view_core::native::ext::shipped_multigrid());
    model.caps = model.caps.with_unicode_boxes(DRAWS_BOX_GLYPHS);
    let mut events = vec![
        UiEvent::GridResize {
            grid: 1,
            width: u64::from(grid_width),
            height: u64::from(grid_height),
        },
        attr(VIEW_SEPARATOR_HL, VIEW_SEPARATOR_FG),
        UiEvent::HlGroupSet {
            name: "WinSeparator".to_string(),
            hl_id: VIEW_SEPARATOR_HL,
        },
    ];
    for (index, slot) in slots.iter().copied().enumerate() {
        let grid = LEFT + index as u64;
        let (row, col, width, height) = slot;
        // the inner size the look asks for, which is the size nvim answers
        // the request with
        let (inner_width, inner_height) = look.inner_request((width, height), 0);
        let (inner_width, inner_height) = if (inner_width, inner_height) == (0, 0) {
            (width, height)
        } else {
            (inner_width, inner_height)
        };
        events.push(UiEvent::WinPos {
            grid,
            win: WinHandle(1000 + index as u64),
            startrow: u64::from(row),
            startcol: u64::from(col),
            width: u64::from(width),
            height: u64::from(height),
        });
        events.push(UiEvent::GridResize {
            grid,
            width: u64::from(inner_width),
            height: u64::from(inner_height),
        });
        events.push(line(grid, 0, TILE_TEXT[index.min(TILE_TEXT.len() - 1)], 0));
    }
    events.extend([
        UiEvent::GridCursorGoto {
            grid: LEFT,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ]);
    drive(&mut model, events);
    model.engine.set_accent_token(Some(ACCENT_FG));
    model
        .engine
        .statusline
        .apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
    for (index, _) in slots.iter().enumerate() {
        let _ = update(
            &mut model,
            Msg::WindowStatus {
                win: WinHandle(1000 + index as u64),
                status: window_status(TILE_TEXT[index.min(TILE_TEXT.len() - 1)], index),
            },
        );
    }
    model
}

/// One window's reported status, distinct per tile so a golden names which
/// frame carries which.
fn window_status(name: &str, index: usize) -> WindowStatus {
    let mut status = WindowStatus::default();
    status.buf = 1 + index as u64;
    status.name = format!("{name}.rs");
    status.row = 1 + index as u32;
    status.col = 1;
    status.errors = index as u32;
    status
}

fn tiled_frame(model: &Model) -> Buffer {
    tiled_frame_and_caret(model).0
}

/// [`tiled_frame`], with the caret the render it painted placed, as
/// `(col, row)`.
fn tiled_frame_and_caret(model: &Model) -> (Buffer, Option<(u16, u16)>) {
    let surface = view_surface::render(model);
    let backend = TestBackend::new(model.term_width, model.term_height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| composite_into(f.buffer_mut(), model, &surface, &Damage::full()))
        .unwrap();
    let caret = surface.cursor.map(|cursor| (cursor.col, cursor.row));
    (terminal.backend().buffer().clone(), caret)
}

/// Every column carrying a vertical frame run, and every row carrying a
/// horizontal one, read back off the composited screen.
fn frame_lines(buf: &Buffer) -> (Vec<u16>, Vec<u16>) {
    let is = |col: u16, row: u16, glyphs: &str| glyphs.contains(buf[(col, row)].symbol());
    let cols = (0..buf.area.width)
        .filter(|&col| {
            (0..buf.area.height)
                .filter(|&row| is(col, row, "│├┤┼┬┴"))
                .count()
                >= 2
        })
        .collect();
    let rows = (0..buf.area.height)
        .filter(|&row| {
            (0..buf.area.width)
                .filter(|&col| is(col, row, "─├┤┼┬┴"))
                .count()
                >= 2
        })
        .collect();
    (cols, rows)
}

/// Paints what nvim puts on grid 1 around its windows: a `│` in every
/// separator column and a status line in every status row.
fn with_nvims_own_lattice(tiles: &mut Tiles) {
    let (grid_width, grid_height) = tiles
        .model
        .engine
        .grids()
        .grid(view_core::grid::registry::GLOBAL_GRID)
        .map(view_core::grid::Grid::size)
        .expect("grid 1 is sized");
    let mut rows = vec![vec![' '; usize::from(grid_width)]; usize::from(grid_height)];
    for &(row, col, width, height) in &tiles.slots {
        let (sep, status) = (col + width, row + height);
        for r in row..=status.min(grid_height - 1) {
            if sep < grid_width {
                rows[usize::from(r)][usize::from(sep)] = '│';
            }
        }
        if status < grid_height {
            for c in col..(col + width).min(grid_width) {
                rows[usize::from(status)][usize::from(c)] = '=';
            }
        }
    }
    let mut events: Vec<UiEvent> = rows
        .iter()
        .enumerate()
        .map(|(r, cells)| line(1, r as u64, &cells.iter().collect::<String>(), 0))
        .collect();
    events.push(UiEvent::Flush);
    drive(&mut tiles.model, events);
}

/// Every column and every row a frame corner stands in, read back off the
/// composited screen. Corners survive an edge filled with text, which a
/// count of line glyphs does not at narrow widths.
fn corner_lines(buf: &Buffer) -> (Vec<u16>, Vec<u16>) {
    let corner = |col: u16, row: u16| "╭╮╰╯".contains(buf[(col, row)].symbol());
    let cols = (0..buf.area.width)
        .filter(|&col| (0..buf.area.height).any(|row| corner(col, row)))
        .collect();
    let rows = (0..buf.area.height)
        .filter(|&row| (0..buf.area.width).any(|col| corner(col, row)))
        .collect();
    (cols, rows)
}

/// Neighbours side by side and stacked, at every width a terminal is
/// likely to have: exactly one cell lies between the facing frame lines,
/// it is gap, and nothing nvim painted there survives.
#[test]
fn two_neighbours_sit_one_gap_apart_on_both_axes() {
    for width in 20..=120u16 {
        for stacked in [false, true] {
            let mut tiles = if stacked {
                stacked_at(true, (width, TILED_HEIGHT), 0)
            } else {
                tiled_at(true, (width, TILED_HEIGHT), 0)
            };
            with_nvims_own_lattice(&mut tiles);
            let buf = tiled_frame(&tiles.model);
            let (cols, rows) = corner_lines(&buf);
            let lines = if stacked { &rows } else { &cols };
            assert_eq!(
                lines.len(),
                4,
                "width {width} stacked={stacked}: two tiles carry two frame lines each: {lines:?}"
            );
            let (near, far) = (lines[1], lines[2]);
            assert_eq!(
                far - near - 1,
                1,
                "width {width} stacked={stacked}: one cell between facing frames: {lines:?}"
            );
            let gap = near + 1;
            let cells: Vec<(u16, u16)> = if stacked {
                (cols[0]..=cols[1]).map(|x| (x, gap)).collect()
            } else {
                (rows[0]..=rows[1]).map(|y| (gap, y)).collect()
            };
            for (x, y) in cells {
                assert_eq!(
                    buf[(x, y)].symbol(),
                    " ",
                    "width {width} stacked={stacked}: ({x}, {y}) between two frames is gap"
                );
            }
            for y in 0..TILED_HEIGHT {
                assert!(
                    !row_text(&buf, y).contains('='),
                    "width {width} stacked={stacked}: nvim's status row survived on row {y}"
                );
            }
        }
    }
}

/// Every terminal size from small to generous, with and without the pill:
/// one empty cell between the frames and the terminal edge on the left,
/// the right and the bottom, and between the frames and the pill (or the
/// top edge) above.
#[test]
fn the_outer_gap_is_one_cell_on_every_side() {
    for width in 20..=120u16 {
        for height in 8..=50u16 {
            for pill in [0u16, 1] {
                let mut tiles = tiled_at(true, (width, height), pill);
                if pill == 1 {
                    with_the_pill(&mut tiles.model);
                }
                with_nvims_own_lattice(&mut tiles);
                let buf = tiled_frame(&tiles.model);
                let (cols, rows) = corner_lines(&buf);
                let size = format!("{width}x{height} pill={pill}");
                assert_eq!(cols.first(), Some(&1), "{size}: left gap {cols:?}");
                assert_eq!(
                    cols.last(),
                    Some(&(width - 2)),
                    "{size}: right gap {cols:?}"
                );
                assert_eq!(rows.first(), Some(&(pill + 1)), "{size}: top gap {rows:?}");
                assert_eq!(
                    rows.last(),
                    Some(&(height - 2)),
                    "{size}: the status row is the bottom gap {rows:?}"
                );
                for y in pill..height {
                    for x in [0, width - 1] {
                        assert_eq!(buf[(x, y)].symbol(), " ", "{size}: edge cell ({x}, {y})");
                    }
                }
                for x in 0..width {
                    for y in [pill, height - 1] {
                        assert_eq!(buf[(x, y)].symbol(), " ", "{size}: edge cell ({x}, {y})");
                    }
                }
            }
        }
    }
}

#[test]
fn no_two_gapless_edge_lines_are_adjacent() {
    let buf = tiled_frame(&tiled(false).model);
    let (cols, rows) = frame_lines(&buf);
    assert!(!cols.is_empty() && !rows.is_empty(), "no lattice was drawn");
    for lines in [&cols, &rows] {
        for pair in lines.windows(2) {
            assert!(
                pair[1] - pair[0] > 1,
                "two edge lines sit side by side, which is a doubled edge: {lines:?}"
            );
        }
    }
}

#[test]
fn a_gapless_junction_takes_the_crossing_glyph() {
    let tiles = tiled(false);
    let buf = tiled_frame(&tiles.model);
    let (_, col, width, _) = tiles.slots[0];
    // the engine layer sits one cell in from the terminal on each axis
    // under gapless, so the lattice's own coordinates shift with it
    let x = col + width + 1;
    assert_eq!(
        buf[(x, 0)].symbol(),
        "┬",
        "the separator column starts where the ring's top run carries on"
    );

    // the nested layout is where a line carries on past the junction
    let nested = tiled_nested(false);
    let buf = tiled_frame(&nested.model);
    let (row, col, _, height) = nested.slots[1];
    assert_eq!(
        buf[(col, row + height + 1)].symbol(),
        "├",
        "the row under the upper right tile starts where the column beside \
         the left tile carries on"
    );
    assert_eq!(
        buf[(TILED_WIDTH - 1, row + height + 1)].symbol(),
        "┤",
        "that row ends on the ring's right column"
    );
}

#[test]
fn only_the_active_tiles_frame_carries_the_accent_fg() {
    let tiles = tiled(true);
    let buf = tiled_frame(&tiles.model);
    let accent = rgb(ACCENT_FG).expect("the accent token resolves to a colour");
    let frame_fg = |slot: (u16, u16, u16, u16)| {
        let (row, col, _, _) = slot;
        buf[(col + 1, row + 1)].fg
    };
    assert_eq!(
        frame_fg(tiles.slots[0]),
        accent,
        "the tile the cursor is in carries the accent"
    );
    assert_ne!(
        frame_fg(tiles.slots[1]),
        accent,
        "every other tile's frame is the quiet separator colour"
    );
}

/// The empty band between the frames and the terminal edge is as wide on
/// every side, with the statusline feature on or off. The hold that keeps
/// `laststatus = 2` under tiles whatever the switch says is covered by
/// `a_panes_flip_reissues_the_hold_the_look_decides` and the live test
/// `a_disabled_statusline_under_tiles_is_held_at_two_until_released`; the
/// painter reads no `laststatus` of its own, so this pass only checks that
/// emptying the fixtures' status segments leaves the frames and the margin
/// unchanged.
#[test]
fn a_gapped_layout_leaves_the_same_margin_on_every_side() {
    for (statusline, mut tiles) in [
        (true, tiled(true)),
        (true, tiled_nested(true)),
        (false, tiled(true)),
        (false, tiled_nested(true)),
    ] {
        tiles.model.statusline_enabled = statusline;
        let buf = tiled_frame(&tiles.model);
        let frame_cells: Vec<(u16, u16)> = (0..TILED_HEIGHT)
            .flat_map(|y| (0..TILED_WIDTH).map(move |x| (x, y)))
            .filter(|&(x, y)| ["╭", "╮", "╰", "╯", "│", "─"].contains(&buf[(x, y)].symbol()))
            .collect();
        let top = frame_cells
            .iter()
            .map(|c| c.1)
            .min()
            .expect("a frame was drawn");
        let bottom = frame_cells
            .iter()
            .map(|c| c.1)
            .max()
            .expect("a frame was drawn");
        let left = frame_cells
            .iter()
            .map(|c| c.0)
            .min()
            .expect("a frame was drawn");
        let right = frame_cells
            .iter()
            .map(|c| c.0)
            .max()
            .expect("a frame was drawn");
        let margins = (
            top,
            TILED_HEIGHT - 1 - bottom,
            left,
            TILED_WIDTH - 1 - right,
        );
        assert_eq!(
            margins,
            (1, 1, 1, 1),
            "statusline = {statusline}: (top, bottom, left, right) empty cells \
             between the frames and the edge"
        );
    }
}

/// The fixture's `Normal` states no background, which is what a
/// transparent colorscheme sends, and the inactive frame is the stated
/// `WinSeparator` fg with nothing blended into it.
#[test]
fn an_inactive_tiles_frame_is_the_separator_colour_the_colorscheme_states() {
    for gaps in [true, false] {
        let mut tiles = tiled(gaps);
        // the right tile takes the cursor, so the left one's outer edge
        // belongs to an inactive tile alone under both looks
        drive(
            &mut tiles.model,
            vec![
                UiEvent::GridCursorGoto {
                    grid: LEFT + 1,
                    row: 0,
                    col: 0,
                },
                UiEvent::Flush,
            ],
        );
        let buf = tiled_frame(&tiles.model);
        let separator = rgb(VIEW_SEPARATOR_FG).expect("the separator resolves to a colour");
        let (row, _, _, height) = tiles.slots[0];
        // a gapped frame is its slot's own edge, which starts one cell in
        // from the terminal; a gapless one is the ring's own column
        let edge = if gaps { 1 } else { 0 };
        let y = row + 1 + height / 2;
        assert_eq!(
            (buf[(edge, y)].symbol(), buf[(edge, y)].fg),
            ("│", separator),
            "gaps = {gaps}: the inactive tile's left edge is WinSeparator's own fg, undimmed"
        );
    }
}

/// Where `WinSeparator` states no colour of its own (unset, or the same
/// fg as `Normal`, which is how nvim's default scheme links it), the
/// inactive frame takes the float border's derivation: the dimmed text
/// colour, or grey where `Normal` has no fg either.
#[test]
fn an_inactive_tiles_frame_without_a_separator_colour_is_the_dimmed_text_colour() {
    const NORMAL_FG: u32 = 0x00A0_B0C0;
    const DIMMED_NORMAL_FG: u32 = 0x0060_6973;
    const GREY_FLOOR: u32 = 0x0080_8080;
    let unset = UiEvent::HlGroupSet {
        name: "WinSeparator".to_string(),
        hl_id: 0,
    };
    let normal_fg = UiEvent::DefaultColorsSet {
        fg: Some(NORMAL_FG),
        bg: None,
        sp: None,
    };
    let cases = [
        ("unset, Normal with no fg", vec![unset.clone()], GREY_FLOOR),
        (
            "unset, Normal with an fg",
            vec![unset, normal_fg.clone()],
            DIMMED_NORMAL_FG,
        ),
        (
            "the same fg as Normal",
            vec![normal_fg, attr(VIEW_SEPARATOR_HL, NORMAL_FG)],
            DIMMED_NORMAL_FG,
        ),
    ];
    for (case, events, expected) in cases {
        for gaps in [true, false] {
            let mut tiles = tiled(gaps);
            let mut events = events.clone();
            events.extend([
                UiEvent::GridCursorGoto {
                    grid: LEFT + 1,
                    row: 0,
                    col: 0,
                },
                UiEvent::Flush,
            ]);
            drive(&mut tiles.model, events);
            let buf = tiled_frame(&tiles.model);
            let (row, _, _, height) = tiles.slots[0];
            let edge = if gaps { 1 } else { 0 };
            let y = row + 1 + height / 2;
            assert_eq!(
                (buf[(edge, y)].symbol(), buf[(edge, y)].fg),
                ("│", rgb(expected).expect("a colour")),
                "{case}, gaps = {gaps}: the inactive tile's left edge"
            );
        }
    }
}

#[test]
fn a_grid_line_on_a_window_leaves_the_frame_rows_undamaged() {
    let mut tiles = tiled(true);
    let _ = tiles.model.take_paint_damage();
    drive(&mut tiles.model, vec![line(LEFT, 1, "typed", 0)]);
    let damage = tiles.model.take_paint_damage();
    let (row, _, _, height) = tiles.slots[0];
    let offset = tiles.model.chrome_rows() + tiles.model.look.grid_offset();
    let damaged = Damage::from_frame(&damage, offset, &[], false);
    assert!(
        damaged.covers(offset + row + 1 + 1),
        "the row the line landed on is repainted"
    );
    for frame_row in [row, row + height - 1] {
        assert!(
            !damaged.covers(offset + frame_row),
            "a grid line inside a window damaged the frame row at {frame_row}"
        );
    }
}

/// A session's first frame, before the engine has sent a picture to put
/// inside it.
fn shell_model(look: view_core::model::Look) -> Model {
    let mut model = Model::new().with_look(look);
    model.term_width = TILED_WIDTH;
    model.term_height = TILED_HEIGHT;
    model.caps = model.caps.with_unicode_boxes(DRAWS_BOX_GLYPHS);
    model.chrome_painted = false;
    model.statusline_enabled = true;
    model
}

fn shell_frame(look: view_core::model::Look) -> Buffer {
    tiled_frame(&shell_model(look))
}

/// The rect the bar claims on that frame, or `None` where the look gives
/// it no row. Read off the surface, since an empty bar paints no glyph
/// either way.
fn shell_bar_rect(look: view_core::model::Look) -> Option<view_surface::Rect> {
    view_surface::render(&shell_model(look))
        .layers
        .iter()
        .find_map(|layer| {
            matches!(layer.kind, view_surface::LayerKind::Statusline(_)).then_some(layer.rect)
        })
}

#[test]
fn the_shell_frame_paints_the_ring_under_tiles_and_the_bar_under_nvim() {
    let tiles = shell_frame(view_core::model::Look::new(
        view_core::model::Panes::Tiles,
        true,
    ));
    assert_eq!(
        tiles[(0, 0)].symbol(),
        "╭",
        "the tiled shell opens with the ring's own corner"
    );
    // tiles keep no row for a bar, so the ring runs to the terminal's own
    // bottom row
    assert_eq!(
        tiles[(TILED_WIDTH - 1, TILED_HEIGHT - 1)].symbol(),
        "╯",
        "and closes on the terminal's own bottom row"
    );

    let nvim = shell_frame(view_core::model::Look::new(
        view_core::model::Panes::Nvim,
        true,
    ));
    assert_eq!(
        row_text(&nvim, TILED_HEIGHT - 1).trim(),
        "",
        "the nvim-mode shell is a bar, which carries no glyph of its own"
    );
    let ringed = (0..TILED_HEIGHT)
        .any(|row| row_text(&nvim, row).contains(['\u{256d}', '\u{2500}', '\u{2502}']));
    assert!(
        !ringed,
        "the nvim-mode shell reserves a row for its bar and frames nothing"
    );

    // the bar's own rect, which the blank row above cannot discriminate:
    // this frame has no grid to measure, and the arithmetic the attached
    // frame uses put a two-cell bar in the ring's top-left corner here
    for gaps in [true, false] {
        for panes in [
            view_core::model::Panes::Tiles,
            view_core::model::Panes::Nvim,
        ] {
            let look = view_core::model::Look::new(panes, gaps);
            let expected = (panes == view_core::model::Panes::Nvim)
                .then(|| view_surface::Rect::new(TILED_HEIGHT - 1, 0, TILED_WIDTH, 1));
            assert_eq!(
                shell_bar_rect(look),
                expected,
                "the shell frame's bar row disagreed with the look \
                 ({panes:?}, gaps {gaps})"
            );
        }
    }
}

/// Nothing reserves a bottom row under tiles: the segments sit in each
/// frame's own bottom edge, so the bar's row would be a blank one the ring
/// has to stop above.
///
/// Four readers answer the question and a disagreement between any two
/// leaves a row painted by nobody or a grid an cell taller than the space
/// for it: the model's own answer, the geometry the spawn's `--cmd` asks
/// nvim for, the outer grid's target size, and whether the composed frame
/// carries a bar layer at all.
#[test]
fn no_bar_row_stands_under_tiles() {
    for gaps in [true, false] {
        for (panes, bar) in [
            (view_core::model::Panes::Tiles, 0),
            (view_core::model::Panes::Nvim, 1),
        ] {
            let look = view_core::model::Look::new(panes, gaps);
            let mut model = shell_model(look);
            model.chrome_painted = true;
            assert_eq!(
                model.statusline_rows(),
                bar,
                "the model's own bar rows ({panes:?}, gaps {gaps})"
            );
            assert_eq!(
                look.bar_rows(true),
                bar,
                "the rule the spawn geometry reads ({panes:?}, gaps {gaps})"
            );
            assert_eq!(
                model.grid_target().1,
                TILED_HEIGHT - look.ring().min(1) - bar,
                "the outer grid's height ({panes:?}, gaps {gaps})"
            );
            assert_eq!(
                shell_bar_rect(look).is_some(),
                bar > 0,
                "the composed frame's bar layer ({panes:?}, gaps {gaps})"
            );
        }
    }
}

/// The rows a gapped tile's two frame edges land on, and the one row a
/// gapless tile's single edge does.
fn edge_rows(model: &Model, slot: (u16, u16, u16, u16)) -> (u16, u16) {
    let offset = model.look.grid_offset() + model.chrome_rows();
    let [top, bottom] = model.look.edge_rows(slot);
    (top + offset, bottom + offset)
}

/// The mode belongs to the session, so it shows only on the tile the user
/// is typing into. Two tiles both claiming `-- INSERT --` would say the user
/// is in both at once.
#[test]
fn an_inactive_tile_shows_no_mode_segment() {
    let tiles = tiled(true);
    let buf = tiled_frame(&tiles.model);
    let (_, active_row) = edge_rows(&tiles.model, tiles.slots[0]);
    let (_, inactive_row) = edge_rows(&tiles.model, tiles.slots[1]);
    assert!(
        row_text(&buf, active_row).contains("-- INSERT --"),
        "the tile the cursor is in lost its mode: {:?}",
        row_text(&buf, active_row)
    );
    // one row, two tiles: the assertion above already read the left half
    // of it, so the right half is where an inactive mode would show
    let (_, _, left_width, _) = tiles.slots[0];
    let right = row_text(&buf, inactive_row);
    let right = right
        .chars()
        .skip(usize::from(left_width))
        .collect::<String>();
    assert!(
        !right.contains("INSERT"),
        "the tile the cursor is not in claimed the mode: {right:?}"
    );
}

/// Under tiles the position comes from the bridge's `window` trigger,
/// because nvim stops emitting `msg_ruler` the moment `laststatus` is 2 and
/// the segment would otherwise read a number frozen at the last frame
/// before the hold went in.
#[test]
fn the_position_segment_reads_the_window_trigger_under_tiles() {
    let tiles = tiled(true);
    let mut model = tiles.model;
    model
        .engine
        .statusline
        .apply(view_core::native::statusline::SegmentUpdate::Ruler(
            "99,99".to_string(),
        ));
    let _ = update(
        &mut model,
        Msg::WindowStatus {
            win: WinHandle(1000),
            status: {
                let mut status = WindowStatus::default();
                status.name = "left.rs".to_string();
                status.row = 42;
                status.col = 13;
                status
            },
        },
    );
    let buf = tiled_frame(&model);
    let (_, bottom) = edge_rows(&model, tiles.slots[0]);
    let edge = row_text(&buf, bottom);
    assert!(
        edge.contains("42:13"),
        "the tile's own position never reached its frame: {edge:?}"
    );
    assert!(
        !edge.contains("99,99"),
        "the tile's frame took the session's stale ruler: {edge:?}"
    );
}

/// A plugin's scratch window is a tile like any other, and its buffer name
/// and cursor say nothing a person reads there: the frame names the tile
/// by its filetype and keeps no position or branch.
#[test]
fn a_plugin_scratch_tile_is_titled_by_its_filetype_and_carries_no_position() {
    let tiles = tiled(true);
    let mut model = tiles.model;
    model
        .engine
        .statusline
        .apply(SegmentUpdate::GitBranch("dev/p6-polish".to_string()));
    let mut status = WindowStatus::default();
    status.name = "NvimTree_1".to_string();
    status.row = 1;
    status.col = 1;
    status.kind = view_core::model::TileKind::classify_window("nofile", "NvimTree", false, false);
    let _ = update(
        &mut model,
        Msg::WindowStatus {
            win: WinHandle(1000),
            status,
        },
    );
    let buf = tiled_frame(&model);
    let (top, bottom) = edge_rows(&model, tiles.slots[0]);
    let (_, _, left_width, _) = tiles.slots[0];
    let left = |row: u16| -> String {
        row_text(&buf, row)
            .chars()
            .take(usize::from(left_width) + 2)
            .collect()
    };
    let (title, segments) = (left(top), left(bottom));
    assert!(
        title.contains("╭ NvimTree ─") && !title.contains("NvimTree_1"),
        "the plugin's tile carries its buffer name: {title:?}"
    );
    assert!(
        !segments.contains("dev/p6-polish") && !segments.contains("1:1"),
        "the plugin's tile carries a file's segments: {segments:?}"
    );
}

/// The vsplit with the tile at `index` reporting `kind`, and a branch on
/// the session so a golden shows which tiles carry it.
fn special_tile(mut tiles: Tiles, index: usize, kind: view_core::model::TileKind) -> Tiles {
    tiles
        .model
        .engine
        .statusline
        .apply(SegmentUpdate::GitBranch("dev/p6-polish".to_string()));
    let mut status = window_status("options", index);
    status.name = "options.txt".to_string();
    status.row = 12;
    status.col = 5;
    status.lines = 40;
    status.kind = kind;
    let _ = update(
        &mut tiles.model,
        Msg::WindowStatus {
            win: WinHandle(1000 + index as u64),
            status,
        },
    );
    tiles
}

/// A help page in the active left tile: titled by its page, and its only
/// segment the position, with no mode, branch or diagnostics. `FloatTitle`
/// is themed, so the help title reads in its own colour and the file title
/// beside it keeps the edge's.
fn help_tile() -> Tiles {
    let mut tiles = special_tile(tiled(true), 0, view_core::model::TileKind::Help);
    theme_the_float_title(&mut tiles.model);
    tiles
}

/// Gives `FloatTitle` a foreground of its own, apart from the accent and
/// the quiet edge colour.
fn theme_the_float_title(model: &mut Model) {
    drive(
        model,
        vec![
            UiEvent::HlAttrDefine {
                id: 903,
                fg: Some(0x5f_af_5f),
                bg: None,
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::HlGroupSet {
                name: "FloatTitle".to_string(),
                hl_id: 903,
            },
        ],
    );
}

/// A plugin's file tree in the active left tile: a fixed-width `nofile`
/// window, titled by the name `[ui] tile_titles` gives its filetype, and
/// carrying the branch alone.
fn sidebar_tile() -> Tiles {
    let mut tiles = special_tile(
        tiled(true),
        0,
        view_core::model::TileKind::classify_window("nofile", "NvimTree", false, true),
    );
    tiles.model.tile_titles = [("NvimTree".to_string(), "files".to_string())].into();
    tiles
}

/// The windowed tree with a branch on the session, which view's own tree
/// tile carries and nothing else.
fn tree_windowed_on_a_branch() -> Tiles {
    let mut tiles = tree_in_the_left_tile(true);
    tiles
        .model
        .engine
        .statusline
        .apply(SegmentUpdate::GitBranch("dev/p6-polish".to_string()));
    tiles
}

/// The quickfix list in the bottom tile of a `:split`: titled `quickfix`,
/// and its only segment the entry the cursor is on out of how many.
fn quickfix_tile() -> Tiles {
    special_tile(
        stacked_at(true, (TILED_WIDTH, TILED_HEIGHT), 0),
        1,
        view_core::model::TileKind::Quickfix,
    )
}

/// A cursor move inside a tile repaints the edge its position is painted
/// on. nvim redraws nothing for one, and the edge row lies outside the
/// window's own grid, so a frame clipped to the damage nvim reported would
/// keep the reading before the move.
///
/// Disconfirm: leaving the edge rows out of the update's own damage paints
/// the first reading again.
#[test]
fn a_cursor_move_repaints_the_edge_its_position_stands_on() {
    let tiles = tiled(true);
    let mut model = tiles.model;
    let moved = |row: u32, col: u32| {
        let mut status = WindowStatus::default();
        status.name = "left.rs".to_string();
        status.row = row;
        status.col = col;
        status
    };
    let _ = update(
        &mut model,
        Msg::WindowStatus {
            win: WinHandle(1000),
            status: moved(1, 1),
        },
    );
    let mut buf = tiled_frame(&model);
    let _ = model.take_paint_damage();
    let _ = update(
        &mut model,
        Msg::WindowStatus {
            win: WinHandle(1000),
            status: moved(42, 13),
        },
    );
    let grid_damage = model.take_paint_damage();
    let damage = Damage::from_frame(
        &grid_damage,
        view_surface::grid_origin(&model).0,
        &[],
        false,
    );
    let surface = view_surface::render(&model);
    composite_into(&mut buf, &model, &surface, &damage);
    let (_, bottom) = edge_rows(&model, tiles.slots[0]);
    let edge = row_text(&buf, bottom);
    assert!(
        edge.contains("42:13"),
        "the moved cursor never reached the frame: {edge:?}"
    );
}

/// A session-wide segment repaints every tile's edge. The mode, the
/// branch and the diagnostic counts reach every frame's own bottom edge,
/// and nvim raises no grid damage for any of them, so a frame clipped to
/// its damage kept the segments from before the update. It shipped that
/// way: `key_flood` died on the composite guard at the bottom edge row.
///
/// Disconfirm: leaving the segment rows out of the frame's damage paints
/// the mode the tile already showed.
#[test]
fn a_segment_change_repaints_every_tiles_edge() {
    let tiles = tiled(true);
    let mut model = tiles.model;
    let mut buf = tiled_frame(&model);
    let _ = model.take_paint_damage();
    let _ = update(
        &mut model,
        Msg::Redraw(vec![UiEvent::MsgShowmode {
            content: vec![(0, "-- VISUAL --".to_string())],
        }]),
    );
    let grid_damage = model.take_paint_damage();
    let damage = Damage::from_frame(
        &grid_damage,
        view_surface::grid_origin(&model).0,
        &[],
        false,
    );
    let surface = view_surface::render(&model);
    composite_into(&mut buf, &model, &surface, &damage);
    let (_, bottom) = edge_rows(&model, tiles.slots[0]);
    let edge = row_text(&buf, bottom);
    assert!(
        edge.contains("VISUAL"),
        "the new mode never reached the frame: {edge:?}"
    );
}

/// A gapped tile's name is in the top edge, where the buffer it holds is
/// read as a title; the counts keep the bottom edge.
#[test]
fn a_gapped_tile_names_its_buffer_in_the_top_edge() {
    let tiles = tiled(true);
    let buf = tiled_frame(&tiles.model);
    let (top, bottom) = edge_rows(&tiles.model, tiles.slots[0]);
    assert!(
        row_text(&buf, top).contains("left.rs"),
        "the top edge carries no name: {:?}",
        row_text(&buf, top)
    );
    assert!(
        !row_text(&buf, bottom).contains("left.rs"),
        "the name was written twice: {:?}",
        row_text(&buf, bottom)
    );
}

/// A gapless tile has one edge row and no top run of its own, so the name
/// and the segments share it.
#[test]
fn a_gapless_tile_puts_the_name_and_the_segments_in_one_row() {
    let tiles = tiled(false);
    let buf = tiled_frame(&tiles.model);
    let (_, bottom) = edge_rows(&tiles.model, tiles.slots[0]);
    let edge = row_text(&buf, bottom);
    let (name, position) = (
        edge.find("left.rs").expect("the edge carries the name"),
        edge.find("1:1").expect("the edge carries the position"),
    );
    assert!(
        name < position,
        "the name follows the segments instead of leading them: {edge:?}"
    );
}

/// A name is measured in the cells it draws. A script that draws two cells
/// to the character fits the edge by count and runs past the closing blank
/// and over the corner.
///
/// Disconfirm: counting `chars()` writes the 36-cell name into a 32-cell
/// edge.
#[test]
fn a_two_cell_name_is_measured_in_cells_and_not_in_chars() {
    // the gapped top edge is the slot less its gap ring, less a blank and a
    // corner either side: 32 cells for text
    for (chars, fits) in [(18_usize, false), (15, true)] {
        let tiles = tiled(true);
        let mut model = tiles.model;
        let _ = update(
            &mut model,
            Msg::WindowStatus {
                win: WinHandle(1000),
                status: {
                    let mut status = WindowStatus::default();
                    status.name = "編".repeat(chars);
                    status
                },
            },
        );
        let buf = tiled_frame(&model);
        let (top, _) = edge_rows(&model, tiles.slots[0]);
        let edge = row_text(&buf, top);
        assert_eq!(
            edge.contains('編'),
            fits,
            "a {chars}-character name drawing {} cells in a 32-cell edge: {edge:?}",
            chars * 2
        );
        if fits {
            // the cell a two-cell glyph covers is reset to a space, so a
            // run that advanced one column per character reads back with
            // the glyphs against each other
            assert!(
                edge.contains("編 編"),
                "a two-cell glyph advanced one column: {edge:?}"
            );
        }
    }
}

/// The gapless edge of a full-width tile ends on the screen's last column,
/// so a name that overran it would take the corner and then the cell
/// outside the buffer. The edge carries 76 cells of text between its two
/// blanks, and a name is measured in the cells its clusters draw, so one
/// of exactly 76 fits and one of 77 is dropped whole.
///
/// Disconfirm: measuring a decomposed name by its characters drops the one
/// that fits, and measuring it by the string's display width paints the
/// one that does not, over the corner and past the buffer.
#[test]
fn a_decomposed_name_stops_inside_the_edge() {
    let slots = vec![(0, 0, TILED_WIDTH - 2, TILED_HEIGHT - 2)];
    let plain = edge_with_name(&slots, "left.rs".to_string());
    // two combining marks, which take no cell of their own
    for (cells, fits) in [(76_usize, true), (77, false)] {
        let name = format!("e\u{301}e\u{301}{}", "a".repeat(cells - 2));
        let edge = edge_with_name(&slots, name);
        assert_eq!(
            edge.chars().last(),
            plain.chars().last(),
            "the name walked over the corner: {edge:?}"
        );
        assert_eq!(
            edge.contains("aaa"),
            fits,
            "a name of {cells} cells in a 76-cell edge: {edge:?}"
        );
    }
}

/// A name reaches view in whatever form the filesystem holds it, and the
/// two forms of `café.rs` are the same name: macOS hands back the
/// decomposed one, Linux usually the composed one, and a user who opens
/// the file on either sees the same frame.
///
/// Disconfirm: a run that places one character per cell gives the mark a
/// cell of its own, which moves `.rs` one column right and leaves the
/// accent standing after the letter.
#[test]
fn a_decomposed_name_paints_as_its_composed_form() {
    let slots = vec![(0, 0, TILED_WIDTH - 2, TILED_HEIGHT - 2)];
    let cells = |name: &str| {
        let mut model = tiled_model(false, TILED_HEIGHT, &slots);
        let _ = update(
            &mut model,
            Msg::WindowStatus {
                win: WinHandle(1000),
                status: {
                    let mut status = WindowStatus::default();
                    status.name = name.to_string();
                    status
                },
            },
        );
        let buf = tiled_frame(&model);
        row_cells(&buf, edge_rows(&model, slots[0]).1)
    };
    let composed = cells("caf\u{e9}.rs");
    let decomposed = cells("cafe\u{301}.rs");
    let differing: Vec<usize> = composed
        .iter()
        .zip(&decomposed)
        .enumerate()
        .filter(|(_, (left, right))| left != right)
        .map(|(col, _)| col)
        .collect();
    assert_eq!(
        differing.len(),
        1,
        "the two forms of one name took different cells: {:?} against {:?}",
        composed.join("|"),
        decomposed.join("|")
    );
    let col = differing[0];
    assert_eq!(
        (composed[col].as_str(), decomposed[col].as_str()),
        ("\u{e9}", "e\u{301}"),
        "the cell they differ in is not the accented letter"
    );
}

/// One tile's gapless edge row, with `name` reported for it.
fn edge_with_name(slots: &[(u16, u16, u16, u16)], name: String) -> String {
    let mut model = tiled_model(false, TILED_HEIGHT, slots);
    let _ = update(
        &mut model,
        Msg::WindowStatus {
            win: WinHandle(1000),
            status: {
                let mut status = WindowStatus::default();
                status.name = name;
                status
            },
        },
    );
    let buf = tiled_frame(&model);
    row_text(&buf, edge_rows(&model, slots[0]).1)
}

/// A group arrives whole or not at all. The separator is a span of its own
/// and the counts are two more, so a fit taken span by span paints a
/// separator with nothing behind it and cuts the diagnostics between the
/// errors and the warnings, which reads as no warnings at all.
///
/// Disconfirm: fitting span by span leaves `E 1` on the edge with the `W 2`
/// it was measured beside dropped.
#[test]
fn an_edge_too_narrow_for_a_whole_group_carries_none_of_it() {
    // 18 cells of text: the mode, and neither room for the counts beside it
    // nor for the separator they would follow
    let slots = vec![(0, 0, 22, TILED_HEIGHT - 3)];
    let mut model = tiled_model(true, TILED_HEIGHT, &slots);
    let _ = update(
        &mut model,
        Msg::WindowStatus {
            win: WinHandle(1000),
            status: {
                let mut status = WindowStatus::default();
                status.name = "left.rs".to_string();
                status.errors = 1;
                status.warnings = 2;
                status
            },
        },
    );
    let buf = tiled_frame(&model);
    let (_, bottom) = edge_rows(&model, slots[0]);
    let edge = row_text(&buf, bottom);
    assert!(
        edge.contains("INSERT"),
        "the edge carries no segments at all: {edge:?}"
    );
    assert!(
        !edge.contains("E 1"),
        "the errors were painted without the warnings beside them: {edge:?}"
    );
}

/// `[native] statusline = false` hands the segments back and leaves the
/// frame standing: the surface the switch answers for is the text, and the
/// tile's own edge is drawn whatever the answer.
#[test]
fn statusline_false_under_tiles_keeps_the_row_and_empties_the_segments() {
    for gaps in [true, false] {
        let tiles = tiled(gaps);
        let mut model = tiles.model;
        model.statusline_enabled = false;
        let buf = tiled_frame(&model);
        let (top, bottom) = edge_rows(&model, tiles.slots[0]);
        let edge = row_text(&buf, bottom);
        assert!(
            !edge.contains("left.rs") && !edge.contains("1:1") && !edge.contains("INSERT"),
            "the handed-back segments were painted anyway (gaps {gaps}): {edge:?}"
        );
        assert!(
            !row_text(&buf, top).contains("left.rs"),
            "the handed-back name was painted anyway (gaps {gaps})"
        );
        let (_, col, width, _) = tiles.slots[0];
        let offset = model.look.grid_offset();
        let run = (col + offset..col + width + offset)
            .filter(|&c| "─┴┼╰┤├".contains(buf[(c, bottom)].symbol()))
            .count();
        assert!(
            run > usize::from(width) / 2,
            "the tile lost its bottom edge with its segments (gaps {gaps}): {run}"
        );
    }
}

/// The left tile handed to the tree, as nvim reports it: the surface
/// claims the window, the redraw places the same slot again, and the scan
/// answers with two rows.
fn tree_in_the_left_tile(gaps: bool) -> Tiles {
    tree_in_the_left_tile_on(gaps, None)
}

/// [`tree_in_the_left_tile`] in a session on `remote`, when one is named,
/// whose listing the far host answers from `/far/root`.
fn tree_in_the_left_tile_on(gaps: bool, remote: Option<&str>) -> Tiles {
    let tiles = tiled(gaps);
    let slots = tiles.slots;
    let mut model = tiles.model;
    model.remote = remote.map(str::to_owned);
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Tree,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Left,
            30,
        ),
    );
    let effects = update(
        &mut model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let mut generation = 0;
    let mut scan = 0;
    for effect in &effects {
        match effect {
            view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                generation: g,
                ..
            }) => generation = *g,
            view_core::msg::Effect::TreeScan { generation: g, .. }
            | view_core::msg::Effect::Rpc(view_core::msg::RpcCall::ListFarTree {
                generation: g,
                ..
            }) => scan = *g,
            _ => {}
        }
    }
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation,
            surface: view_core::native::geometry::NativeSurface::Tree,
            win: WinHandle(1000),
        },
    );
    let listing = if remote.is_some() {
        Msg::FarTreeScanResult {
            generation: scan,
            root: "/far/root".to_string(),
            entries: vec![
                view_core::native::tree::TreeEntry::new("alpha.rs".into(), false, 0),
                view_core::native::tree::TreeEntry::new("beta.rs".into(), false, 0),
            ],
            truncated: false,
        }
    } else {
        Msg::TreeScanResult {
            generation: scan,
            entries: vec![
                view_core::native::tree::TreeEntry::new("alpha.rs".into(), false, 0),
                view_core::native::tree::TreeEntry::new("beta.rs".into(), false, 0),
            ],
        }
    };
    let _ = update(&mut model, listing);
    let (row, col, width, height) = slots[0];
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1000),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    Tiles { slots, model }
}

/// A selection step in the windowed tree changes the tile's rows with no
/// cell change from nvim, so the pane's own rows are the only damage that
/// repaints them. Composing runs the debug guard against a from-scratch
/// recomposite, and the front buffer is checked against one here too.
#[test]
fn a_windowed_trees_own_change_damages_its_pane_rows() {
    let mut model = tree_in_the_left_tile(false).model;
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let _ = model.take_paint_damage();
    shadow.compose(&model, &surface, &Damage::full());
    shadow.commit();

    model
        .tree_mut()
        .expect("the tree is open")
        .move_selection(1);
    let surface = view_surface::render(&model);
    let mut rows = shadow.overlay_damage(&surface);
    let before = rows.len();
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    assert!(
        rows.len() > before,
        "the tree's selection moved and its pane named no row"
    );
    let offset = view_surface::grid_origin(&model).0;
    let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();
    assert_eq!(
        shadow.front(),
        &tiled_frame(&model),
        "the tree's moved selection left stale rows on screen"
    );
}

/// A windowed tree in a remote session names the host and the far root on
/// its tile's edge, with gaps and without.
#[test]
fn a_windowed_far_tree_names_its_host_and_root() {
    for gaps in [false, true] {
        let model = tree_in_the_left_tile_on(gaps, Some("prod")).model;
        let front: String = tiled_frame(&model)
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(
            front.contains("prod:/far/root") && front.contains("alpha.rs"),
            "gaps {gaps}: {front:?}"
        );
    }
}

/// A tree selection step leaves the tile's title as it was, so the edge
/// rows above and below the pane are not repainted for it.
#[test]
fn a_windowed_trees_selection_step_damages_no_edge_row() {
    for gaps in [false, true] {
        let mut model = tree_in_the_left_tile(gaps).model;
        let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
        let mut shadow = Shadow::new();
        assert!(shadow.resize(area));
        let surface = view_surface::render(&model);
        let _ = shadow.overlay_damage(&surface);
        shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
        let _ = model.take_paint_damage();
        shadow.compose(&model, &surface, &Damage::full());
        shadow.commit();
        let pane = shadow.native_panes.first().expect("the tree has a pane").0;

        model
            .tree_mut()
            .expect("the tree is open")
            .move_selection(1);
        let surface = view_surface::render(&model);
        let _ = shadow.overlay_damage(&surface);
        let mut rows = Vec::new();
        shadow.native_pane_damage(&model, &surface, area, &mut rows);
        assert!(!rows.is_empty(), "the step damaged nothing (gaps {gaps})");
        let edges = [pane.y.saturating_sub(1), pane.y + pane.height];
        assert!(
            rows.iter().all(|row| !edges.contains(row)),
            "a step with no title change repainted an edge (gaps {gaps}): {rows:?}"
        );
        shadow.compose(&model, &surface, &Damage::full());
        shadow.commit();
    }
}

/// The viewer's decode answer for the one picture `effects` asks for.
fn decode_answer(effects: &[view_core::msg::Effect], id: u32) -> Msg {
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            view_core::msg::Effect::DecodeImage { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("a picture was asked for");
    Msg::ImageDecoded {
        generation,
        purpose: view_core::msg::ImageUse::Viewer,
        image: Ok(std::sync::Arc::new(view_core::model::DecodedImage {
            id,
            width: 2,
            height: 2,
            rgba: std::sync::Arc::new(vec![u8::try_from(id * 60).unwrap(); 16]),
        })),
    }
}

/// Stepping the windowed viewer to the next picture changes the tile's
/// title as well as its pane, so the edge carrying the title repaints with
/// the rows under it. The title names the viewer as the pill does.
#[test]
fn a_windowed_viewers_step_repaints_its_title() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};

    let tiles = tiled(true);
    let (row, col, width, height) = tiles.slots[0];
    let mut model = tiles.model;
    model.caps = model.caps.with_kitty_graphics(false);
    model.open.image = true;
    model.surfaces.set_layout(
        NativeSurface::Image,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 50),
    );
    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["a.png".into(), "b.png".into()],
        },
    );
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                generation,
                ..
            }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed viewer asks for its window");
    let _ = update(&mut model, decode_answer(&effects, 1));
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Image,
            win: WinHandle(1000),
        },
    );
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1000),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::GridCursorGoto {
                grid: LEFT,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ],
    );
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let _ = model.take_paint_damage();
    shadow.compose(&model, &surface, &Damage::full());
    shadow.commit();
    // a settled frame, so the full first paint's rows are not carried into
    // the step's own
    let surface = view_surface::render(&model);
    let mut rows = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    let offset = view_surface::grid_origin(&model).0;
    let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();

    let effects = update(
        &mut model,
        Msg::Key(view_core::msg::Key {
            notation: "n".to_string(),
        }),
    );
    let _ = update(&mut model, decode_answer(&effects, 2));
    let surface = view_surface::render(&model);
    let mut rows = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    let offset = view_surface::grid_origin(&model).0;
    let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();
    let front: String = shadow
        .front()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(
        front.contains("Pictures: b.png 2/2"),
        "the title never named the step under the name the pill shows: {front:?}"
    );
    assert_eq!(
        shadow.front(),
        &tiled_frame(&model),
        "the step left the old title on screen"
    );
}

/// One frame the way the terminal loop draws it: damage pass, compose,
/// commit. Answers everything the screen shows.
fn shadow_frame(shadow: &mut Shadow, model: &mut Model) -> String {
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let surface = view_surface::render(model);
    let mut rows = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(model, &surface, area, &mut rows);
    let offset = view_surface::grid_origin(model).0;
    let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
    shadow.compose(model, &surface, &damage);
    shadow.commit();
    shadow
        .front()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

/// A windowed viewer's tile title is the current one on every frame of its
/// life: absent before it opens, naming the first picture, naming the
/// second after a step, and gone once it closes. The second picture decodes
/// to other pixels and to the first's, where the title is all that changes.
#[test]
fn a_windowed_viewers_tile_title_follows_it_through_open_step_and_close() {
    for second in [2, 1] {
        title_through_open_step_and_close(second);
    }
}

/// A picture's window with no viewer behind it, as when the window outlives
/// the viewer for a frame, is blanked: the cells under it show nothing of
/// the frame before.
#[test]
fn a_picture_window_with_nothing_to_show_is_blanked() {
    use view_core::native::geometry::NativeSurface;

    let model = Model::new();
    let area = ratatui::layout::Rect::new(0, 0, WIDTH, HEIGHT);
    let rows: Vec<String> = (0..HEIGHT)
        .map(|row| {
            format!(
                "{:<1$}",
                if row == 1 { "zqzq" } else { "" },
                usize::from(WIDTH)
            )
        })
        .collect();
    let mut buf = Buffer::with_lines(rows);
    super::paint_native_pane(
        &model,
        NativeSurface::Image,
        &view_core::theme::Theme::from_hl(&view_core::hl::HlTable::new()),
        view_surface::overlay::BorderSet::for_caps(model.caps),
        area,
        &Damage::full(),
        &mut buf,
    );
    let shown: String = buf.content().iter().map(|cell| cell.symbol()).collect();
    assert!(!shown.contains("zqzq"), "the frame before showed through");
}

fn title_through_open_step_and_close(second: u32) {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};

    let tiles = tiled(true);
    let (row, col, width, height) = tiles.slots[0];
    let mut model = tiles.model;
    model.caps = model.caps.with_kitty_graphics(false);
    model.open.image = true;
    model.surfaces.set_layout(
        NativeSurface::Image,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 50),
    );
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let before = shadow_frame(&mut shadow, &mut model);
    assert!(!before.contains(".png"), "a title before any viewer opened");

    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["a.png".into(), "b.png".into()],
        },
    );
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                generation,
                ..
            }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed viewer asks for its window");
    let _ = update(&mut model, decode_answer(&effects, 1));
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Image,
            win: WinHandle(1000),
        },
    );
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1000),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    let opened = shadow_frame(&mut shadow, &mut model);
    assert!(opened.contains("a.png 1/2"), "the opening frame's title");
    // a frame with nothing new, so the step's repaint is its own damage
    // and none carried from the opening frame's full one
    let _ = shadow_frame(&mut shadow, &mut model);

    let effects = update(
        &mut model,
        Msg::Key(view_core::msg::Key {
            notation: "n".to_string(),
        }),
    );
    let _ = update(&mut model, decode_answer(&effects, second));
    let stepped = shadow_frame(&mut shadow, &mut model);
    assert!(
        stepped.contains("b.png 2/2") && !stepped.contains("a.png"),
        "the step frame's title, the second picture decoded as {second}"
    );

    let _ = update(
        &mut model,
        Msg::Key(view_core::msg::Key {
            notation: "q".to_string(),
        }),
    );
    let closed = shadow_frame(&mut shadow, &mut model);
    assert!(!closed.contains(".png"), "the closed viewer's title stayed");
}

/// A windowed pane's tile name is written into the buffers the frame before
/// it grew, both the one the frame paints from and the copy the next frame
/// compares against, so a steady frame allocates no name.
///
/// Disconfirm: a fresh `String` per name, or a derived `Clone` under the
/// cross-frame copy, drops the room the buffer was given.
#[test]
fn a_windowed_panes_name_reuses_its_buffers_across_frames() {
    const ROOM: usize = 64;
    let (mut model, _) =
        viewer_in_the_left_tile(Some(0x10_20_30), true, view_core::model::Panes::Tiles);
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let _ = shadow_frame(&mut shadow, &mut model);
    // room no fresh buffer for a five-byte name would have
    shadow.scratch.names[0].name.reserve(ROOM);
    shadow.native_names[0].name.reserve(ROOM);
    let _ = shadow_frame(&mut shadow, &mut model);
    let built = &shadow.scratch.names[0].name;
    let kept = &shadow.native_names[0].name;
    assert_eq!(built, "a.png");
    assert!(
        built.capacity() >= ROOM,
        "the frame built its name into a new buffer"
    );
    assert!(
        kept.capacity() >= ROOM,
        "the copy kept for the next frame is a new buffer"
    );
}

/// The left tile handed to the picture viewer, `NormalFloat` given a
/// background of its own and `Normal` given `normal_bg`, with the decode
/// answered by a 2 by 2 picture whose top-left pixel is transparent and
/// the rest opaque red when `decoded`, under `panes`. Answers the model and
/// the pane rect.
fn viewer_in_the_left_tile(
    normal_bg: Option<u32>,
    decoded: bool,
    panes: view_core::model::Panes,
) -> (Model, ratatui::layout::Rect) {
    viewer_in_a_drawn_left_tile(normal_bg, decoded, panes, Vec::new())
}

/// [`viewer_in_the_left_tile`], with `drawn` applied after the window opens
/// and before view claims it: what nvim draws into the scratch buffer while
/// the open's reply is on its way.
fn viewer_in_a_drawn_left_tile(
    normal_bg: Option<u32>,
    decoded: bool,
    panes: view_core::model::Panes,
    drawn: Vec<UiEvent>,
) -> (Model, ratatui::layout::Rect) {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};

    let tiles = tiled(true);
    let (row, col, width, height) = tiles.slots[0];
    let mut model = tiles
        .model
        .with_look(view_core::model::Look::new(panes, true));
    drive(
        &mut model,
        vec![
            UiEvent::DefaultColorsSet {
                fg: None,
                bg: normal_bg,
                sp: None,
            },
            UiEvent::HlAttrDefine {
                id: 904,
                fg: None,
                bg: Some(0x40_50_60),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::HlGroupSet {
                name: "NormalFloat".to_string(),
                hl_id: 904,
            },
        ],
    );
    model.caps = model.caps.with_kitty_graphics(false);
    model.open.image = true;
    model.surfaces.set_layout(
        NativeSurface::Image,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 50),
    );
    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["a.png".into()],
        },
    );
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                generation,
                ..
            }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed viewer asks for its window");
    if decoded {
        let decode = effects
            .iter()
            .find_map(|effect| match effect {
                view_core::msg::Effect::DecodeImage { generation, .. } => Some(*generation),
                _ => None,
            })
            .expect("a picture was asked for");
        let _ = update(
            &mut model,
            Msg::ImageDecoded {
                generation: decode,
                purpose: view_core::msg::ImageUse::Viewer,
                image: Ok(std::sync::Arc::new(view_core::model::DecodedImage {
                    id: 1,
                    width: 2,
                    height: 2,
                    rgba: std::sync::Arc::new(vec![
                        0, 0, 0, 0, 255, 0, 0, 255, //
                        255, 0, 0, 255, 255, 0, 0, 255,
                    ]),
                })),
            },
        );
    }
    drive(&mut model, drawn);
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Image,
            win: WinHandle(1000),
        },
    );
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1000),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let pane = shadow
        .native_panes
        .first()
        .expect("the viewer has a pane")
        .0;
    (model, pane)
}

/// The picture's top-left cell (the transparent pixel), its bottom-right
/// cell (opaque red) and a margin cell beside it.
fn picture_and_margin(model: &Model, pane: ratatui::layout::Rect) -> [ratatui::buffer::Cell; 3] {
    let buf = tiled_frame(model);
    let image = view_core::model::DecodedImage {
        id: 1,
        width: 2,
        height: 2,
        rgba: std::sync::Arc::new(Vec::new()),
    };
    let fitted = view_surface::fit_picture(
        &image,
        view_surface::Rect::new(pane.y, pane.x, pane.width, pane.height),
    );
    let margin = if fitted.col > pane.x {
        (pane.x, fitted.row)
    } else {
        assert!(
            fitted.row > pane.y,
            "the picture left no margin: {fitted:?}"
        );
        (fitted.col, pane.y)
    };
    let last = (
        fitted.col + fitted.width - 1,
        fitted.row + fitted.height - 1,
    );
    [
        buf[(fitted.col, fitted.row)].clone(),
        buf[last].clone(),
        buf[margin].clone(),
    ]
}

/// A windowed picture sits on `Normal`'s background: its margins take it
/// whether or not the cursor is in its window, its transparent pixels blend
/// over it, and the rows shown until it decodes take it too.
#[test]
fn a_windowed_picture_sits_on_the_normal_background() {
    let normal = ratatui::style::Color::Rgb(0x10, 0x20, 0x30);
    let (model, pane) =
        viewer_in_the_left_tile(Some(0x10_20_30), true, view_core::model::Panes::Tiles);
    let [clear, red, margin] = picture_and_margin(&model, pane);
    assert_eq!(margin.bg, normal, "the margin is not Normal's background");
    assert_eq!(clear.symbol(), "\u{2580}");
    assert_eq!(clear.fg, normal, "a transparent pixel missed Normal");
    assert_eq!(clear.bg, normal, "a transparent pixel missed Normal");
    assert_eq!(red.bg, ratatui::style::Color::Rgb(255, 0, 0));

    let (model, pane) =
        viewer_in_the_left_tile(Some(0x10_20_30), false, view_core::model::Panes::Tiles);
    let buf = tiled_frame(&model);
    let cell = &buf[(pane.x + pane.width / 2, pane.y + pane.height / 2)];
    assert_eq!(cell.bg, normal, "the undecoded pane is not Normal's");

    // the cursor in the other window, under a colorscheme that dims the
    // windows it is not in, and the scratch buffer's `~` drawn into the
    // picture window's grid before view claimed it
    let height = tiled(true)
        .model
        .engine
        .grids()
        .grid(GridId(LEFT))
        .expect("the left tile has a grid")
        .size()
        .1;
    let mut drawn: Vec<UiEvent> = (0..height)
        .map(|row| line(LEFT, u64::from(row), "~", 0))
        .collect();
    drawn.extend([
        UiEvent::HlAttrDefine {
            id: 906,
            fg: None,
            bg: Some(0x50_60_70),
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        },
        UiEvent::HlGroupSet {
            name: "NormalNC".to_string(),
            hl_id: 906,
        },
        UiEvent::GridCursorGoto {
            grid: RIGHT,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ]);
    let (model, pane) = viewer_in_a_drawn_left_tile(
        Some(0x10_20_30),
        true,
        view_core::model::Panes::Tiles,
        drawn,
    );
    assert_eq!(
        model.engine.grids().cursor_grid(),
        Some(GridId(RIGHT)),
        "the cursor is not in the other window"
    );
    let [_, _, margin] = picture_and_margin(&model, pane);
    assert_eq!(
        margin.bg, normal,
        "an unfocused picture window's margin is not Normal's background"
    );
    assert_ne!(margin.symbol(), "~", "the margin shows its grid's cell");
}

/// A windowed picture is a tile: under `panes = "tiles"` view frames it and
/// titles the frame `Pictures: <name>`, and under `panes = "nvim"` it sits
/// in nvim's own window with no frame of view's. Either way its cells stay
/// inside the pane nvim gave it.
#[test]
fn a_windowed_picture_is_a_framed_tile_titled_pictures() {
    for panes in [
        view_core::model::Panes::Tiles,
        view_core::model::Panes::Nvim,
    ] {
        let (model, pane) = viewer_in_the_left_tile(Some(0x10_20_30), true, panes);
        let frame = tiled_frame(&model);
        let rows: Vec<String> = (0..frame.area.height)
            .map(|row| row_text(&frame, row))
            .collect();
        let screen = rows.join("\n");
        let drawn: Vec<(u16, u16)> = (0..frame.area.height)
            .flat_map(|row| (0..frame.area.width).map(move |col| (col, row)))
            .filter(|&at| frame[at].symbol() == "\u{2580}" || frame[at].symbol() == "\u{2584}")
            .collect();
        assert!(!drawn.is_empty(), "{panes:?}: no picture cell:\n{screen}");
        for (col, row) in drawn {
            assert!(
                (pane.x..pane.x + pane.width).contains(&col)
                    && (pane.y..pane.y + pane.height).contains(&row),
                "{panes:?}: a picture cell at ({col}, {row}) is outside its pane {pane:?}:\n{screen}"
            );
        }
        let titled = rows.iter().position(|row| row.contains("Pictures: a.png"));
        match panes {
            view_core::model::Panes::Tiles => {
                let edge = pane.y.checked_sub(1).expect("a frame row above the pane");
                assert_eq!(
                    titled,
                    Some(usize::from(edge)),
                    "the tile's top edge is not titled:\n{screen}"
                );
                let top = &rows[usize::from(edge)];
                assert!(
                    top.contains(['\u{256d}', '\u{250c}', '\u{252c}', '\u{251c}']),
                    "the title is on no frame edge:\n{screen}"
                );
            }
            _ => assert!(
                !screen.contains(['\u{256d}', '\u{256e}', '\u{2570}', '\u{256f}']),
                "view framed a window nvim draws:\n{screen}"
            ),
        }
    }
}

/// Stepping from a wide picture to a tall one repaints the margins the wide
/// one covered, so none of its cells stay on screen beside the new one.
#[test]
fn a_windowed_viewers_step_clears_the_last_pictures_cells_from_its_margins() {
    for panes in [
        view_core::model::Panes::Tiles,
        view_core::model::Panes::Nvim,
    ] {
        step_to_a_tall_picture(panes);
    }
}

fn step_to_a_tall_picture(panes: view_core::model::Panes) {
    let (mut model, pane) = viewer_in_the_left_tile(Some(0x10_20_30), true, panes);
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let _ = model.take_paint_damage();
    shadow.compose(&model, &surface, &Damage::full());
    shadow.commit();

    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["tall.png".into()],
        },
    );
    let _ = update(
        &mut model,
        Msg::ImageDecoded {
            generation: effects
                .iter()
                .find_map(|effect| match effect {
                    view_core::msg::Effect::DecodeImage { generation, .. } => Some(*generation),
                    _ => None,
                })
                .expect("a picture was asked for"),
            purpose: view_core::msg::ImageUse::Viewer,
            image: Ok(std::sync::Arc::new(view_core::model::DecodedImage {
                id: 2,
                width: 1,
                height: 8,
                rgba: std::sync::Arc::new([0, 0, 255, 255].repeat(8)),
            })),
        },
    );
    let surface = view_surface::render(&model);
    let mut rows = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    let offset = view_surface::grid_origin(&model).0;
    let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();
    let red = ratatui::style::Color::Rgb(255, 0, 0);
    let left = pane.x + 1;
    let stale = (pane.y..pane.y + pane.height).find(|&row| {
        let cell = &shadow.front()[(left, row)];
        cell.fg == red || cell.bg == red
    });
    assert_eq!(
        stale, None,
        "the last picture stayed in the margin ({panes:?})"
    );
}

/// A picture window that moves or changes size shows blank cells around the
/// picture. The global grid under a window keeps whatever nvim drew there
/// before the window covered it, a separator column of the old layout among
/// it, and nvim never redraws those cells.
#[test]
fn a_moved_or_resized_picture_window_shows_no_old_cell_around_the_picture() {
    for panes in [
        view_core::model::Panes::Tiles,
        view_core::model::Panes::Nvim,
    ] {
        for (shift, shrink) in [(0, 0), (3, 0), (0, 3), (2, 2)] {
            picture_window_after_a_move(panes, shift, shrink);
        }
    }
}

fn picture_window_after_a_move(panes: view_core::model::Panes, shift: u16, shrink: u16) {
    let tiles = tiled(true);
    let (row, col, width, height) = tiles.slots[0];
    let (mut model, _) = viewer_in_the_left_tile(Some(0x10_20_30), true, panes);
    let (width, height) = (width - shift, height - shrink);
    let mut events: Vec<UiEvent> = (0..row + tiles.slots[0].3)
        .map(|r| UiEvent::GridLine {
            grid: 1,
            row: u64::from(r),
            col_start: u64::from(col),
            cells: vec![GridCell {
                text: "X".to_string(),
                hl_id: 0,
                repeat: u64::from(tiles.slots[0].2),
            }],
        })
        .collect();
    events.extend([
        UiEvent::GridResize {
            grid: LEFT,
            width: u64::from(width),
            height: u64::from(height),
        },
        UiEvent::WinPos {
            grid: LEFT,
            win: WinHandle(1000),
            startrow: u64::from(row),
            startcol: u64::from(col + shift),
            width: u64::from(width),
            height: u64::from(height),
        },
        UiEvent::Flush,
    ]);
    drive(&mut model, events);
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let pane = shadow
        .native_panes
        .first()
        .expect("the viewer has a pane")
        .0;
    let buf = tiled_frame(&model);
    let stale: Vec<(u16, u16)> = (pane.y..pane.y + pane.height)
        .flat_map(|r| (pane.x..pane.x + pane.width).map(move |c| (c, r)))
        .filter(|&cell| buf[cell].symbol() == "X")
        .collect();
    assert_eq!(
        stale,
        Vec::new(),
        "the picture window moved by {shift} and shrunk by {shrink} shows the \
         global grid under it ({panes:?})"
    );
}

/// A picture window's margins show nothing of the scratch buffer behind it.
/// Before view claims the window, nvim draws `~` down the empty buffer's
/// first column under the default `fillchars`, and a `cursorline` row across
/// it, into the window's own grid.
#[test]
fn a_picture_windows_margins_show_none_of_its_grids_decorations() {
    const CURSORLINE_HL: u64 = 905;
    const CURSORLINE_BG: u32 = 0x70_80_90;
    let (width, height) = tiled(true)
        .model
        .engine
        .grids()
        .grid(GridId(LEFT))
        .expect("the left tile has a grid")
        .size();
    for panes in [
        view_core::model::Panes::Tiles,
        view_core::model::Panes::Nvim,
    ] {
        let mut drawn = vec![
            UiEvent::HlAttrDefine {
                id: CURSORLINE_HL,
                fg: None,
                bg: Some(CURSORLINE_BG),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::GridLine {
                grid: LEFT,
                row: 0,
                col_start: 0,
                cells: vec![GridCell {
                    text: " ".to_string(),
                    hl_id: CURSORLINE_HL,
                    repeat: u64::from(width),
                }],
            },
        ];
        drawn.extend((1..height).map(|row| line(LEFT, u64::from(row), "~", 0)));
        drawn.push(UiEvent::Flush);
        let (model, pane) = viewer_in_a_drawn_left_tile(Some(0x10_20_30), true, panes, drawn);
        let buf = tiled_frame(&model);
        let shown: Vec<(u16, u16)> = (pane.y..pane.y + pane.height)
            .flat_map(|r| (pane.x..pane.x + pane.width).map(move |c| (c, r)))
            .filter(|&cell| buf[cell].symbol() == "~" || Some(buf[cell].bg) == rgb(CURSORLINE_BG))
            .collect();
        assert_eq!(
            shown,
            Vec::new(),
            "the picture window's margins show its grid's `~` or cursorline ({panes:?})"
        );
    }
}

/// The tiles' model with the picture viewer open as a float over it,
/// `Normal` given `normal_bg` and `NormalFloat` given `float_bg`, with the
/// picture the viewer opens on decoded as `first`.
fn float_viewer(
    normal_bg: Option<u32>,
    float_bg: Option<u32>,
    first: view_core::model::DecodedImage,
) -> Model {
    let mut model = tiled(true).model;
    let mut events = vec![UiEvent::DefaultColorsSet {
        fg: None,
        bg: normal_bg,
        sp: None,
    }];
    if let Some(bg) = float_bg {
        events.push(UiEvent::HlAttrDefine {
            id: 904,
            fg: None,
            bg: Some(bg),
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        });
        events.push(UiEvent::HlGroupSet {
            name: "NormalFloat".to_string(),
            hl_id: 904,
        });
    }
    drive(&mut model, events);
    model.caps = model.caps.with_kitty_graphics(false);
    model.open.image = true;
    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["a.png".into()],
        },
    );
    let _ = update(&mut model, decode_with(&effects, first));
    model
}

fn decode_with(effects: &[view_core::msg::Effect], image: view_core::model::DecodedImage) -> Msg {
    Msg::ImageDecoded {
        generation: effects
            .iter()
            .find_map(|effect| match effect {
                view_core::msg::Effect::DecodeImage { generation, .. } => Some(*generation),
                _ => None,
            })
            .expect("a picture was asked for"),
        purpose: view_core::msg::ImageUse::Viewer,
        image: Ok(std::sync::Arc::new(image)),
    }
}

/// The picture layer's rect and the frame layer's interior, as terminal
/// `Rect`s.
fn float_picture_and_box(model: &Model) -> (ratatui::layout::Rect, ratatui::layout::Rect) {
    let surface = view_surface::render(model);
    let rect = |rect: view_surface::Rect| {
        ratatui::layout::Rect::new(rect.col, rect.row, rect.width, rect.height)
    };
    let picture = surface
        .layers
        .iter()
        .find(|layer| matches!(layer.kind, view_surface::LayerKind::Image(_)))
        .expect("the viewer draws a picture");
    let frame = surface
        .layers
        .iter()
        .find(|layer| matches!(layer.kind, view_surface::LayerKind::Stream(_)))
        .expect("the viewer draws a frame");
    let frame = rect(frame.rect);
    (
        rect(picture.rect),
        ratatui::layout::Rect::new(frame.x + 1, frame.y + 1, frame.width - 2, frame.height - 2),
    )
}

/// A float picture's backdrop is the float body's colour, which is the
/// colour the box interior around it is painted with: with `NormalFloat`
/// stated, with it unset under a `Normal` background, and with neither.
#[test]
fn a_floating_pictures_backdrop_is_its_boxs_interior_colour() {
    let square = || view_core::model::DecodedImage {
        id: 1,
        width: 2,
        height: 2,
        rgba: std::sync::Arc::new(vec![
            0, 0, 0, 0, 255, 0, 0, 255, //
            255, 0, 0, 255, 255, 0, 0, 255,
        ]),
    };
    let rgb = |color: u32| Some(rgb(color).expect("an rgb colour"));
    let cases = [
        (Some(0x10_20_30), Some(0x40_50_60), rgb(0x40_50_60)),
        (Some(0x10_20_30), None, rgb(0x10_20_30)),
        (None, None, Some(ratatui::style::Color::Reset)),
    ];
    for (normal, float, expected) in cases {
        let model = float_viewer(normal, float, square());
        let (picture, inner) = float_picture_and_box(&model);
        assert!(picture.x > inner.x, "the picture left no side margin");
        let buf = tiled_frame(&model);
        let margin = &buf[(picture.x - 1, picture.y)];
        let clear = &buf[(picture.x, picture.y)];
        assert_eq!(
            Some(margin.bg),
            expected,
            "the box interior (Normal {normal:?}, NormalFloat {float:?})"
        );
        assert_eq!(
            clear.bg, margin.bg,
            "a transparent pixel left the box's colour (Normal {normal:?}, NormalFloat {float:?})"
        );
    }
}

/// Stepping the float from a wide picture to a tall one repaints the whole
/// box: no cell of the wide picture stays beside the tall one, and the
/// screen equals a frame composited from nothing.
#[test]
fn a_floating_viewers_step_to_a_tall_picture_leaves_no_cell_of_the_wide_one() {
    let red = ratatui::style::Color::Rgb(255, 0, 0);
    let wide = view_core::model::DecodedImage {
        id: 1,
        width: 16,
        height: 2,
        rgba: std::sync::Arc::new([255, 0, 0, 255].repeat(32)),
    };
    let mut model = float_viewer(Some(0x10_20_30), Some(0x40_50_60), wide);
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let _ = model.take_paint_damage();
    shadow.compose(&model, &surface, &Damage::full());
    shadow.commit();
    // a settled frame, so the full first paint's rows are not carried into
    // the step's own
    let surface = view_surface::render(&model);
    let mut rows = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    let offset = view_surface::grid_origin(&model).0;
    let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();
    let (wide_rect, _) = float_picture_and_box(&model);
    assert!(
        (wide_rect.x..wide_rect.x + wide_rect.width)
            .any(|col| shadow.front()[(col, wide_rect.y)].fg == red),
        "the wide picture never reached the screen"
    );

    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["tall.png".into()],
        },
    );
    let tall = view_core::model::DecodedImage {
        id: 2,
        width: 1,
        height: 8,
        rgba: std::sync::Arc::new([0, 0, 255, 255].repeat(8)),
    };
    let _ = update(&mut model, decode_with(&effects, tall));
    let surface = view_surface::render(&model);
    let mut rows = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    let offset = view_surface::grid_origin(&model).0;
    let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
    shadow.compose(&model, &surface, &damage);
    shadow.commit();

    let (tall_rect, inner) = float_picture_and_box(&model);
    assert!(tall_rect.width < wide_rect.width, "the step kept the shape");
    let stale = (inner.y..inner.y + inner.height)
        .flat_map(|row| (inner.x..inner.x + inner.width).map(move |col| (col, row)))
        .find(|&at| {
            let cell = &shadow.front()[at];
            cell.fg == red || cell.bg == red
        });
    assert_eq!(stale, None, "a cell of the wide picture stayed in the box");
    assert_eq!(
        shadow.front(),
        &tiled_frame(&model),
        "the step left the screen unlike a frame painted from nothing"
    );
}

/// With no `Normal` background the picture's margins and its transparent
/// pixels show the terminal's own, and an opaque pixel keeps its colour.
#[test]
fn a_windowed_picture_with_no_background_shows_the_terminals_own() {
    let (model, pane) = viewer_in_the_left_tile(None, true, view_core::model::Panes::Tiles);
    let [clear, red, margin] = picture_and_margin(&model, pane);
    assert_eq!(margin.bg, ratatui::style::Color::Reset);
    assert_eq!(clear.symbol(), " ");
    assert_eq!(clear.bg, ratatui::style::Color::Reset, "a clear pixel drew");
    assert_eq!(red.symbol(), "\u{2580}");
    assert_eq!(red.fg, ratatui::style::Color::Rgb(255, 0, 0));
    assert_eq!(red.bg, ratatui::style::Color::Rgb(255, 0, 0));
}

/// `model` composited for a terminal that shows pictures: placeholder cells
/// for picture 1 on `bg` across `picture`, and every other cell as the
/// half-block frame paints it.
fn assert_placeholders_beside_half_blocks(
    mut model: Model,
    picture: ratatui::layout::Rect,
    bg: ratatui::style::Color,
) {
    let half = tiled_frame(&model);
    model.caps = model.caps.with_kitty_graphics(true);
    let kitty = tiled_frame(&model);
    for row in 0..model.term_height {
        for col in 0..model.term_width {
            let (cell, inside) = (&kitty[(col, row)], picture.contains((col, row).into()));
            if !inside {
                assert_eq!(cell, &half[(col, row)], "({col},{row}) outside the picture");
                continue;
            }
            assert!(
                cell.symbol().starts_with('\u{10EEEE}'),
                "({col},{row}) {:?}",
                cell.symbol()
            );
            assert_eq!(
                cell.fg,
                ratatui::style::Color::Rgb(0, 0, 1),
                "({col},{row})"
            );
            assert_eq!(cell.bg, bg, "({col},{row})");
        }
    }
}

/// On a terminal that shows pictures a windowed picture is placeholder
/// cells on `Normal`'s background, and the pane around it is unchanged.
#[test]
fn a_windowed_picture_on_a_kitty_terminal_is_placeholder_cells() {
    let (model, pane) =
        viewer_in_the_left_tile(Some(0x10_20_30), true, view_core::model::Panes::Tiles);
    let image = view_core::model::DecodedImage {
        id: 1,
        width: 2,
        height: 2,
        rgba: std::sync::Arc::new(Vec::new()),
    };
    let picture = super::super::image::windowed_area(&image, pane, None);
    let normal = ratatui::style::Color::Rgb(0x10, 0x20, 0x30);
    assert_placeholders_beside_half_blocks(model, picture, normal);
}

/// A live frame drawn at its pane's pixels fills the pane, at a cell that
/// is not twice as tall as it is wide, so the terminal shows it at the size
/// it was drawn.
#[test]
fn a_windowed_live_frame_drawn_for_its_pane_fills_the_pane() {
    let pane = ratatui::layout::Rect::new(41, 1, 39, 22);
    let image = view_core::model::DecodedImage {
        id: 1,
        width: 39 * 9,
        height: 22 * 19,
        rgba: std::sync::Arc::new(Vec::new()),
    };
    let area = super::super::image::windowed_area(&image, pane, Some((9, 19)));
    assert_eq!(area, pane);
}

/// The engine's cursor stands in the window the windowed viewer covers, and
/// no caret is placed over the picture while the viewer holds the keyboard.
#[test]
fn a_focused_windowed_picture_shows_no_caret() {
    let (mut model, _) =
        viewer_in_the_left_tile(Some(0x10_20_30), true, view_core::model::Panes::Tiles);
    drive(
        &mut model,
        vec![UiEvent::GridCursorGoto {
            grid: LEFT,
            row: 0,
            col: 0,
        }],
    );
    assert_eq!(
        model.focus(),
        view_core::model::Focus::Pane(view_core::native::geometry::NativeSurface::Image)
    );
    assert_eq!(view_surface::render(&model).cursor, None);
}

/// On a terminal that shows pictures a floating picture is placeholder
/// cells on the box's interior colour, and the box around it is unchanged.
#[test]
fn a_floating_picture_on_a_kitty_terminal_is_placeholder_cells() {
    let square = view_core::model::DecodedImage {
        id: 1,
        width: 2,
        height: 2,
        rgba: std::sync::Arc::new([255, 0, 0, 255].repeat(4)),
    };
    let model = float_viewer(Some(0x10_20_30), Some(0x40_50_60), square);
    let (picture, _) = float_picture_and_box(&model);
    let float = ratatui::style::Color::Rgb(0x40, 0x50, 0x60);
    assert_placeholders_beside_half_blocks(model, picture, float);
}

/// The windowed tree draws inside the rect nvim gave its window and
/// nowhere else: its entries stand in the left tile's columns, and the
/// right tile still carries the buffer text nvim painted there.
#[test]
fn the_tree_view_paints_into_its_native_panes_rect() {
    let tiles = tree_in_the_left_tile(false);
    let (row, col, width, _) = tiles.slots[0];
    let model = tiles.model;
    let buf = tiled_frame(&model);
    let offset = model.look.grid_offset();
    let inside = |line: &str| -> String {
        line.chars()
            .skip(usize::from(col + offset))
            .take(usize::from(width))
            .collect()
    };
    let mut found = false;
    for screen_row in row..row + 6 {
        if inside(&row_text(&buf, screen_row)).contains("alpha.rs") {
            found = true;
        }
    }
    assert!(found, "the tree painted nothing into its pane");
    assert!(
        (row..row + 6).any(|screen_row| row_text(&buf, screen_row).contains("right")),
        "the tree's pane took the neighbour's text with it"
    );
}

/// The agent panel windowed into the right tile, mirroring
/// `tree_in_the_left_tile`: claims the existing tile's window (same grid,
/// same handle), and carries one transcript line so the golden shows
/// painted content.
fn agent_in_the_right_tile(gaps: bool) -> Tiles {
    agent_in_the_right_tile_at(gaps, (TILED_WIDTH, TILED_HEIGHT))
}

/// [`agent_in_the_right_tile`] on a terminal of `size`.
fn agent_in_the_right_tile_at(gaps: bool, size: (u16, u16)) -> Tiles {
    let tiles = tiled_at(gaps, size, 0);
    let slots = tiles.slots;
    let mut model = tiles.model;
    model.ai_trusted = true;
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Agent,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Right,
            30,
        ),
    );
    let effects = update(
        &mut model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let mut generation = 0;
    for effect in &effects {
        if let view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
            generation: g,
            ..
        }) = effect
        {
            generation = *g;
        }
    }
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation,
            surface: view_core::native::geometry::NativeSurface::Agent,
            win: WinHandle(1001),
        },
    );
    model.ai_panel_mut().agent_name = Some("Stub".to_owned());
    model
        .ai_panel_mut()
        .transcript
        .echo_user_prompt("what does the gaps toggle do?");
    let (row, col, width, height) = slots[1];
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT + 1,
                win: WinHandle(1001),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    Tiles { slots, model }
}

/// The band a windowed palette paints carries no nvim window or frame
/// of its own (`view_surface::render` pushes its `Layer` straight from the
/// anchor and the cmdline state, with no `OpenNativeWindow`/`WinPos` round
/// trip to simulate), so the fixture is one full-width window -- the shape
/// a person actually sees while editing a single file and pressing `:`.
fn palette_in_the_bottom_band(gaps: bool) -> Tiles {
    let (grid_width, grid_height) = outer_grid(gaps, TILED_HEIGHT);
    let slots = vec![(0, 0, grid_width, grid_height - 1)];
    let mut model = tiled_model(gaps, TILED_HEIGHT, &slots);
    model.palette_enabled = true;
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Palette,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Bottom,
            30,
        ),
    );
    drive(
        &mut model,
        vec![
            UiEvent::CmdlineShow {
                content: vec![(0, "e file.txt".to_string())],
                pos: 10,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
            UiEvent::Flush,
        ],
    );
    Tiles { slots, model }
}

/// [`palette_in_the_bottom_band`]'s own mirror at a `size` whose share
/// resolves to the band's own floor: `size = 20` on this fixture's 24-row
/// terminal shares to four rows before the gap, which used to lose two of
/// those four to the gap taken out of the band's own content and paint an
/// emptied frame with the typed command nowhere on it. The floor now
/// comes out of the rows around the band instead, so the input row stays
/// visible at the same `size`.
fn palette_in_the_bottom_band_at_the_floor(gaps: bool) -> Tiles {
    let (grid_width, grid_height) = outer_grid(gaps, TILED_HEIGHT);
    let slots = vec![(0, 0, grid_width, grid_height - 1)];
    let mut model = tiled_model(gaps, TILED_HEIGHT, &slots);
    model.palette_enabled = true;
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Palette,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Bottom,
            10,
        ),
    );
    drive(
        &mut model,
        vec![
            UiEvent::CmdlineShow {
                content: vec![(0, "ec".to_string())],
                pos: 2,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
            UiEvent::Flush,
        ],
    );
    Tiles { slots, model }
}

/// [`palette_in_the_bottom_band`]'s own mirror for `anchor = "top"`.
fn palette_in_the_top_band(gaps: bool) -> Tiles {
    let (grid_width, grid_height) = outer_grid(gaps, TILED_HEIGHT);
    let slots = vec![(0, 0, grid_width, grid_height - 1)];
    let mut model = tiled_model(gaps, TILED_HEIGHT, &slots);
    model.palette_enabled = true;
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Palette,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Top,
            30,
        ),
    );
    drive(
        &mut model,
        vec![
            UiEvent::CmdlineShow {
                content: vec![(0, "e file.txt".to_string())],
                pos: 10,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
            UiEvent::Flush,
        ],
    );
    Tiles { slots, model }
}

/// The windowed band's own caret lands one cell past the last character of
/// the query it is drawn beside, in every anchor and gap mode: the band's
/// content has no pad column of its own (`overlay::windowed_interior_origin`),
/// unlike a floating overlay's, so a caret computed with the padded offset
/// used to sit one column past that, on top of the next cell.
#[test]
fn a_windowed_palette_caret_lands_one_past_the_last_typed_character() {
    for gaps in [true, false] {
        for band in [
            palette_in_the_bottom_band(gaps),
            palette_in_the_top_band(gaps),
        ] {
            let surface = view_surface::render(&band.model);
            let rect = surface
                .layers
                .iter()
                .find_map(|l| {
                    matches!(l.kind, view_surface::LayerKind::Palette(_)).then_some(l.rect)
                })
                .expect("the windowed palette painted its own tile layer");
            let cursor = surface
                .cursor
                .expect("the windowed palette holds the caret while `:` is open");
            // query text is `:e file.txt` (firstc `:` plus the typed content,
            // `pos = 10`, one past the last typed character), preceded on
            // its row by the border (no pad, one cell) and the `"> "`
            // prompt mark (two cells): the caret sits right after the `t`
            // of `.txt`.
            let expected_col = rect.col + 1 + 2 + 11;
            assert_eq!(
                cursor.row,
                rect.row + 1,
                "windowed palette caret row not on the band's own input row"
            );
            assert_eq!(
                cursor.col, expected_col,
                "windowed palette caret column not right after the last typed character"
            );
        }
    }
}

/// The caret is where the text goes, for every native surface that
/// takes typed text -- the palette and the agent panel; the tree and the
/// notification stream are selection surfaces with no insertion point of
/// their own, the same reason `overlay_cursor` answers `None` for their
/// overlay forms -- under both placements each surface can be painted in.
///
/// Windowed halves reuse the agent's own golden fixture
/// (`agent_in_the_right_tile`), plus one `GridCursorGoto` onto its grid:
/// opening a surface leaves the keyboard in it (`enter = true`, see
/// `open_native_window`'s doc), which is nvim's own cursor move, so the
/// fixture has to make it too, moving the cursor from where `tiled()`
/// first put it. The palette never becomes nvim's curwin at all under
/// either placement (see `pending_open`'s doc), so its own windowed rect is
/// read off `render`'s `Layer` output below, the same way the overlay
/// placement's already was: it carries no nvim window to derive one from.
#[test]
fn every_text_taking_native_surface_puts_its_caret_inside_its_own_painted_rect() {
    let mut agent = agent_in_the_right_tile(true);
    drive(
        &mut agent.model,
        vec![
            UiEvent::GridCursorGoto {
                grid: LEFT + 1,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ],
    );
    assert_caret_inside_rect(
        &agent.model,
        chrome_shifted(&agent.model, agent.slots[1]),
        "windowed agent",
    );

    let mut model = tiled(true).model;
    model.palette_enabled = true;
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Palette,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Bottom,
            30,
        ),
    );
    drive(
        &mut model,
        vec![UiEvent::CmdlineShow {
            content: vec![(0, "e file.txt".to_string())],
            pos: 11,
            firstc: ":".to_string(),
            prompt: String::new(),
            indent: 0,
            level: 1,
        }],
    );
    let surface = view_surface::render(&model);
    let rect = surface
        .layers
        .iter()
        .find_map(|l| matches!(l.kind, view_surface::LayerKind::Palette(_)).then_some(l.rect))
        .expect("the windowed palette painted its own tile layer");
    assert_caret_inside_rect(
        &model,
        (rect.row, rect.col, rect.width, rect.height),
        "windowed palette",
    );

    let mut model = tiled(true).model;
    model.ai_trusted = true;
    let _ = update(
        &mut model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    model.ai_panel_mut().transcript.echo_user_prompt("hi");
    let overlay = model
        .focused_overlay()
        .expect("the agent panel opened as the top overlay");
    let rect = model.overlay_rect(overlay);
    assert_caret_inside_rect(
        &model,
        (rect.row, rect.col, rect.width, rect.height),
        "overlay agent",
    );

    // the floating palette is not tracked in `model.overlays()` at all --
    // `render` derives its box straight from `model.engine.cmdline` plus
    // `palette_enabled` -- so its own painted rect has to come from the
    // layer `render` actually produced.
    let mut model = tiled(true).model;
    model.palette_enabled = true;
    drive(
        &mut model,
        vec![UiEvent::CmdlineShow {
            content: vec![(0, "e file.txt".to_string())],
            pos: 11,
            firstc: ":".to_string(),
            prompt: String::new(),
            indent: 0,
            level: 1,
        }],
    );
    let surface = view_surface::render(&model);
    let rect = surface
        .layers
        .iter()
        .find_map(|l| matches!(l.kind, view_surface::LayerKind::Palette(_)).then_some(l.rect))
        .expect("the palette opened as a floating layer");
    assert_caret_inside_rect(
        &model,
        (rect.row, rect.col, rect.width, rect.height),
        "overlay palette",
    );
}

/// Renders `model` and asserts the caret it puts on screen lands inside
/// `rect`, `(row, col, width, height)` in terminal cells -- the same rect
/// the compositor painted `label`'s content into, so a caret outside it
/// names a surface whose text and whose cursor disagree about where they
/// are.
///
/// `slot` shifted by the same chrome offset the compositor paints that tile
/// at: `WinPos`'s `startrow`/`startcol` are grid-local, the coordinate space
/// a pane's `filled` box and `tiled_model`'s own `slots` are written in,
/// but a caret is a terminal cell -- exactly the
/// distinction `pane_cursor` (`view-surface`'s own windowed caret arm) has
/// to add `origin` back in for. Read off the rendered `EngineGrid` layer's
/// own rect, since that layer is built at that offset by
/// [`view_surface::render`] itself.
fn chrome_shifted(model: &Model, slot: (u16, u16, u16, u16)) -> (u16, u16, u16, u16) {
    let (row, col, width, height) = slot;
    let (orow, ocol) = view_surface::render(model)
        .layers
        .iter()
        .find_map(|l| {
            matches!(l.kind, view_surface::LayerKind::EngineGrid)
                .then_some((l.rect.row, l.rect.col))
        })
        .unwrap_or((0, 0));
    (
        row.saturating_add(orow),
        col.saturating_add(ocol),
        width,
        height,
    )
}

fn assert_caret_inside_rect(model: &Model, rect: (u16, u16, u16, u16), label: &str) {
    let (row, col, width, height) = rect;
    let cursor = view_surface::render(model)
        .cursor
        .unwrap_or_else(|| panic!("{label}: a surface holding the keyboard always has a caret"));
    assert!(
        cursor.row >= row && cursor.row < row.saturating_add(height),
        "{label}: caret row {} outside its own rows {row}..{}",
        cursor.row,
        row.saturating_add(height)
    );
    assert!(
        cursor.col >= col && cursor.col < col.saturating_add(width),
        "{label}: caret col {} outside its own columns {col}..{}",
        cursor.col,
        col.saturating_add(width)
    );
}

/// The notification stream windowed into the left tile, one history entry
/// recorded before the tile is claimed so the golden shows painted content.
fn notifications_in_the_left_tile(gaps: bool) -> Tiles {
    let tiles = tiled(gaps);
    let slots = tiles.slots;
    let mut model = tiles.model;
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Notifications,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Left,
            30,
        ),
    );
    let _ = model.engine.record_message(
        "echomsg".to_string(),
        vec![(0, "3 files saved".to_string())],
        false,
    );
    let effects = update(
        &mut model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "notifications".to_string(),
            verb: "history".to_string(),
        },
    );
    let mut generation = 0;
    for effect in &effects {
        if let view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
            generation: g,
            ..
        }) = effect
        {
            generation = *g;
        }
    }
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation,
            surface: view_core::native::geometry::NativeSurface::Notifications,
            win: WinHandle(1000),
        },
    );
    let (row, col, width, height) = slots[0];
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1000),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    Tiles { slots, model }
}

/// The notification stream windowed into a full-width band at the bottom
/// edge -- the ticker, [`notifications_in_the_left_tile`]'s horizontal-split
/// sibling, over the same real two-window vertical split
/// [`palette_in_the_bottom_band`] draws its own band on.
fn notifications_in_the_bottom_band(gaps: bool) -> Tiles {
    let (grid_width, grid_height) = outer_grid(gaps, TILED_HEIGHT);
    let band_height = 6;
    let main_height = grid_height - 2 - band_height;
    let slots = vec![
        (0, 0, grid_width, main_height),
        (main_height + 1, 0, grid_width, band_height),
    ];
    let mut model = tiled_model(gaps, TILED_HEIGHT, &slots);
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Notifications,
        view_core::native::geometry::SurfaceLayout::new(
            view_core::native::geometry::SurfacePlacement::Windowed,
            view_core::native::geometry::Anchor::Bottom,
            30,
        ),
    );
    let _ = model.engine.record_message(
        "echomsg".to_string(),
        vec![(0, "3 files saved".to_string())],
        false,
    );
    let effects = update(
        &mut model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "notifications".to_string(),
            verb: "history".to_string(),
        },
    );
    let mut generation = 0;
    for effect in &effects {
        if let view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
            generation: g,
            ..
        }) = effect
        {
            generation = *g;
        }
    }
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation,
            surface: view_core::native::geometry::NativeSurface::Notifications,
            win: WinHandle(1001),
        },
    );
    let (row, col, width, height) = slots[1];
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT + 1,
                win: WinHandle(1001),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    Tiles { slots, model }
}

/// The committed picture of the ticker: the recorded message inside a
/// full-width band at the bottom, the buffer's text inside the top one.
#[test]
fn notifications_ticker_windowed() {
    let goldens = Goldens::default();
    for tier in TIERS {
        goldens.check(
            &format!("{}-notifications-ticker-windowed", tier.0),
            &tiles_dump(tier, notifications_in_the_bottom_band(true)),
        );
    }
}

/// The frame of an overlay against a side edge, and the tile border it
/// covers, read on the frame's top row: `(gutter, border)` for the column
/// on the frame's inner side and the one past it.
fn inner_side_of_the_frame(tiles: &Tiles, against_right: bool) -> (String, String) {
    let open = tiles
        .model
        .overlays()
        .last()
        .expect("the scene opened an overlay");
    let rect = tiles.model.overlay_rect(open);
    let buf = tiled_frame(&tiles.model);
    let (gutter, border) = if against_right {
        (rect.col - 1, rect.col - 2)
    } else {
        (rect.col + rect.width, rect.col + rect.width + 1)
    };
    let cell = |col: u16| buf[(col, rect.row)].symbol().to_string();
    (cell(gutter), cell(border))
}

/// Under gapped tiles the right-anchored agent panel stands one blank
/// column clear of the tile it covers, and that tile's top border turns
/// its corner just before the column.
#[test]
fn a_right_anchored_overlay_stands_a_gap_clear_of_the_tile_it_covers() {
    let (gutter, border) = inner_side_of_the_frame(&agent_overlay_beside_the_tiles(true), true);
    assert_eq!(gutter, " ");
    assert!(["+", "╮"].contains(&border.as_str()), "{border:?}");
}

/// The left-anchored tree mirrors it on the frame's right side.
#[test]
fn a_left_anchored_overlay_stands_a_gap_clear_of_the_tile_it_covers() {
    let mut tiles = tiled(true);
    open_surface(
        &mut tiles.model,
        view_core::native::geometry::NativeSurface::Tree,
        view_core::native::geometry::SurfacePlacement::Overlay,
        view_core::native::geometry::Anchor::Left,
        None,
    );
    let (gutter, border) = inner_side_of_the_frame(&tiles, false);
    assert_eq!(gutter, " ");
    assert!(["+", "╭"].contains(&border.as_str()), "{border:?}");
}

/// Every tile a docked float covers part of keeps its whole frame on a
/// wide terminal and on a small one: its two corners on the float's side
/// one gap clear of the float, and its border on every row between them.
/// The right-hand column is split, so the float stands beside two tiles
/// at once whichever side it docks to. With the tree docked left and the
/// agent docked right together, the single tile is one both cover part of.
#[test]
fn a_tile_beside_a_docked_float_keeps_its_whole_frame() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfacePlacement};
    let legs: [&[(NativeSurface, Anchor)]; 4] = [
        &[(NativeSurface::Agent, Anchor::Right)],
        &[(NativeSurface::Tree, Anchor::Left)],
        &[(NativeSurface::Tree, Anchor::Right)],
        &[
            (NativeSurface::Tree, Anchor::Left),
            (NativeSurface::Agent, Anchor::Right),
        ],
    ];
    for size in [(220u16, 50u16), (60, 16)] {
        for (scene, fixture) in [
            ("nested", nested_at as fn(bool, (u16, u16)) -> Tiles),
            ("single", single_at),
        ] {
            for leg in legs {
                let mut tiles = fixture(true, size);
                for &(surface, anchor) in leg {
                    open_surface(
                        &mut tiles.model,
                        surface,
                        SurfacePlacement::Overlay,
                        anchor,
                        None,
                    );
                }
                let buf = tiled_frame(&tiles.model);
                let (origin_row, origin_col) = view_surface::grid_origin(&tiles.model);
                for open in tiles.model.overlays() {
                    let rect = tiles.model.overlay_rect(open);
                    let right = open.geometry.anchor == Anchor::Right;
                    let (side, gutter) = if right {
                        (rect.col - 2, rect.col - 1)
                    } else {
                        (rect.col + rect.width + 1, rect.col + rect.width)
                    };
                    let (opens, closes) = if right {
                        ("╮", "╯")
                    } else {
                        ("╭", "╰")
                    };
                    let beside: Vec<_> = tiles
                        .slots
                        .iter()
                        .filter(|&&(_, col, width, _)| {
                            origin_col + col <= side && origin_col + col + width > side
                        })
                        .collect();
                    let label = format!("{size:?} {scene} {leg:?} {:?}", open.geometry.anchor);
                    assert!(
                        !beside.is_empty(),
                        "{label}: the float covers part of a tile"
                    );
                    for &(row, _, _, height) in beside {
                        let (top, bottom) = (origin_row + row, origin_row + row + height - 1);
                        let at = |r: u16| buf[(side, r)].symbol().to_string();
                        assert_eq!(at(top), opens, "{label}: corner at ({side}, {top})");
                        assert_eq!(at(bottom), closes, "{label}: corner at ({side}, {bottom})");
                        for r in top + 1..bottom {
                            assert_eq!(at(r), "│", "{label}: border at ({side}, {r})");
                            assert_eq!(buf[(gutter, r)].symbol(), " ", "{label}: gutter at {r}");
                        }
                    }
                }
            }
        }
    }
}

/// Every tile a docked float covers part of shows its text from the
/// grid's first column, in the first cell inside its frame or past the
/// lattice column the float joins on, whichever side the float docks to.
#[test]
fn a_tile_beside_a_docked_float_shows_its_text_inside_its_frame() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfacePlacement};
    let legs = [
        (NativeSurface::Tree, Anchor::Left),
        (NativeSurface::Tree, Anchor::Right),
        (NativeSurface::Agent, Anchor::Right),
        (NativeSurface::Agent, Anchor::Left),
    ];
    for (gaps, size) in [true, false]
        .into_iter()
        .flat_map(|gaps| [(220u16, 50u16), (60, 16)].map(|size| (gaps, size)))
    {
        for (scene, fixture) in [
            ("nested", nested_at as fn(bool, (u16, u16)) -> Tiles),
            ("single", single_at),
        ] {
            for (surface, anchor) in legs {
                let mut tiles = fixture(gaps, size);
                open_surface(
                    &mut tiles.model,
                    surface,
                    SurfacePlacement::Overlay,
                    anchor,
                    None,
                );
                let buf = tiled_frame(&tiles.model);
                let (origin_row, origin_col) = view_surface::grid_origin(&tiles.model);
                let open = tiles.model.overlays().last().expect("the float is open");
                let rect = tiles.model.overlay_rect(open);
                let right = anchor == Anchor::Right;
                // the tile's edge on the float's side: its frame's border
                // one gap clear of the float, or the lattice column the
                // float joins on
                let side = match (gaps, right) {
                    (true, true) => rect.col - 2,
                    (true, false) => rect.col + rect.width + 1,
                    (false, _) => tiles.model.joined(open).expect("the float joins").col,
                };
                let ring = u16::from(gaps);
                let label = format!("gaps={gaps} {size:?} {scene} {surface:?} {anchor:?}");
                let mut covered = 0;
                for (index, &(row, col, width, _)) in tiles.slots.iter().enumerate() {
                    if origin_col + col > side || origin_col + col + width <= side {
                        continue;
                    }
                    covered += 1;
                    let first = if right {
                        origin_col + col + ring
                    } else {
                        side + 1
                    };
                    let glyph = &TILE_TEXT[index.min(TILE_TEXT.len() - 1)][..1];
                    assert_eq!(
                        buf[(first, origin_row + row + ring)].symbol(),
                        glyph,
                        "{label}: tile {index}'s first column at {first}"
                    );
                }
                assert!(covered > 0, "{label}: the float covers part of a tile");
            }
        }
    }
}

/// One window filling a terminal of `size`, with its status row under it.
fn single_at(gaps: bool, size: (u16, u16)) -> Tiles {
    let (grid_width, grid_height) = outer_grid_at(gaps, size, 0);
    let slots = vec![(0, 0, grid_width, grid_height - 1)];
    Tiles {
        model: tiled_model_at(gaps, size, 0, &slots),
        slots,
    }
}

/// Where the gutter of the agent panel docked right stands on a
/// `size` terminal under gapped tiles, in the grid's own columns.
fn agent_gutter(size: (u16, u16)) -> u16 {
    let mut tiles = single_at(true, size);
    open_surface(
        &mut tiles.model,
        view_core::native::geometry::NativeSurface::Agent,
        view_core::native::geometry::SurfacePlacement::Overlay,
        view_core::native::geometry::Anchor::Right,
        None,
    );
    let open = tiles.model.overlays().last().expect("the panel is open");
    let gutter = tiles
        .model
        .overlay_gutter(open)
        .expect("gapped tiles give a gutter");
    gutter.col - view_surface::grid_origin(&tiles.model).1
}

/// A tile the agent panel leaves one or two columns of, too few for a
/// frame, is drawn with none: no corner and no border beside the gutter,
/// only the quiet line down its first column that marks a window too
/// narrow for a frame.
#[test]
fn a_tile_the_docked_float_leaves_too_narrow_draws_no_frame() {
    let size = (80, 24);
    let gutter = agent_gutter(size);
    let (grid_width, grid_height) = outer_grid_at(true, size, 0);
    for kept in [1u16, 2] {
        let col = gutter - kept;
        let slots = vec![
            (0, 0, col - 1, grid_height - 1),
            (0, col, grid_width - col, grid_height - 1),
        ];
        let mut tiles = Tiles {
            model: tiled_model_at(true, size, 0, &slots),
            slots,
        };
        open_surface(
            &mut tiles.model,
            view_core::native::geometry::NativeSurface::Agent,
            view_core::native::geometry::SurfacePlacement::Overlay,
            view_core::native::geometry::Anchor::Right,
            None,
        );
        let pane = tiles
            .model
            .engine
            .painted_grids()
            .panes_in_z_order()
            .into_iter()
            .find(|pane| pane.id == GridId(LEFT + 1))
            .expect("the right tile is placed");
        assert_eq!(tiles.model.tile_box(&pane), None, "{kept} columns kept");
        let buf = tiled_frame(&tiles.model);
        let (origin_row, origin_col) = view_surface::grid_origin(&tiles.model);
        for c in col..gutter {
            for r in origin_row..origin_row + grid_height - 1 {
                let symbol = buf[(origin_col + c, r)].symbol().to_string();
                let glyphs = if c == col {
                    "╭╮╰╯─"
                } else {
                    "╭╮╰╯│─"
                };
                assert!(
                    !glyphs.contains(symbol.as_str()),
                    "{kept} columns kept: a frame glyph {symbol:?} at ({c}, {r})"
                );
            }
        }
    }
}

/// A docked float half the band tall, beside two stacked tiles, closes
/// the frame of the tile whose rows it shares and leaves the other's
/// right border where nvim laid it out.
#[test]
fn a_short_docked_float_closes_only_the_tile_beside_it() {
    use view_core::native::geometry::{Anchor, OverlayBox};
    let size = (80, 24);
    let (grid_width, grid_height) = outer_grid_at(true, size, 0);
    let slots = vec![(0, 0, grid_width, 4), (5, 0, grid_width, grid_height - 6)];
    let mut tiles = Tiles {
        model: tiled_model_at(true, size, 0, &slots),
        slots,
    };
    tiles.model.push_overlay(
        OverlayBox::new(30, 20).with_anchor(Anchor::Right),
        view_core::model::OverlayKind::Ai,
    );
    tiles.model.follow_the_docks();
    let open = tiles.model.overlays().last().expect("the panel is open");
    let rect = tiles.model.overlay_rect(open);
    let (origin_row, origin_col) = view_surface::grid_origin(&tiles.model);
    assert!(
        rect.row > origin_row + 4,
        "the float stands clear of the top tile's rows: {rect:?}"
    );
    let buf = tiled_frame(&tiles.model);
    let far = origin_col + grid_width - 1;
    assert_eq!(
        buf[(far, origin_row)].symbol(),
        "╮",
        "the top tile's corner"
    );
    assert_eq!(
        buf[(far, origin_row + 3)].symbol(),
        "╯",
        "the top tile's corner"
    );
    let side = rect.col - 2;
    assert_eq!(
        buf[(side, origin_row + 5)].symbol(),
        "╮",
        "the lower tile is closed"
    );
    assert_eq!(
        buf[(side, origin_row + grid_height - 2)].symbol(),
        "╯",
        "the lower tile is closed"
    );
}

/// The caret in a tile the agent panel closes stays on the tile's last
/// visible text column, off the border, whether nvim's cursor is on the
/// column under the border or on one under the panel, and a glyph
/// predicted on either column is dropped. A tile the panel leaves one
/// column, too few for a frame, shows its text bare in that column, with
/// the caret held to it.
#[test]
fn the_caret_stays_off_the_border_a_docked_float_closes() {
    let grid = LEFT + 1;
    let probe = agent_overlay_beside_the_tiles(true);
    let registry = probe.model.engine.painted_grids();
    // the fixture never answers the resize the panel asks for, so the
    // grid still runs under the panel the way it does until nvim does
    let (grid_width, _) = registry
        .grid(GridId(grid))
        .expect("the right tile is placed")
        .size();
    let (_, pane_col) = registry.pane_origin(GridId(grid)).expect("placed");
    let open = probe.model.overlays().last().expect("the panel is open");
    let border = probe.model.overlay_rect(open).col - 2;
    let on_border = border - view_surface::grid_origin(&probe.model).1 - pane_col;
    for at in [on_border, grid_width - 1] {
        let mut tiles = agent_overlay_beside_the_tiles(true);
        // an entered panel holds the caret in its composer
        tiles.model.ai_panel_mut().focused = false;
        drive(
            &mut tiles.model,
            vec![
                UiEvent::GridCursorGoto {
                    grid,
                    row: 1,
                    col: u64::from(at),
                },
                UiEvent::Flush,
            ],
        );
        let stamp =
            view_core::native::speculate::SpecStamp::new(std::time::Duration::from_millis(1));
        assert!(tiles
            .model
            .speculate
            .predict("insert", GridId(grid), 'x', (1, at), stamp)
            .is_some());
        let surface = view_surface::render(&tiles.model);
        let cursor = surface.cursor.expect("the frame places a caret");
        assert_eq!(
            cursor.col,
            border - 1,
            "cursor at {at}: the caret is off the border"
        );
        let predicted = surface.layers.iter().any(|layer| {
            matches!(&layer.kind, view_surface::LayerKind::Speculated(cells) if !cells.is_empty())
        });
        assert!(!predicted, "cursor at {at}: no glyph is predicted there");
    }
    let size = (80, 24);
    let gutter = agent_gutter(size);
    let (grid_width, grid_height) = outer_grid_at(true, size, 0);
    let col = gutter - 1;
    let slots = vec![
        (0, 0, col - 1, grid_height - 1),
        (0, col, grid_width - col, grid_height - 1),
    ];
    let mut tiles = Tiles {
        model: tiled_model_at(true, size, 0, &slots),
        slots,
    };
    open_surface(
        &mut tiles.model,
        view_core::native::geometry::NativeSurface::Agent,
        view_core::native::geometry::SurfacePlacement::Overlay,
        view_core::native::geometry::Anchor::Right,
        None,
    );
    tiles.model.ai_panel_mut().focused = false;
    for at in [0, 3] {
        drive(
            &mut tiles.model,
            vec![
                UiEvent::GridCursorGoto {
                    grid,
                    row: 1,
                    col: at,
                },
                UiEvent::Flush,
            ],
        );
        let stamp =
            view_core::native::speculate::SpecStamp::new(std::time::Duration::from_millis(1));
        let at = u16::try_from(at).unwrap();
        assert!(tiles
            .model
            .speculate
            .predict("insert", GridId(grid), 'x', (1, at), stamp)
            .is_some());
        let surface = view_surface::render(&tiles.model);
        let caret = surface.cursor.map(|cursor| cursor.col);
        assert_eq!(
            caret,
            Some(view_surface::grid_origin(&tiles.model).1 + col),
            "cursor at {at}: the caret is held to the one column shown"
        );
        let stray = surface.layers.iter().any(|layer| {
            matches!(&layer.kind, view_surface::LayerKind::Speculated(cells)
                if cells.iter().any(|cell| cell.col != col))
        });
        assert!(
            !stray,
            "cursor at {at}: no glyph is predicted off the column shown"
        );
    }
}

/// Glyphs predicted in two tiles in one frame are each held to their own
/// tile's columns: the one on the border the agent panel closes the right
/// tile with is dropped, and the one in the open left tile is painted.
#[test]
fn predictions_in_two_tiles_are_each_held_to_their_own_columns() {
    let mut tiles = agent_overlay_beside_the_tiles(true);
    tiles.model.ai_panel_mut().focused = false;
    let open = tiles.model.overlays().last().expect("the panel is open");
    let border = tiles.model.overlay_rect(open).col - 2;
    let registry = tiles.model.engine.painted_grids();
    let (_, pane_col) = registry.pane_origin(GridId(LEFT + 1)).expect("placed");
    let on_border = border - view_surface::grid_origin(&tiles.model).1 - pane_col;
    let stamp = view_core::native::speculate::SpecStamp::new(std::time::Duration::from_millis(1));
    for (grid, col) in [(LEFT, on_border), (LEFT + 1, on_border)] {
        assert!(tiles
            .model
            .speculate
            .predict("insert", GridId(grid), 'x', (1, col), stamp)
            .is_some());
    }
    let surface = view_surface::render(&tiles.model);
    let cells: Vec<_> = surface
        .layers
        .iter()
        .find_map(|layer| match &layer.kind {
            view_surface::LayerKind::Speculated(cells) => Some(cells.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let grids: Vec<_> = cells.iter().map(|cell| cell.grid).collect();
    assert_eq!(
        grids,
        [GridId(LEFT)],
        "only the left tile's glyph: {cells:?}"
    );
}

/// The agent panel floating at the right edge over the nested scene, whose
/// right column is split in two.
fn agent_overlay_beside_the_nested_tiles(gaps: bool) -> Tiles {
    let mut tiles = tiled_nested(gaps);
    open_surface(
        &mut tiles.model,
        view_core::native::geometry::NativeSurface::Agent,
        view_core::native::geometry::SurfacePlacement::Overlay,
        view_core::native::geometry::Anchor::Right,
        None,
    );
    tiles.model.ai_panel_mut().agent_name = Some("Stub".to_owned());
    tiles
}

/// The gapless nested scene with its stacked pair on the right, or
/// mirrored onto the left.
fn tiled_nested_beside(right: bool) -> Tiles {
    let tiles = tiled_nested(false);
    if right {
        return tiles;
    }
    let (grid_width, _) = outer_grid_at(false, (TILED_WIDTH, TILED_HEIGHT), 0);
    let slots: Vec<_> = tiles
        .slots
        .iter()
        .map(|&(row, col, width, height)| (row, grid_width - col - width, width, height))
        .collect();
    Tiles {
        model: tiled_model_at(false, (TILED_WIDTH, TILED_HEIGHT), 0, &slots),
        slots,
    }
}

/// Under gapless tiles the docked agent panel's left column is a lattice
/// column: the ring's top row meets it in `┬`, the row between the two
/// stacked tiles in `┤` and their bottom edge in `┴`, and its rows beside
/// the active tile carry the accent while the rest stay quiet. The tree
/// docked left mirrors it on its right column, and with both open each
/// joins on its own column. The float's layer leaves that column to the
/// lattice.
#[test]
fn a_gapless_docked_float_joins_the_lattice() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfacePlacement};
    let (agent, tree) = (
        (NativeSurface::Agent, Anchor::Right),
        (NativeSurface::Tree, Anchor::Left),
    );
    for (docks, mirror) in [
        (vec![agent], false),
        (vec![tree], true),
        (vec![tree, agent], false),
    ] {
        let mut tiles = tiled_nested_beside(!mirror);
        for &(surface, anchor) in &docks {
            open_surface(
                &mut tiles.model,
                surface,
                SurfacePlacement::Overlay,
                anchor,
                None,
            );
        }
        drive(
            &mut tiles.model,
            vec![
                UiEvent::GridCursorGoto {
                    grid: LEFT + 1,
                    row: 0,
                    col: 0,
                },
                UiEvent::Flush,
            ],
        );
        let (origin_row, _) = view_surface::grid_origin(&tiles.model);
        let (_, _, _, top_height) = tiles.slots[1];
        let separator = origin_row + top_height;
        let buf = tiled_frame(&tiles.model);
        let layers = view_surface::render(&tiles.model).layers;
        for open in tiles.model.overlays() {
            let rect = tiles.model.overlay_rect(open);
            let right = open.geometry.anchor == Anchor::Right;
            let col = if right {
                rect.col
            } else {
                rect.col + rect.width - 1
            };
            // the stacked pair, and the active tile on top of it, sit on
            // the dock's side of the screen
            let stacked = right != mirror;
            let bottom = rect.row + rect.height - 1;
            let at = |row: u16| buf[(col, row)].symbol().to_string();
            let label = format!("{docks:?}: {:?}", open.geometry.anchor);
            let layer = layers
                .iter()
                .find(|layer| {
                    matches!(
                        (&layer.kind, right),
                        (view_surface::LayerKind::Ai(_), true)
                            | (view_surface::LayerKind::Tree(_), false)
                    )
                })
                .expect("the float paints a layer");
            assert!(
                !(layer.rect.col..layer.rect.col + layer.rect.width).contains(&col),
                "{label}: the float's layer {:?} covers the join column {col}",
                layer.rect
            );
            let inside = if right { col + 1 } else { col - 1 };
            for row in rect.row..=bottom {
                let symbol = buf[(inside, row)].symbol().to_string();
                assert!(
                    !"╭╮╰╯│".contains(symbol.as_str()),
                    "{label}: the float draws a second side {symbol:?} at row {row}"
                );
            }
            assert_eq!(at(rect.row), "┬", "{label}: the ring's top row");
            assert_eq!(at(bottom), "┴", "{label}: the bottom edge");
            let tee = if right { "┤" } else { "├" };
            for row in rect.row + 1..bottom {
                let want = if stacked && row == separator {
                    tee
                } else {
                    "│"
                };
                assert_eq!(at(row), want, "{label}: row {row}");
                let fg = buf[(col, row)].fg;
                let beside_active = stacked && row <= separator;
                assert_eq!(
                    fg == rgb(ACCENT_FG).unwrap(),
                    beside_active,
                    "{label}: row {row} accent is {beside_active}"
                );
            }
        }
    }
}

/// Under gapless tiles the caret in a tile a docked float covers stays on
/// the column beside the lattice column the float joins on, whether nvim's
/// cursor is on that column or under the float, and a glyph predicted on
/// either is dropped. The tile the tree docked left covers shows its first
/// column beside the join, predicts a glyph there, and holds the caret on
/// the tile's last text column while nvim's grid still runs past it.
#[test]
fn the_caret_stays_off_the_lattice_column_a_gapless_docked_float_joins() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfacePlacement};
    let grid = LEFT + 1;
    for (surface, anchor) in [
        (NativeSurface::Agent, Anchor::Right),
        (NativeSurface::Tree, Anchor::Left),
    ] {
        let right = anchor == Anchor::Right;
        let scene = || {
            let mut tiles = tiled_nested_beside(right);
            open_surface(
                &mut tiles.model,
                surface,
                SurfacePlacement::Overlay,
                anchor,
                None,
            );
            // an entered panel holds the caret in its composer
            if right {
                tiles.model.ai_panel_mut().focused = false;
            }
            tiles
        };
        let probe = scene();
        let open = probe.model.overlays().last().expect("the float is open");
        let join = probe.model.joined(open).expect("the float joins").col;
        let beside = if right { join - 1 } else { join + 1 };
        let registry = probe.model.engine.painted_grids();
        let (_, pane_col) = registry.pane_origin(GridId(grid)).expect("placed");
        let origin_col = view_surface::grid_origin(&probe.model).1;
        let (grid_width, _) = registry.grid(GridId(grid)).expect("placed").size();
        // the fixture never answers the resize the float asks for, so a
        // grid docked right still runs under the float; one docked left
        // starts past the join, where nvim's first column stands, and runs
        // past the tile's far edge. Each entry is the cursor's grid column,
        // the column its glyph is predicted on, and the caret's column.
        let columns = if right {
            vec![
                (join - origin_col - pane_col, None, beside),
                (grid_width - 1, None, beside),
            ]
        } else {
            assert_eq!(
                origin_col + pane_col,
                beside,
                "{anchor:?}: text starts beside"
            );
            let (_, _, text_width, _) = registry.pane_text(GridId(grid)).expect("placed");
            let last = beside + text_width - 1;
            vec![(0, Some(beside), beside + 1), (grid_width - 1, None, last)]
        };
        for (at, glyph, caret) in columns {
            let screen = origin_col + pane_col + at;
            let mut tiles = scene();
            drive(
                &mut tiles.model,
                vec![
                    UiEvent::GridCursorGoto {
                        grid,
                        row: 1,
                        col: u64::from(at),
                    },
                    UiEvent::Flush,
                ],
            );
            let stamp =
                view_core::native::speculate::SpecStamp::new(std::time::Duration::from_millis(1));
            assert!(tiles
                .model
                .speculate
                .predict("insert", GridId(grid), 'x', (1, at), stamp)
                .is_some());
            let surface = view_surface::render(&tiles.model);
            let cursor = surface.cursor.expect("the frame places a caret");
            assert_eq!(
                cursor.col, caret,
                "{anchor:?}, cursor at {screen}: the caret's column, the float joining at {join}"
            );
            let predicted = surface.layers.iter().find_map(|layer| {
                matches!(&layer.kind, view_surface::LayerKind::Speculated(cells) if !cells.is_empty())
                    .then_some(layer.rect.col)
            });
            assert_eq!(
                predicted, glyph,
                "{anchor:?}, cursor at {screen}: the column a glyph is predicted on"
            );
        }
    }
}

/// The agent panel painted before its agent has answered is the panel the
/// agent's first event leaves: its bottom border drawn, and the tile beside
/// it closed on the same column from the tile's top row to its bottom one.
#[test]
fn the_agent_panel_paints_its_whole_frame_before_the_agent_answers() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfacePlacement};
    let painted = |tiles: &Tiles, gaps: bool| {
        let open = tiles
            .model
            .overlays()
            .iter()
            .find(|open| matches!(open.kind, view_core::model::OverlayKind::Ai))
            .expect("the panel is open");
        let rect = tiles.model.overlay_rect(open);
        let (buf, painted_caret) = tiled_frame_and_caret(&tiles.model);
        let bottom: String = (rect.col..rect.col + rect.width)
            .map(|col| buf[(col, rect.row + rect.height - 1)].symbol().to_string())
            .collect();
        let side = if gaps { rect.col - 2 } else { rect.col };
        let (origin_row, _) = view_surface::grid_origin(&tiles.model);
        let (row, _, _, height) = tiles.slots[1];
        let column: Vec<String> = (origin_row + row..origin_row + row + height)
            .map(|r| buf[(side, r)].symbol().to_string())
            .collect();
        let cursor = view_surface::render(&tiles.model)
            .cursor
            .expect("the panel places a caret");
        let caret = (cursor.col, cursor.row);
        assert_eq!(
            painted_caret,
            Some(caret),
            "the frame painted and a second render place one caret"
        );
        (rect, bottom, column, caret)
    };
    for gaps in [true, false] {
        let mut tiles = tiled_at(gaps, (220, 50), 0);
        open_surface(
            &mut tiles.model,
            NativeSurface::Agent,
            SurfacePlacement::Overlay,
            Anchor::Right,
            None,
        );
        let opening = painted(&tiles, gaps);
        let _ = update(
            &mut tiles.model,
            Msg::Ai(view_core::native::ai_event::AiEvent::SessionReady {
                session_id: "s".to_string(),
                agent: Some("view-ai-stub-agent".to_string()),
                protocol_version: 1,
            }),
        );
        let ready = painted(&tiles, gaps);
        for (state, (rect, bottom, column, caret)) in [("opening", &opening), ("ready", &ready)] {
            let label = format!("gaps={gaps} {state}");
            let run = usize::from(rect.width) - 2;
            let ruled = bottom.chars().skip(1).take(run).all(|c| c == '─');
            assert!(
                ruled && bottom.ends_with('╯'),
                "{label}: the panel's bottom border is drawn: {bottom:?}"
            );
            assert!(
                column.iter().all(|glyph| glyph != " "),
                "{label}: the tile is closed on one column top to bottom: {column:?}"
            );
            assert_eq!(
                caret.1,
                rect.row + rect.height - 2,
                "{label}: the caret sits on the composer row"
            );
        }
        assert_eq!(opening, ready, "gaps={gaps}: the frame changed once ready");
    }
}

/// The agent panel floating at the right edge over the two-tile scene, the
/// placement a config that names none opens it at.
fn agent_overlay_beside_the_tiles(gaps: bool) -> Tiles {
    let mut tiles = tiled(gaps);
    open_surface(
        &mut tiles.model,
        view_core::native::geometry::NativeSurface::Agent,
        view_core::native::geometry::SurfacePlacement::Overlay,
        view_core::native::geometry::Anchor::Right,
        None,
    );
    tiles.model.ai_panel_mut().agent_name = Some("Stub".to_owned());
    tiles
        .model
        .ai_panel_mut()
        .transcript
        .echo_user_prompt("what does the gaps toggle do?");
    tiles
}

/// Opens `surface` at `placement` and `anchor`. A windowed open claims the
/// window already placed at `slot`, as `(index, slot)` into the fixture's
/// own slot list, the way nvim hands view the split it opened.
fn open_surface(
    model: &mut Model,
    surface: view_core::native::geometry::NativeSurface,
    placement: view_core::native::geometry::SurfacePlacement,
    anchor: view_core::native::geometry::Anchor,
    slot: Option<(usize, (u16, u16, u16, u16))>,
) {
    use view_core::native::geometry::NativeSurface;
    model.ai_trusted = true;
    model.surfaces.set_layout(
        surface,
        view_core::native::geometry::SurfaceLayout::new(placement, anchor, 30),
    );
    let (feature, verb) = match surface {
        NativeSurface::Tree => ("tree", "toggle"),
        NativeSurface::Agent => ("ai", "toggle"),
        _ => {
            let _ = model.engine.record_message(
                "echomsg".to_string(),
                vec![(0, "3 files saved".to_string())],
                false,
            );
            ("notifications", "history")
        }
    };
    let effects = update(
        model,
        Msg::FeatureInvoke {
            generation: None,
            feature: feature.to_string(),
            verb: verb.to_string(),
        },
    );
    let Some((index, (row, col, width, height))) = slot else {
        return;
    };
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                generation,
                ..
            }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed open asks nvim for a window");
    let win = WinHandle(1000 + index as u64);
    let _ = update(
        model,
        Msg::NativeWindowOpened {
            generation,
            surface,
            win,
        },
    );
    drive(
        model,
        vec![
            UiEvent::WinPos {
                grid: LEFT + index as u64,
                win,
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
}

/// A slot as `(row, col, width, height)`.
type Slot = (u16, u16, u16, u16);

/// Where a frame line starts and ends along its axis.
type Ends = (Option<u16>, Option<u16>);

/// The slots of a layout on a grid of `grid` cells: a vsplit, over a
/// full-width window when `bottom_split` holds, beside a full-height
/// column (`Left`/`Right`) or under/over a full-width band
/// (`Top`/`Bottom`) that a windowed surface takes. Every window keeps its
/// status row under it and the last one stands on the grid's last row.
/// Answers the slots and the index of the one the surface takes.
fn walk_layout(
    grid: (u16, u16),
    bottom_split: bool,
    edge: Option<view_core::native::geometry::Anchor>,
) -> (Vec<Slot>, Option<usize>) {
    use view_core::native::geometry::Anchor;
    let (width, height) = grid;
    let band = 4;
    let side = width / 3;
    // the region the vsplit fills, as (row, col, width, rows incl. status)
    let (region, own) = match edge {
        Some(Anchor::Left) => (
            (0, side + 1, width - side - 1, height),
            (0, 0, side, height - 1),
        ),
        Some(Anchor::Right) => (
            (0, 0, width - side - 1, height),
            (0, width - side, side, height - 1),
        ),
        Some(Anchor::Top) => ((band + 1, 0, width, height - band - 1), (0, 0, width, band)),
        Some(_) => (
            (0, 0, width, height - band - 1),
            (height - band - 1, 0, width, band),
        ),
        None => ((0, 0, width, height), (0, 0, 0, 0)),
    };
    let (row, col, region_width, rows) = region;
    let left_width = (region_width - 1) / 2;
    let right = (col + left_width + 1, region_width - left_width - 1);
    let mut slots = if bottom_split {
        let top = (rows - 2) / 2;
        vec![
            (row, col, left_width, top),
            (row, right.0, right.1, top),
            (row + top + 1, col, region_width, rows - top - 2),
        ]
    } else {
        vec![
            (row, col, left_width, rows - 1),
            (row, right.0, right.1, rows - 1),
        ]
    };
    if edge.is_none() {
        return (slots, None);
    }
    slots.push(own);
    let index = slots.len() - 1;
    (slots, Some(index))
}

/// Where a surface's frame line at `facing` ends, beside where the tiles'
/// frames end on the same axis, each as `(first, last)` along it.
///
/// `at(along, across)` names a cell by its place along the facing line and
/// across it, which lets one walk read a column or a row. The tiles' frames
/// are read off the cells outside `span`, the surface's own extent across
/// the line, and below the pill's `chrome` rows.
fn frame_ends(
    buf: &Buffer,
    facing: u16,
    span: (u16, u16),
    (along_len, across_len): (u16, u16),
    chrome: u16,
    at: impl Fn(u16, u16) -> (u16, u16),
) -> (Ends, Ends) {
    let frame =
        |(col, row): (u16, u16)| row >= chrome && "╭╮╰╯├┤┬┴┼│─".contains(buf[(col, row)].symbol());
    let ends = |hits: Vec<u16>| (hits.first().copied(), hits.last().copied());
    let own = (0..along_len)
        .filter(|&along| frame(at(along, facing)))
        .collect();
    let tiles = (0..along_len)
        .filter(|&along| {
            (0..across_len)
                .filter(|across| !(span.0..=span.1).contains(across))
                .any(|across| frame(at(along, across)))
        })
        .collect();
    (ends(own), ends(tiles))
}

/// Every side surface, floating or in a window of its own, and every band
/// across the tiles, on terminals from small to generous, under both gap
/// settings, with and without the pill and a full-width window under the
/// vsplit, in every [`attach_shapes`] member: the facing frame line of
/// the surface turns on the first and last rows (a band: columns) the
/// tiles' own frames turn on.
#[test]
fn every_windowed_surface_frames_on_the_tile_ring_rows() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfacePlacement};
    let cases = [
        (NativeSurface::Tree, SurfacePlacement::Overlay, Anchor::Left),
        (
            NativeSurface::Tree,
            SurfacePlacement::Overlay,
            Anchor::Right,
        ),
        (
            NativeSurface::Tree,
            SurfacePlacement::Windowed,
            Anchor::Left,
        ),
        (
            NativeSurface::Tree,
            SurfacePlacement::Windowed,
            Anchor::Right,
        ),
        (
            NativeSurface::Agent,
            SurfacePlacement::Overlay,
            Anchor::Left,
        ),
        (
            NativeSurface::Agent,
            SurfacePlacement::Overlay,
            Anchor::Right,
        ),
        (
            NativeSurface::Agent,
            SurfacePlacement::Windowed,
            Anchor::Left,
        ),
        (
            NativeSurface::Agent,
            SurfacePlacement::Windowed,
            Anchor::Right,
        ),
        (
            NativeSurface::Notifications,
            SurfacePlacement::Windowed,
            Anchor::Left,
        ),
        (
            NativeSurface::Notifications,
            SurfacePlacement::Windowed,
            Anchor::Right,
        ),
        (
            NativeSurface::Notifications,
            SurfacePlacement::Windowed,
            Anchor::Top,
        ),
        (
            NativeSurface::Notifications,
            SurfacePlacement::Windowed,
            Anchor::Bottom,
        ),
    ];
    let shapes = attach_shapes();
    for size in [(60u16, 16u16), (80, 24), (120, 40)] {
        for gaps in [true, false] {
            for pill in [0u16, 1] {
                for bottom_split in [false, true] {
                    for shape in &shapes {
                        for case in cases {
                            surface_frames_on_the_tile_rows(
                                size,
                                gaps,
                                pill,
                                (bottom_split, shape),
                                case,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Gapless tiles close on the right as they do on the left: the rightmost
/// tile's frame runs down the column past its slot, on every row it spans.
#[test]
fn a_gapless_rightmost_tile_closes_its_frame_on_the_right() {
    let tiles = tiled(false);
    let buf = tiled_frame(&tiles.model);
    let (origin_row, origin_col) = view_surface::grid_origin(&tiles.model);
    let (row, col, width, height) = tiles.slots[1];
    let right = origin_col + col + width;
    assert!(right < buf.area.width, "the right edge column is on screen");
    for r in origin_row + row - 1..=origin_row + row + height {
        assert!(
            "╮┤╯│".contains(buf[(right, r)].symbol()),
            "row {r}: the right edge at column {right} is {:?}",
            buf[(right, r)].symbol()
        );
    }
}

/// One member of [`every_windowed_surface_frames_on_the_tile_ring_rows`]'s
/// walk.
fn surface_frames_on_the_tile_rows(
    size: (u16, u16),
    gaps: bool,
    pill: u16,
    (bottom_split, shape): (bool, &[view_core::native::ext::Ext]),
    (surface, placement, anchor): (
        view_core::native::geometry::NativeSurface,
        view_core::native::geometry::SurfacePlacement,
        view_core::native::geometry::Anchor,
    ),
) {
    use view_core::native::ext::Ext;
    use view_core::native::geometry::{Anchor, SurfacePlacement};
    let keeps_cmdline = !shape.contains(&Ext::Messages);
    let label = format!(
        "{size:?} gaps={gaps} pill={pill} bottom_split={bottom_split} \
         attached={shape:?} {surface:?} {placement:?} {anchor:?}"
    );
    let windowed = placement == SurfacePlacement::Windowed;
    let (grid_width, grid_height) = outer_grid_at(gaps, size, pill);
    // nvim's command-line row is the grid's last, under every window
    let windows = (grid_width, grid_height - u16::from(keeps_cmdline));
    let (slots, own_slot) = walk_layout(windows, bottom_split, windowed.then_some(anchor));
    let mut model = tiled_model_at(gaps, size, pill, &slots);
    if pill == 1 {
        with_the_pill(&mut model);
    }
    let mut surfaces = shape.to_vec();
    if pill == 1 {
        surfaces.push(Ext::Tabline);
    }
    model.attach_surfaces(surfaces);
    assert_eq!(
        (model.chrome_rows(), model.cmdline_rows()),
        (pill, u16::from(keeps_cmdline)),
        "{label}: the fixture's own rows"
    );
    open_surface(
        &mut model,
        surface,
        placement,
        anchor,
        own_slot.map(|index| (index, slots[index])),
    );
    // the surface's box on the terminal, as inclusive
    // (top, bottom, left, right)
    let (top, bottom, left, right) = if windowed {
        let (row, col, width, height) = model
            .engine
            .grids()
            .panes_in_z_order()
            .into_iter()
            .find(|pane| pane.kind.native_surface() == Some(surface))
            .map(|pane| pane.filled)
            .unwrap_or_else(|| panic!("{label}: no pane was placed"));
        let (origin_row, origin_col) = view_surface::grid_origin(&model);
        let (row, col) = (row + origin_row, col + origin_col);
        if gaps {
            (row, row + height - 1, col, col + width - 1)
        } else {
            (row - 1, row + height, col - 1, col + width)
        }
    } else {
        let overlay = model
            .overlays()
            .last()
            .unwrap_or_else(|| panic!("{label}: nothing opened"));
        let rect = model.overlay_rect(overlay);
        (
            rect.row,
            rect.row + rect.height - 1,
            rect.col,
            rect.col + rect.width - 1,
        )
    };
    let buf = tiled_frame(&model);
    let across = matches!(anchor, Anchor::Top | Anchor::Bottom);
    let (facing, (own, tiles)) = if across {
        let facing = if anchor == Anchor::Top { bottom } else { top };
        let at = |along: u16, across: u16| (along, across);
        let ends = frame_ends(&buf, facing, (top, bottom), size, pill, at);
        (facing, ends)
    } else {
        let facing = if anchor == Anchor::Left { right } else { left };
        let at = |along: u16, across: u16| (across, along);
        let ends = frame_ends(&buf, facing, (left, right), (size.1, size.0), pill, at);
        (facing, ends)
    };
    assert_eq!(
        own, tiles,
        "{label}: the surface's frame line at {facing} ends on {own:?}, \
         the tiles' frames on {tiles:?}"
    );
    if across {
        return;
    }
    // the ring is as wide on both sides, so the edge column a side surface
    // frames on mirrors the outermost frame column on the far side
    let (_, origin_col) = view_surface::grid_origin(&model);
    let frame_cols = slots
        .iter()
        .enumerate()
        .filter(|&(index, _)| Some(index) != own_slot)
        .map(|(_, &(_, col, width, _))| {
            let left = origin_col + col;
            if gaps {
                (left, left + width - 1)
            } else {
                (left - 1, left + width)
            }
        });
    let (outer, expected) = if anchor == Anchor::Left {
        let far = frame_cols.map(|(_, right)| right).max();
        (left, far.map(|far| size.0 - 1 - far))
    } else {
        let far = frame_cols.map(|(left, _)| left).min();
        (right, far.map(|far| size.0 - 1 - far))
    };
    assert_eq!(
        Some(outer),
        expected,
        "{label}: the surface's outer column against the tiles' ring"
    );
    let row = (top + bottom) / 2;
    assert!(
        "│┤├".contains(buf[(outer, row)].symbol()),
        "{label}: the surface's outer column {outer} is painted {:?} at row {row}",
        buf[(outer, row)].symbol()
    );
}

/// A toast stack anchored to one of the four corners, over the same two-tile
/// scene every other golden here uses -- toasts float over the tiles and
/// claim none, so this needs none of the native-window machinery the
/// windowed surfaces above do.
fn toast_stack_in_the_corner(gaps: bool, anchor: view_core::native::geometry::Anchor) -> Tiles {
    let tiles = tiled(gaps);
    let slots = tiles.slots;
    let mut model = tiles.model;
    let layout = model
        .surfaces
        .layout(view_core::native::geometry::NativeSurface::Notifications);
    model.surfaces.set_layout(
        view_core::native::geometry::NativeSurface::Notifications,
        view_core::native::geometry::SurfaceLayout::new(layout.placement, anchor, layout.size),
    );
    // the tile's middle, which three boxes from either end leave clear, so
    // each picture shows the stack at its own corner
    drive(
        &mut model,
        vec![
            UiEvent::GridCursorGoto {
                grid: LEFT,
                row: u64::from(slots[0].3 / 2 - 2),
                col: 0,
            },
            UiEvent::Flush,
        ],
    );
    stack_three_toasts(&mut model);
    Tiles { slots, model }
}

/// Three short notices on the stack, past the startup hold.
fn stack_three_toasts(model: &mut Model) {
    let _ = model
        .engine
        .messages
        .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
    for text in ["saved", "2 matches", "linted"] {
        drive(
            model,
            vec![UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, text.to_string())],
                replace_last: false,
            }],
        );
    }
}

/// A first launch whose config writes three channels of surfaces view
/// draws, and whose own keys view maps over: one box names the channels,
/// the features view draws and the keys in one line, with the lines that
/// give them back, and no value the config wrote reaches the screen.
fn launch_notice_once() -> Tiles {
    use view_core::native::surfaces::Taken;
    let mut tiles = tiled(true);
    tiles.model.statusline_enabled = true;
    // the tab line is drawn by view here, so the bar's report lands in the
    // box beside the other two
    let mut surfaces = tiles.model.attached_surfaces().to_vec();
    surfaces.push(view_core::native::ext::Ext::Tabline);
    tiles.model.attach_surfaces(surfaces);
    let key = |feature: &str, lhs: &str, action: &str, off_switch: &'static str| {
        (
            format!("{feature}:key:{lhs}"),
            Taken::Key {
                lhs: lhs.to_string(),
                action: action.to_string(),
                off_switch,
            },
        )
    };
    let taken = vec![
        (
            "picker".to_string(),
            Taken::Drawing {
                feature: "picker",
                off_switch: "native.picker = false",
            },
        ),
        key(
            "picker",
            "<leader>ff",
            "picker files",
            "native.picker = false",
        ),
        key(
            "window",
            "<D-Left>",
            "window focus left",
            "[keys] profile = \"editor\"",
        ),
    ];
    let _ = view_core::update::update(
        &mut tiles.model,
        view_core::msg::Msg::MappingsClaimed {
            claimed: vec![view_core::native::mappings::MappingClaim::new(
                "notifications",
                "<leader>fm",
                false,
            )
            .with_verb("history")],
            colon_mapped: false,
            generation: 0,
        },
    );
    let _ = view_core::update::tell_taken_over(&mut tiles.model, taken);
    for (channel, holder) in [
        (
            "vim.notify",
            "@/home/a/.local/share/nvim/lazy/a.renderer/lua/a/renderer/notify.lua",
        ),
        ("statusline", "%{%v:lua.require'a.bar'.statusline()%}"),
        ("tabline", "%!v:lua.a_tabs()"),
    ] {
        let _ = view_core::update::update(
            &mut tiles.model,
            view_core::msg::Msg::ChannelHeld {
                channel: channel.to_string(),
                holder: holder.to_string(),
            },
        );
    }
    tiles
}

/// The agent windowed in the right tile with notices arriving: the column
/// moves into the left tile, and the stack sits in its top right corner,
/// clear of the agent's frame.
fn notices_beside_the_agent() -> Tiles {
    let mut tiles = agent_in_the_right_tile(true);
    stack_three_toasts(&mut tiles.model);
    tiles
}

/// The agent panel drawn over the right of the tiles with notices
/// arriving: the stack sits in the part of the tiles the panel leaves,
/// clear of the panel's frame.
fn notices_beside_the_tiled_agent() -> Tiles {
    let mut tiles = agent_overlay_beside_the_tiles(true);
    stack_three_toasts(&mut tiles.model);
    tiles
}

/// The cursor on the first row of the right tile, under the stack's top
/// right corner: the stack starts on the row under the cursor.
fn notices_stepped_past_the_cursor() -> Tiles {
    let mut tiles = tiled(true);
    drive(
        &mut tiles.model,
        vec![
            UiEvent::GridCursorGoto {
                grid: LEFT + 1,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ],
    );
    stack_three_toasts(&mut tiles.model);
    tiles
}

/// The four committed pictures of the toast stack growing away from its own
/// corner, at three tiers each.
#[test]
fn notifications_corner_scenes() {
    let goldens = Goldens::default();
    let corners = [
        ("top-left", view_core::native::geometry::Anchor::TopLeft),
        ("top-right", view_core::native::geometry::Anchor::TopRight),
        (
            "bottom-left",
            view_core::native::geometry::Anchor::BottomLeft,
        ),
        (
            "bottom-right",
            view_core::native::geometry::Anchor::BottomRight,
        ),
    ];
    for (name, anchor) in corners {
        for tier in TIERS {
            goldens.check(
                &format!("{}-notifications-corner-{name}", tier.0),
                &tiles_dump(tier, toast_stack_in_the_corner(true, anchor)),
            );
        }
    }
}

/// The exit slide's own paint, beside its rect (`view-surface`'s
/// `a_toast_stack_leaves_toward_its_own_corner` already pins that a left
/// corner's rect narrows from column 0 and a right corner's slides): a
/// right corner's box keeps its own leading text at a moving column, so the
/// character painted at its own left edge stays the message's first letter
/// every frame; a left corner's box cannot move that column at all, so the
/// text painted there has to slide instead -- the letter shown at its fixed
/// left edge has to change as the box narrows, or the box is merely
/// shrinking in place with a frozen header.
#[test]
fn a_dismissed_toasts_own_text_slides_at_every_corner() {
    use view_core::native::geometry::Anchor;

    for anchor in [
        Anchor::TopLeft,
        Anchor::TopRight,
        Anchor::BottomLeft,
        Anchor::BottomRight,
    ] {
        let tiles = toast_stack_in_the_corner(true, anchor);
        let mut model = tiles.model;
        // the interpolated exit is `Tier::Full` only (`start_toast_exit`'s
        // own gate); a lower tier drops straight to the settled state with
        // no motion to pin at all.
        model.caps.tier = view_core::model::Tier::Full;
        let first = model.engine.messages.entries[0].id();
        let _ = update(&mut model, Msg::ToastExpired { id: first });

        let mut left_edge_chars = Vec::new();
        // only while the departing box is still standing: once it settles
        // (`toast_motion` gone) the next box takes slot 0 in its place,
        // which is a different box's own first letter; a sliver too narrow
        // to hold an interior column (border cells only) carries nothing
        // this pin can read either, so both are excluded from the slide.
        while model.toast_motion.is_some() {
            let surface = view_surface::render(&model);
            let departing = surface
                .layers
                .iter()
                .find(|l| matches!(l.kind, view_surface::LayerKind::Toast { slot: 0, .. }));
            if let Some(layer) = departing {
                if layer.rect.width >= 3 {
                    let buf = tiled_frame(&model);
                    let ch = buf[(layer.rect.col + 1, layer.rect.row + 1)]
                        .symbol()
                        .to_string();
                    left_edge_chars.push(ch);
                }
            }
            let _ = update(&mut model, Msg::AnimTick);
        }
        assert!(
            left_edge_chars.len() > 1,
            "{anchor:?} produced too few moving frames: {left_edge_chars:?}"
        );

        if anchor.is_left_corner() {
            assert!(
                left_edge_chars.windows(2).any(|w| w[0] != w[1]),
                "{anchor:?}: the box's own left edge painted the same \
                 letter every frame. The text stood still while the box \
                 shrank around it: {left_edge_chars:?}"
            );
        } else {
            assert!(
                left_edge_chars.iter().all(|c| c == &left_edge_chars[0]),
                "{anchor:?}: a right corner's box must keep its own \
                 leading letter at its own left edge as it slides, not \
                 crop from the start too: {left_edge_chars:?}"
            );
        }
    }
}

/// A surface's own window holds an unnamed scratch buffer, so its frame
/// carries the surface's name where an ordinary tile carries the file's,
/// and its bottom edge carries neither the mode nor a cursor position:
/// nvim's are the scratch window's own and describe nothing a person is
/// editing.
#[test]
fn a_native_panes_frame_carries_its_surfaces_name() {
    let tiles = tree_in_the_left_tile(true);
    let (_, col, width, _) = tiles.slots[0];
    let buf = tiled_frame(&tiles.model);
    let offset = tiles.model.look.grid_offset();
    let (top_row, bottom_row) = edge_rows(&tiles.model, tiles.slots[0]);
    let run = |row: u16| -> String {
        row_text(&buf, row)
            .chars()
            .skip(usize::from(col + offset))
            .take(usize::from(width))
            .collect()
    };
    let top = run(top_row);
    assert!(
        top.contains("Tree"),
        "the tree's frame did not name the surface: {top:?}"
    );
    assert!(
        !top.contains("left.rs"),
        "the tree's frame kept the buffer name of the window it took: {top:?}"
    );
    let bottom = run(bottom_row);
    assert!(
        !bottom.contains("-- INSERT --"),
        "the tree's frame claims nvim's mode: {bottom:?}"
    );
    assert!(
        !bottom.chars().any(|ch| ch == ':'),
        "the tree's frame claims a cursor position: {bottom:?}"
    );
}

fn ai_verb(verb: &str) -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: verb.to_string(),
    }
}

/// The windowed agent tile's edge names the agent alone while one runs,
/// numbers it once a second runs, and names the list while it is open, on
/// every frame of a painter that keeps its last frame.
#[test]
fn the_agent_tile_title_numbers_its_agent_and_names_the_list() {
    let mut model = agent_in_the_right_tile(true).model;
    model.fleet_mut().set_enabled(true);
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));

    let alone = shadow_frame(&mut shadow, &mut model);
    assert!(
        alone.contains("Stub") && !alone.contains("Agent 1"),
        "{alone}"
    );

    let _ = update(&mut model, ai_verb("new"));
    let second = shadow_frame(&mut shadow, &mut model);
    assert!(second.contains("Agent 2 · "), "{second}");

    let _ = update(&mut model, ai_verb("agents"));
    let listed = shadow_frame(&mut shadow, &mut model);
    assert!(
        listed.contains("Agents") && !listed.contains("Agent 2 · "),
        "{listed}"
    );
    assert!(
        listed.contains("<CR> open"),
        "the tile draws the list: {listed}"
    );

    let _ = update(&mut model, ai_verb("agents"));
    let back = shadow_frame(&mut shadow, &mut model);
    assert!(
        back.contains("Agent 2 · ") && !back.contains("Agents"),
        "{back}"
    );
}

/// One agent draws the windowed tile as the conversation's own view.
#[test]
fn one_agent_draws_the_agent_tile_exactly_as_before() {
    let model = agent_in_the_right_tile(true).model;
    let (_, _, width, height) = model
        .engine
        .painted_grids()
        .native_pane_text(view_core::native::geometry::NativeSurface::Agent)
        .expect("the agent tile is placed");
    let has_keyboard = model.focus()
        == view_core::model::Focus::Pane(view_core::native::geometry::NativeSurface::Agent);
    assert_eq!(
        view_surface::agent_panel_view(&model, height, width, has_keyboard),
        model
            .ai_panel()
            .view(usize::from(height), usize::from(width), has_keyboard)
    );
}

/// The gapless look has one edge row and no top run, so the name leads the
/// segments there. The surface's name still has to be on it, and the
/// segments still have to be gone.
#[test]
fn a_gapless_native_panes_edge_keeps_the_name_and_drops_the_segments() {
    let tiles = tree_in_the_left_tile(false);
    let (_, col, width, _) = tiles.slots[0];
    let buf = tiled_frame(&tiles.model);
    let offset = tiles.model.look.grid_offset();
    let (_, edge_row) = edge_rows(&tiles.model, tiles.slots[0]);
    let edge: String = row_text(&buf, edge_row)
        .chars()
        .skip(usize::from(col + offset))
        .take(usize::from(width))
        .collect();
    assert!(
        edge.contains("Tree"),
        "the gapless edge lost the surface's name: {edge:?}"
    );
    assert!(
        !edge.contains("-- INSERT --"),
        "the gapless edge claims nvim's mode: {edge:?}"
    );
    assert!(
        !edge.chars().any(|ch| ch == ':'),
        "the gapless edge claims a cursor position: {edge:?}"
    );
}

/// A tiled lattice with the pill above it: three tabpages, the second
/// current, a remote host at the left edge and the agent's `running` word
/// at the right -- the row a person doing agentic work over ssh sees above
/// their own split.
fn pill_tabs_scene() -> Tiles {
    let mut tiles = tiled_at(true, (TILED_WIDTH, TILED_HEIGHT), 1);
    let mut surfaces = view_core::native::ext::shipped_multigrid();
    surfaces.push(view_core::native::ext::Ext::Tabline);
    tiles.model.attach_surfaces(surfaces);
    theme_the_pill_row(&mut tiles.model);
    tiles.model.remote = Some("deploy@prod-box".to_string());
    tiles.model.ai_trusted = true;
    tiles.model.ai_panel_mut().session_id = Some("s-1".to_string());
    tiles.model.ai_panel_mut().turn_in_flight = true;
    drive(
        &mut tiles.model,
        vec![UiEvent::TablineUpdate {
            current: view_core::events::TabHandle(2),
            tabs: ["work", "docs", "notes"]
                .into_iter()
                .enumerate()
                .map(|(index, name)| view_core::events::TabEntry {
                    tab: view_core::events::TabHandle(index as u64 + 1),
                    name: name.to_string(),
                })
                .collect(),
        }],
    );
    tiles
}

/// Gives `Normal`, `TabLine` and `TabLineSel` backgrounds of their own, the
/// way a colorscheme does, so every pill has a colour its round ends can
/// be drawn in.
fn theme_the_pill_row(model: &mut Model) {
    let mut events = vec![UiEvent::DefaultColorsSet {
        fg: None,
        bg: Some(0x0f_0f_0f),
        sp: None,
    }];
    for (id, group, fg, bg) in [
        (901_u64, "TabLine", 0x11_11_11_u32, 0xa1_a1_a1_u32),
        (902, "TabLineSel", 0x22_22_22, 0xa2_a2_a2),
    ] {
        events.push(UiEvent::HlAttrDefine {
            id,
            fg: Some(fg),
            bg: Some(bg),
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        });
        events.push(UiEvent::HlGroupSet {
            name: group.to_string(),
            hl_id: id,
        });
    }
    drive(model, events);
}

/// The same lattice with the pill in `"buffers"` mode: one tabpage, four
/// buffers, the second both unsaved and current.
fn pill_buffers_scene() -> Tiles {
    let mut tiles = tiled_at(true, (TILED_WIDTH, TILED_HEIGHT), 1);
    let mut surfaces = view_core::native::ext::shipped_multigrid();
    surfaces.push(view_core::native::ext::Ext::Tabline);
    tiles.model.attach_surfaces(surfaces);
    theme_the_pill_row(&mut tiles.model);
    tiles.model.tabline_shows = view_core::native::pill::TablineShows::Buffers;
    drive(
        &mut tiles.model,
        vec![UiEvent::TablineUpdate {
            current: view_core::events::TabHandle(1),
            tabs: vec![view_core::events::TabEntry {
                tab: view_core::events::TabHandle(1),
                name: "work".to_string(),
            }],
        }],
    );
    tiles.model.buffers = ["main.rs", "model.rs", "paint.rs", "update.rs"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            view_core::model::BufferEntry::new(
                index as u64 + 1,
                name.to_string(),
                name == "model.rs",
                index == 0,
            )
        })
        .collect();
    tiles
}

/// The `"nvim"` mode bar over a real grid: view's own bottom row, with
/// background, accent mode and filetype, over the window nvim painted
/// under `panes = "nvim"` -- the other look mode, which keeps no lattice
/// of its own for the bar to sit under.
fn nvim_statusline_bar_scene() -> Model {
    let look = view_core::model::Look::new(view_core::model::Panes::Nvim, true);
    let mut model = Model::new().with_look(look);
    model.term_width = TILED_WIDTH;
    model.term_height = TILED_HEIGHT;
    model.statusline_enabled = true;
    let grid_height = u64::from(TILED_HEIGHT - model.statusline_rows());
    drive(
        &mut model,
        vec![
            UiEvent::GridResize {
                grid: 1,
                width: u64::from(TILED_WIDTH),
                height: grid_height,
            },
            line(1, 0, "pub fn paint_pill(pill: &PillView) {", 0),
            UiEvent::Flush,
        ],
    );
    model.engine.set_accent_token(Some(ACCENT_FG));
    model
        .engine
        .statusline
        .apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
    model.engine.statusline.apply(SegmentUpdate::Buffer {
        name: "pill.rs".to_string(),
        modified: true,
        filetype: "rust".to_string(),
    });
    model
        .engine
        .statusline
        .apply(SegmentUpdate::GitBranch("dev/p6-polish".to_string()));
    model.engine.statusline.apply(SegmentUpdate::Diagnostics {
        errors: 2,
        warnings: 1,
    });
    model
        .engine
        .statusline
        .apply(SegmentUpdate::Ruler("1:1".to_string()));
    model
}

/// An engine that last answered 14 s ago, raised between two notices:
/// the banner stands in the column's first slot in the warning role, both
/// lines of it, whatever arrived before or after.
fn raise_wedge_banner(model: &mut Model) {
    let _ = model
        .engine
        .messages
        .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
    let notice = |model: &mut Model, text: &str| {
        drive(
            model,
            vec![UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, text.to_string())],
                replace_last: false,
            }],
        );
    };
    notice(model, "saved");
    // a scheme's own warning colour, so the dump shows which rows take it
    drive(
        model,
        vec![
            attr(WARNING_HL, WARNING_FG),
            UiEvent::HlGroupSet {
                name: "WarningMsg".to_string(),
                hl_id: WARNING_HL,
            },
        ],
    );
    let _ = update(
        model,
        Msg::EngineLiveness {
            wedge: Some(view_core::native::supervision::WedgeKind::ReadSide),
            observed_for: std::time::Duration::from_secs(4),
        },
    );
    notice(model, "linted");
}

fn wedge_banner_dump(tier: (&str, bool, bool, bool, bool)) -> String {
    let (_, sync, truecolor, kitty, unicode_boxes) = tier;
    let mut model = nvim_statusline_bar_scene();
    raise_wedge_banner(&mut model);
    model.caps = view_core::model::TermCaps::from_probe(sync, truecolor, kitty)
        .with_unicode_boxes(unicode_boxes);
    screen_dump(&tiled_frame(&model))
}

fn wedge_banner_tiles() -> Tiles {
    let mut tiles = tiled(true);
    raise_wedge_banner(&mut tiles.model);
    tiles
}

fn nvim_bar_dump(tier: (&str, bool, bool, bool, bool)) -> String {
    let (_, sync, truecolor, kitty, unicode_boxes) = tier;
    let mut model = nvim_statusline_bar_scene();
    model.caps = view_core::model::TermCaps::from_probe(sync, truecolor, kitty)
        .with_unicode_boxes(unicode_boxes);
    screen_dump(&tiled_frame(&model))
}

/// One scene's dump function, `TIERS`' own row in, a screen dump out.
type SceneDump = fn((&'static str, bool, bool, bool, bool)) -> String;

/// The tiled family's own scene registry: a stem beside the dump it
/// produces at a given tier. Both the golden test and
/// `every_tiled_scene_has_a_golden_at_every_tier` read this one table, the
/// same shape `CORNERS` closes in `native_overlay_goldens.rs`, so a scene
/// missing an entry here never runs and never passes the coverage check --
/// there is no second, hand-kept stem list either one could fall out of
/// step with.
const TILED_SCENES: &[(&str, SceneDump)] = &[
    ("vsplit-tiles", |tier| tiles_dump(tier, tiled(true))),
    ("vsplit-gapless", |tier| tiles_dump(tier, tiled(false))),
    ("vsplit-gapless-nested", |tier| {
        tiles_dump(tier, tiled_nested(false))
    }),
    ("vsplit-tiles-float", |tier| {
        tiles_dump(tier, tiled_float(true))
    }),
    ("vsplit-tiles-nested", |tier| {
        tiles_dump(tier, tiled_nested(true))
    }),
    ("vsplit-tiles-fitted", |tier| {
        tiles_dump(tier, tiled_fitted(true))
    }),
    ("tree-windowed", |tier| {
        tiles_dump(tier, tree_windowed_on_a_branch())
    }),
    ("agent-windowed", |tier| {
        tiles_dump(tier, agent_in_the_right_tile(true))
    }),
    ("notices-beside-agent-windowed", |tier| {
        tiles_dump(tier, notices_beside_the_agent())
    }),
    ("notices-beside-agent-tiled", |tier| {
        tiles_dump(tier, notices_beside_the_tiled_agent())
    }),
    ("notices-step-past-cursor", |tier| {
        tiles_dump(tier, notices_stepped_past_the_cursor())
    }),
    ("agent-overlay", |tier| {
        tiles_dump(tier, agent_overlay_beside_the_tiles(true))
    }),
    ("agent-overlay-gapless-nested", |tier| {
        tiles_dump(tier, agent_overlay_beside_the_nested_tiles(false))
    }),
    ("palette-windowed", |tier| {
        tiles_dump(tier, palette_in_the_bottom_band(true))
    }),
    ("palette-windowed-gapless", |tier| {
        tiles_dump(tier, palette_in_the_bottom_band(false))
    }),
    ("palette-windowed-floor", |tier| {
        tiles_dump(tier, palette_in_the_bottom_band_at_the_floor(true))
    }),
    ("palette-windowed-top", |tier| {
        tiles_dump(tier, palette_in_the_top_band(true))
    }),
    ("notifications-windowed", |tier| {
        tiles_dump(tier, notifications_in_the_left_tile(true))
    }),
    ("help-tile", |tier| tiles_dump(tier, help_tile())),
    ("quickfix-tile", |tier| tiles_dump(tier, quickfix_tile())),
    ("sidebar-tile", |tier| tiles_dump(tier, sidebar_tile())),
    ("pill-tabs", |tier| tiles_dump(tier, pill_tabs_scene())),
    ("pill-buffers", |tier| {
        tiles_dump(tier, pill_buffers_scene())
    }),
    ("nvim-statusline-bar", nvim_bar_dump),
    ("launch-notice-once", |tier| {
        tiles_dump(tier, launch_notice_once())
    }),
    ("wedge-banner", wedge_banner_dump),
    ("wedge-banner-tiles", |tier| {
        tiles_dump(tier, wedge_banner_tiles())
    }),
];

/// The committed picture of every tiled-family scene, one per tier, driven
/// from [`TILED_SCENES`].
#[test]
fn tiled_scene_goldens() {
    let goldens = Goldens::default();
    for (stem, dump) in TILED_SCENES {
        for tier in TIERS {
            goldens.check(&format!("{}-{stem}", tier.0), &dump(tier));
        }
    }
}

#[test]
fn every_tiled_scene_has_a_golden_at_every_tier() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("goldens");
    for (stem, _) in TILED_SCENES {
        for tier in TIERS {
            let path = dir.join(format!("{}-{stem}.txt", tier.0));
            assert!(
                path.exists(),
                "{stem} has no {} golden at {}",
                tier.0,
                path.display()
            );
        }
    }
}

/// A window's new slot, its grid's size and the letter its grid is filled
/// with.
type MidResizeTile = ((u16, u16, u16, u16), (u16, u16), char);

/// What the fixture writes over the whole global grid before a resize: the
/// old layout's separator, status and command-line rows stand in for it,
/// and none of them may show once the resize is half applied.
const STALE: &str = "@";

/// A two-window fixture on a terminal of a size: [`tiled_at`] or
/// [`stacked_at`].
type Layout = fn(bool, (u16, u16), u16) -> Tiles;

/// `layout`'s windows on a terminal of `size`, first to last, as `(grid,
/// slot)`. `reversed` gives the first window the higher grid id, which is
/// how nvim numbers the window its own `:vsplit` or `:split` opens, and
/// which paints it after its neighbour.
fn layout_slots(
    layout: Layout,
    gaps: bool,
    size: (u16, u16),
    reversed: bool,
) -> Vec<(u64, (u16, u16, u16, u16))> {
    let slots = layout(gaps, size, 0).slots;
    let count = slots.len() as u64;
    slots
        .into_iter()
        .enumerate()
        .map(|(index, slot)| {
            let index = index as u64;
            let grid = if reversed { count - 1 - index } else { index };
            (LEFT + grid, slot)
        })
        .collect()
}

/// Places every window of `layout` again for a terminal of `to`, and
/// resizes the global grid to it, leaving the window grids at whatever size
/// they had: the half of a resize nvim sends before a config's
/// `VimResized` handlers run and the redraw that resizes the window grids.
fn place_at(model: &mut Model, layout: Layout, gaps: bool, to: (u16, u16), reversed: bool) {
    let (grid_width, grid_height) = outer_grid_at(gaps, to, 0);
    model.term_width = to.0;
    model.term_height = to.1;
    let mut placed = vec![UiEvent::GridResize {
        grid: 1,
        width: u64::from(grid_width),
        height: u64::from(grid_height),
    }];
    for (grid, (row, col, width, height)) in layout_slots(layout, gaps, to, reversed) {
        placed.push(UiEvent::WinPos {
            grid,
            win: WinHandle(1000 + grid - LEFT),
            startrow: u64::from(row),
            startcol: u64::from(col),
            width: u64::from(width),
            height: u64::from(height),
        });
    }
    placed.push(UiEvent::Flush);
    drive(model, placed);
}

/// `layout` laid out and drawn for a terminal of `from`, each window's
/// grid filled edge to edge with its own letter and the global grid with
/// [`STALE`], then placed again by nvim for a terminal of `to` with the
/// grids still at their `from` sizes (see [`place_at`]).
///
/// Answers the model, each window's new slot, its grid's size and letter.
fn mid_resize(
    layout: Layout,
    gaps: bool,
    (from, to): ((u16, u16), (u16, u16)),
    reversed: bool,
) -> (Model, Vec<MidResizeTile>) {
    // no title or status segment the fixture writes carries either
    let letters = ['#', '%'];
    // in grid order, which is the order the fixture numbers grids in
    let mut from_slots = layout_slots(layout, gaps, from, reversed);
    from_slots.sort_unstable();
    let from_slots: Vec<_> = from_slots.into_iter().map(|(_, slot)| slot).collect();
    let mut model = tiled_model_at(gaps, from, 0, &from_slots);
    let (grid_width, grid_height) = outer_grid_at(gaps, from, 0);
    let stale = STALE.repeat(usize::from(grid_width));
    let mut fill: Vec<UiEvent> = (0..grid_height)
        .map(|row| line(1, u64::from(row), &stale, 0))
        .collect();
    let mut tiles = Vec::new();
    let slots = layout_slots(layout, gaps, to, reversed);
    for (letter, (grid, slot)) in letters.into_iter().zip(slots) {
        let size = model
            .engine
            .grids()
            .grid(GridId(grid))
            .map(view_core::grid::Grid::size)
            .expect("the window grid is sized");
        let text = letter.to_string().repeat(usize::from(size.0));
        fill.extend((0..size.1).map(|row| line(grid, u64::from(row), &text, 0)));
        tiles.push((slot, size, letter));
    }
    fill.push(UiEvent::Flush);
    drive(&mut model, fill);
    place_at(&mut model, layout, gaps, to, reversed);
    (model, tiles)
}

/// Every tile's text stays inside its frame, and its frame stands on the
/// edge of its text, while a resize is half applied: grown, where the slot
/// outgrows the grid, and shrunk, where the grid overhangs the slot. With
/// the first window painted last, as nvim numbers the one its own split
/// opens, a shrunk first grid's letters would otherwise land in the tile
/// beside or under it. Nothing the global grid kept from the old layout
/// shows anywhere. Side by side and stacked, gapped and gapless alike,
/// since nvim sends every layout and look the same two halves.
#[test]
fn a_tile_frame_follows_its_grid_through_a_half_applied_resize() {
    let (small, large) = ((60, 18), (TILED_WIDTH, TILED_HEIGHT));
    let layouts: [(&str, Layout); 2] = [("vsplit", tiled_at), ("split", stacked_at)];
    for ((name, layout), gaps, reversed) in layouts
        .into_iter()
        .flat_map(|layout| [true, false].map(|gaps| (layout, gaps)))
        .flat_map(|(layout, gaps)| [false, true].map(|reversed| (layout, gaps, reversed)))
    {
        for (from, to) in [(small, large), (large, small)] {
            let (model, tiles) = mid_resize(layout, gaps, (from, to), reversed);
            let buf = tiled_frame(&model);
            let offset = model.look.grid_offset();
            let ring = u16::from(gaps);
            let case = format!("{name} gaps={gaps} reversed={reversed} {from:?} -> {to:?}");
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    assert_ne!(
                        buf[(x, y)].symbol(),
                        STALE,
                        "{case}: the old layout shows at ({x}, {y}):\n{}",
                        screen_dump(&buf)
                    );
                }
            }
            for ((row, col, width, height), (grid_width, grid_height), letter) in tiles {
                let filled_width = width.min(grid_width + 2 * ring);
                let filled_height = height.min(grid_height + 2 * ring);
                let (left, top) = (offset + col + ring, offset + row + ring);
                let (right, bottom) = (
                    offset + col + filled_width - ring,
                    offset + row + filled_height - ring,
                );
                for y in 0..buf.area.height {
                    for x in 0..buf.area.width {
                        let text = buf[(x, y)].symbol() == letter.to_string();
                        let inside = (left..right).contains(&x) && (top..bottom).contains(&y);
                        assert_eq!(
                            text,
                            inside,
                            "{case}: tile {letter} at ({x}, {y}) of text {left}..{right} \
                             x {top}..{bottom}:\n{}",
                            screen_dump(&buf)
                        );
                    }
                }
                // the columns either side of the text are the frame's own
                // under either look: the ring's sides gapped, the lattice
                // columns gapless
                // and the corner above-left of it is where the frame's top
                // edge meets its left one
                if let (Some(before), Some(above)) = (left.checked_sub(1), top.checked_sub(1)) {
                    assert!(
                        "╭├┬┼".contains(buf[(before, above)].symbol()),
                        "{case}: tile {letter}'s frame has no top-left corner at \
                         ({before}, {above}):\n{}",
                        screen_dump(&buf)
                    );
                }
                if let Some(before) = left.checked_sub(1) {
                    assert!(
                        "│├┤┼".contains(buf[(before, top)].symbol()),
                        "{case}: tile {letter}'s frame is not on its text's edge at \
                         column {before}:\n{}",
                        screen_dump(&buf)
                    );
                }
                if right < buf.area.width {
                    assert!(
                        "│├┤┼┬┴╮╯".contains(buf[(right, top)].symbol()),
                        "{case}: tile {letter}'s frame is not on its text's edge at \
                         column {right}:\n{}",
                        screen_dump(&buf)
                    );
                }
            }
        }
    }
}

/// A gapless resize by one cell leaves one grid a cell short of its slot,
/// and the frame's edge beside that grid then runs next to a parallel one:
/// the neighbour's edge between two tiles, the ring's on the outside. The
/// two stay two plain lines. Every cell of a tile's side columns between
/// its corners is a vertical line, and no cell of its top or bottom run
/// between its corners is a tee. Below a tile's bottom corner a side column
/// carries a line only where another tile's frame stands.
#[test]
fn a_gapless_frame_one_cell_short_of_its_slot_stays_a_plain_line() {
    type Leg = (
        &'static str,
        Layout,
        (u16, u16),
        (u16, u16),
        usize,
        Option<usize>,
    );
    // `short` is the tile whose grid the grow leaves one cell short, and
    // `settled` the one whose grid is then resized to its new slot.
    // `vsplit interior` and `split interior` hold the edge the short tile
    // shares with its neighbour, `vsplit outer` the ring's right column.
    // `split outer` has no parallel run under its short bottom tile, since
    // the gapless ring has no bottom run, and holds that tile's own frame.
    // `vsplit bottom` resizes one of the two bottom-row grids, so the ring
    // column beside the short tile ends at that tile's corner.
    let legs: [Leg; 5] = [
        ("vsplit interior", tiled_at, (60, 18), (1, 0), 0, None),
        ("vsplit outer", tiled_at, (61, 18), (1, 0), 1, None),
        ("split interior", stacked_at, (60, 19), (0, 1), 0, None),
        ("split outer", stacked_at, (60, 18), (0, 1), 1, None),
        ("vsplit bottom", tiled_at, (60, 18), (0, 1), 1, Some(0)),
    ];
    for (name, layout, from, (dw, dh), short, settled) in legs {
        for reversed in [false, true] {
            let to = (from.0 + dw, from.1 + dh);
            let (mut model, mut tiles) = mid_resize(layout, false, (from, to), reversed);
            if let Some(index) = settled {
                let (grid, (_, _, width, height)) =
                    layout_slots(layout, false, to, reversed)[index];
                // a gapless grid fills its slot
                drive(
                    &mut model,
                    vec![
                        UiEvent::GridResize {
                            grid,
                            width: u64::from(width),
                            height: u64::from(height),
                        },
                        UiEvent::Flush,
                    ],
                );
                tiles[index].1 = (width, height);
            }
            let buf = tiled_frame(&model);
            let offset = model.look.grid_offset();
            let case = format!("{name} reversed={reversed} {from:?} -> {to:?}");
            let shorts: Vec<usize> = tiles
                .iter()
                .enumerate()
                .filter(|(_, ((_, _, w, h), (gw, gh), _))| w > gw || h > gh)
                .map(|(index, _)| index)
                .collect();
            assert_eq!(shorts, vec![short], "{case}: the leg's premise");
            let boxes: Vec<_> = tiles
                .iter()
                .map(
                    |&((row, col, width, height), (grid_width, grid_height), letter)| {
                        let (left, top) = (offset + col, offset + row);
                        let right = left + width.min(grid_width);
                        let bottom = top + height.min(grid_height);
                        (letter, left, top, right, bottom)
                    },
                )
                .collect();
            let side_cells = |&(_, left, top, right, bottom): &(char, u16, u16, u16, u16)| {
                let sides = [left.checked_sub(1), Some(right)];
                sides
                    .into_iter()
                    .flatten()
                    .flat_map(move |x| (top.saturating_sub(1)..=bottom).map(move |y| (x, y)))
            };
            let framed: std::collections::BTreeSet<(u16, u16)> =
                boxes.iter().flat_map(side_cells).collect();
            // where a neighbour's run ends on this tile's side, a tee there
            // is a real junction
            let corners: std::collections::BTreeSet<(u16, u16)> = boxes
                .iter()
                .flat_map(side_cells)
                .filter(|&(x, y)| {
                    boxes.iter().any(|&(_, left, top, right, bottom)| {
                        (x + 1 == left || x == right)
                            && (Some(y) == top.checked_sub(1) || y == bottom)
                    })
                })
                .collect();
            for (letter, left, top, right, bottom) in boxes.iter().copied() {
                let sides = [left.checked_sub(1), Some(right)];
                for x in sides.into_iter().flatten().filter(|&x| x < buf.area.width) {
                    for y in (top..bottom).filter(|&y| !corners.contains(&(x, y))) {
                        assert_eq!(
                            buf[(x, y)].symbol(),
                            "│",
                            "{case}: tile {letter}'s side at ({x}, {y}):\n{}",
                            screen_dump(&buf)
                        );
                    }
                    for y in (bottom + 1..buf.area.height).filter(|&y| !framed.contains(&(x, y))) {
                        assert!(
                            !"│├┤┼".contains(buf[(x, y)].symbol()),
                            "{case}: tile {letter}'s side runs on below its corner at \
                             ({x}, {y}):\n{}",
                            screen_dump(&buf)
                        );
                    }
                }
                let runs = [top.checked_sub(1), Some(bottom)];
                for y in runs.into_iter().flatten().filter(|&y| y < buf.area.height) {
                    for x in left..right {
                        assert!(
                            !"┬┴┼├┤".contains(buf[(x, y)].symbol()),
                            "{case}: tile {letter}'s edge row at ({x}, {y}) is a tee:\n{}",
                            screen_dump(&buf)
                        );
                    }
                }
            }
        }
    }
}

/// A gapless left tile beside a stacked pair keeps its tees where a line
/// really meets another while one grid is a cell short of its slot. With
/// the left grid a column short its edge is a plain line beside the
/// separator, which keeps the `├` under the upper right tile, and the two
/// columns meet the ring's top row as `┬┬` and the bottom row as `┴┴`. With
/// the upper right grid a row short its bottom run and the lower tile's top
/// run are stacked `├` over `├` on the separator and `┤` over `┤` on the
/// ring's right column, with no tee between them.
#[test]
fn a_gapless_junction_stays_on_its_lines_through_a_half_applied_resize() {
    for (name, index, (dw, dh)) in [("left narrow", 0, (1, 0)), ("upper short", 1, (0, 1))] {
        let nested = tiled_nested(false);
        let mut model = nested.model;
        let offset = model.look.grid_offset();
        let (_, _, width, height) = nested.slots[index];
        drive(
            &mut model,
            vec![
                UiEvent::GridResize {
                    grid: LEFT + index as u64,
                    width: u64::from(width - dw),
                    height: u64::from(height - dh),
                },
                UiEvent::Flush,
            ],
        );
        let buf = tiled_frame(&model);
        let at = |x: u16, y: u16| buf[(x, y)].symbol().to_string();
        let dump = screen_dump(&buf);
        let (upper_row, sep, _, upper_height) = nested.slots[1];
        let sep = offset + sep - 1;
        let under = offset + upper_row + upper_height;
        let (ring_top, ring_right, foot) = (offset - 1, buf.area.width - 1, buf.area.height - 1);
        if index == 0 {
            let edge = sep - 1;
            for y in ring_top + 1..foot {
                let want = if y == under { "├" } else { "│" };
                assert_eq!(
                    at(sep, y),
                    want,
                    "{name}: separator at ({sep}, {y}):\n{dump}"
                );
                assert_eq!(
                    at(edge, y),
                    "│",
                    "{name}: left edge at ({edge}, {y}):\n{dump}"
                );
            }
            let pair = |y: u16| format!("{}{}", at(edge, y), at(sep, y));
            assert_eq!(pair(ring_top), "┬┬", "{name}: ring top:\n{dump}");
            assert_eq!(pair(foot), "┴┴", "{name}: bottom row:\n{dump}");
        } else {
            for (x, glyph) in [(sep, "├"), (ring_right, "┤")] {
                for y in [under - 1, under] {
                    assert_eq!(at(x, y), glyph, "{name}: junction at ({x}, {y}):\n{dump}");
                }
            }
            for y in [under - 1, under] {
                for x in sep + 1..ring_right {
                    assert!(
                        !"┬┴┼├┤".contains(at(x, y).as_str()),
                        "{name}: a run at ({x}, {y}) is a tee:\n{dump}"
                    );
                }
            }
        }
    }
}

/// The agent panel opening over the tile the caret stood in, on a terminal
/// that draws each write as it lands and on one that holds the frame for
/// its sync bracket: at no point partway through the frame does the
/// terminal show a caret inside the panel, or anywhere else, but on the
/// composer the frame ends on.
///
/// Disconfirm: dropping the hide `queue_frame` writes ahead of the cells
/// fails this at the first cell the panel paints.
#[test]
fn the_agent_panel_opening_over_the_caret_shows_no_caret_until_its_own() {
    for (gaps, sync) in [(true, false), (false, false), (true, true), (false, true)] {
        let size = (TILED_WIDTH, TILED_HEIGHT);
        let mut before = tiled_at(gaps, size, 0).model;
        let (_, col, _, height) = tiled_at(gaps, size, 0).slots[1];
        drive(
            &mut before,
            vec![
                UiEvent::GridCursorGoto {
                    grid: LEFT + 1,
                    row: u64::from(height / 2),
                    col: 0,
                },
                UiEvent::Flush,
            ],
        );
        let mut after = agent_in_the_right_tile_at(gaps, size).model;
        drive(
            &mut after,
            vec![
                UiEvent::GridCursorGoto {
                    grid: LEFT + 1,
                    row: 0,
                    col: 0,
                },
                UiEvent::Flush,
            ],
        );
        before.caps.sync = sync;
        after.caps.sync = sync;
        let standing = view_surface::render(&before)
            .cursor
            .expect("the editor has a caret before the panel opens");
        assert!(
            standing.col >= col,
            "gaps={gaps}: the caret stands in the tile the panel takes"
        );

        let (shown, frame) = crate::terminal::tests::whole_frames(&before, &after);
        crate::terminal::tests::assert_the_caret_waits_for_its_frame(
            &shown,
            &frame,
            size,
            &format!("gaps={gaps} sync={sync}: the agent panel opening"),
        );
    }
}

/// A tile shrinking by rows and by columns while the terminal keeps its
/// size: the frame that draws the tile's new border leaves every cell of
/// its old rect showing what the layout now puts there, painted from the
/// damage the change itself reported. Every row of the tile carries text,
/// so a vacated cell left unpainted still shows it.
///
/// Disconfirm: `draw_resynced` skipping every blank cell it is handed fails
/// this at the first vacated cell of the old top border.
#[test]
fn a_tile_that_shrinks_blanks_the_cells_it_left_in_the_frame_that_draws_it() {
    let goldens = Goldens::default();
    const FILL: char = '%';
    for gaps in [true, false] {
        let look = if gaps { "gapped" } else { "gapless" };
        let tiles = tiled(gaps);
        let mut model = tiles.model;
        let grid = LEFT + 1;
        let (row, col, width, height) = tiles.slots[1];
        let fill = |model: &mut Model, (width, height): (u16, u16)| {
            let (inner_width, inner_height) = match model.look.inner_request((width, height), 0) {
                (0, 0) => (width, height),
                inner => inner,
            };
            let text = FILL.to_string().repeat(usize::from(inner_width));
            let mut events = vec![
                UiEvent::WinPos {
                    grid,
                    win: WinHandle(1001),
                    startrow: u64::from(row),
                    startcol: u64::from(col),
                    width: u64::from(width),
                    height: u64::from(height),
                },
                UiEvent::GridResize {
                    grid,
                    width: u64::from(inner_width),
                    height: u64::from(inner_height),
                },
            ];
            events.extend((0..inner_height).map(|r| line(grid, u64::from(r), &text, 0)));
            events.push(UiEvent::Flush);
            drive(model, events);
        };
        fill(&mut model, (width, height));
        // the gapless lattice ties every sibling in a row to one shared
        // height, so a shrink only view's own damage repaints has to keep
        // it: a mismatched height draws the divider into rows no window
        // covers, a shape nvim's own tiled layout never leaves standing.
        let shrunk = if gaps {
            (width - 7, height - 5)
        } else {
            (width - 7, height)
        };
        let (shown, frame) =
            crate::terminal::tests::frames_with_their_damage(&mut model, |model| {
                fill(model, shrunk);
            });

        let (cols, rows) = (model.term_width, model.term_height);
        let mut term = vt100::Parser::new(rows, cols, 0);
        term.process(&shown);
        term.process(&frame);
        let screen = term.screen();
        let want = tiled_frame(&model);
        let mut dump = Vec::new();
        for y in 0..rows {
            let mut text = String::new();
            for x in 0..cols {
                let seen = screen
                    .cell(y, x)
                    .map(|cell| cell.contents().to_owned())
                    .filter(|glyph| !glyph.is_empty())
                    .unwrap_or_else(|| " ".to_owned());
                let owed = want[(x, y)].symbol();
                assert_eq!(
                    seen, owed,
                    "{look}: ({x}, {y}) shows {seen:?} after the shrink, where the \
                     layout now puts {owed:?}"
                );
                text.push_str(&seen);
            }
            dump.push(text.trim_end().to_owned());
        }
        let golden = if gaps {
            "tile-shrunk"
        } else {
            "tile-shrunk-gapless"
        };
        goldens.check(golden, dump.join("\n").trim_end_matches('\n'));
    }
}

/// The agent panel's caret stands right after the prompt mark of the
/// composer the panel is painted with: settled, while a grow is half
/// applied, and on a terminal shrunk under a slot nvim has yet to move,
/// where the panel is painted cut at the terminal's edge. A click on the
/// part of the grown slot the panel does not cover reaches no grid.
#[test]
fn the_agent_caret_sits_on_the_composer_the_panel_paints() {
    for gaps in [true, false] {
        for (grown, shrunk) in [(false, false), (true, false), (false, true)] {
            let case = format!("gaps={gaps} grown={grown} shrunk={shrunk}");
            let from = if shrunk {
                (TILED_WIDTH, TILED_HEIGHT)
            } else {
                (60, 18)
            };
            let mut model = agent_in_the_right_tile_at(gaps, from).model;
            drive(
                &mut model,
                vec![
                    UiEvent::GridCursorGoto {
                        grid: LEFT + 1,
                        row: 0,
                        col: 0,
                    },
                    UiEvent::Flush,
                ],
            );
            if grown {
                let to = (TILED_WIDTH, TILED_HEIGHT);
                place_at(&mut model, tiled_at, gaps, to, false);
                let (row, col, width, height) = tiled(gaps).slots[1];
                let far = (col + width - 1, row + height - 1);
                assert_eq!(
                    model.engine.grids().hit_test(far.0, far.1),
                    None,
                    "{case}: a click on the bare part of the grown slot"
                );
            }
            if shrunk {
                (model.term_width, model.term_height) = (60, 18);
            }
            let buf = tiled_frame(&model);
            let cursor = view_surface::render(&model)
                .cursor
                .unwrap_or_else(|| panic!("{case}: the focused panel has a caret"));
            let (row, col) = (cursor.row, cursor.col);
            assert!(
                row < buf.area.height && col < buf.area.width,
                "{case}: the caret at ({col}, {row}) is off the terminal:\n{}",
                screen_dump(&buf)
            );
            let mark = col.checked_sub(2).map(|x| buf[(x, row)].symbol());
            assert_eq!(
                mark,
                Some(">"),
                "{case}: the caret at ({col}, {row}) is not after the composer's \
                 prompt mark:\n{}",
                screen_dump(&buf)
            );
        }
    }
}

/// A media tile in the left slot of a two-tile layout `width` cells wide,
/// its window placed, playing a file whose title is `title`, or one that
/// has said nothing yet when `title` is `None`. Answers the model and the
/// tile's pane.
fn media_tile_in_the_left_slot(width: u16, title: Option<&str>) -> (Model, ratatui::layout::Rect) {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
    use view_core::native::media_view::MediaStatus;
    use view_core::native::open::MediaMode;

    let tiles = tiled_at(true, (width, TILED_HEIGHT), 0);
    let (row, col, slot_width, height) = tiles.slots[0];
    let mut model = tiles.model;
    model.open.media = true;
    model.open.media_mode = MediaMode::Pane;
    model.media_pane_available = true;
    model.surfaces.set_layout(
        NativeSurface::Media,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 50),
    );
    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["talk.flac".into(), "second.flac".into()],
        },
    );
    let (window, run) = effects
        .iter()
        .fold((None, None), |(window, run), effect| match effect {
            view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                generation,
                ..
            }) => (Some(*generation), run),
            view_core::msg::Effect::Media(view_core::msg::MediaCall::Start {
                generation, ..
            }) => (window, Some(*generation)),
            _ => (window, run),
        });
    let window = window.expect("a windowed tile asks for its window");
    let run = run.expect("the tile starts a run");
    if let Some(title) = title {
        let mut status = MediaStatus::default();
        status.title = title.to_string();
        status.position_ms = 83_000;
        status.duration_ms = Some(296_000);
        status.volume = 80;
        status.count = 2;
        let _ = update(
            &mut model,
            Msg::MediaStatus {
                generation: run,
                status,
            },
        );
    }
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation: window,
            surface: NativeSurface::Media,
            win: WinHandle(1000),
        },
    );
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1000),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(slot_width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let pane = shadow.native_panes.first().expect("the tile has a pane").0;
    (model, pane)
}

/// The media tile's frame under tiles: titled with the file, its bottom
/// edge carrying what the player last said, and the file name alone before
/// it has said anything. At every width the edge's text stays on the edge
/// row between its corners, a two-cell title included.
#[test]
fn a_media_tile_frame_under_tiles() {
    let (model, pane) = media_tile_in_the_left_slot(TILED_WIDTH, Some("A Talk"));
    let frame = tiled_frame(&model);
    let top = row_text(&frame, pane.y - 1);
    let bottom = row_text(&frame, pane.y + pane.height);
    assert!(top.contains("Media: talk.flac"), "{top}");
    assert!(
        bottom.contains("▶ 01:23 / 04:56 A Talk vol 80% 1/2"),
        "{bottom}"
    );

    let (model, pane) = media_tile_in_the_left_slot(TILED_WIDTH, None);
    let bottom = row_text(&tiled_frame(&model), pane.y + pane.height);
    assert!(bottom.contains(" talk.flac "), "{bottom}");
    assert!(!bottom.contains('▶'), "{bottom}");

    for width in [80_u16, 50, 36, 28, 22] {
        for title in ["A Talk", "日本語のタイトルの長い名前"] {
            let (model, pane) = media_tile_in_the_left_slot(width, Some(title));
            let frame = tiled_frame(&model);
            let edge = pane.y + pane.height;
            let cells = row_cells(&frame, edge);
            let (left, right) = (usize::from(pane.x - 1), usize::from(pane.x + pane.width));
            let text: String = cells[left..=right].concat();
            assert!(
                cells[left].chars().all(|c| "╰└├┴┼".contains(c))
                    && cells[right].chars().all(|c| "╯┘┤┴┼".contains(c)),
                "{width} {title}: the edge's corners were written over: {text:?}"
            );
            assert!(
                text.contains('▶'),
                "{width} {title}: the play mark is gone: {text:?}"
            );
            let outside: String = cells[right + 1..].concat();
            assert!(
                !outside.contains('▶') && !outside.contains("vol"),
                "{width} {title}: the status ran past the tile: {outside:?}"
            );
        }
    }
}

/// A new status from the player changes the windowed media tile's bottom
/// edge and nothing in its pane or nvim's grid, so the edge row is damage
/// of its own: the position, the pause mark and the volume each repaint it,
/// and the front buffer matches a from-scratch frame after each.
#[test]
fn a_windowed_media_tiles_new_status_repaints_its_edge() {
    use view_core::model::OverlayKind;
    use view_core::native::media_view::MediaStatus;

    let (mut model, pane) = media_tile_in_the_left_slot(TILED_WIDTH, Some("A Talk"));
    let generation = model
        .overlays()
        .iter()
        .find_map(|overlay| match &overlay.kind {
            OverlayKind::Media(state) => Some(state.generation()),
            _ => None,
        })
        .expect("the tile is open");
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let _ = model.take_paint_damage();
    shadow.compose(&model, &surface, &Damage::full());
    shadow.commit();
    let edge = pane.y + pane.height;
    let mut status = MediaStatus::default();
    status.title = "A Talk".to_owned();
    status.duration_ms = Some(296_000);
    status.volume = 80;
    status.count = 2;
    for step in 0..3 {
        match step {
            0 => status.position_ms = 84_000,
            1 => status.paused = true,
            _ => status.volume = 78,
        }
        let _ = update(
            &mut model,
            Msg::MediaStatus {
                generation,
                status: status.clone(),
            },
        );
        let surface = view_surface::render(&model);
        let mut rows = shadow.overlay_damage(&surface);
        shadow.native_pane_damage(&model, &surface, area, &mut rows);
        assert!(
            rows.contains(&edge),
            "step {step}: the edge was not damaged: {rows:?}"
        );
        let offset = view_surface::grid_origin(&model).0;
        let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
        shadow.compose(&model, &surface, &damage);
        shadow.commit();
        assert_eq!(shadow.front(), &tiled_frame(&model), "step {step}");
    }
}

/// A video in a windowed media tile is drawn in its pane, in half blocks on
/// a terminal with no pictures, each cell carrying the frame's colours,
/// while the bottom edge still reads the player's status. A file with no
/// picture after it takes the frame off the pane.
#[test]
fn a_windowed_media_tile_draws_its_frame_in_half_blocks() {
    use std::sync::Arc;
    use view_core::model::{DecodedImage, LiveFrame, OverlayKind};
    use view_core::native::media_view::MediaStatus;

    let (mut model, pane) = media_tile_in_the_left_slot(TILED_WIDTH, Some("A Talk"));
    assert!(!model.caps.kitty_graphics);
    let generation = model
        .overlays()
        .iter()
        .find_map(|overlay| match &overlay.kind {
            OverlayKind::Media(state) => Some(state.generation()),
            _ => None,
        })
        .expect("the tile is open");
    let mut status = MediaStatus::default();
    status.title = "A Talk".to_owned();
    status.volume = 80;
    status.video = true;
    let _ = update(&mut model, Msg::MediaStatus { generation, status });
    let red_over_blue: Vec<u8> = [[255_u8, 0, 0, 255], [0, 0, 255, 255]]
        .iter()
        .flat_map(|px| px.repeat(4))
        .collect();
    let image = DecodedImage {
        id: 41,
        width: 4,
        height: 2,
        rgba: Arc::new(red_over_blue),
    };
    let _ = update(
        &mut model,
        Msg::MediaFrame {
            generation,
            frame: LiveFrame::new(41, 1, Arc::new(image)),
        },
    );
    let frame = tiled_frame(&model);
    let blocks: Vec<_> = (pane.y..pane.y + pane.height)
        .flat_map(|row| (pane.x..pane.x + pane.width).map(move |col| (col, row)))
        .filter(|&at| frame[at].symbol() == "▀")
        .map(|at| (frame[at].fg, frame[at].bg))
        .collect();
    let (red, blue) = (
        ratatui::style::Color::Rgb(255, 0, 0),
        ratatui::style::Color::Rgb(0, 0, 255),
    );
    assert_eq!(blocks.first(), Some(&(red, red)), "the top is not red");
    assert_eq!(blocks.last(), Some(&(blue, blue)), "the bottom is not blue");
    assert!(
        blocks
            .iter()
            .all(|&(fg, bg)| [red, blue].contains(&fg) && [red, blue].contains(&bg)),
        "a cell carries a colour the frame does not"
    );
    let bottom = row_text(&frame, pane.y + pane.height);
    assert!(bottom.contains("A Talk vol 80%"), "{bottom}");

    let _ = update(
        &mut model,
        Msg::MediaStatus {
            generation,
            status: MediaStatus::default(),
        },
    );
    let frame = tiled_frame(&model);
    let left = (pane.y..pane.y + pane.height)
        .flat_map(|row| (pane.x..pane.x + pane.width).map(move |col| (col, row)))
        .any(|at| frame[at].symbol() == "▀");
    assert!(!left, "the last frame stayed on a file with no picture");
}

/// A model with the browser tile open in a window of its own in the left
/// slot, and that tile's pane.
fn browser_tile_in_the_left_slot() -> (Model, ratatui::layout::Rect) {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};

    let tiles = tiled_at(true, (TILED_WIDTH, TILED_HEIGHT), 0);
    let (row, col, slot_width, height) = tiles.slots[0];
    let mut model = tiles.model;
    model.surfaces.set_layout(
        NativeSurface::Browser,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 50),
    );
    let effects = update(
        &mut model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "browser".to_owned(),
            verb: "open docs.rs".to_owned(),
        },
    );
    let window = effects
        .iter()
        .find_map(|effect| match effect {
            view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                generation,
                ..
            }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed tile asks for its window");
    let _ = update(
        &mut model,
        Msg::NativeWindowOpened {
            generation: window,
            surface: NativeSurface::Browser,
            win: WinHandle(1000),
        },
    );
    drive(
        &mut model,
        vec![
            UiEvent::WinPos {
                grid: LEFT,
                win: WinHandle(1000),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(slot_width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ],
    );
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let pane = shadow.native_panes.first().expect("the tile has a pane").0;
    (model, pane)
}

/// An address typed on the bottom edge of a browser tile in a window of its
/// own changes that edge and nothing in its pane or nvim's grid, so the
/// edge row is damage of its own: entering address mode and each letter
/// typed repaint it, and the front buffer matches a from-scratch frame
/// after each.
#[test]
fn a_windowed_browsers_typed_address_repaints_its_edge() {
    use view_core::model::OverlayKind;
    use view_core::native::browser_view::BrowseMode;

    let (mut model, pane) = browser_tile_in_the_left_slot();
    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let _ = model.take_paint_damage();
    shadow.compose(&model, &surface, &Damage::full());
    shadow.commit();
    let edge = pane.y + pane.height;
    for step in 0..3 {
        let state = model
            .overlays_mut()
            .iter_mut()
            .find_map(|overlay| match &mut overlay.kind {
                OverlayKind::Browser(state) => Some(state),
                _ => None,
            })
            .expect("the tile is open");
        match step {
            0 => {
                let _ = state.set_mode(BrowseMode::Address);
            }
            1 => {
                let _ = state.edit_address("r");
            }
            _ => {
                let _ = state.edit_address("s");
            }
        }
        let surface = view_surface::render(&model);
        let mut rows = shadow.overlay_damage(&surface);
        shadow.native_pane_damage(&model, &surface, area, &mut rows);
        assert!(
            rows.contains(&edge),
            "step {step}: the edge was not damaged: {rows:?}"
        );
        let offset = view_surface::grid_origin(&model).0;
        let damage = Damage::from_frame(&model.take_paint_damage(), offset, &rows, false);
        shadow.compose(&model, &surface, &damage);
        shadow.commit();
        assert_eq!(shadow.front(), &tiled_frame(&model), "step {step}");
    }
    assert!(
        row_text(shadow.front(), edge).contains("rs"),
        "{}",
        row_text(shadow.front(), edge)
    );
}

/// Labels over the page of a browser tile in a window of its own stand at
/// their cells from the pane's top left, and their coming repaints the
/// pane's rows while the picture under them is unchanged.
#[test]
fn hint_labels_stand_over_a_windowed_page_and_repaint_its_rows() {
    use std::sync::Arc;
    use view_core::model::{DecodedImage, LiveFrame, OverlayKind};
    use view_core::native::browser_view::PageRect;

    let (mut model, _) = browser_tile_in_the_left_slot();
    fn state(model: &mut Model) -> &mut view_core::native::browser_view::BrowserState {
        model
            .overlays_mut()
            .iter_mut()
            .find_map(|overlay| match &mut overlay.kind {
                OverlayKind::Browser(state) => Some(state),
                _ => None,
            })
            .expect("the tile is open")
    }
    let generation = state(&mut model).generation();
    let image = DecodedImage {
        id: 5,
        width: 8,
        height: 8,
        rgba: Arc::new(vec![90; 8 * 8 * 4]),
    };
    let frame = LiveFrame::new(5, 1, Arc::new(image));
    let _ = update(&mut model, Msg::BrowserFrame { generation, frame });

    let area = ratatui::layout::Rect::new(0, 0, model.term_width, model.term_height);
    let mut shadow = Shadow::new();
    assert!(shadow.resize(area));
    let surface = view_surface::render(&model);
    let _ = shadow.overlay_damage(&surface);
    shadow.native_pane_damage(&model, &surface, area, &mut Vec::new());
    let pane = shadow.native_panes.first().expect("the tile has a pane").0;

    let request = state(&mut model).begin_hints();
    assert!(state(&mut model).awaits_hints(generation, request));
    let target = view_core::native::browser_view::HintTarget::new(0, PageRect::new(0, 0, 2, 2));
    assert_eq!(state(&mut model).take_hints(vec![target]), 1);
    let surface = view_surface::render(&model);
    let mut rows = Vec::new();
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    assert!(rows.contains(&pane.y), "{rows:?}");
    let buf = tiled_frame(&model);
    assert_eq!(buf[(pane.x, pane.y)].symbol(), "a");

    state(&mut model).leave_hints();
    let surface = view_surface::render(&model);
    let mut rows = Vec::new();
    shadow.native_pane_damage(&model, &surface, area, &mut rows);
    assert!(
        rows.contains(&pane.y),
        "the labels' going repaints: {rows:?}"
    );
    assert_ne!(tiled_frame(&model)[(pane.x, pane.y)].symbol(), "a");
}
