//! Against real nvim: a zoom the `window zoom` verb made and ended some
//! other way puts view's own tree back at its width, and drops the layout
//! nvim saved for that zoom.
//!
//! Every width is the window's layout slot, read back from nvim with
//! `nvim_win_get_width()` after the redraws went through `update()` and the
//! effect loop, so the size under test is the one nvim settled on.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use view_core::msg::Msg;
use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
use view_oracle::{EngineSession, UI_EXT_OPTIONS_MULTIGRID};

const COLS: u16 = 160;
const ROWS: u16 = 30;
const QUIESCE_SILENCE: Duration = Duration::from_millis(200);
const QUIESCE_DEADLINE: Duration = Duration::from_secs(10);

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

/// Every window's slot width, in window-number order, which is left to
/// right for side-by-side windows.
fn widths(engine: &mut EngineSession) -> Vec<usize> {
    let text = engine
        .eval_str("join(map(range(1, winnr('$')), 'nvim_win_get_width(win_getid(v:val))'), ',')")
        .unwrap();
    text.split(',').map(|w| w.parse().unwrap()).collect()
}

/// View's own tree windowed on the left beside two buffer windows, the
/// cursor in the first buffer window.
fn tree_beside_two_buffers() -> EngineSession {
    let mut engine = tree_beside_a_buffer();
    keys(&mut engine, ":vsplit<CR>");
    engine
}

/// View's own tree windowed on the left beside one buffer window, the
/// cursor in it.
fn tree_beside_a_buffer() -> EngineSession {
    let mut engine = EngineSession::spawn_with_ext(COLS, ROWS, UI_EXT_OPTIONS_MULTIGRID)
        .expect("EngineSession against real nvim");
    settle(&mut engine, "attach");
    engine.register_bridge().unwrap();
    engine.set_panes("tiles").unwrap();
    settle(&mut engine, "tiles");
    engine.set_surface(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
    );
    invoke(&mut engine, "tree", "toggle");
    settle(&mut engine, "tree");
    assert_eq!(engine.eval_str("&filetype").unwrap(), "view-tree");
    keys(&mut engine, "<C-w>l");
    engine
}

/// The zoomed buffer window closed: its neighbour takes the columns it
/// gave up, and the tree the zoom squeezed comes back to its width.
#[test]
fn closing_the_zoomed_window_puts_the_tree_back_at_its_width() {
    let mut engine = tree_beside_two_buffers();
    let before = widths(&mut engine);
    assert_eq!(before.len(), 3, "the tree and two buffers: {before:?}");
    assert!(before[0] > 1, "the tree has no width: {before:?}");

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    let zoomed = widths(&mut engine);
    assert!(
        zoomed[0] <= 1 && zoomed[2] <= 1,
        "the zoom squeezed neither the tree nor the other buffer: {zoomed:?}"
    );
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");

    keys(&mut engine, ":close<CR>");
    let closed = widths(&mut engine);
    assert_eq!(
        closed[0], before[0],
        "the tree the zoom squeezed is not back at its width: {before:?} -> {closed:?}"
    );
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "nvim kept the layout of a zoom that ended"
    );
}

/// Another window zoomed while the verb's zoom stands, the way a plugin
/// maximizes one without entering it: the tree stays squeezed under that
/// zoom, and the layout the verb saved is dropped.
#[test]
fn another_window_zoomed_over_the_verbs_zoom_is_left_standing() {
    let mut engine = tree_beside_two_buffers();
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");

    engine
        .eval_str("win_execute(win_getid(3), 'wincmd _ | wincmd |')")
        .unwrap();
    settle(&mut engine, "the other window zoomed");
    let own = widths(&mut engine);
    assert!(
        own[0] <= 1 && own[1] <= 1,
        "the other zoom squeezed neither the tree nor the buffer: {own:?}"
    );
    // a second quiet window, in case a size the flush answered lands late
    settle(&mut engine, "after the other zoom");
    assert_eq!(widths(&mut engine), own, "the other zoom was fought");
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "nvim kept the layout of a zoom that ended"
    );
}

