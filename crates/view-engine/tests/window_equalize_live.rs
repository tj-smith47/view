//! Live-nvim proof of `EngineHandle::zoom_window`: the second press puts
//! every window of the tabpage back at the size it had before the zoom, a
//! plugin's own pinned sidebar and a horizontal split included, whatever
//! floats came or went in between, and a tabpage whose windows changed or
//! moved while zoomed is equalized with the listed window set to its size
//! instead.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::mpsc;
use std::time::Instant;

use view_core::msg::Msg;
use view_core::native::placement::LayoutReport;
use view_engine::process::{Engine, EngineConfig};
use view_engine::{DamagePump, EngineHandle, SinkCutover};

/// Every window of the current tabpage, floats included, as
/// `id:widthxheight`.
const LAYOUT: &str = "join(map(nvim_tabpage_list_wins(0), \
                      {_, w -> w .. ':' .. winwidth(w) .. 'x' .. winheight(w)}), ' ')";

/// Every tiled window of the current tabpage, as `id:widthxheight`.
const TILED: &str = "join(map(filter(nvim_tabpage_list_wins(0), \
                     {_, w -> nvim_win_get_config(w).relative ==# ''}), \
                     {_, w -> w .. ':' .. winwidth(w) .. 'x' .. winheight(w)}), ' ')";

/// Closes every float on the current tabpage.
const CLOSE_FLOATS: &str = ":lua for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
                            if vim.api.nvim_win_get_config(w).relative ~= '' then \
                            vim.api.nvim_win_close(w, true) end end";

/// Runs each of `cmds` and drains the redraws it sends.
fn run(handle: &EngineHandle, rx: &mpsc::Receiver<Msg>, pump: &DamagePump, cmds: &[&str]) {
    for cmd in cmds {
        handle.command(cmd).unwrap();
        while rx.try_recv().is_ok() {}
        let _ = pump.take_damage();
    }
}

/// The layout nvim reports with `generation`, read off `rx` within two
/// round trips.
fn report_for(rx: &mpsc::Receiver<Msg>, generation: u64) -> LayoutReport {
    let deadline = Instant::now() + common::rpc_deadline_for(2);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Msg::LayoutReported(report)) if report.generation == generation => return report,
            Ok(_) => {}
            Err(_) => panic!("nvim reported no layout with generation {generation}"),
        }
    }
}

/// Polls `width(nr)` until it reads `want` or two round trips pass.
fn wait_width(
    handle: &EngineHandle,
    rx: &mpsc::Receiver<Msg>,
    pump: &DamagePump,
    nr: u8,
    want: impl Fn(u16) -> bool,
) {
    let deadline = Instant::now() + common::rpc_deadline_for(2);
    while Instant::now() < deadline {
        let width: u16 = handle
            .eval_str(&format!("winwidth({nr})"))
            .unwrap()
            .parse()
            .unwrap();
        if want(width) {
            return;
        }
        while rx.try_recv().is_ok() {}
        let _ = pump.take_damage();
    }
}

/// Four side-by-side windows, the third split in two: the first pinned as
/// a surface would be, the second pinned at 30 columns as a plugin's
/// sidebar is, a float open over them, the cursor in the first.
const SETUP: [&str; 13] = [
    ":vsplit",
    ":vsplit",
    ":vsplit",
    ":2wincmd w",
    ":vertical resize 30",
    ":setlocal winfixwidth",
    ":3wincmd w",
    ":split",
    ":resize 5",
    ":lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), false, \
     {relative = 'editor', row = 2, col = 2, width = 10, height = 3})",
    ":1wincmd w",
    ":vertical resize 24",
    ":setlocal winfixwidth winfixheight",
];

