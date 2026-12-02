//! Live-nvim check of `EngineHandle::open_file_at`: the line, the window a
//! file already shows, each target, a sidebar, and every open that cannot
//! happen being answered with a message and no prompt.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::mpsc;

use rmpv::Value;
use view_core::events::WinHandle;
use view_core::msg::{Msg, ReviewOpenTarget};
use view_engine::process::{Engine, EngineConfig};
use view_test_support::ScratchDir;

/// An engine whose routed messages the test reads.
fn spawn() -> (Engine, mpsc::Receiver<Msg>) {
    let mut engine = Engine::spawn(EngineConfig::isolated()).expect("spawn engine");
    let (tx, rx) = mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    (engine, rx)
}

fn eval(engine: &Engine, expr: &str) -> Value {
    engine
        .handle
        .request("nvim_eval", vec![Value::from(expr)])
        .expect("evaluate")
}

/// The current buffer's full name, the cursor line, and the window count.
fn state(engine: &Engine) -> (String, u64, u64) {
    let reply = eval(engine, "[expand('%:p'), line('.'), winnr('$')]");
    let fields = reply.as_array().expect("a list");
    (
        fields[0].as_str().unwrap_or_default().to_owned(),
        fields[1].as_u64().unwrap(),
        fields[2].as_u64().unwrap(),
    )
}

fn current_window(engine: &Engine) -> WinHandle {
    WinHandle(eval(engine, "win_getid()").as_u64().unwrap())
}

/// The window nvim's answer to the open tagged `generation` names, or
/// `None` when no answer came.
fn answer(rx: &mpsc::Receiver<Msg>, generation: u64) -> Option<Option<WinHandle>> {
    let deadline = common::rpc_poll_deadline();
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Msg::PickedOpened {
                generation: g,
                window,
            }) if g == generation => return Some(window),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

/// Whether nvim answered the open tagged `generation`, naming the window
/// the cursor is in.
fn answered(engine: &Engine, rx: &mpsc::Receiver<Msg>, generation: u64) -> bool {
    answer(rx, generation).is_some_and(|window| window == Some(current_window(engine)))
}

