//! Live-nvim proof of `SHOW_REPORT_CHUNK`: which buffer and window a report
//! lands in, and what is left once its tab is closed, are state only a run
//! against nvim decides.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use view_engine::handle::EngineHandle;
use view_engine::process::{Engine, EngineConfig};

fn lines(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

/// Shows `words` and waits for the notify to run: a request on the same
/// channel is ordered behind it.
fn show(handle: &EngineHandle, words: &[&str]) {
    handle.show_report(&lines(words)).unwrap();
    let _ = handle.eval_str("1").unwrap();
}

fn eval(handle: &EngineHandle, expr: &str) -> String {
    handle.eval_str(expr).unwrap()
}

/// Every buffer named `view://doctor`, as a list of handles.
const REPORT_BUFS: &str =
    "string(filter(range(1, bufnr('$')), {_, b -> bufexists(b) && bufname(b) ==# 'view://doctor'}))";

#[test]
fn a_report_opens_in_one_read_only_buffer_and_tab_that_q_closes() {
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let handle = &engine.handle;
    handle.command(":call setline(1, ['my own text'])").unwrap();
    handle.command(":set number relativenumber").unwrap();
    let own_win = eval(handle, "win_getid()");
    let own_buf = eval(handle, "bufnr('%')");

    show(handle, &["first report", "line two"]);
    assert_eq!(eval(handle, "tabpagenr('$')"), "2", "a tab of its own");
    assert_eq!(eval(handle, "bufname('%')"), "view://doctor");
    let buf = eval(handle, "bufnr('%')");
    assert_eq!(eval(handle, "&buftype"), "nofile");
    assert_eq!(eval(handle, "&modifiable"), "0");
    assert_eq!(eval(handle, "&modified"), "0");
    assert_eq!(eval(handle, "&buflisted"), "0");
    assert_eq!(eval(handle, "&swapfile"), "0");
    assert_eq!(eval(handle, "&filetype"), "");
    assert_eq!(eval(handle, "line('.')"), "1");
    for option in ["wrap", "linebreak", "breakindent"] {
        assert_eq!(eval(handle, &format!("&l:{option}")), "1", "{option}");
    }
    for option in ["number", "relativenumber"] {
        assert_eq!(eval(handle, &format!("&l:{option}")), "0", "{option}");
    }

    // a second report, asked for from another tab, replaces the text and
    // goes to the window already showing it
    handle.command(":normal! G").unwrap();
    handle.command(":tabfirst").unwrap();
    show(handle, &["second report", "b", "c"]);
    assert_eq!(eval(handle, REPORT_BUFS), format!("[{buf}]"), "one buffer");
    assert_eq!(eval(handle, "tabpagenr('$')"), "2", "no second tab");
    assert_eq!(eval(handle, "tabpagenr()"), "2", "moved to the report");
    assert_eq!(eval(handle, "bufnr('%')"), buf);
    assert_eq!(
        eval(handle, "string(getline(1, '$'))"),
        "['second report', 'b', 'c']"
    );
    assert_eq!(eval(handle, "line('.')"), "1");
    assert_eq!(eval(handle, "&modifiable"), "0");

    // the person's own window and text are left as they were
    assert_eq!(
        eval(handle, &format!("string(getbufline({own_buf}, 1, '$'))")),
        "['my own text']"
    );
    assert_eq!(eval(handle, &format!("win_id2tabwin({own_win})[0]")), "1");

    handle.command(":q").unwrap();
    assert_eq!(eval(handle, "tabpagenr('$')"), "1", ":q closes the tab");
    assert_eq!(eval(handle, REPORT_BUFS), "[]", "the buffer is wiped");
    assert_eq!(eval(handle, "win_getid()"), own_win);

    show(handle, &["third report"]);
    let fresh = eval(handle, "bufnr('%')");
    assert_ne!(fresh, buf, "a fresh buffer");
    assert_eq!(eval(handle, "bufname('%')"), "view://doctor");
    assert_eq!(eval(handle, "tabpagenr('$')"), "2");
    assert_eq!(eval(handle, "string(getline(1, '$'))"), "['third report']");
}