/// The person moves into the buffer the zoom squeezed, which nvim widens
/// to `'winwidth'`, and zooms it by hand: the tree stays squeezed through
/// both keys.
#[test]
fn moving_into_the_squeezed_window_and_zooming_it_leaves_the_tree_squeezed() {
    let mut engine = tree_beside_two_buffers();
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");

    keys(&mut engine, "<C-w>l");
    let entered = widths(&mut engine);
    assert!(
        entered[0] <= 1 && entered[2] > 1,
        "nvim did not widen the entered window, or the tree came back: {entered:?}"
    );
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "1",
        "moving the cursor ended the zoom"
    );

    keys(&mut engine, "<C-w>|");
    settle(&mut engine, "after the person's own zoom");
    let own = widths(&mut engine);
    assert!(
        own[0] <= 1 && own[1] <= 1,
        "the person's own zoom was fought: {own:?}"
    );
}

/// Every window's slot width and height, in window-number order.
fn layout(engine: &mut EngineSession) -> String {
    engine
        .eval_str(
            "join(map(range(1, winnr('$')), \
             'nvim_win_get_width(win_getid(v:val)) . \"x\" . \
             nvim_win_get_height(win_getid(v:val))'), ',')",
        )
        .unwrap()
}

/// The tree, a buffer, and a split holding a side-by-side pair: the zoom
/// of the buffer leaves the window above the pair wider and taller than
/// the minimum. The second press puts every window back, and the tree's
/// width the person sets afterwards is kept as its share.
#[test]
fn a_zoom_over_nested_splits_is_undone_by_the_second_press() {
    let mut engine = tree_beside_two_buffers();
    keys(&mut engine, "<C-w>l:split<CR><C-w>j:vsplit<CR>");
    keys(&mut engine, ":2wincmd w<CR>");
    let before = layout(&mut engine);
    assert_eq!(before.split(',').count(), 5, "{before}");

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    let zoomed = layout(&mut engine);
    assert_ne!(zoomed, before, "nothing zoomed");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "the second press");
    assert_eq!(
        layout(&mut engine),
        before,
        "the second press did not put the layout back (zoomed: {zoomed})"
    );
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "0");

    let share = engine.surface_layout(NativeSurface::Tree).size;
    engine
        .eval_str("win_execute(win_getid(1), 'vertical resize 60')")
        .unwrap();
    settle(&mut engine, "the tree resized");
    assert_ne!(
        engine.surface_layout(NativeSurface::Tree).size,
        share,
        "the tree's new width was not kept as its share"
    );
}

/// The tree, a buffer, and a split holding a side-by-side pair, with the
/// buffer zoomed by hand: the verb reads the layout as zoomed and evens it
/// out in one press, to the layout `<C-w>=` leaves as it is.
#[test]
fn the_verb_on_a_nested_layout_zoomed_by_hand_evens_it_out() {
    let mut engine = tree_beside_two_buffers();
    keys(&mut engine, "<C-w>l:split<CR><C-w>j:vsplit<CR>");
    keys(&mut engine, ":2wincmd w<CR>");
    let before = layout(&mut engine);
    assert_eq!(before.split(',').count(), 5, "{before}");

    keys(&mut engine, ":wincmd _ | wincmd |<CR>");
    let zoomed = layout(&mut engine);
    assert_ne!(zoomed, before, "the hand zoom moved nothing");

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "the press");
    let evened = layout(&mut engine);
    assert_ne!(evened, zoomed, "the press left the zoom standing");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "0");
    keys(&mut engine, ":wincmd =<CR>");
    assert_eq!(
        layout(&mut engine),
        evened,
        "the press did not even the layout out (zoomed: {zoomed})"
    );
}

/// The tree, a buffer, and a split holding a side-by-side pair: the verb
/// zooms the window above the pair, and the person then zooms the buffer
/// beside it by hand. The tree stays squeezed under the person's zoom.
#[test]
fn another_window_zoomed_over_a_nested_zoom_is_left_standing() {
    let mut engine = tree_beside_two_buffers();
    keys(&mut engine, "<C-w>l:split<CR><C-w>j:vsplit<CR>");
    keys(&mut engine, ":3wincmd w<CR>");
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");

    engine
        .eval_str("win_execute(win_getid(2), 'wincmd _ | wincmd |')")
        .unwrap();
    settle(&mut engine, "the other window zoomed");
    let own = widths(&mut engine);
    assert!(own[0] <= 1, "the tree is not squeezed: {own:?}");
    settle(&mut engine, "after the other zoom");
    assert_eq!(widths(&mut engine), own, "the other zoom was fought");
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "nvim kept the layout of a zoom that ended"
    );
}

