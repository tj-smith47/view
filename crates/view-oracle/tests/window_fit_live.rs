//! Against real nvim: `window fit` sizes the focused tile to the longest
//! line it shows, and `[ui] fit_active` does the same on every window the
//! cursor enters.
//!
//! Every width is the window's layout slot, read back from nvim with
//! `nvim_win_get_width()` after the verb went through `update()` and the
//! effect loop, so the arithmetic under test is the chunk nvim ran. The slot
//! is what the fit sets; `winwidth()` reads the grid view asks for inside
//! it, which follows only once view has seen the slot move. The expected
//! width is derived here from the case's own inputs: the number column is
//! `numberwidth`'s default of 4 and the frame's inset is read off the
//! session's look.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use view_core::msg::Msg;
use view_oracle::{EngineSession, UI_EXT_OPTIONS_MULTIGRID};

/// Wide enough that the widest case, a 200-column line with the number
/// column and a frame, fits beside a squeezed neighbour.
const COLS: u16 = 250;
const ROWS: u16 = 30;
const QUIESCE_SILENCE: Duration = Duration::from_millis(200);
const QUIESCE_DEADLINE: Duration = Duration::from_secs(10);

/// nvim's own `winwidth` default, the floor a fitted text area never goes
/// under.
const WINWIDTH: usize = 20;

/// The columns `number` adds with `numberwidth` at its default.
const NUMBER_COLUMN: usize = 4;

fn settle(engine: &mut EngineSession, step: &str) {
    assert!(
        engine.quiesce(QUIESCE_SILENCE, QUIESCE_DEADLINE).unwrap(),
        "{step}: the session never settled"
    );
}

fn keys(engine: &mut EngineSession, notation: &str) {
    engine.arm_and_input(notation).unwrap();
    settle(engine, notation);
}

fn invoke(engine: &mut EngineSession, feature: &str, verb: &str) {
    engine
        .feed(Msg::FeatureInvoke {
            generation: None,
            feature: feature.to_string(),
            verb: verb.to_string(),
        })
        .unwrap();
}

/// Runs an ex command and waits for nvim to have run it. The command must
/// hold no single quote.
fn ex(engine: &mut EngineSession, cmd: &str) {
    engine.eval_str(&format!("execute('{cmd}')")).unwrap();
}

/// The current window's slot width.
fn slot(engine: &mut EngineSession) -> usize {
    let text = engine.eval_str("nvim_win_get_width(0)").unwrap();
    text.parse()
        .unwrap_or_else(|_| panic!("the slot width answered {text:?}"))
}

/// Every window's slot width, in window-number order, which is left to
/// right for side-by-side windows.
fn widths(engine: &mut EngineSession) -> Vec<usize> {
    let text = engine
        .eval_str("join(map(range(1, winnr('$')), 'nvim_win_get_width(win_getid(v:val))'), ',')")
        .unwrap();
    text.split(',').map(|w| w.parse().unwrap()).collect()
}

/// Replaces the current buffer's text with `lines`, each given as a run of
/// `x` of that many columns.
fn set_lines(engine: &mut EngineSession, lines: &[usize]) {
    let list: Vec<String> = lines.iter().map(|n| format!("repeat('x', {n})")).collect();
    engine.eval_str("deletebufline('%', 1, '$')").unwrap();
    engine
        .eval_str(&format!("setline(1, [{}])", list.join(", ")))
        .unwrap();
}

/// Two side-by-side windows under tiles, the cursor in the left one.
fn session(gaps: bool) -> EngineSession {
    let mut engine = EngineSession::spawn_with_ext(COLS, ROWS, UI_EXT_OPTIONS_MULTIGRID)
        .expect("EngineSession against real nvim");
    settle(&mut engine, "attach");
    keys(&mut engine, ":vsplit<CR>");
    engine.set_panes("tiles").unwrap();
    settle(&mut engine, "tiles");
    if !gaps {
        invoke(&mut engine, "ui", "gaps");
        settle(&mut engine, "gapless");
    }
    assert_eq!(engine.model().look.gaps, gaps);
    engine
}

