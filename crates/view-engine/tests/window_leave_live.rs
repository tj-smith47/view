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

/// The number every leave in this file goes out with.
const LEAVE_SEQ: u64 = 7;

/// The next `Msg::WindowLeft`, skipping the redraw traffic around it.
fn next_window_left(rx: &mpsc::Receiver<Msg>) -> Option<WinHandle> {
    let deadline = Instant::now() + common::rpc_deadline();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(remaining > Duration::ZERO, "no Msg::WindowLeft arrived");
        match rx.recv_timeout(remaining) {
            Ok(Msg::WindowLeft { win, seq, .. }) => {
                assert_eq!(seq, LEAVE_SEQ, "the answer carries its request's number");
                return win;
            }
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
    handle.confirm_window_leave(LEAVE_SEQ).unwrap();
    assert_eq!(next_window_left(&rx), Some(alone), "alone in its tabpage");

    handle.command(":vnew").unwrap();
    let entered = current_win(&engine);
    handle.focus_previous_window().unwrap();
    handle.confirm_window_leave(LEAVE_SEQ).unwrap();
    assert_eq!(
        next_window_left(&rx),
        Some(alone),
        "back to the previous window"
    );

    handle.command(":wincmd p").unwrap();
    assert_eq!(current_win(&engine), entered);
    handle.command(":only").unwrap();
    handle.focus_previous_window().unwrap();
    handle.confirm_window_leave(LEAVE_SEQ).unwrap();
    assert_eq!(
        next_window_left(&rx),
        Some(entered),
        "the previous window closed"
    );
}

/// The next `Msg::NativeWindowClosed`, skipping the traffic around it.
fn next_close_ran(rx: &mpsc::Receiver<Msg>) -> WinHandle {
    let deadline = Instant::now() + common::rpc_deadline();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            remaining > Duration::ZERO,
            "no Msg::NativeWindowClosed arrived"
        );
        match rx.recv_timeout(remaining) {
            Ok(Msg::NativeWindowClosed { win }) => return win,
            Ok(_) => continue,
            Err(err) => panic!("channel closed before the close ran: {err}"),
        }
    }
}

/// The text of line `line` of the buffer `win` shows.
fn line_of(engine: &Engine, win: WinHandle, line: usize) -> String {
    engine
        .handle
        .eval_str(&format!(
            "get(getbufline(winbufnr({}), {line}), 0, '')",
            win.0
        ))
        .unwrap()
}

/// A tile's window beside `code`, holding a scratch buffer that takes no
/// text, with the cursor in it.
fn tile_beside_code(engine: &Engine) -> WinHandle {
    engine.handle.command(":vnew").unwrap();
    engine
        .handle
        .command(":setlocal nomodifiable buftype=nofile")
        .unwrap();
    current_win(engine)
}

/// `count` calls of about 2 ms each, queued in nvim ahead of whatever is
/// sent next.
fn queue_slow_calls(engine: &Engine, count: usize) {
    for _ in 0..count {
        engine
            .handle
            .notify(
                "nvim_exec_lua",
                vec![
                    rmpv::Value::from(
                        "local t = vim.uv.hrtime()\n\
                         while vim.uv.hrtime() - t < 2e6 do end",
                    ),
                    rmpv::Value::Array(Vec::new()),
                ],
            )
            .unwrap();
    }
}

/// The leave as view sends it: the call, its confirmation behind it, and
/// the keys typed meanwhile held until the confirmation's answer arrives.
/// Returns how long the answer took from the leave going out.
fn leave_then_type(
    engine: &Engine,
    rx: &mpsc::Receiver<Msg>,
    keys: &[&str],
) -> (WinHandle, Duration) {
    let sent = Instant::now();
    engine.handle.focus_previous_window().unwrap();
    engine.handle.confirm_window_leave(LEAVE_SEQ).unwrap();
    let answer = next_window_left(rx).expect("nvim names a window");
    let waited = sent.elapsed();
    for key in keys {
        engine.handle.input(key).unwrap();
    }
    (answer, waited)
}

/// The keys typed behind a leave, held in view until nvim answers the
/// confirmation sent behind it, are read in the window the leave put the
/// cursor in, every round, with nothing queued ahead and with calls queued
/// ahead of the leave. Sent straight behind the leave they would reach the
/// window being left, since nvim reads a key ahead of a call still waiting
/// to run. The answer's wait is printed for each half.
#[test]
fn keys_held_behind_a_leave_until_its_answer_land_where_it_went() {
    let mut engine = spawn();
    let (tx, rx) = mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    let code = current_win(&engine);
    tile_beside_code(&engine);
    let mut line = 1;
    for queued in [0, 8] {
        let mut waits = Vec::new();
        for round in 0..20 {
            queue_slow_calls(&engine, queued);
            let (answer, waited) =
                leave_then_type(&engine, &rx, &["o", "t", "y", "p", "e", "d", "<Esc>"]);
            assert_eq!(answer, code, "queued {queued}, round {round}");
            waits.push(waited);
            line += 1;
            engine.handle.confirm_window_leave(LEAVE_SEQ).unwrap();
            assert_eq!(next_window_left(&rx), Some(code));
            assert_eq!(
                line_of(&engine, code, line),
                "typed",
                "queued {queued}, round {round}: the keys missed the window"
            );
            engine.handle.command(":wincmd p").unwrap();
        }
        waits.sort_unstable();
        eprintln!(
            "leave answer with {queued} calls queued ahead: median {:?}, max {:?}",
            waits[waits.len() / 2],
            waits[waits.len() - 1]
        );
    }
}