/// The verb zooms a buffer, `<C-w>l` moves into the buffer it squeezed,
/// and the press comes from there: every window is back at its width, and
/// the tree keeps its share.
#[test]
fn the_press_from_the_window_the_cursor_moved_into_puts_the_layout_back() {
    let mut engine = tree_beside_two_buffers();
    let before = layout(&mut engine);
    let share = engine.surface_layout(NativeSurface::Tree).size;
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    keys(&mut engine, "<C-w>l");

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "the press from the entered window");
    assert_eq!(
        layout(&mut engine),
        before,
        "the press from the entered window did not put the layout back"
    );
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "0");
    assert_eq!(
        engine.surface_layout(NativeSurface::Tree).size,
        share,
        "the tree's share moved"
    );
}

/// With the tab line left to nvim, `:tabclose` of the tabpage the verb
/// zoomed: a trip to the other tabpage and back, with a split opened and
/// closed there, leaves the zoom standing,
/// so the second press puts the uneven layout back, and after a second
/// zoom the tabpage shown next keeps the tree the person's own zoom
/// squeezed there.
#[test]
fn closing_the_zoomed_tabpage_leaves_the_next_one_alone_without_view_tabline() {
    let ext: Vec<&str> = UI_EXT_OPTIONS_MULTIGRID
        .iter()
        .copied()
        .filter(|name| *name != "ext_tabline")
        .collect();
    let mut engine =
        EngineSession::spawn_with_ext(COLS, ROWS, &ext).expect("EngineSession against real nvim");
    settle(&mut engine, "attach");
    engine.register_bridge().unwrap();
    engine.set_panes("tiles").unwrap();
    settle(&mut engine, "tiles");
    engine.set_surface(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
    );
    keys(&mut engine, ":vsplit<CR>:vertical resize 30<CR>:tabnew<CR>");
    invoke(&mut engine, "tree", "toggle");
    settle(&mut engine, "tree");
    keys(&mut engine, "<C-w>l<C-w>|");
    let squeezed = widths(&mut engine);
    assert!(
        squeezed[0] <= 1,
        "the hand zoom left the tree: {squeezed:?}"
    );

    keys(&mut engine, "1gt");
    let before = layout(&mut engine);
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    let zoomed = layout(&mut engine);
    keys(&mut engine, "2gt");
    keys(&mut engine, ":split<CR>:close<CR>");
    keys(&mut engine, "1gt");
    assert_eq!(layout(&mut engine), zoomed, "the trip moved a window");
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "the second press");
    assert_eq!(
        layout(&mut engine),
        before,
        "the zoom did not stand across the trip (zoomed: {zoomed})"
    );

    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");
    keys(&mut engine, ":tabclose<CR>");
    settle(&mut engine, "after the close");
    assert_eq!(
        widths(&mut engine),
        squeezed,
        "the tabpage shown next had its tree resized"
    );
}

/// `winbar=%f` on `tree | (A over B)`: the verb zooms A, and the person
/// then zooms B by hand. A keeps its winbar row above `winminheight`, and
/// the tree stays squeezed under the person's zoom.
#[test]
fn another_window_zoomed_over_the_verbs_zoom_under_a_winbar_is_left_standing() {
    let mut engine = tree_beside_two_buffers();
    keys(&mut engine, ":3close<CR>:2wincmd w<CR>:split<CR>");
    keys(&mut engine, ":set winbar=%f<CR>");
    keys(&mut engine, ":2wincmd w<CR>");
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");

    engine
        .eval_str("win_execute(win_getid(3), 'wincmd _ | wincmd |')")
        .unwrap();
    settle(&mut engine, "the other window zoomed");
    let own = widths(&mut engine);
    assert!(own[0] <= 1, "the tree is not squeezed: {own:?}");
    assert_eq!(
        engine
            .eval_str("nvim_win_get_height(win_getid(2))")
            .unwrap(),
        "2",
        "the window above is not at winminheight and its winbar"
    );
    settle(&mut engine, "after the other zoom");
    assert_eq!(widths(&mut engine), own, "the other zoom was fought");
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "nvim kept the layout of a zoom that ended"
    );
}

/// The cursor moved into the other buffer, and the press made before view
/// drew the move: nvim zooms the window it moved into.
fn press_racing_a_window_switch(engine: &mut EngineSession) {
    assert_eq!(
        engine.eval_str("win_gotoid(win_getid(3))").unwrap(),
        "1",
        "the switch was refused"
    );
    invoke(engine, "window", "zoom");
    settle(engine, "zoom");
    assert_eq!(
        engine.eval_str("t:view_zoom.win == win_getid(3)").unwrap(),
        "1",
        "nvim zoomed another window than the one it moved into"
    );
}