#[test]
fn the_second_press_puts_every_window_back_where_it_was() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(64);
    let (pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(160, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let handle = &engine.handle;
    run(handle, &rx, &pump, &SETUP);
    let before = handle.eval_str(LAYOUT).unwrap();
    assert!(
        before.contains(":30x"),
        "the plugin's sidebar is not at 30 columns: {before}"
    );
    let surface: u64 = handle.eval_str("win_getid(1)").unwrap().parse().unwrap();

    while rx.try_recv().is_ok() {}
    handle.zoom_window(1, false, &[]).unwrap();
    let report = report_for(&rx, 1);
    assert_eq!(
        report.zoom, surface,
        "nvim reported no zoom around the window"
    );
    assert_eq!(
        report.windows.len(),
        5,
        "the report lists a float or misses a tiled window: {report:?}"
    );
    assert!(
        report
            .windows
            .iter()
            .all(|window| window.win == surface || window.narrowest || window.shortest),
        "the zoom left a window off its minimum: {report:?}"
    );
    wait_width(handle, &rx, &pump, 1, |width| width > 100);
    let zoomed = handle.eval_str(LAYOUT).unwrap();
    assert_ne!(zoomed, before, "the first press never zoomed");

    handle
        .zoom_window(2, true, &[(surface, Some(20), None)])
        .unwrap();
    wait_width(handle, &rx, &pump, 2, |width| width == 30);

    assert_eq!(
        handle.eval_str(LAYOUT).unwrap(),
        before,
        "the second press left a window away from where it was before the zoom"
    );
    assert_eq!(
        handle.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "the saved layout outlived the second press"
    );
    assert_eq!(
        handle.eval_str("&l:winfixwidth").unwrap(),
        "1",
        "the surface lost its pin"
    );
}

#[test]
fn a_window_closed_while_zoomed_equalizes_on_the_second_press() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(64);
    let (pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(160, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let handle = &engine.handle;
    run(handle, &rx, &pump, &SETUP);
    let surface: u64 = handle.eval_str("win_getid(1)").unwrap().parse().unwrap();

    handle.zoom_window(1, false, &[]).unwrap();
    wait_width(handle, &rx, &pump, 1, |width| width > 100);
    run(handle, &rx, &pump, &[":5close", ":1wincmd w"]);

    handle
        .zoom_window(2, true, &[(surface, Some(20), None)])
        .unwrap();
    wait_width(handle, &rx, &pump, 1, |width| width == 20);

    let width = |nr: u8| -> i32 {
        handle
            .eval_str(&format!("winwidth({nr})"))
            .unwrap()
            .parse()
            .unwrap()
    };
    assert_eq!(width(1), 20, "the surface is not at its size");
    let (third, fourth) = (width(3), width(4));
    assert!(
        (third - fourth).abs() <= 1 && third > 40,
        "the unpinned windows were not spread evenly: {third} and {fourth}"
    );
    assert_eq!(
        handle.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "the saved layout outlived the second press"
    );
}

/// A zoom of a window already zoomed by hand moves nothing, so the same
/// press evens the tabpage out, keeps no layout, and reports no zoom.
#[test]
fn a_zoom_that_moves_nothing_keeps_no_layout_and_evens_the_tabpage_out() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(64);
    let (pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(160, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let handle = &engine.handle;
    run(
        handle,
        &rx,
        &pump,
        &[":vsplit", ":vsplit", ":wincmd _ | wincmd |"],
    );
    while rx.try_recv().is_ok() {}
    handle.zoom_window(1, false, &[]).unwrap();
    let report = report_for(&rx, 1);
    assert_eq!(report.zoom, 0, "a zoom that moved nothing reported one");
    assert_eq!(
        handle.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "a zoom that moved nothing kept a layout"
    );
    wait_width(handle, &rx, &pump, 2, |width| width > 40);
    let width = |nr: u8| -> i32 {
        handle
            .eval_str(&format!("winwidth({nr})"))
            .unwrap()
            .parse()
            .unwrap()
    };
    let widths = [width(1), width(2), width(3)];
    assert!(
        widths.iter().all(|w| (w - widths[0]).abs() <= 1),
        "the press did not even the tabpage out: {widths:?}"
    );
}

/// A spawned, attached engine with [`SETUP`] run, its receiver, its pump
/// and the cutover that has to live as long as the pump.
fn set_up() -> (Engine, mpsc::Receiver<Msg>, DamagePump, SinkCutover) {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(64);
    let (pump, cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(160, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    run(&engine.handle, &rx, &pump, &SETUP);
    (engine, rx, pump, cutover)
}

/// Zooms, runs `between`, and presses again, answering the tiled layout
/// from before the zoom and the one after the second press.
fn zoom_around(
    handle: &EngineHandle,
    rx: &mpsc::Receiver<Msg>,
    pump: &DamagePump,
    between: &[&str],
) -> (String, String) {
    let before = handle.eval_str(TILED).unwrap();
    let surface: u64 = handle.eval_str("win_getid(1)").unwrap().parse().unwrap();
    handle.zoom_window(1, false, &[]).unwrap();
    wait_width(handle, rx, pump, 1, |width| width > 100);
    run(handle, rx, pump, between);
    handle
        .zoom_window(2, true, &[(surface, Some(20), None)])
        .unwrap();
    wait_width(handle, rx, pump, 2, |width| width == 30);
    (before, handle.eval_str(TILED).unwrap())
}

#[test]
fn a_float_closed_while_zoomed_leaves_the_restore_exact() {
    let (engine, rx, pump, _cutover) = set_up();
    let (before, after) = zoom_around(&engine.handle, &rx, &pump, &[CLOSE_FLOATS]);
    assert_eq!(
        after, before,
        "a float that closed between the presses moved a window"
    );
}

#[test]
fn a_float_opened_after_another_closed_is_left_alone_by_the_restore() {
    let (engine, rx, pump, _cutover) = set_up();
    let handle = &engine.handle;
    let (before, after) = zoom_around(
        handle,
        &rx,
        &pump,
        &[
            CLOSE_FLOATS,
            ":lua vim.g.other = vim.api.nvim_open_win(\
             vim.api.nvim_create_buf(false, true), false, \
             {relative = 'editor', row = 5, col = 5, width = 40, height = 10})",
        ],
    );
    assert_eq!(after, before, "the second press moved a window");
    assert_eq!(
        handle
            .eval_str("winwidth(g:other) .. 'x' .. winheight(g:other)")
            .unwrap(),
        "40x10",
        "the second press resized a float"
    );
}

#[test]
fn a_window_moved_while_zoomed_equalizes_on_the_second_press() {
    let (engine, rx, pump, _cutover) = set_up();
    let handle = &engine.handle;
    let surface: u64 = handle.eval_str("win_getid(1)").unwrap().parse().unwrap();
    handle.zoom_window(1, false, &[]).unwrap();
    wait_width(handle, &rx, &pump, 1, |width| width > 100);
    // the first window stays first in the window list, so only the shape
    // of the layout tells the move apart
    let order = handle
        .eval_str("string(nvim_tabpage_list_wins(0))")
        .unwrap();
    run(handle, &rx, &pump, &[":1wincmd w", ":wincmd K"]);
    assert_eq!(
        handle
            .eval_str("string(nvim_tabpage_list_wins(0))")
            .unwrap(),
        order,
        "the move changed the window order"
    );
    handle
        .zoom_window(2, true, &[(surface, Some(20), None)])
        .unwrap();
    wait_width(handle, &rx, &pump, 2, |width| width == 1);

    let height = |nr: u8| -> i32 {
        handle
            .eval_str(&format!("winheight({nr})"))
            .unwrap()
            .parse()
            .unwrap()
    };
    let (upper, lower) = (height(3), height(4));
    assert!(
        (upper - lower).abs() <= 1,
        "the split moved under the top window was not evened out: {upper} and {lower}, {}",
        handle.eval_str(LAYOUT).unwrap()
    );
    assert_eq!(
        handle.eval_str("exists('t:view_zoom')").unwrap(),
        "0",
        "the saved layout outlived the second press"
    );
}
