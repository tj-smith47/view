//! What a live nvim does when it is told the window gained or lost focus
//! (`EngineHandle::set_focus`): the autocommands it fires and the files it
//! leaves unread. And what the check a gain is followed by
//! (`EngineHandle::checktime_shown`) does with a file changed elsewhere.
//!
//! Unix only: the second UI attaches over the engine's Unix socket.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;
use std::sync::mpsc::{self, Receiver};

use rmpv::Value;
use view_core::msg::{CheckTimeOutcome, Msg};
use view_engine::process::{AttachTarget, Engine, EngineAddr, EngineConfig};
use view_test_support::{settle_mtime, ScratchDir};

/// Counts each focus autocommand in a global of its own.
const COUNT_FOCUS: &str = "vim.g.gained = 0 vim.g.lost = 0
vim.api.nvim_create_autocmd('FocusGained', { callback = function()
  vim.g.gained = vim.g.gained + 1
end })
vim.api.nvim_create_autocmd('FocusLost', { callback = function()
  vim.g.lost = vim.g.lost + 1
end })";

fn lua(engine: &Engine, chunk: &str) -> Value {
    engine
        .handle
        .request_timeout(
            "nvim_exec_lua",
            vec![Value::from(chunk), Value::Array(vec![])],
            common::rpc_deadline(),
        )
        .unwrap()
}

/// How often each focus autocommand has fired: gains, then losses. A
/// request is answered after every notification sent ahead of it on its
/// connection.
fn fired(engine: &Engine) -> (i64, i64) {
    let counts = lua(engine, "return { vim.g.gained, vim.g.lost }");
    let counts = counts.as_array().unwrap();
    (counts[0].as_i64().unwrap(), counts[1].as_i64().unwrap())
}

fn first_line(engine: &Engine) -> String {
    lua(
        engine,
        "return vim.api.nvim_buf_get_lines(0, 0, 1, false)[1]",
    )
    .as_str()
    .unwrap()
    .to_owned()
}

/// An attached engine counting its focus autocommands.
fn attached() -> Engine {
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    lua(&engine, COUNT_FOCUS);
    engine
}

/// `engine` editing a scratch file holding `original`, with a later
/// modification time than a write made now would share.
fn editing(engine: &Engine, dir: &ScratchDir) -> std::path::PathBuf {
    let path = dir.path().join("watched.txt");
    std::fs::write(&path, "original\n").unwrap();
    edit(engine, &path);
    settle_mtime();
    path
}

fn edit(engine: &Engine, path: &Path) {
    engine
        .handle
        .request_timeout(
            "nvim_cmd",
            vec![
                Value::Map(vec![
                    (Value::from("cmd"), Value::from("edit")),
                    (
                        Value::from("args"),
                        Value::Array(vec![Value::from(path.to_string_lossy().as_ref())]),
                    ),
                ]),
                Value::Map(vec![]),
            ],
            common::rpc_deadline(),
        )
        .unwrap();
}

/// An attached engine whose answers to a check arrive on the receiver.
fn checking() -> (Engine, Receiver<Msg>) {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(256);
    let _ = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    lua(&engine, COUNT_FOCUS);
    (engine, rx)
}

/// What the check numbered `request_id` answered, path by path.
fn reply(rx: &Receiver<Msg>, request_id: u64) -> Vec<(std::path::PathBuf, CheckTimeOutcome)> {
    loop {
        match rx.recv_timeout(common::rpc_deadline()) {
            Ok(Msg::CheckTimeReply {
                request_id: id,
                results,
            }) if id == request_id => return results,
            Ok(_) => {}
            Err(e) => panic!("check {request_id} was never answered: {e}"),
        }
    }
}

/// The check over every shown buffer, answered.
fn shown(
    engine: &Engine,
    rx: &Receiver<Msg>,
    request_id: u64,
) -> Vec<(std::path::PathBuf, CheckTimeOutcome)> {
    engine.handle.checktime_shown(request_id).unwrap();
    reply(rx, request_id)
}

fn unsaved(engine: &Engine) {
    lua(
        engine,
        "vim.api.nvim_buf_set_lines(0, 0, 1, false, { 'unsaved' })",
    );
}

#[test]
fn each_focus_call_fires_its_autocommand_once() {
    let engine = attached();
    engine.handle.set_focus(false).unwrap();
    assert_eq!(fired(&engine), (0, 1));
    engine.handle.set_focus(true).unwrap();
    assert_eq!(fired(&engine), (1, 1));
    // nvim keeps no focus state to compare a call against, so a repeat
    // fires again, as a repeated report does in its own terminal UI
    engine.handle.set_focus(true).unwrap();
    assert_eq!(fired(&engine), (2, 1));
}