/// A press that races a window switch zooms the window nvim zoomed, and
/// the second press puts every window back where it was.
#[test]
fn a_press_racing_a_window_switch_is_put_back_by_the_second_press() {
    let mut engine = tree_beside_two_buffers();
    let before = layout(&mut engine);
    press_racing_a_window_switch(&mut engine);
    let zoomed = layout(&mut engine);
    assert_ne!(zoomed, before, "nothing zoomed");
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "the second press");
    assert_eq!(
        layout(&mut engine),
        before,
        "the second press did not put the layout back (zoomed: {zoomed})"
    );
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "0");
}

/// The same race, and then the person's own `<C-w>=`: the tree the zoom
/// squeezed comes back to its width, and nvim drops the saved layout.
#[test]
fn an_equalize_after_a_press_racing_a_window_switch_puts_the_tree_back() {
    let mut engine = tree_beside_two_buffers();
    let before = widths(&mut engine);
    press_racing_a_window_switch(&mut engine);
    assert!(widths(&mut engine)[0] <= 1, "the zoom left the tree");
    keys(&mut engine, ":wincmd =<CR>");
    settle(&mut engine, "after the equalize");
    let evened = widths(&mut engine);
    assert_eq!(
        evened[0], before[0],
        "the tree the zoom squeezed is not back at its width: {before:?} -> {evened:?}"
    );
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "nvim kept the layout of a zoom that ended"
    );
}

/// The tree, a buffer, and a split stacking two buffers: the verb zooms
/// the lone buffer, the cursor moves into the upper of the pair, and
/// `<C-w>|` there widens the pair's column. The tree stays squeezed under
/// the person's own zoom, as the same key leaves it in a flat layout.
#[test]
fn widening_a_split_in_a_nested_column_leaves_the_tree_squeezed() {
    let mut engine = tree_beside_two_buffers();
    keys(&mut engine, "<C-w>l:split<CR>:2wincmd w<CR>");
    assert_eq!(widths(&mut engine).len(), 4, "the tree and three buffers");
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert_eq!(engine.eval_str("exists('t:view_zoom')").unwrap(), "1");

    keys(&mut engine, ":3wincmd w<CR>");
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "1",
        "moving the cursor into the pair ended the zoom"
    );
    keys(&mut engine, "<C-w>|");
    settle(&mut engine, "after the person's own zoom");
    let own = widths(&mut engine);
    assert!(
        own[0] <= 1 && own[1] <= 1,
        "the person's own zoom was fought: {own:?}"
    );
    settle(&mut engine, "a second quiet window");
    assert_eq!(widths(&mut engine), own, "the person's own zoom was fought");
    assert_eq!(
        engine.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "nvim kept the layout of a zoom that ended"
    );
}

/// Whether nvim keeps a zoom on the current tabpage that no `<C-w>=` has
/// ended.
fn zoom_stands(engine: &mut EngineSession) -> bool {
    engine
        .eval_str("exists('t:view_zoom') && !get(t:view_zoom, 'ended', 0)")
        .unwrap()
        == "1"
}

/// `A | B | tree` under `noequalalways`, `A` zoomed. In one chunk a 'laststatus' change fills the
/// zoom again and the tree's window closes, handing its columns to `B`. The
/// check the fill schedules runs after both and finds `B` grown, from a
/// close, which no config's evening gave, so the zoom stands as it does
/// where the check runs between the two.
#[test]
fn a_close_after_a_fill_leaves_the_check_the_fill_scheduled_to_view() {
    let mut engine = EngineSession::spawn_with_ext(COLS, ROWS, UI_EXT_OPTIONS_MULTIGRID)
        .expect("EngineSession against real nvim");
    settle(&mut engine, "attach");
    engine.register_bridge().unwrap();
    engine.set_panes("tiles").unwrap();
    settle(&mut engine, "tiles");
    engine.set_surface(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 30),
    );
    invoke(&mut engine, "tree", "toggle");
    settle(&mut engine, "tree");
    keys(&mut engine, ":set noequalalways<CR><C-w>h:vsplit<CR>");
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert!(zoom_stands(&mut engine), "the verb made no zoom");
    keys(
        &mut engine,
        ":lua vim.o.laststatus = 3 vim.o.laststatus = 2 \
         for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
         if vim.bo[vim.api.nvim_win_get_buf(w)].filetype == 'view-tree' then \
         vim.api.nvim_win_close(w, true) end end<CR>",
    );
    let widths = widths(&mut engine);
    assert!(
        widths.len() == 2 && widths[1] > 1,
        "the tree's columns went elsewhere: {widths:?}"
    );
    assert!(
        zoom_stands(&mut engine),
        "the check the fill scheduled ended the zoom over a close: {widths:?}"
    );
}