fn inset(engine: &EngineSession) -> usize {
    usize::from(engine.model().look.inset().1)
}

/// The width a fit gives, from the case's own inputs.
fn expected_width(longest: usize, tw: usize, cc: &str, numbered: bool, inset: usize) -> usize {
    let mut target = (longest + 1).max(WINWIDTH);
    // a relative colorcolumn entry is counted from textwidth, which is 0
    // wherever this branch reads it, so it marks nothing
    let cap = if tw > 0 {
        Some(tw)
    } else {
        cc.split(',')
            .find(|entry| !entry.is_empty() && entry.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|entry| entry.parse().ok())
    };
    if let Some(cap) = cap {
        target = target.min(cap);
    }
    target + if numbered { NUMBER_COLUMN } else { 0 } + 2 * inset
}

/// The walk the arithmetic table names: every line length on both sides
/// of each cap, both textwidths, a colorcolumn that is absolute, relative,
/// a list led by a relative entry, or absent, with and without the number
/// column, gapped and gapless.
#[test]
fn fit_widens_to_the_longest_visible_line_within_its_cap() {
    for gaps in [true, false] {
        let mut engine = session(gaps);
        let inset = inset(&engine);
        assert_eq!(inset, usize::from(gaps), "the frame's columns a side");
        let mut checked = 0;
        for longest in [5, 40, 79, 81, 200] {
            for tw in [0, 72] {
                for cc in ["", "81", "+1", "+1,90"] {
                    for numbered in [false, true] {
                        ex(&mut engine, "wincmd =");
                        set_lines(&mut engine, &[3, longest]);
                        let nu = if numbered { "number" } else { "nonumber" };
                        ex(&mut engine, &format!("setlocal tw={tw} cc={cc} {nu}"));
                        invoke(&mut engine, "window", "fit");
                        let got = slot(&mut engine);
                        let want = expected_width(longest, tw, cc, numbered, inset);
                        assert_eq!(
                            got, want,
                            "longest {longest}, tw {tw}, cc {cc:?}, {nu}, gaps {gaps}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 80);

        // a line scrolled out of view is not measured, and one scrolled
        // into view is
        ex(&mut engine, "wincmd =");
        ex(&mut engine, "setlocal tw=0 cc= nonumber");
        let mut lines = vec![10; 99];
        lines.push(150);
        set_lines(&mut engine, &lines);
        ex(&mut engine, "normal! gg");
        invoke(&mut engine, "window", "fit");
        assert_eq!(
            slot(&mut engine),
            expected_width(10, 0, "", false, inset),
            "the 150-column line is below the window's last row"
        );
        ex(&mut engine, "normal! G");
        invoke(&mut engine, "window", "fit");
        assert_eq!(
            slot(&mut engine),
            expected_width(150, 0, "", false, inset),
            "the 150-column line is on screen now"
        );
    }
}

/// A fixed-width sidebar keeps its width when the tile beside it is
/// fitted, and a fit from inside the sidebar or a terminal moves nothing.
#[test]
fn fit_leaves_winfixwidth_sidebars_alone() {
    let mut engine = session(true);
    let inset = inset(&engine);
    keys(&mut engine, ":vsplit<CR>");
    keys(
        &mut engine,
        "<C-w>t:setlocal winfixwidth<CR>:vertical resize 30<CR><C-w>l",
    );
    set_lines(&mut engine, &[40]);
    ex(&mut engine, "setlocal nonumber tw=0 cc=");
    let before = widths(&mut engine);
    assert_eq!(before[0], 30, "the sidebar's own width: {before:?}");

    invoke(&mut engine, "window", "fit");
    let after = widths(&mut engine);
    assert_eq!(after[0], 30, "the sidebar moved: {before:?} -> {after:?}");
    assert_eq!(after[1], expected_width(40, 0, "", false, inset));
    assert_ne!(
        after[2], before[2],
        "the tile on the far side takes the rest"
    );

    // from inside the sidebar the fit has nothing it may size
    keys(&mut engine, "<C-w>t");
    invoke(&mut engine, "window", "fit");
    assert_eq!(
        widths(&mut engine),
        after,
        "a fit from the sidebar moved a tile"
    );

    // nor from a terminal, whose lines are the program's own
    keys(&mut engine, "<C-w>b:terminal true<CR>");
    assert_eq!(engine.eval_str("&buftype").unwrap(), "terminal");
    let terminal = widths(&mut engine);
    invoke(&mut engine, "window", "fit");
    assert_eq!(
        widths(&mut engine),
        terminal,
        "a fit from a terminal moved a tile"
    );
}

/// With `noequalalways` nvim takes the columns from the neighbour and the
/// tile past it stays put; with `equalalways` both share what is left.
#[test]
fn fit_under_noequalalways_moves_only_the_neighbour() {
    let mut engine = session(true);
    let inset = inset(&engine);
    keys(&mut engine, ":vsplit<CR>");
    set_lines(&mut engine, &[30]);
    ex(&mut engine, "setlocal nonumber tw=0 cc=");
    let fitted = expected_width(30, 0, "", false, inset);

    for equalalways in [false, true] {
        let option = if equalalways {
            "equalalways"
        } else {
            "noequalalways"
        };
        ex(&mut engine, &format!("set {option}"));
        ex(&mut engine, "wincmd =");
        keys(&mut engine, "<C-w>t");
        let before = widths(&mut engine);
        invoke(&mut engine, "window", "fit");
        let after = widths(&mut engine);
        assert_eq!(after[0], fitted, "{option}: {before:?} -> {after:?}");
        assert_ne!(
            after[1], before[1],
            "{option}: the neighbour gives the columns"
        );
        if equalalways {
            assert_ne!(after[2], before[2], "{option}: the far tile shares them");
            assert!(
                after[1].abs_diff(after[2]) <= 1,
                "{option}: the two others are not equal: {after:?}"
            );
        } else {
            assert_eq!(after[2], before[2], "{option}: the far tile moved");
        }
    }
}

/// `fit_active` fits the window the cursor enters, leaves a zoomed layout
/// zoomed when the cursor comes back from a float, and stops once it is
/// turned off.
#[test]
fn fit_active_fits_on_enter_and_skips_a_zoomed_layout() {
    let mut engine = session(true);
    let inset = inset(&engine);
    ex(&mut engine, "setglobal nonumber tw=0 cc=");
    set_lines(&mut engine, &[30]);
    keys(&mut engine, "<C-w>l:enew<CR>");
    set_lines(&mut engine, &[60]);
    ex(&mut engine, "wincmd =");
    keys(&mut engine, "<C-w>h");
    let even = widths(&mut engine);

    engine.set_fit_active(true).unwrap();
    keys(&mut engine, "<C-w>l");
    assert_eq!(
        slot(&mut engine),
        expected_width(60, 0, "", false, inset),
        "entering the right tile fits it: {even:?} -> {:?}",
        widths(&mut engine)
    );
    keys(&mut engine, "<C-w>h");
    let left = expected_width(30, 0, "", false, inset);
    assert_eq!(slot(&mut engine), left);

    // a float entered and closed over an unzoomed tile fits it again
    ex(&mut engine, "vertical resize 90");
    let float = ":lua vim.api.nvim_open_win(0, true, \
                 { relative = 'editor', row = 2, col = 2, width = 20, height = 3 })<CR>\
                 :close<CR>";
    keys(&mut engine, float);
    assert_eq!(
        slot(&mut engine),
        left,
        "coming back from the float refits an unzoomed tile"
    );

    // the same round trip over a zoomed tile leaves the zoom standing
    keys(&mut engine, "<C-w>_<C-w>|");
    let zoomed = widths(&mut engine);
    assert!(zoomed[1] <= 1, "the zoom squeezed the sibling: {zoomed:?}");
    keys(&mut engine, float);
    assert_eq!(widths(&mut engine), zoomed, "the float undid the zoom");

    engine.set_fit_active(false).unwrap();
    ex(&mut engine, "wincmd =");
    let off = widths(&mut engine);
    keys(&mut engine, "<C-w>l<C-w>h");
    assert_eq!(widths(&mut engine), off, "a fit ran with fit_active off");
}

/// A fit on a zoomed tile hands the squeezed columns back and keeps the
/// rows the zoom took, and the next zoom press zooms again. The tile has a
/// window stacked under it, so the zoom has rows to keep.
#[test]
fn a_fit_on_a_zoomed_tile_keeps_its_height_and_zooms_again() {
    let mut engine = session(true);
    let inset = inset(&engine);
    keys(&mut engine, ":split<CR>");
    ex(&mut engine, "setlocal nonumber tw=0 cc=");
    set_lines(&mut engine, &[30]);
    let size = |engine: &mut EngineSession, what: &str, winnr: u8| -> usize {
        let text = engine
            .eval_str(&format!("nvim_win_get_{what}(win_getid({winnr}))"))
            .unwrap();
        text.parse().unwrap()
    };

    keys(&mut engine, "<C-w>_<C-w>|");
    let height = size(&mut engine, "height", 1);
    assert!(
        size(&mut engine, "height", 2) <= 1 && size(&mut engine, "width", 3) <= 1,
        "the zoom squeezed both siblings"
    );

    invoke(&mut engine, "window", "fit");
    settle(&mut engine, "fit on the zoomed tile");
    assert_eq!(
        size(&mut engine, "width", 1),
        expected_width(30, 0, "", false, inset)
    );
    assert!(
        size(&mut engine, "width", 3) > 1,
        "the tile beside got no columns back"
    );
    assert_eq!(
        size(&mut engine, "height", 1),
        height,
        "the fit gave up the rows the zoom took"
    );

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom after the fit");
    assert!(
        size(&mut engine, "width", 3) <= 1,
        "the zoom press after the fit did not zoom"
    );
    assert_eq!(size(&mut engine, "height", 1), height);
}

/// A zoom is read over the tiles alone, the way `window zoom` reads it, so
/// view's own tree standing at its full width beside a zoomed tile leaves
/// the layout zoomed for `fit_active`.
#[test]
fn fit_active_reads_a_zoom_past_views_own_sidebar() {
    use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};

    let work = view_test_support::ScratchDir::new("window-fit-sidebar").unwrap();
    std::fs::write(work.path().join("notes.txt"), "notes\n").unwrap();
    let mut engine = EngineSession::spawn_with_ext(COLS, ROWS, UI_EXT_OPTIONS_MULTIGRID)
        .expect("EngineSession against real nvim");
    settle(&mut engine, "attach");
    keys(&mut engine, &format!(":cd {}<CR>", work.path().display()));
    engine.set_panes("tiles").unwrap();
    settle(&mut engine, "tiles");
    engine.set_surface(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
    );
    invoke(&mut engine, "tree", "toggle");
    settle(&mut engine, "tree");
    assert_eq!(engine.eval_str("&filetype").unwrap(), "view-tree");
    keys(&mut engine, "<C-w>l:vsplit<CR>");
    ex(&mut engine, "setglobal nonumber tw=0 cc=");
    set_lines(&mut engine, &[30]);

    engine.set_fit_active(true).unwrap();
    keys(&mut engine, "<C-w>_<C-w>|");
    ex(&mut engine, "call nvim_win_set_width(win_getid(1), 30)");
    let zoomed = widths(&mut engine);
    assert_eq!(zoomed[0], 30, "the tree stands at its width: {zoomed:?}");
    assert!(zoomed[2] <= 1, "the zoom squeezed the tile: {zoomed:?}");

    let float = ":lua vim.api.nvim_open_win(0, true, \
                 { relative = 'editor', row = 2, col = 2, width = 20, height = 3 })<CR>\
                 :close<CR>";
    keys(&mut engine, float);
    assert_eq!(
        widths(&mut engine),
        zoomed,
        "the tree beside the zoom read as an unzoomed layout"
    );
}

/// `[ui] fit_active` over a zoom the verb made beside a split holding a
/// side-by-side pair, where the window above the pair keeps more than
/// `winminwidth`: a float opened over the zoom and closed again moves the
/// cursor back into the zoomed window, which keeps the size the zoom gave
/// it.
#[test]
fn fit_active_leaves_a_nested_zoom_standing_past_a_float() {
    let mut engine = session(true);
    keys(
        &mut engine,
        "<C-w>l:split<CR><C-w>j:vsplit<CR>:1wincmd w<CR>",
    );
    ex(&mut engine, "setglobal nonumber tw=0 cc=");
    set_lines(&mut engine, &[30]);
    engine.set_fit_active(true).unwrap();
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");
    let zoomed = widths(&mut engine);
    assert!(
        zoomed[1] > 1,
        "the window above the pair is at the minimum: {zoomed:?}"
    );

    let float = ":lua vim.api.nvim_open_win(0, true, \
                 { relative = 'editor', row = 2, col = 2, width = 20, height = 3 })<CR>\
                 :close<CR>";
    keys(&mut engine, float);
    assert_eq!(
        widths(&mut engine),
        zoomed,
        "the zoomed window was fitted to its text"
    );
}

/// `a | b | c` under `[ui] fit_active`, with the verb's zoom of `b`: the
/// cursor looks into `c` and comes back. With `terminal`, `c` is a terminal,
/// which no fit touches, so `b` alone is read on the way back. Without it,
/// `c` holds a buffer under `equalalways`, where a fit of `c` would even
/// the whole tabpage out. The zoom stands through both moves, and the
/// second press puts every window back.
fn a_look_out_of_the_verbs_zoom_and_back_keeps_it(terminal: bool) {
    let mut engine = session(true);
    engine.register_bridge().unwrap();
    keys(&mut engine, ":vsplit<CR>");
    ex(&mut engine, "setglobal nonumber tw=0 cc=");
    if terminal {
        keys(&mut engine, ":3wincmd w<CR>:terminal true<CR>");
        assert_eq!(engine.eval_str("&buftype").unwrap(), "terminal");
    } else {
        keys(&mut engine, ":3wincmd w<CR>");
        set_lines(&mut engine, &[10]);
    }
    keys(&mut engine, ":2wincmd w<CR>");
    set_lines(&mut engine, &[30]);
    assert_eq!(engine.eval_str("&equalalways").unwrap(), "1");
    let before = widths(&mut engine);
    engine.set_fit_active(true).unwrap();
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");
    let zoomed = widths(&mut engine);
    assert!(
        zoomed[0] <= 1 && zoomed[2] <= 1,
        "the zoom squeezed neither side: {zoomed:?}"
    );

    keys(&mut engine, "<C-w>l");
    let looked = widths(&mut engine);
    assert!(
        looked[0] <= 1,
        "the look into the squeezed window evened the zoom out: {zoomed:?} -> {looked:?}"
    );
    keys(&mut engine, "<C-w>h");
    assert_eq!(
        widths(&mut engine),
        looked,
        "coming back fitted the zoomed window"
    );
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "the second press");
    assert_eq!(
        widths(&mut engine),
        before,
        "the second press did not put the layout back"
    );
}

/// [`a_look_out_of_the_verbs_zoom_and_back_keeps_it`] through a terminal.
#[test]
fn fit_active_keeps_the_verbs_zoom_through_a_look_into_a_terminal() {
    a_look_out_of_the_verbs_zoom_and_back_keeps_it(true);
}

/// [`a_look_out_of_the_verbs_zoom_and_back_keeps_it`] through a buffer
/// under `equalalways`.
#[test]
fn fit_active_keeps_the_verbs_zoom_through_a_look_into_a_squeezed_window() {
    a_look_out_of_the_verbs_zoom_and_back_keeps_it(false);
}
