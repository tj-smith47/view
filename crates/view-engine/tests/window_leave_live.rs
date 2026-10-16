//! Live-nvim proof of [`EngineHandle::confirm_window_leave`]: sent behind a
//! leave, its answer names the window the leave put the cursor in, and the
//! window it started in when the leave moved nothing. Also of the pill's
//! buffer pick from a view window, which opens the way the picker opens.
//!
//! [`EngineHandle::confirm_window_leave`]: view_engine::handle::EngineHandle::confirm_window_leave
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use view_core::events::WinHandle;
use view_core::msg::Msg;
use view_engine::process::{Engine, EngineConfig};

fn spawn() -> Engine {
    let engine = Engine::spawn(EngineConfig::isolated()).expect("spawn engine");
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("attach ui");
    engine
}

fn current_win(engine: &Engine) -> WinHandle {
    WinHandle(
        engine
            .handle
            .eval_str("win_getid()")
            .unwrap()
            .parse()
            .unwrap(),
    )
}

/// The next `Msg::WindowLeft`, skipping the redraw traffic around it.
fn next_window_left(rx: &mpsc::Receiver<Msg>) -> Option<WinHandle> {
    let deadline = Instant::now() + common::rpc_deadline();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(remaining > Duration::ZERO, "no Msg::WindowLeft arrived");
        match rx.recv_timeout(remaining) {
            Ok(Msg::WindowLeft { win }) => return win,
            Ok(_) => continue,
            Err(err) => panic!("channel closed before a WindowLeft arrived: {err}"),
        }
    }
}

/// `wincmd p` with nowhere to go, alone in a tabpage or after the previous
/// window closed, is answered with the window it started in; with a
/// previous window, with that one.
#[test]
fn a_previous_window_leave_answers_where_the_cursor_ended() {
    let mut engine = spawn();
    let (tx, rx) = mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    let handle = &engine.handle;

    let alone = current_win(&engine);
    handle.focus_previous_window().unwrap();
    handle.confirm_window_leave().unwrap();
    assert_eq!(next_window_left(&rx), Some(alone), "alone in its tabpage");

    handle.command(":vnew").unwrap();
    let entered = current_win(&engine);
    handle.focus_previous_window().unwrap();
    handle.confirm_window_leave().unwrap();
    assert_eq!(
        next_window_left(&rx),
        Some(alone),
        "back to the previous window"
    );

    handle.command(":wincmd p").unwrap();
    assert_eq!(current_win(&engine), entered);
    handle.command(":only").unwrap();
    handle.focus_previous_window().unwrap();
    handle.confirm_window_leave().unwrap();
    assert_eq!(
        next_window_left(&rx),
        Some(entered),
        "the previous window closed"
    );
}

/// A window command typed as two keys, the way a surface passes `<C-w>` and
/// its follower on, has run by the time the answer is read, every time.
#[test]
fn a_typed_window_command_has_run_when_the_answer_is_read() {
    let mut engine = spawn();
    let (tx, rx) = mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    let handle = &engine.handle;

    handle.command(":vnew").unwrap();
    let left = current_win(&engine);
    handle.command(":wincmd l").unwrap();
    let right = current_win(&engine);
    assert_ne!(left, right);
    for round in 0..50 {
        let (key, want) = if round % 2 == 0 {
            ("h", left)
        } else {
            ("l", right)
        };
        handle.input("<C-w>").unwrap();
        handle.input(key).unwrap();
        handle.confirm_window_leave().unwrap();
        assert_eq!(
            next_window_left(&rx),
            Some(want),
            "round {round}, <C-w>{key}"
        );
    }
}

/// A buffer picked from the pill while the cursor is in one of view's own
/// windows opens the way the picker's Enter opens it. With only a quickfix
/// list and a `winfixbuf` window behind the view window, neither takes the
/// buffer, a new window shows it, and no error reaches the user. The pill's
/// own switch, sent from a view window, changes nothing.
#[test]
fn a_buffer_picked_from_a_view_window_skips_windows_that_cannot_take_it() {
    let mut engine = spawn();
    let (tx, rx) = mpsc::sync_channel(64);
    let (_pump, _cutover) = engine.start_pump(tx);
    let _drain = std::thread::spawn(move || rx.into_iter().count());
    let handle = &engine.handle;
    handle.command(":badd picked.txt").unwrap();
    let picked: u64 = handle
        .eval_str("bufnr('picked.txt')")
        .unwrap()
        .parse()
        .unwrap();
    let fixed = current_win(&engine);
    let fixed_buf = handle.eval_str("bufnr('%')").unwrap();
    handle.command(":copen").unwrap();
    let quickfix = current_win(&engine);
    let quickfix_buf = handle.eval_str("bufnr('%')").unwrap();
    handle.command(":wincmd t").unwrap();
    handle.command(":vnew").unwrap();
    handle
        .command(&format!(":call setwinvar({}, '&winfixbuf', 1)", fixed.0))
        .unwrap();
    let view_win = current_win(&engine);
    let scratch = handle.eval_str("bufnr('%')").unwrap();
    handle
        .command(&format!(
            ":lua vim.g.view_native_windows = {{ tree = {{ win = {} }} }}",
            view_win.0
        ))
        .unwrap();
    handle.command(":let v:errmsg = ''").unwrap();

    handle.select_buffer(picked).unwrap();
    assert_eq!(current_win(&engine), view_win, "the pill's switch moved");
    assert_eq!(
        handle
            .eval_str(&format!("winbufnr({})", view_win.0))
            .unwrap(),
        scratch,
        "the view window was switched to the picked buffer"
    );

    handle
        .open_picked(
            &view_core::native::picker::Picked::Buffer { handle: picked },
            view_core::msg::OpenIn::Current,
            &[view_win],
            0,
        )
        .unwrap();
    for (win, buf, what) in [
        (view_win, &scratch, "the view window"),
        (fixed, &fixed_buf, "the winfixbuf window"),
        (quickfix, &quickfix_buf, "the quickfix window"),
    ] {
        assert_eq!(
            &handle.eval_str(&format!("winbufnr({})", win.0)).unwrap(),
            buf,
            "{what} took the picked buffer"
        );
    }
    assert_eq!(
        handle.eval_str("bufnr('%')").unwrap(),
        picked.to_string(),
        "the picked buffer is not shown"
    );
    assert_eq!(
        handle.eval_str("v:errmsg").unwrap(),
        "",
        "an error reached the user"
    );
}