/// nvim's message history.
fn messages(engine: &Engine) -> String {
    engine
        .handle
        .request(
            "nvim_exec2",
            vec![
                Value::from("messages"),
                Value::Map(vec![(Value::from("output"), Value::from(true))]),
            ],
        )
        .expect("read the message history")
        .as_map()
        .and_then(|m| m.iter().find(|(k, _)| k.as_str() == Some("output")))
        .and_then(|(_, v)| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Whether nvim waits on a prompt: its mode is blocking.
fn at_a_prompt(engine: &Engine) -> bool {
    engine
        .handle
        .request("nvim_get_mode", vec![])
        .unwrap()
        .as_map()
        .and_then(|m| m.iter().find(|(k, _)| k.as_str() == Some("blocking")))
        .and_then(|(_, v)| v.as_bool())
        .unwrap_or(true)
}

fn file(dir: &ScratchDir, name: &str, lines: usize) -> String {
    let path = dir.join(name);
    let text: String = (1..=lines).map(|n| format!("line {n}\n")).collect();
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn open_file_at_puts_the_cursor_on_the_line() {
    let dir = ScratchDir::resolved("open-at-line").unwrap();
    let path = file(&dir, "wire 100% #x.rs", 60);
    for (target, windows) in [(ReviewOpenTarget::Current, 1), (ReviewOpenTarget::Split, 2)] {
        let (engine, rx) = spawn();
        engine
            .handle
            .open_file_at(&path, Some(42), target, &[], 1)
            .unwrap();
        assert!(answered(&engine, &rx, 1), "{target:?}: never answered");
        assert_eq!(state(&engine), (path.clone(), 42, windows), "{target:?}");
    }

    let (engine, rx) = spawn();
    engine
        .handle
        .open_file_at(&path, Some(400), ReviewOpenTarget::Current, &[], 2)
        .unwrap();
    assert!(answered(&engine, &rx, 2));
    assert_eq!(state(&engine).1, 60, "the line is held to the last");
    engine
        .handle
        .open_file_at(&path, None, ReviewOpenTarget::Current, &[], 3)
        .unwrap();
    assert!(answered(&engine, &rx, 3));
    assert_eq!(state(&engine).1, 60, "no line keeps the cursor");
}

/// A file some window already shows is entered there, whatever the target,
/// by its own path or a symlink to it, the line held to the buffer's last.
#[test]
fn a_file_another_window_shows_is_entered_there() {
    let dir = ScratchDir::resolved("open-at-shown").unwrap();
    let path = file(&dir, "shown.rs", 20);
    let (engine, rx) = spawn();
    common::open_file(&engine.handle, &path).unwrap();
    let shown = current_window(&engine);
    engine.handle.command("vsplit | enew").unwrap();
    assert_ne!(current_window(&engine), shown);

    engine
        .handle
        .open_file_at(&path, Some(7), ReviewOpenTarget::Split, &[], 1)
        .unwrap();

    assert!(answered(&engine, &rx, 1));
    assert_eq!(current_window(&engine), shown);
    assert_eq!(state(&engine), (path.clone(), 7, 2));

    engine
        .handle
        .open_file_at(&path, None, ReviewOpenTarget::Split, &[], 2)
        .unwrap();
    assert!(answered(&engine, &rx, 2));
    assert_eq!(
        state(&engine),
        (path.clone(), 7, 2),
        "no line keeps the cursor"
    );

    engine
        .handle
        .open_file_at(&path, Some(400), ReviewOpenTarget::Split, &[], 3)
        .unwrap();
    assert!(answered(&engine, &rx, 3));
    assert_eq!(
        state(&engine),
        (path.clone(), 20, 2),
        "held to the last line"
    );

    let pattern = file(&dir, "[sx]hown.rs", 5);
    engine
        .handle
        .open_file_at(&pattern, Some(2), ReviewOpenTarget::Split, &[], 5)
        .unwrap();
    assert!(answered(&engine, &rx, 5));
    assert_ne!(
        current_window(&engine),
        shown,
        "a pattern matches no buffer"
    );
    assert_eq!(state(&engine), (pattern, 2, 3));
    engine.handle.command("close").unwrap();

    #[cfg(unix)]
    {
        let link = dir.join("link.rs");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        engine.handle.command("wincmd w").unwrap();
        assert_ne!(current_window(&engine), shown);
        engine
            .handle
            .open_file_at(
                &link.to_string_lossy(),
                Some(3),
                ReviewOpenTarget::Split,
                &[],
                4,
            )
            .unwrap();
        assert!(answered(&engine, &rx, 4));
        assert_eq!(current_window(&engine), shown);
        assert_eq!(state(&engine), (path, 3, 2));
    }
}

/// A line inside a closed fold is opened to, in a window already showing
/// the file and in one the file opens in.
#[test]
fn a_line_inside_a_closed_fold_is_shown() {
    let dir = ScratchDir::resolved("open-at-fold").unwrap();
    let text: String = (1..=30)
        .map(|n| {
            if n % 10 == 0 {
                format!("block {n}\n")
            } else {
                format!("\tline {n}\n")
            }
        })
        .collect();
    let folded = dir.join("folded.rs").to_string_lossy().into_owned();
    std::fs::write(&folded, text).unwrap();
    let other = file(&dir, "other.rs", 3);
    let (engine, rx) = spawn();
    engine
        .handle
        .command("set foldmethod=indent foldlevelstart=0")
        .unwrap();
    common::open_file(&engine.handle, &other).unwrap();

    engine
        .handle
        .open_file_at(&folded, Some(15), ReviewOpenTarget::Current, &[], 1)
        .unwrap();
    assert!(answered(&engine, &rx, 1));
    assert_eq!(state(&engine).1, 15);
    assert_eq!(eval(&engine, "foldclosed(15)").as_i64(), Some(-1), "opened");

    engine.handle.command("normal! zM").unwrap();
    assert!(eval(&engine, "foldclosed(25)").as_i64().unwrap() > 0);
    engine
        .handle
        .open_file_at(&folded, Some(25), ReviewOpenTarget::Current, &[], 2)
        .unwrap();
    assert!(answered(&engine, &rx, 2));
    assert_eq!(state(&engine).1, 25);
    assert_eq!(eval(&engine, "foldclosed(25)").as_i64(), Some(-1), "shown");
}

/// A float showing the file is no window to enter: the file opens where
/// the target names.
#[test]
fn a_float_showing_the_file_is_not_entered() {
    let dir = ScratchDir::resolved("open-at-float").unwrap();
    let path = file(&dir, "floated.rs", 20);
    let (engine, rx) = spawn();
    common::open_file(&engine.handle, &path).unwrap();
    engine.handle.command("enew").unwrap();
    engine
        .handle
        .command(
            "lua vim.api.nvim_open_win(vim.fn.bufnr('#'), false, \
             { relative = 'editor', row = 1, col = 1, \
             width = 20, height = 5 })",
        )
        .unwrap();
    let editor = current_window(&engine);

    engine
        .handle
        .open_file_at(&path, Some(9), ReviewOpenTarget::Current, &[], 1)
        .unwrap();

    assert!(answered(&engine, &rx, 1));
    assert_eq!(current_window(&engine), editor);
    assert_eq!(state(&engine).1, 9);
}

/// A window on another tab showing the file is no window to enter: the
/// file opens on the tab the person is on.
#[test]
fn a_window_on_another_tab_is_not_entered() {
    let dir = ScratchDir::resolved("open-at-tab").unwrap();
    let path = file(&dir, "tabbed.rs", 20);
    let (engine, rx) = spawn();
    common::open_file(&engine.handle, &path).unwrap();
    engine.handle.command("tabnew").unwrap();
    let editor = current_window(&engine);

    engine
        .handle
        .open_file_at(&path, Some(9), ReviewOpenTarget::Current, &[], 1)
        .unwrap();

    assert!(answered(&engine, &rx, 1));
    assert_eq!(current_window(&engine), editor);
    assert_eq!(state(&engine), (path, 9, 1));
}

/// The file opens in place over a buffer nvim can leave: a modified one
/// with `hidden` set, with `bufhidden=hide`, or in a second window, and an
/// unmodified one under `nohidden`.
#[test]
fn a_modified_buffer_nvim_can_hide_is_opened_over() {
    for (setup, windows) in [
        ("set hidden", 1),
        ("set nohidden | setlocal bufhidden=hide", 1),
        ("set nohidden | split", 2),
        ("set nohidden | setlocal nomodified", 1),
    ] {
        let dir = ScratchDir::resolved("open-at-hidden").unwrap();
        let kept = file(&dir, "kept.rs", 3);
        let other = file(&dir, "other.rs", 30);
        let (engine, rx) = spawn();
        common::open_file(&engine.handle, &kept).unwrap();
        engine.handle.command("call setline(1, 'edited')").unwrap();
        engine.handle.command(setup).unwrap();

        engine
            .handle
            .open_file_at(&other, Some(12), ReviewOpenTarget::Current, &[], 1)
            .unwrap();

        assert!(answered(&engine, &rx, 1), "{setup}");
        assert_eq!(state(&engine), (other, 12, windows), "{setup}");
    }
}

/// Asked from a sidebar view claims, the file opens in an ordinary window
/// and the sidebar keeps its buffer.
#[test]
fn a_file_asked_for_from_a_sidebar_opens_beside_it() {
    let dir = ScratchDir::resolved("open-at-sidebar").unwrap();
    let path = file(&dir, "asked.rs", 20);
    let (engine, rx) = spawn();
    engine.handle.command("vsplit | enew | file agent").unwrap();
    let sidebar = current_window(&engine);

    engine
        .handle
        .open_file_at(&path, Some(5), ReviewOpenTarget::Current, &[sidebar], 1)
        .unwrap();

    assert!(answered(&engine, &rx, 1));
    assert_ne!(current_window(&engine), sidebar);
    assert_eq!(state(&engine), (path, 5, 2));
    assert!(eval(&engine, "bufwinnr('agent')").as_i64().unwrap() > 0);
}

/// Every open that cannot happen is answered, says why, and leaves nvim
/// at no prompt: a file that does not exist, one whose path is as long as
/// a location keeps, a `BufReadCmd` that raises, and a path the
/// hidden-buffer rules refuse. A file that does not exist
/// is answered with no window and leaves the cursor where it was, a
/// sidebar included. A modified buffer nvim cannot hide keeps its window
/// and the file opens in a split, with no `E37`.
#[test]
fn an_open_that_cannot_happen_says_why_and_leaves_no_prompt() {
    let dir = ScratchDir::resolved("open-at-refused").unwrap();
    let kept = file(&dir, "kept.rs", 3);
    let other = file(&dir, "other.rs", 30);
    let raising = file(&dir, "raising.rs", 3);
    let gone = dir.join("gone.rs").to_string_lossy().into_owned();
    let (engine, rx) = spawn();
    common::open_file(&engine.handle, &kept).unwrap();
    engine.handle.command("vsplit | enew | file agent").unwrap();
    let sidebar = current_window(&engine);

    engine
        .handle
        .open_file_at(&gone, Some(2), ReviewOpenTarget::Current, &[sidebar], 1)
        .unwrap();
    assert_eq!(answer(&rx, 1), Some(None));
    assert_eq!(current_window(&engine), sidebar);
    // the message keeps its end where the path is wider than the line
    let said = messages(&engine);
    assert!(said.contains("gone.rs does not exist"), "{said}");
    assert!(
        !eval(&engine, "v:errmsg")
            .as_str()
            .unwrap_or_default()
            .contains("does not exist"),
        "a file the question asks to create is no error"
    );
    assert!(!at_a_prompt(&engine));
    let long = format!(
        "{}/{}",
        dir.to_string_lossy(),
        vec!["a".repeat(200); 19].join("/")
    );
    assert!(long.len() <= 4096, "the longest path a location keeps");
    engine
        .handle
        .open_file_at(&long, Some(2), ReviewOpenTarget::Current, &[sidebar], 5)
        .unwrap();
    assert_eq!(answer(&rx, 5), Some(None));
    assert!(!at_a_prompt(&engine), "a path at the bound");
    let wide = dir
        .join(vec!["文".repeat(80); 4].join("/"))
        .to_string_lossy()
        .into_owned();
    engine
        .handle
        .open_file_at(&wide, Some(2), ReviewOpenTarget::Current, &[sidebar], 7)
        .unwrap();
    assert_eq!(answer(&rx, 7), Some(None));
    assert!(!at_a_prompt(&engine), "a path of double-width characters");
    assert_eq!(
        eval(
            &engine,
            "strdisplaywidth(split(execute('messages'), \"\\n\")[-1]) < &columns"
        )
        .as_i64(),
        Some(1),
        "the message keeps its end within one line"
    );
    engine.handle.command("close").unwrap();
    assert_eq!(state(&engine).0, kept);

    engine
        .handle
        .command("autocmd BufReadCmd *raising.rs error('no reader for this file')")
        .unwrap();
    engine
        .handle
        .open_file_at(&raising, Some(2), ReviewOpenTarget::Current, &[], 2)
        .unwrap();
    assert!(answered(&engine, &rx, 2));
    assert!(messages(&engine).contains("no reader for this file"));
    assert!(!at_a_prompt(&engine));

    let trailing = format!("{}/", dir.to_string_lossy());
    let refused = engine
        .handle
        .open_file_at(&trailing, Some(1), ReviewOpenTarget::Current, &[], 3);
    assert!(matches!(
        refused,
        Err(view_engine::handle::EngineError::UnusablePath { .. })
    ));
    assert!(messages(&engine).contains("cannot be opened"));
    let refused = engine.handle.open_file_at(
        &format!("{long}/"),
        Some(1),
        ReviewOpenTarget::Current,
        &[],
        6,
    );
    assert!(refused.is_err());
    assert!(!at_a_prompt(&engine), "a refused path at the bound");

    common::open_file(&engine.handle, &kept).unwrap();
    engine.handle.command("set nohidden").unwrap();
    engine
        .handle
        .command("only | call setline(1, 'edited')")
        .unwrap();
    let edited = current_window(&engine);
    engine
        .handle
        .open_file_at(&other, Some(12), ReviewOpenTarget::Current, &[], 4)
        .unwrap();
    assert!(answered(&engine, &rx, 4));
    assert_eq!(state(&engine), (other, 12, 2));
    assert!(!messages(&engine).contains("E37"), "{}", messages(&engine));
    assert!(!at_a_prompt(&engine));
    let kept_text = engine
        .handle
        .request(
            "nvim_eval",
            vec![Value::from(format!(
                "getbufline(winbufnr(win_id2win({})), 1)",
                edited.0
            ))],
        )
        .unwrap();
    assert_eq!(kept_text, Value::Array(vec![Value::from("edited")]));
}