/// nvim's own check asks about unsaved text in a prompt that holds every
/// request behind it, so the focus call runs none: a request sent behind a
/// gain is answered, and neither buffer was read again.
#[test]
fn a_focus_call_reads_no_file_and_asks_nothing() {
    let dir = ScratchDir::new("focus-noread").unwrap();
    let engine = attached();
    let path = editing(&engine, &dir);
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    engine.handle.set_focus(true).unwrap();
    assert_eq!(first_line(&engine), "original");
    unsaved(&engine);
    engine.handle.set_focus(true).unwrap();
    assert_eq!(first_line(&engine), "unsaved");
    assert_eq!(
        lua(&engine, "return vim.api.nvim_get_mode().blocking"),
        Value::from(false)
    );
    assert_eq!(fired(&engine), (2, 0));
}

/// The autocommands run for the current buffer with no modeline pass, as
/// nvim's own focus call runs them.
#[test]
fn a_focus_call_matches_the_current_buffers_name_and_reads_no_modeline() {
    let dir = ScratchDir::new("focus-pattern").unwrap();
    let engine = attached();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "text\n# vim: set shiftwidth=7 :\n").unwrap();
    edit(&engine, &path);
    lua(
        &engine,
        "vim.g.md = 0 vim.g.rs = 0 vim.o.shiftwidth = 3 vim.bo.shiftwidth = 3
for _, kind in ipairs({ 'md', 'rs' }) do
  vim.api.nvim_create_autocmd('FocusGained', { pattern = '*.' .. kind,
    callback = function() vim.g[kind] = vim.g[kind] + 1 end })
end",
    );
    engine.handle.set_focus(true).unwrap();
    let seen = lua(&engine, "return { vim.g.md, vim.g.rs, vim.bo.shiftwidth }");
    assert_eq!(
        seen,
        Value::Array(vec![Value::from(1), Value::from(0), Value::from(3)])
    );
}

/// What nvim's own focus call does on a gain beside the autocommand and
/// the check: a `VimResume` owed after `:suspend` fires, and the UI that
/// gained focus is the one `:detach` acts on.
#[test]
fn a_gain_fires_a_resume_that_is_owed_and_makes_its_ui_the_current_one() {
    let engine = attached();
    lua(
        &engine,
        "vim.g.resumed = 0
vim.api.nvim_create_autocmd('VimResume', { callback = function()
  vim.g.resumed = vim.g.resumed + 1
end })
vim.cmd('suspend')",
    );
    engine.handle.set_focus(false).unwrap();
    assert_eq!(lua(&engine, "return vim.g.resumed"), Value::from(0));
    engine.handle.set_focus(true).unwrap();
    assert_eq!(lua(&engine, "return vim.g.resumed"), Value::from(1));

    let Some(EngineAddr::Socket(sock)) = engine.addr() else {
        panic!("a local engine has a socket");
    };
    let target = AttachTarget::new(EngineAddr::Socket(sock.clone()), true);
    let second = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
    second
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    // the UI attached last is the current one until another gains focus
    engine.handle.set_focus(true).unwrap();
    let _ = fired(&engine);
    let left = lua(&second, "vim.cmd('detach') return #vim.api.nvim_list_uis()");
    assert_eq!(left, Value::from(1), "the first UI was the one detached");
}

/// The check a gain is followed by reads a buffer with nothing unsaved
/// again, whatever `autoread` says, and names the path it looked at.
#[test]
fn the_shown_check_reloads_a_buffer_with_nothing_unsaved_whatever_autoread_says() {
    for autoread in [true, false] {
        let dir = ScratchDir::new("focus-shown-reload").unwrap();
        let (engine, rx) = checking();
        lua(&engine, &format!("vim.o.autoread = {autoread}"));
        let path = editing(&engine, &dir);
        std::fs::write(&path, "changed elsewhere\n").unwrap();
        let answer = shown(&engine, &rx, 1);
        assert_eq!(
            answer,
            [(
                path.canonicalize().unwrap(),
                CheckTimeOutcome::HandledSilently
            )],
            "autoread {autoread}"
        );
        assert_eq!(first_line(&engine), "changed elsewhere");
        assert_eq!(lua(&engine, "return vim.bo.modified"), Value::from(false));
    }
}

/// Unsaved text over a changed file is answered as a conflict, for view's
/// own question: nvim asks nothing, keeps the text, and answers the next
/// request. A second check of the same change, by path as the watcher
/// sends it or over the shown buffers again, finds it handled.
#[test]
fn the_shown_check_answers_a_conflict_once_and_leaves_nvim_asking_nothing() {
    let dir = ScratchDir::new("focus-shown-conflict").unwrap();
    let (engine, rx) = checking();
    let path = editing(&engine, &dir);
    let real = path.canonicalize().unwrap();
    unsaved(&engine);
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    assert_eq!(
        shown(&engine, &rx, 1),
        [(real.clone(), CheckTimeOutcome::Conflict)]
    );
    assert_eq!(first_line(&engine), "unsaved");
    assert_eq!(
        lua(&engine, "return vim.api.nvim_get_mode().blocking"),
        Value::from(false)
    );
    let name = real.to_string_lossy().into_owned();
    engine
        .handle
        .checktime(2, std::slice::from_ref(&name), false)
        .unwrap();
    assert_eq!(
        reply(&rx, 2),
        [(real.clone(), CheckTimeOutcome::HandledSilently)],
        "the watcher's check behind the gain's"
    );
    assert_eq!(
        shown(&engine, &rx, 3),
        [(real, CheckTimeOutcome::HandledSilently)],
        "a second gain"
    );
}