/// A `<C-w>` nvim reads as the argument of another key, in
/// operator-pending mode, or after `<C-w>g` is no window command, so the
/// `=` after it leaves the zoom standing. A `<C-w>=` after such a key has
/// taken its own argument, after a count, or after a register name ends
/// the zoom. Beside the tree alone, which holds its width, the `<C-w>=`
/// moves no window, so the zoom ends only where view's hook reads the key.
#[test]
fn a_ctrl_w_read_as_another_keys_argument_leaves_the_zoom_standing() {
    const STANDS: [&str; 9] = [
        "f<C-w>==",
        "g'<C-w>=<Esc>",
        "g`<C-w>=<Esc>",
        "t<C-w>==",
        "r<C-w>=<Esc>",
        "\"<C-w>=<Esc>",
        "m<C-w>=<Esc>",
        "d<C-w>=<Esc>",
        "<C-w>g<C-w>=<Esc>",
    ];
    const ENDS: [&str; 4] = ["ff<C-w>=", "2<C-w>=", "\"a<C-w>=", "qaq<C-w>="];
    let mut engine = tree_beside_a_buffer();
    invoke(&mut engine, "window", "zoom");
    settle(&mut engine, "zoom");
    assert!(zoom_stands(&mut engine), "the verb made no zoom");
    for notation in STANDS {
        keys(&mut engine, notation);
        assert!(zoom_stands(&mut engine), "{notation} ended the zoom");
    }
    for notation in ENDS {
        keys(&mut engine, notation);
        assert_eq!(
            engine.eval_str("exists('t:view_zoom')").unwrap(),
            "0",
            "{notation} left the zoom standing"
        );
        invoke(&mut engine, "window", "zoom");
        settle(&mut engine, "zoom again");
        assert!(zoom_stands(&mut engine), "the verb made no zoom");
    }
}

/// A session without view's bridge draws what one with it draws, for the
/// same keys: the hooks only watch what nvim does. A zoom made by the verb
/// is ended by `<C-w>=` only where the bridge reads the key, and a `<C-w>`
/// read as another key's argument leaves it standing in both.
#[test]
fn a_session_draws_the_same_with_and_without_the_bridge() {
    let spawn = || {
        let mut engine = EngineSession::spawn_with_ext(COLS, ROWS, UI_EXT_OPTIONS_MULTIGRID)
            .expect("EngineSession against real nvim");
        settle(&mut engine, "attach");
        engine
    };
    let mut with = spawn();
    with.register_bridge().unwrap();
    let mut without = spawn();
    without.without_bridge();
    for engine in [&mut with, &mut without] {
        keys(engine, "ione<CR>two<Esc>");
        keys(engine, ":vsplit<CR>:split<CR>");
        keys(engine, "<C-w>_<C-w>|");
        keys(engine, "f<C-w>==");
        keys(engine, "2<C-w>=");
        keys(engine, "<C-w>l:resize 5<CR>");
    }
    let bridged = "len(filter(nvim_get_autocmds({}), \
                   {_, a -> get(a, 'group_name', '') =~# '^view_bridge_\\d\\+$'})) > 0";
    assert_eq!(with.eval_str(bridged).unwrap(), "1");
    assert_eq!(without.eval_str(bridged).unwrap(), "0");
    assert_eq!(with.screen_rows(), without.screen_rows());
    for engine in [&mut with, &mut without] {
        keys(engine, ":only<CR>");
        engine.set_panes("tiles").unwrap();
        settle(engine, "tiles");
        engine.set_surface(
            NativeSurface::Tree,
            SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
        );
        invoke(engine, "tree", "toggle");
        settle(engine, "tree");
        keys(engine, "<C-w>l");
        invoke(engine, "window", "zoom");
        settle(engine, "zoom");
        keys(engine, "f<C-w>==");
        assert!(zoom_stands(engine), "f<C-w>== ended the zoom");
        keys(engine, "<C-w>=");
    }
    assert_eq!(
        with.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "<C-w>= left the zoom standing under the bridge"
    );
    assert!(
        zoom_stands(&mut without),
        "a zoom ended in a session with no bridge to read <C-w>="
    );
}