/// A call sent behind the leave, the way the review flow sends its show
/// behind leaving a tile, runs in the window the leave went to.
#[test]
fn a_call_sent_behind_a_leave_runs_after_it() {
    let mut engine = spawn();
    let (tx, rx) = mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    let code = current_win(&engine);
    tile_beside_code(&engine);
    for round in 0..20 {
        queue_slow_calls(&engine, round % 3);
        engine.handle.focus_previous_window().unwrap();
        engine
            .handle
            .notify(
                "nvim_exec_lua",
                vec![
                    rmpv::Value::from("vim.g.seen = vim.api.nvim_get_current_win()"),
                    rmpv::Value::Array(Vec::new()),
                ],
            )
            .unwrap();
        engine.handle.confirm_window_leave(LEAVE_SEQ).unwrap();
        assert_eq!(next_window_left(&rx), Some(code), "round {round}");
        assert_eq!(
            engine.handle.eval_str("g:seen").unwrap(),
            code.0.to_string(),
            "round {round}: the call ran ahead of the leave"
        );
        engine.handle.command(":wincmd p").unwrap();
    }
}

/// What nvim does with the leave behind a key that waits for more, an
/// operator and a `getchar()`, typed as `<Cmd>silent! wincmd p<CR>` into
/// its input queue and sent as a call. Typed, `getchar()` takes the
/// `<Cmd>` key and the rest of the text is typed into the window as normal
/// mode keys, editing its buffer. Sent as a call, the leave stays out of
/// the keys either waits on, edits no buffer, and the operator's own
/// `<Esc>` ends it. Each reading is printed.
#[test]
fn a_leave_typed_as_keys_is_read_by_a_key_waiting_for_more() {
    let mut engine = spawn();
    let (tx, rx) = mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    let _drain = std::thread::spawn(move || rx.into_iter().count());
    let handle = &engine.handle;
    handle
        .command(":call setline(1, ['code one', 'code two'])")
        .unwrap();
    let code = current_win(&engine);
    handle.command(":vnew").unwrap();
    let tile = current_win(&engine);
    let read = |what: &str| handle.eval_str(what).unwrap();
    let reset = || {
        handle.input("<Esc><Esc>").unwrap();
        handle
            .command(&format!(":call win_gotoid({})", tile.0))
            .unwrap();
        handle
            .command(":call nvim_buf_set_lines(0, 0, -1, v:false, ['tile one', 'tile two'])")
            .unwrap();
        handle.command(":let g:got = -1").unwrap();
    };
    let leave_as_keys = || handle.input("<Cmd>silent! wincmd p<CR>").unwrap();
    let leave_as_call = || handle.focus_previous_window().unwrap();
    let reading = |tile_before: &str| {
        let reading = (
            read("win_getid()"),
            read("mode(1)"),
            read("g:got"),
            read(&format!(
                "join(getbufline(winbufnr({}), 1, '$'), '|')",
                tile.0
            )),
            read(&format!(
                "join(getbufline(winbufnr({}), 1, '$'), '|')",
                code.0
            )),
        );
        eprintln!("{tile_before}: {reading:?}");
        reading
    };

    let mut readings = Vec::new();
    for (name, leave) in [
        ("as keys", &leave_as_keys as &dyn Fn()),
        ("as a call", &leave_as_call),
    ] {
        reset();
        handle.input("d").unwrap();
        leave();
        readings.push(reading(&format!("operator, leave {name}")));
        reset();
        handle.input(":let g:got = getchar()<CR>").unwrap();
        leave();
        readings.push(reading(&format!("getchar(), leave {name}")));
    }
    let untouched = ("tile one|tile two", "code one|code two");
    let edits = |at: usize| (readings[at].3.as_str(), readings[at].4.as_str()) != untouched;
    assert!(
        edits(1),
        "the typed leave left the buffers alone under getchar()"
    );
    assert!(!edits(2), "the leave as a call fed the operator");
    assert!(!edits(3), "the leave as a call was typed into a buffer");
}

/// A close of one of view's windows tells view it ran, whatever it did:
/// when it closes the window, when the window is the only one and stays,
/// and when the window is no longer view's.
#[test]
fn a_close_of_a_view_window_says_it_ran() {
    use view_core::msg::WinSplit;
    use view_core::native::geometry::NativeSurface;
    let mut engine = spawn();
    let (tx, rx) = mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    let handle = &engine.handle;

    let opened = |surface| {
        handle
            .open_native_window_sync(surface, WinSplit::Right, 40, true)
            .unwrap()
            .expect("nvim opened the window")
    };
    let closed = opened(NativeSurface::Media);
    handle.close_native_window(closed.0).unwrap();
    assert_eq!(next_close_ran(&rx), closed, "a close that closes");

    let alone = opened(NativeSurface::Media);
    handle.command(":only").unwrap();
    handle.close_native_window(alone.0).unwrap();
    assert_eq!(next_close_ran(&rx), alone, "the only window");
    assert_eq!(current_win(&engine), alone, "the only window closed");

    handle.close_native_window(alone.0).unwrap();
    assert_eq!(next_close_ran(&rx), alone, "a window no longer view's");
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
        handle.confirm_window_leave(LEAVE_SEQ).unwrap();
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