/// A key sent straight behind the gain and its check is the motion it
/// always is, and the check still answers the conflict.
#[test]
fn a_key_sent_behind_the_gain_moves_the_cursor_and_the_check_still_answers() {
    let dir = ScratchDir::new("focus-shown-key").unwrap();
    let (engine, rx) = checking();
    let path = editing(&engine, &dir);
    unsaved(&engine);
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    engine.handle.set_focus(true).unwrap();
    engine.handle.checktime_shown(1).unwrap();
    engine.handle.input("l").unwrap();
    assert_eq!(
        reply(&rx, 1),
        [(path.canonicalize().unwrap(), CheckTimeOutcome::Conflict)]
    );
    assert_eq!(first_line(&engine), "unsaved");
    assert_eq!(lua(&engine, "return vim.fn.col('.')"), Value::from(2));
}

/// The other order: the watcher's check finds the conflict, and the gain's
/// check behind it finds the change handled.
#[test]
fn the_shown_check_behind_the_watchers_finds_the_change_handled() {
    let dir = ScratchDir::new("focus-shown-second").unwrap();
    let (engine, rx) = checking();
    let path = editing(&engine, &dir);
    let real = path.canonicalize().unwrap();
    unsaved(&engine);
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    let name = real.to_string_lossy().into_owned();
    engine
        .handle
        .checktime(1, std::slice::from_ref(&name), false)
        .unwrap();
    assert_eq!(reply(&rx, 1), [(real.clone(), CheckTimeOutcome::Conflict)]);
    assert_eq!(
        shown(&engine, &rx, 2),
        [(real, CheckTimeOutcome::HandledSilently)]
    );
    assert_eq!(first_line(&engine), "unsaved");
}

/// What the check leaves out: a path that became a pipe, which nothing
/// may open, a buffer for a file not written yet, a buffer no window
/// shows, and a buffer that is no file's.
#[test]
fn the_shown_check_names_only_regular_files_a_window_shows() {
    let dir = ScratchDir::new("focus-shown-set").unwrap();
    let (engine, rx) = checking();
    let hidden = dir.path().join("hidden.txt");
    std::fs::write(&hidden, "hidden original\n").unwrap();
    edit(&engine, &hidden);
    let piped = editing(&engine, &dir);
    lua(&engine, "vim.cmd('new') vim.bo.buftype = 'nofile'");
    let unwritten = dir.path().join("unwritten.txt");
    engine
        .handle
        .request_timeout(
            "nvim_exec_lua",
            vec![
                Value::from("vim.cmd.split(...)"),
                Value::Array(vec![Value::from(unwritten.to_string_lossy().as_ref())]),
            ],
            common::rpc_deadline(),
        )
        .unwrap();
    std::fs::write(&hidden, "hidden changed\n").unwrap();
    std::fs::remove_file(&piped).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&piped)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo refused to create the pipe");
    assert_eq!(shown(&engine, &rx, 1), []);
    let hidden_text = lua(
        &engine,
        "return vim.api.nvim_buf_get_lines(vim.fn.bufnr('hidden.txt'), 0, 1, false)[1]",
    );
    assert_eq!(hidden_text, Value::from("hidden original"));
}

#[test]
fn each_attached_ui_reports_its_own_focus() {
    let engine = attached();
    let Some(EngineAddr::Socket(sock)) = engine.addr() else {
        panic!("a local engine has a socket");
    };
    let target = AttachTarget::new(EngineAddr::Socket(sock.clone()), true);
    let second = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
    second
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    second.handle.set_focus(false).unwrap();
    let _ = lua(&second, "return 0");
    assert_eq!(fired(&engine), (0, 1), "the second view's loss fires");
    engine.handle.set_focus(false).unwrap();
    assert_eq!(fired(&engine), (0, 2), "nvim fires for each view's report");
    second.handle.set_focus(true).unwrap();
    let _ = lua(&second, "return 0");
    assert_eq!(fired(&engine), (1, 2));
}

/// tmux reports the pane's focus the moment reports are asked for, which
/// is before view attaches. The autocommand needs no attached UI.
#[test]
fn a_focus_call_before_the_ui_attaches_fires_its_autocommand() {
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    lua(&engine, COUNT_FOCUS);
    engine.handle.set_focus(true).unwrap();
    engine.handle.set_focus(false).unwrap();
    assert_eq!(fired(&engine), (1, 1));
}
