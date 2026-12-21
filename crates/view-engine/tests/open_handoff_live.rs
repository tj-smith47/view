//! Live-nvim check of `EngineHandle::register_open_handoff`: `:e`, `:tabe`,
//! `:sp` and `gf` on a picture or a video reach view as one path and leave
//! the editor where it was. A path that does not exist, a name that is only
//! an extension, a background load, and a file a handler of the config's
//! own claims all stay nvim's.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use rmpv::Value;
use view_core::grid::{Grid, GridOp};
use view_core::msg::Msg;
use view_engine::damage::DamagePump;
use view_engine::process::{Engine, EngineConfig};
use view_engine::ui_events::UiEvent;
use view_test_support::ScratchDir;

/// How long a hand-off that is not coming is waited for.
const QUIET: Duration = Duration::from_millis(300);

/// How long a callback's word that is coming is waited for.
const SETTLED: Duration = Duration::from_secs(10);

fn scratch_root(label: &str) -> ScratchDir {
    let root = ScratchDir::resolved(&format!("open-handoff-{label}")).expect("create test root");
    for (name, body) in [
        ("A.txt", "pic.png\n"),
        ("B.txt", "b\n"),
        ("pic.png", "not a picture\n"),
        ("SHOT.PNG", "not a picture\n"),
        ("clip.mkv", "not a video\n"),
        (".png", "a name that is only an extension\n"),
    ] {
        std::fs::write(root.join(name), body).expect("write a fixture file");
    }
    root
}

/// An engine in `root` with the hand-off registered for the classes given,
/// showing `A.txt` with `B.txt` as its alternate.
fn spawn(root: &Path, image: bool, media: bool) -> (Engine, Receiver<Msg>) {
    spawn_in(root, Some((image, media)))
}

/// An engine in `root`, with the hand-off registered for the `(image,
/// media)` classes when given, showing `A.txt` with `B.txt` as its
/// alternate.
fn spawn_in(root: &Path, handoff: Option<(bool, bool)>) -> (Engine, Receiver<Msg>) {
    let (engine, rx, _pump) = spawn_with(root, handoff, view_engine::UI_EXT_OPTIONS, (80, 24));
    (engine, rx)
}

/// [`spawn_in`] attached with `surfaces` on a screen `(columns, rows)`
/// in size, with the pump that holds what nvim draws.
fn spawn_with(
    root: &Path,
    handoff: Option<(bool, bool)>,
    surfaces: &[&str],
    (columns, rows): (u16, u16),
) -> (Engine, Receiver<Msg>, DamagePump) {
    let mut engine = Engine::spawn(EngineConfig::isolated()).expect("spawn engine");
    let (tx, rx) = mpsc::sync_channel(4096);
    let (pump, _cutover) = engine.start_pump(tx);
    engine.handle.ui_attach(columns, rows, surfaces).unwrap();
    if let Some((image, media)) = handoff {
        engine.handle.register_open_handoff(image, media).unwrap();
    }
    command(&engine, &format!("cd {}", root.display()));
    command(&engine, "edit B.txt");
    command(&engine, "edit A.txt");
    (engine, rx, pump)
}

/// `name`, a path under the root written with `/`, in this platform's own
/// separator, as nvim gives a buffer's name back.
fn native(name: &str) -> String {
    name.replace('/', std::path::MAIN_SEPARATOR_STR)
}

/// How an autocommand names `name` under `root`: `<afile>` as the buffer's
/// name and `<amatch>` as the full path, which nvim on Windows writes with
/// backslashes and with forward slashes in turn.
fn spelled(root: &Path, name: &str) -> (String, String) {
    let full = root.join(name).display().to_string();
    if cfg!(windows) {
        (full.replace('/', "\\"), full.replace('\\', "/"))
    } else {
        (full.clone(), full)
    }
}

fn command(engine: &Engine, line: &str) {
    timed(engine, "nvim_command", vec![Value::from(line)]);
}

/// Sends `method` and returns nvim's answer. A request nvim does not answer
/// in time, as under a prompt nothing types at, fails the test with the
/// method and the first line of its first argument.
fn timed(engine: &Engine, method: &str, params: Vec<Value>) -> Value {
    let first = params
        .first()
        .and_then(Value::as_str)
        .map(|arg| arg.lines().next().unwrap_or_default().to_owned());
    engine
        .handle
        .request_timeout(method, params, common::rpc_deadline_for(4))
        .unwrap_or_else(|err| panic!("{method} {first:?}: {err:?}"))
}

/// What the editor shows once every callback queued so far has run: the
/// current buffer's tail, the alternate's, the listed buffers' tails, and
/// the window and tab counts.
#[derive(Debug, PartialEq, Eq)]
struct Shown {
    current: String,
    alternate: String,
    listed: Vec<String>,
    windows: u64,
    tabs: u64,
}

fn shown(engine: &Engine) -> Shown {
    let reply = lua(
        engine,
        "local done = false
        vim.schedule(function() done = true end)
        vim.wait(5000, function() return done end)
        local listed = {}
        for _, b in ipairs(vim.fn.getbufinfo({ buflisted = 1 })) do
          listed[#listed + 1] = vim.fn.fnamemodify(b.name, ':t')
        end
        return { vim.fn.expand('%:t'), vim.fn.expand('#:t'), listed,
          vim.fn.winnr('$'), vim.fn.tabpagenr('$') }",
    );
    let fields = reply.as_array().expect("a list");
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    Shown {
        current: text(&fields[0]),
        alternate: text(&fields[1]),
        listed: fields[2].as_array().unwrap().iter().map(text).collect(),
        windows: fields[3].as_u64().unwrap(),
        tabs: fields[4].as_u64().unwrap(),
    }
}

/// Every path handed over until `within` passes with nothing more.
fn handed(rx: &Receiver<Msg>, within: Duration) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    while let Ok(msg) = rx.recv_timeout(view_test_support::host_deadline(within)) {
        if let Msg::OpenHandedOver { path, .. } = msg {
            paths.push(path);
        }
    }
    paths
}

fn as_it_was() -> Shown {
    Shown {
        current: "A.txt".into(),
        alternate: "B.txt".into(),
        listed: vec!["B.txt".into(), "A.txt".into()],
        windows: 1,
        tabs: 1,
    }
}

#[test]
fn every_edit_of_a_picture_or_a_video_reaches_view_and_leaves_the_editor_as_it_was() {
    let root = scratch_root("edits");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    command(&engine, "tabnew");
    command(&engine, "tabprevious");
    let start = Shown {
        tabs: 2,
        listed: vec!["B.txt".into(), "A.txt".into(), String::new()],
        ..as_it_was()
    };
    assert_eq!(shown(&engine), start);
    for (line, file) in [
        ("edit pic.png", "pic.png"),
        ("edit SHOT.PNG", "SHOT.PNG"),
        ("edit clip.mkv", "clip.mkv"),
        ("tabedit pic.png", "pic.png"),
        ("split pic.png", "pic.png"),
        ("vsplit clip.mkv", "clip.mkv"),
        ("normal! gg0gf", "pic.png"),
    ] {
        command(&engine, line);
        let after = shown(&engine);
        let paths = handed(&rx, QUIET);
        assert_eq!(paths, [root.join(file)], "{line}");
        assert_eq!(after, start, "{line}");
        assert_eq!(
            eval(&engine, "tabpagenr()").as_u64(),
            Some(1),
            "{line} left the cursor on another tab"
        );
    }
}

#[test]
fn two_edits_in_one_tick_go_back_to_the_buffer_the_first_left() {
    let root = scratch_root("tick");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    command(&engine, "edit pic.png | edit clip.mkv");
    assert_eq!(shown(&engine), as_it_was());
    assert_eq!(
        handed(&rx, QUIET),
        [root.join("pic.png"), root.join("clip.mkv")]
    );
}

#[test]
fn a_picture_that_does_not_exist_is_a_new_buffer_that_writes() {
    let root = scratch_root("new");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    command(&engine, "edit new.png");
    let after = shown(&engine);
    assert!(
        handed(&rx, QUIET).is_empty(),
        "a missing file was handed over"
    );
    assert_eq!(after.current, "new.png");
    command(&engine, "write");
    assert!(root.join("new.png").is_file(), ":w wrote no new.png");
}

#[test]
fn a_class_turned_off_and_a_handler_of_the_config_keep_the_file() {
    let root = scratch_root("kept");
    let (engine, rx) = spawn(&root, true, false);
    handed(&rx, QUIET);
    command(&engine, "edit clip.mkv");
    let after = shown(&engine);
    assert!(
        handed(&rx, QUIET).is_empty(),
        "media is off, yet clip.mkv was handed over"
    );
    assert_eq!(after.current, "clip.mkv");

    command(&engine, "edit A.txt");
    lua(
        &engine,
        "vim.api.nvim_create_autocmd('BufReadCmd', {
          pattern = '*.png',
          callback = function(args)
            vim.api.nvim_buf_set_lines(args.buf, 0, -1, false, { 'MINE' })
          end,
        })",
    );
    command(&engine, "edit pic.png");
    let after = shown(&engine);
    assert!(
        handed(&rx, QUIET).is_empty(),
        "the config reads *.png itself, yet pic.png was handed over"
    );
    assert_eq!(after.current, "pic.png");
    let line = eval(&engine, "getline(1)");
    assert_eq!(line.as_str(), Some("MINE"));
}

#[test]
fn a_split_made_away_from_the_window_puts_the_cursor_back_in_it() {
    let root = scratch_root("away");
    let (engine, rx) = spawn(&root, true, true);
    command(&engine, "vsplit B.txt");
    command(&engine, "wincmd l");
    handed(&rx, QUIET);
    let before = shown(&engine);
    command(&engine, "topleft vsplit pic.png");
    let after = shown(&engine);
    assert_eq!(handed(&rx, QUIET), [root.join("pic.png")]);
    assert_eq!(after, before);
    let window = eval(&engine, "winnr()");
    assert_eq!(
        window.as_u64(),
        Some(2),
        "the cursor left the window it was in"
    );
}

fn lua(engine: &Engine, chunk: &str) -> Value {
    timed(
        engine,
        "nvim_exec_lua",
        vec![Value::from(chunk), Value::Array(Vec::new())],
    )
}

fn eval(engine: &Engine, expr: &str) -> Value {
    timed(engine, "nvim_eval", vec![Value::from(expr)])
}

#[test]
fn a_name_that_is_only_an_extension_opens_as_text_once() {
    let root = scratch_root("dot");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    lua(
        &engine,
        "vim.g.reads = 0
        vim.api.nvim_create_autocmd('BufReadPost', {
          group = vim.api.nvim_create_augroup('count_reads', {}),
          pattern = '*',
          callback = function() vim.g.reads = vim.g.reads + 1 end,
        })",
    );
    command(&engine, "edit .png");
    let after = shown(&engine);
    assert!(handed(&rx, QUIET).is_empty(), ".png was handed over");
    assert_eq!(
        after,
        Shown {
            current: ".png".into(),
            alternate: "A.txt".into(),
            listed: vec!["B.txt".into(), "A.txt".into(), ".png".into()],
            ..as_it_was()
        }
    );
    assert_eq!(eval(&engine, "g:reads").as_u64(), Some(1), "reads of .png");
    assert_eq!(
        eval(&engine, "[getline(1, '$'), &modified, changenr()]"),
        Value::Array(vec![
            Value::Array(vec![Value::from("a name that is only an extension")]),
            Value::from(0),
            Value::from(0),
        ]),
        "the text, unmodified, with nothing to undo"
    );
}

#[test]
fn a_background_load_reads_the_file_and_hands_nothing_over() {
    let root = scratch_root("bufload");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    lua(
        &engine,
        "vim.g.loaded = vim.fn.bufadd(vim.fn.fnamemodify('pic.png', ':p'))
        vim.fn.bufload(vim.g.loaded)",
    );
    let after = shown(&engine);
    assert!(
        handed(&rx, QUIET).is_empty(),
        "a background load of pic.png was handed over"
    );
    assert_eq!(after.current, "A.txt");
    assert_eq!(
        eval(&engine, "getbufline(g:loaded, 1, '$')"),
        Value::Array(vec![Value::from("not a picture")]),
        "the loaded buffer"
    );
}

#[test]
fn a_plugin_that_draws_pictures_in_a_window_keeps_them() {
    let root = scratch_root("plugin");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    lua(
        &engine,
        "vim.g.drawn = 0
        vim.api.nvim_create_autocmd('BufWinEnter', {
          group = vim.api.nvim_create_augroup('everything', {}),
          pattern = { '*', '*.*' },
          callback = function() end,
        })",
    );
    command(&engine, "edit pic.png");
    let after = shown(&engine);
    assert_eq!(
        handed(&rx, QUIET),
        [root.join("pic.png")],
        "a BufWinEnter on every file kept pic.png"
    );
    assert_eq!(after, as_it_was());

    lua(
        &engine,
        "vim.api.nvim_create_autocmd('BufWinEnter', {
          group = vim.api.nvim_create_augroup('pictures', {}),
          pattern = '*.png',
          callback = function() vim.g.drawn = vim.g.drawn + 1 end,
        })",
    );
    command(&engine, "edit pic.png");
    let after = shown(&engine);
    assert!(
        handed(&rx, QUIET).is_empty(),
        "a plugin draws *.png, yet pic.png was handed over"
    );
    assert_eq!(after.current, "pic.png");
    assert_eq!(eval(&engine, "g:drawn").as_u64(), Some(1), "the plugin ran");
    assert_eq!(eval(&engine, "getline(1)").as_str(), Some("not a picture"));

    command(&engine, "edit A.txt");
    lua(
        &engine,
        "vim.api.nvim_create_autocmd('BufRead', {
          group = vim.api.nvim_create_augroup('videos', {}),
          pattern = '*.mkv',
          callback = function() vim.g.drawn = vim.g.drawn + 1 end,
        })",
    );
    command(&engine, "edit clip.mkv");
    let after = shown(&engine);
    assert!(
        handed(&rx, QUIET).is_empty(),
        "a plugin reads *.mkv, yet clip.mkv was handed over"
    );
    assert_eq!(after.current, "clip.mkv");
    assert_eq!(
        eval(&engine, "g:drawn").as_u64(),
        Some(2),
        "the plugin read it"
    );
}

#[test]
fn an_edit_from_a_buffer_that_wipes_itself_keeps_an_alternate_to_go_back_to() {
    let root = scratch_root("wipe");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    command(&engine, "enew");
    command(&engine, "setlocal bufhidden=wipe");
    command(&engine, "edit pic.png");
    let after = shown(&engine);
    assert_eq!(handed(&rx, QUIET), [root.join("pic.png")]);
    assert_eq!(after, as_it_was());
}

/// Records, in `g:ev`, every event the edit the next `probe` runs fires,
/// as its name, `<afile>` and `<amatch>`, `SwapExists` with the `v:errmsg`
/// its handler reads, and answers a swap file with
/// `g:choice`. Where that is `raise` it raises over the answer already
/// given, and where it is `{answer}!raise` it answers, `!raise` leaving
/// the prompt to answer, and then raises, as many calls deep as a number
/// after `raise` says.
/// Defines `probe(cmd, undofile, plant, ignore)`, which runs `cmd` on a
/// fresh buffer list under `'eventignore'` `ignore` and returns what the
/// edit left: whether it raised, the name, the lines, `'readonly'`, `'ff'`,
/// `'fenc'`, `'binary'`, `b:changedtick`, `undotree().seq_last`, the swap
/// file's extension, `'eventignore'`, `v:errmsg`, the error and the
/// events. The error is the whole message after the `Vim(cmd):` of the
/// command that raised it. `plant` names a swap file to copy `g:swap_keep`
/// to first. `g:turned` is set once the main loop has turned after it.
/// `prepare(plant, ignore)` does what `probe` does before it runs `cmd`,
/// sets `v:errmsg` to `earlier` and clears `:messages`. `messages()` returns
/// `:messages`. `shows()` returns what a typed edit left: the name, the
/// lines, `'readonly'`, `'modified'`, the swap file's extension,
/// `v:errmsg`, `:messages`, the events and the screen.
/// `loaded(name)` loads `name` in the background and returns whether that
/// raised, whether the buffer is loaded, its lines, `'readonly'`, the
/// error and the events. `settled()` returns the events fired since, by
/// the main loop between two requests, and wipes the buffer list. A file
/// named `.png` has the filetype `pngtext`, so `FileType` fires on every
/// read.
const PROBE: &str = "\
local swp, und = ...
vim.o.directory = swp .. '//'
vim.o.undodir = und
vim.o.updatecount = 200
vim.o.swapfile = true
vim.o.fileformats = 'unix,dos'
vim.o.fileencodings = 'ucs-bom,utf-8,latin1'
vim.filetype.add({ filename = { ['.png'] = 'pngtext' } })
local group = vim.api.nvim_create_augroup('recorder', {})
local function raise(depth)
  if depth <= 1 then
    error('the swap handler raised')
  end
  raise(depth - 1)
  return depth
end
local timing = { SafeState = true, SafeStateAgain = true, CursorHold = true,
  CursorHoldI = true, CursorMoved = true, CursorMovedC = true,
  ModeChanged = true, UIEnter = true, UILeave = true, VimLeave = true,
  VimLeavePre = true, Signal = true, ChanInfo = true, ChanOpen = true,
  Progress = true }
for _, event in ipairs(vim.fn.getcompletion('', 'event')) do
  -- a `*Cmd` handler would replace the read it records
  if not timing[event] and event:match('^%u') and not event:match('Cmd$') then
    vim.api.nvim_create_autocmd(event, {
      group = group,
      pattern = '*',
      callback = function(args)
        local answer, bang, depth =
          vim.g.choice:match('^(%a?)(!?)raise(%d*)$')
        if event == 'SwapExists' and answer then
          if bang == '!' then
            vim.v.swapchoice = answer
          end
          raise(tonumber(depth) or 1)
        elseif event == 'SwapExists' then
          vim.v.swapchoice = vim.g.choice
        end
        local seen = vim.g.ev
        seen[#seen + 1] = event .. ' <' .. args.file .. '> <'
          .. args.match .. '>'
          .. (event == 'SwapExists' and ' ' .. vim.v.errmsg or '')
        vim.g.ev = seen
      end,
    })
  end
end
vim.g.ev = {}
vim.g.choice = ''
local recorded = 0
-- each engine keeps its swap files in a directory of its own
local function unswapped(text)
  return (text:gsub('swp%-view', 'swp-nvim'))
end
-- the throwpoint before the message names the autocommand that raised it,
-- which is the hand-off's `BufReadCmd` under view, and a value thrown has
-- no `Vim` prefix after it
local function said(ok, err)
  local text = tostring(err)
  return ok and '' or unswapped(text:match('^.-Vim%(?%a*%)?:(.*)$')
    or text:match('Autocommands for \"[^\"]*\".-: (.*)$') or text)
end
function _G.prepare(plant, ignore)
  vim.cmd('silent! %bwipe!')
  if plant ~= '' then
    vim.fn.writefile(vim.fn.readblob(vim.g.swap_keep), swp .. '/' .. plant)
  end
  vim.o.eventignore = ignore
  vim.g.ev = {}
  vim.v.errmsg = 'earlier'
  vim.cmd('messages clear')
end
function _G.probe(cmd, undofile, plant, ignore)
  prepare(plant, ignore)
  vim.o.undofile = undofile
  local ok, err = pcall(vim.cmd, cmd)
  local row = { ok, vim.fn.expand('%:.'),
    vim.api.nvim_buf_get_lines(0, 0, -1, false), vim.bo.readonly, vim.bo.ff,
    vim.bo.fenc, vim.bo.binary, vim.b.changedtick, vim.fn.undotree().seq_last,
    vim.fn.fnamemodify(vim.fn.swapname('%'), ':e'), vim.o.eventignore,
    unswapped(vim.v.errmsg), said(ok, err), vim.g.ev }
  recorded = #vim.g.ev
  vim.g.turned = false
  vim.api.nvim_create_autocmd('SafeState', { once = true, callback = function()
    vim.g.turned = true
  end })
  return row
end
function _G.messages()
  -- the header names the autocommand the error was raised in
  return unswapped(vim.fn.execute('messages')
    :gsub('Error in [^\\n]-Autocommands for \"[^\"]*\":',
      'Error in an autocommand:'))
end
function _G.shows()
  local screen = {}
  for row = 1, vim.o.lines do
    local cells = {}
    for col = 1, vim.o.columns do
      cells[col] = vim.fn.screenstring(row, col)
    end
    screen[row] = table.concat(cells)
  end
  recorded = #vim.g.ev
  return { vim.fn.expand('%:.'), vim.api.nvim_buf_get_lines(0, 0, -1, false),
    vim.bo.readonly, vim.bo.modified,
    vim.fn.fnamemodify(vim.fn.swapname('%'), ':e'), unswapped(vim.v.errmsg),
    messages(), vim.g.ev, screen }
end
function _G.loaded(name)
  local buf = vim.fn.bufadd(name)
  local ok, err = pcall(vim.fn.bufload, buf)
  recorded = #vim.g.ev
  return { ok, vim.api.nvim_buf_is_loaded(buf),
    vim.api.nvim_buf_get_lines(buf, 0, -1, false), vim.bo[buf].readonly,
    said(ok, err), vim.g.ev }
end
function _G.settled()
  local later = vim.list_slice(vim.g.ev, recorded + 1)
  vim.o.undofile = false
  vim.o.eventignore = ''
  vim.cmd('silent! %bwipe!')
  return later
end";

/// Runs `call`, typing `key` at the prompt it stops at when one is given.
fn answering(engine: &Engine, call: &str, key: Option<&str>) -> Value {
    answering_looking(engine, call, key, "").0
}

/// [`answering`], evaluating `look` while nvim waits at the prompt, before
/// the key is typed.
fn answering_looking(
    engine: &Engine,
    call: &str,
    key: Option<&str>,
    look: &str,
) -> (Value, Option<Value>) {
    let handle = engine.handle.clone();
    let chunk = call.to_owned();
    let worker = std::thread::spawn(move || {
        // a prompt nothing answers fails the row as a timeout
        handle.request_timeout(
            "nvim_exec_lua",
            vec![Value::from(chunk), Value::Array(Vec::new())],
            common::rpc_deadline_for(4),
        )
    });
    let mut looked = None;
    if let Some(key) = key {
        waiting_at_prompt(engine, call, key);
        if !look.is_empty() {
            looked = Some(eval(engine, look));
        }
        timed(engine, "nvim_input", vec![Value::from(key)]);
    }
    let value = worker
        .join()
        .unwrap()
        .unwrap_or_else(|err| panic!("{call}: {err:?}"));
    (value, looked)
}

/// Types `key` once nvim waits at a prompt, `what` naming the wait.
fn type_at_prompt(engine: &Engine, what: &str, key: &str) {
    waiting_at_prompt(engine, what, key);
    timed(engine, "nvim_input", vec![Value::from(key)]);
}

/// The mode nvim reports.
fn mode(engine: &Engine) -> String {
    let mode = timed(engine, "nvim_get_mode", Vec::new());
    mode.as_map()
        .unwrap()
        .iter()
        .find(|(k, _)| k.as_str() == Some("mode"))
        .and_then(|(_, v)| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Returns once nvim waits at a prompt for `key`, `what` naming the wait.
fn waiting_at_prompt(engine: &Engine, what: &str, key: &str) {
    let deadline = common::rpc_poll_deadline();
    // `r?` is nvim's mode while a confirm prompt waits for its key
    while !mode(engine).starts_with('r') {
        assert!(
            Instant::now() < deadline,
            "{what}: no prompt to type {key} at"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Types `i` until Insert mode starts, then `<C-c>`, and waits for Normal
/// mode. nvim drops what is typed while an interrupt stands, so the first
/// `i` may be lost; the `<C-c>` is read once the key the Abort set is gone.
fn interrupts(engine: &Engine, case: &str) {
    // `mode()` is answered once the keys typed before it have run
    for (key, want) in [("i", "i"), ("<C-c>", "n")] {
        let deadline = common::rpc_poll_deadline();
        timed(engine, "nvim_input", vec![Value::from(key)]);
        while eval(engine, "mode()") != Value::from(want) {
            assert!(
                Instant::now() < deadline,
                "{case}: {key} left the mode {}",
                mode(engine)
            );
            if key == "i" {
                timed(engine, "nvim_input", vec![Value::from(key)]);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Returns once the main loop has turned after the last `probe`, which is
/// when nvim fires what it fires between two requests. Requests queued
/// together run in one turn, so one sent straight after `probe` may run
/// before those events.
fn turned(engine: &Engine, case: &str) {
    let deadline = common::rpc_poll_deadline();
    while eval(engine, "g:turned") != Value::from(true) {
        assert!(
            Instant::now() < deadline,
            "{case}: the main loop never turned"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Types `keys`, then `key` at the prompt the edit stops at when one is
/// given. A request sent after it is answered once the typed keys have
/// run, since nvim reads what is typed first.
fn typing(engine: &Engine, keys: &str, key: Option<&str>) {
    timed(engine, "nvim_input", vec![Value::from(keys)]);
    if let Some(key) = key {
        type_at_prompt(engine, keys, key);
    }
}

/// The fields of a `probe` row, by position.
const FIELDS: [&str; 14] = [
    "raised nothing",
    "name",
    "lines",
    "readonly",
    "fileformat",
    "fileencoding",
    "binary",
    "changedtick",
    "undo seq_last",
    "swap file",
    "eventignore",
    "v:errmsg",
    "error",
    "events",
];

/// nvim's warning that a swap file is older than the file it recovers.
const STALE: &str = "E308: Warning: Original file may have been changed";

/// The tag a read's message gives the fixtures' LF files: nvim's
/// `'fileformats'` puts `dos` first on Windows, so a file read as `unix`
/// says so there.
const UNIX_FORMAT: &str = if cfg!(windows) { "[unix]" } else { "" };

/// Writes the files the read is compared on, each named only by its
/// extension so the hand-off reads it itself, plus an undo file for
/// `s_undo/.png` and swap files left by an nvim that has gone for
/// `s_swap/.png`, for `s_stale/.png`, which changed after its swap file
/// was written, for `s_trunc/.png` and `s_cut/.png`, whose swap files are
/// cut short, and for `s_same/.png`, whose swap file holds the file's own
/// text. Returns each of those directories with its swap file's tail.
fn read_fixture(root: &Path) -> Vec<(String, String)> {
    for (dir, body) in [
        ("s_plain", &b"hello\nworld\n"[..]),
        ("s_crlf", b"a\r\nb\r\n"),
        ("s_bom", b"\xef\xbb\xbfbom\n"),
        ("s_ro", b"ro\n"),
        ("s_undo", b"u0\n"),
        ("s_swap", b"s1\n"),
        ("s sp", b"sp\n"),
        ("s%p", b"pc\n"),
        ("s_live", b"l1\n"),
        ("s_stale", b"t1\n"),
        ("s_trunc", b"r1\n"),
        ("s_cut", b"c1\n"),
        ("s_same", b"q1\n"),
        ("s_a,b", b"ab\n"),
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join(".png"), body).unwrap();
    }
    let mut perms = std::fs::metadata(root.join("s_ro/.png"))
        .unwrap()
        .permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(root.join("s_ro/.png"), perms).unwrap();
    for dir in ["swp-helper", "swp-nvim", "swp-view", "und"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let (helper, _rx) = spawn_in(root, None);
    let swaps = [
        ("s_swap", "changed"),
        ("s_stale", "stale"),
        ("s_trunc", "trunc"),
        ("s_cut", "cut"),
        ("s_same", "q1"),
        ("s_a,b", "comma"),
    ];
    let chunk = format!(
        "local root = ...
            vim.o.directory = root .. '/swp-helper//'
            vim.o.undodir = root .. '/und'
            vim.o.updatecount = 200
            vim.o.swapfile = true
            vim.o.undofile = true
            vim.cmd('edit s_undo/.png')
            vim.fn.setline(1, 'u1')
            vim.cmd('silent write')
            vim.o.undofile = false
            local tails = {{}}
            for _, swap in ipairs({{ {} }}) do
              vim.cmd('edit ' .. swap[1] .. '/.png')
              vim.fn.setline(1, swap[2])
              vim.cmd('silent preserve')
              -- the owner's pid is one no host hands out, since a host
              -- that hands the helper's own to a live process, as Windows
              -- soon does, turns the swap file's prompt into W325
              local blob = vim.fn.readblob(vim.fn.swapname('%'))
              blob = blob:sub(1, 24) .. '\\252\\255\\255\\127' .. blob:sub(29)
              vim.fn.writefile(blob, root .. '/' .. swap[1] .. '.keep')
              tails[#tails + 1] = vim.fn.fnamemodify(vim.fn.swapname('%'), ':t')
            end
            return tails",
        swaps
            .map(|(dir, line)| format!("{{ '{dir}', '{line}' }}"))
            .join(", "),
    );
    // the root travels as a vararg because a Windows path's backslashes
    // are escapes inside a Lua string
    let tails = timed(
        &helper,
        "nvim_exec_lua",
        vec![
            Value::from(chunk),
            Value::Array(vec![Value::from(root.display().to_string())]),
        ],
    );
    // cut short of its first block, which nvim recovers with E295, and
    // after it, which nvim recovers with E309
    for (keep, len) in [("s_trunc.keep", 100), ("s_cut.keep", 4096)] {
        std::fs::File::options()
            .write(true)
            .open(root.join(keep))
            .unwrap()
            .set_len(len)
            .unwrap();
    }
    // a day ahead, so the file is newer than a swap file planted from the
    // keep at any time the test runs
    std::fs::File::options()
        .write(true)
        .open(root.join("s_stale/.png"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(86_400))
        .unwrap();
    swaps
        .iter()
        .zip(tails.as_array().unwrap())
        .map(|((dir, _), tail)| ((*dir).to_owned(), tail.as_str().unwrap().to_owned()))
        .collect()
}

/// nvim and view side by side over [`read_fixture`], each with [`PROBE`]
/// loaded and its swap files in a directory of its own.
struct Reading {
    root: ScratchDir,
    tails: Vec<(String, String)>,
    nvim: Engine,
    _nvim_rx: Receiver<Msg>,
    nvim_pump: DamagePump,
    view: Engine,
    view_rx: Receiver<Msg>,
    view_pump: DamagePump,
}

impl Reading {
    fn new(label: &str) -> Self {
        Self::attached(label, view_engine::UI_EXT_OPTIONS, (80, 24))
    }

    /// [`Reading::new`] with both engines attached with `surfaces` on a
    /// screen `size` in `(columns, rows)`.
    fn attached(label: &str, surfaces: &[&str], size: (u16, u16)) -> Self {
        let root = scratch_root(label);
        let tails = read_fixture(&root);
        let setup = |engine: &Engine, swp: &str| {
            timed(
                engine,
                "nvim_exec_lua",
                vec![
                    Value::from(PROBE),
                    Value::Array(vec![
                        Value::from(root.join(swp).display().to_string()),
                        Value::from(root.join("und").display().to_string()),
                    ]),
                ],
            );
        };
        let (nvim, nvim_rx, nvim_pump) = spawn_with(&root, None, surfaces, size);
        setup(&nvim, "swp-nvim");
        let (view, view_rx, view_pump) = spawn_with(&root, Some((true, true)), surfaces, size);
        setup(&view, "swp-view");
        handed(&view_rx, QUIET);
        Self {
            root,
            tails,
            nvim,
            _nvim_rx: nvim_rx,
            nvim_pump,
            view,
            view_rx,
            view_pump,
        }
    }

    /// Each engine with the pump that holds what it draws: nvim first.
    fn engines(&self) -> [(&Engine, &DamagePump); 2] {
        [(&self.nvim, &self.nvim_pump), (&self.view, &self.view_pump)]
    }

    /// The swap file planted for `name`, and the keep it is copied from as
    /// a Lua string literal, since a Windows path's backslashes are escapes
    /// inside one.
    fn planting(&self, name: &str) -> (String, String) {
        let dir = name.split('/').next().unwrap_or_default();
        let (dir, tail) = self
            .tails
            .iter()
            .find(|(held, _)| held == dir)
            .unwrap_or(&self.tails[0]);
        (
            tail.clone(),
            format!(
                "'{}'",
                self.root
                    .join(format!("{dir}.keep"))
                    .display()
                    .to_string()
                    .replace('\\', "\\\\")
            ),
        )
    }

    /// An nvim for each engine that is still running and holds
    /// `s_live/.png` in that engine's swap directory.
    fn held(&self) -> [(Engine, Receiver<Msg>); 2] {
        ["swp-nvim", "swp-view"].map(|swp| {
            let (holder, rx) = spawn_in(&self.root, None);
            timed(
                &holder,
                "nvim_exec_lua",
                vec![
                    Value::from(
                        "vim.o.directory = ... .. '//'
                        vim.go.swapfile = true
                        vim.cmd('edit s_live/.png | silent bwipe! A.txt B.txt')
                        vim.o.updatecount = 200
                        vim.fn.setline(1, 'held')
                        vim.cmd('silent preserve')",
                    ),
                    Value::Array(vec![Value::from(self.root.join(swp).display().to_string())]),
                ],
            );
            (holder, rx)
        })
    }

    fn nothing_handed_over(&self) {
        assert!(
            handed(&self.view_rx, QUIET).is_empty(),
            "a declined file was handed over"
        );
    }
}

/// The messages nvim has shown since the last call, as `kind: text`, once
/// it has drawn for `QUIET` with none more. The line naming where an error
/// was raised is kept, since it differs between the two engines.
fn messages_shown(pump: &DamagePump) -> Vec<String> {
    let mut shown = Vec::new();
    let mut last = Instant::now();
    while last.elapsed() < view_test_support::host_deadline(QUIET) {
        for event in pump.take_damage() {
            if let UiEvent::MsgShow { kind, content, .. } = event {
                let text: String = content.into_iter().map(|(_, text)| text).collect();
                shown.push(format!("{kind}: {text}"));
                last = Instant::now();
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    shown
}

/// Each message as `kind: ` and its first line, with view's swap directory
/// written as nvim's.
fn first_lines(shown: &[String]) -> Vec<String> {
    shown
        .iter()
        .map(|m| {
            m.lines()
                .next()
                .unwrap_or_default()
                .replace("swp-view", "swp-nvim")
        })
        .collect()
}

/// The name `line` edits, as typed and unescaped: the words after its last
/// `edit` or `view` that are no `++opt`, up to a typed `\r` or a bar.
fn edited(line: &str) -> String {
    let at = ["edit ", "view "]
        .iter()
        .filter_map(|word| line.rfind(word).map(|at| at + word.len()))
        .max()
        .unwrap_or_else(|| panic!("{line}: no edit"));
    line[at..]
        .split(r"\r")
        .next()
        .unwrap_or_default()
        .split(" |")
        .next()
        .unwrap_or_default()
        .split(' ')
        .filter(|word| !word.starts_with("++"))
        .collect::<Vec<_>>()
        .join(" ")
        .replace('\\', "")
}

/// A traceback LuaJIT shortened, split at its `\t...` line.
fn shortened(error: &str) -> Option<(Vec<&str>, Vec<&str>)> {
    let lines: Vec<&str> = error.split('\n').collect();
    let at = lines.iter().position(|line| *line == "\t...")?;
    Some((lines[..at].to_vec(), lines[at + 1..].to_vec()))
}

/// The ways a request row's edit differs from nvim's, each one the chunk
/// doc names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Residual {
    Same,
    /// A handler deep enough that LuaJIT shortens its traceback shows
    /// fewer of its frames at the tail: six fewer in a live request.
    Deep,
    /// A `:view` or `:view!` of a buffer read before is read as `:e!` reads
    /// it, with the swap file checked and kept.
    ViewAgain,
    /// A `try` around an edit whose prompt was answered: nvim's edit fails
    /// with the `E325` the `try` catches, and the hand-off's carries on.
    Attention,
}

/// The handler's answer and the key typed at the prompt nvim shows: after
/// a `?` the handler leaves `SwapExists` unanswered.
fn prompting(choice: &str) -> (&str, Option<&str>) {
    match choice.split_once('?') {
        Some((answer, key)) => (answer, Some(key)),
        None => (choice, None),
    }
}

/// One edit run as a request in both engines. `ticks` is how much higher
/// the fallback leaves `b:changedtick`, which the chunk doc names: two
/// where it reads. `wrote` is the error
/// `:w` gives after the edit, where the row checks it.
struct RequestRow<'a> {
    edit: &'a str,
    choice: &'a str,
    undofile: bool,
    planted: bool,
    ticks: i64,
    wrote: Option<&'a str>,
    residual: Residual,
}

fn request_row(reading: &Reading, row: &RequestRow) {
    let RequestRow {
        edit,
        choice,
        undofile,
        planted,
        ticks,
        wrote,
        residual,
    } = *row;
    let root = &reading.root;
    let (choice, prompted) = prompting(choice);
    let name = edited(edit);
    let (plant, keep) = reading.planting(&name);
    let size = std::fs::metadata(root.join(&name)).unwrap().len();
    let run = |engine: &Engine| {
        lua(
            engine,
            &format!("vim.g.choice = '{choice}' vim.g.swap_keep = {keep}"),
        );
        let call = format!(
            "return probe('{}', {undofile}, '{}', '{}')",
            edit.replace('\\', "\\\\"),
            if planted { plant.as_str() } else { "" },
            if planted { "FocusLost" } else { "" },
        );
        let fields = match answering(engine, &call, prompted) {
            Value::Array(fields) => fields,
            other => panic!("{edit}: {other:?}"),
        };
        turned(engine, edit);
        let written = wrote.is_some().then(|| {
            lua(
                engine,
                &format!(
                    "local ok, err = pcall(vim.cmd, 'write')
                    return {{ ok, tostring(err):match('E%d+'),
                      vim.fn.getfsize('{name}') }}"
                ),
            )
        });
        let later = lua(engine, "return settled()");
        let said = lua(engine, "return messages()");
        if choice.starts_with('a') || prompted == Some("a") {
            interrupts(engine, edit);
        }
        (fields, later, written, said)
    };
    let ((want, want_later, want_written, want_said), (got, got_later, got_written, got_said)) =
        (run(&reading.nvim), run(&reading.view));
    let case = format!(
        "{edit} (swap answer {choice}, typed {prompted:?}, handler {})",
        handler_of(&reading.nvim)
    );
    assert_eq!(got_said, want_said, "{case}: messages");
    assert_eq!(
        (want.len(), got.len()),
        (FIELDS.len(), FIELDS.len()),
        "{case}"
    );
    if let (Some(code), Some(written)) = (wrote, &got_written) {
        assert_eq!(
            written,
            &Value::Array(vec![
                Value::from(false),
                Value::from(code),
                Value::from(size)
            ]),
            "{case}: `:w` and the file's size after it"
        );
        assert_eq!(got_written, want_written, "{case}: `:w`");
    }
    let (bufname, full) = spelled(root, &name);
    // an Abort raises in the read, as in nvim, and nvim then enters nothing
    let abandoned = choice == "q" || prompted == Some("q");
    // a recovery that cannot read its swap file fails after the read
    let read = (got[0].as_bool() == Some(true)
        || got[12]
            .as_str()
            .is_some_and(|e| e.starts_with("E295") || e.starts_with("E309")))
        && !abandoned;
    // `:read ++edit` marks the buffer modified and nvim clears it, which
    // leaves one `BufModifiedSet` for the next turn of the main loop, the
    // one a recovered buffer fires anyway
    let mut want_later = want_later.as_array().unwrap().clone();
    let modified_set = |e: &Value| e.as_str().is_some_and(|e| e.starts_with("BufModifiedSet "));
    if read && !want_later.iter().any(modified_set) {
        want_later.push(Value::from(format!("BufModifiedSet <{bufname}> <{full}>")));
    }
    assert_eq!(got_later, Value::Array(want_later), "{case}: events later");
    for event in got[FIELDS.len() - 1].as_array().unwrap() {
        let event = event.as_str().unwrap();
        if let Some((_, matched)) = event
            .strip_prefix("BufRead")
            .and_then(|rest| rest.rsplit_once(" <"))
        {
            let matched = matched.trim_end_matches('>');
            assert!(Path::new(matched).exists(), "{case}: <amatch> of {event}");
        }
    }
    for ((field, want), got) in FIELDS.iter().zip(&want).zip(&got) {
        match *field {
            "changedtick" => assert_eq!(
                got.as_i64().zip(want.as_i64()).map(|(g, w)| g - w),
                Some(ticks),
                "{case}: the changedtick the chunk doc names"
            ),
            // the differences the chunk doc names for an edit given up at
            // the swap file prompt, and for the prompt itself
            "events" if abandoned => {
                let mut more = want.as_array().unwrap().clone();
                // the given-up buffer is entered again before nvim leaves it
                let at = more
                    .iter()
                    .position(|e| e.as_str().is_some_and(|e| e.starts_with("BufWinLeave ")))
                    .unwrap_or_else(|| panic!("{case}: no BufWinLeave in {want:?}"));
                let mut again = Vec::new();
                if prompted == Some("q") {
                    again.push(format!("BufReadPre <{name}> <{full}>"));
                }
                again.push(format!("BufEnter <{bufname}> <{full}>"));
                again.push(format!("BufWinEnter <{bufname}> <{full}>"));
                more.splice(at..at, again.into_iter().map(Value::from));
                assert_eq!(got, &Value::Array(more), "{case}: {field}");
            }
            "events" if residual == Residual::Attention => {
                let mut want = want.as_array().unwrap().clone();
                assert_eq!(
                    want.pop(),
                    Some(Value::from("Vim(edit):E325: ATTENTION")),
                    "{case}: {field}"
                );
                assert_eq!(got, &Value::Array(want), "{case}: {field}");
            }
            "raised nothing"
                if prompted.is_some_and(|key| key != "a") && residual != Residual::Attention =>
            {
                assert_eq!(
                    (got.as_bool(), want.as_bool()),
                    (Some(true), Some(false)),
                    "{case}: {field}"
                );
            }
            "error" if prompted.is_some_and(|key| key != "a") => {
                assert_eq!(got.as_str(), Some(""), "{case}: {field}");
            }
            "swap file" if residual == Residual::ViewAgain => {
                assert!(
                    got.as_str().is_some_and(|ext| ext.starts_with("sw"))
                        && want.as_str() == Some(""),
                    "{case}: {field}: {got:?} {want:?}"
                );
            }
            // the swap file checked once more
            "events" if residual == Residual::ViewAgain => {
                let asked = |events: &Value| {
                    let (asks, rest): (Vec<Value>, Vec<Value>) =
                        events.as_array().unwrap().iter().cloned().partition(|e| {
                            e.as_str().is_some_and(|e| e.starts_with("SwapExists "))
                        });
                    (asks.len(), rest)
                };
                let ((got_asks, got_rest), (want_asks, want_rest)) = (asked(got), asked(want));
                assert_eq!(got_rest, want_rest, "{case}: {field}");
                assert_eq!(
                    got_asks,
                    want_asks + usize::from(planted),
                    "{case}: {field}"
                );
            }
            "error" if residual == Residual::Deep => {
                let (got, want) = (got.as_str().unwrap(), want.as_str().unwrap());
                let ((got_head, got_tail), (want_head, want_tail)) = (
                    shortened(got).unwrap_or_else(|| panic!("{case}: {got}")),
                    shortened(want).unwrap_or_else(|| panic!("{case}: {want}")),
                );
                assert_eq!(got_head, want_head, "{case}: the traceback's head");
                assert!(
                    got_tail.len() < want_tail.len()
                        && want_tail.ends_with(&got_tail)
                        && !got.contains("local channel"),
                    "{case}: the traceback's tail, shorter: {got_tail:#?}\n{want_tail:#?}"
                );
            }
            _ => assert_eq!(got, want, "{case}: {field}"),
        }
    }
}

#[test]
fn a_file_view_declines_is_read_as_nvims_own_edit_reads_it() {
    let reading = Reading::new("read");
    let row = |edit, choice, undofile, planted, ticks, wrote| RequestRow {
        edit,
        choice,
        undofile,
        planted,
        ticks,
        wrote,
        residual: Residual::Same,
    };
    for request in [
        row("edit s_plain/.png", "o", false, false, 2, None),
        row("edit ++ff=unix s_crlf/.png", "o", false, false, 2, None),
        row("edit ++enc=latin1 s_bom/.png", "o", false, false, 2, None),
        row("edit ++bin s_crlf/.png", "o", false, false, 2, None),
        row("edit s_ro/.png", "o", false, false, 2, None),
        row("view s_plain/.png", "o", false, false, 2, None),
        row("edit s_undo/.png", "o", true, false, 2, None),
        row(r"edit s\ sp/.png", "o", false, false, 2, None),
        row(r"edit s\%p/.png", "o", false, false, 2, None),
        row("edit s_swap/.png", "o", false, true, 2, None),
        row("edit s_swap/.png", "e", false, true, 2, None),
        row("edit s_swap/.png", "q", false, true, 0, None),
        row("edit s_swap/.png", "a", false, true, 0, None),
        row("edit s_swap/.png", "r", false, true, 2, None),
        row("edit s_swap/.png", "d", false, true, 2, None),
        row("edit s_swap/.png", "?o", false, true, 2, None),
        row("edit s_swap/.png", "?e", false, true, 2, None),
        row("edit s_swap/.png", "?r", false, true, 2, None),
        row("edit s_swap/.png", "?d", false, true, 2, None),
        row("edit s_swap/.png", "?q", false, true, 0, None),
        row("edit s_swap/.png", "?a", false, true, 0, None),
        // the engine's own recovery answers `r` before the handler raises,
        // and nvim recovers the file writable
        row("edit s_swap/.png", "raise", false, true, 0, Some("E13")),
        row("edit s_swap/.png", "o!raise", false, true, 0, Some("E45")),
        row("edit s_swap/.png", "e!raise", false, true, 0, Some("E45")),
        row("edit s_swap/.png", "d!raise", false, true, 0, Some("E45")),
        row("edit s_swap/.png", "q!raise", false, true, 0, Some("E32")),
        row("edit s_swap/.png", "a!raise", false, true, 0, Some("E32")),
        row(
            "silent! edit s_swap/.png",
            "o!raise",
            false,
            true,
            2,
            Some("E45"),
        ),
        row("edit s_stale/.png", "r", false, true, 2, Some("E45")),
        row("edit s_stale/.png", "raise", false, true, 0, Some("E45")),
        // an E308 an earlier recovery left is no answer for this one
        row(
            &format!("let v:errmsg = \"{STALE}\" | edit s_stale/.png"),
            "r",
            false,
            true,
            2,
            Some("E45"),
        ),
        RequestRow {
            residual: Residual::Deep,
            ..row("edit s_swap/.png", "o!raise25", false, true, 0, Some("E45"))
        },
        row(
            r#"execute "normal :edit s_swap/.png\r""#,
            "a",
            false,
            true,
            0,
            None,
        ),
        row(
            r#"execute "normal :edit s_swap/.png\r""#,
            "a!raise",
            false,
            true,
            0,
            None,
        ),
        row(
            r#"execute "normal :edit s_swap/.png\r:let g:after = 1\r""#,
            "a",
            false,
            true,
            0,
            None,
        ),
        // the keys waiting to be typed are typed after the Abort
        row(
            r#"call feedkeys("ihello\<Esc>", "t") | edit s_swap/.png"#,
            "a",
            false,
            true,
            0,
            None,
        ),
        // a `try` catches the E308 a stale recovery gives
        row(
            "try | edit s_stale/.png | catch | call add(g:ev, v:exception) | endtry",
            "r",
            false,
            true,
            2,
            None,
        ),
        row("edit s_trunc/.png", "r", false, true, 2, None),
        // the edit after a recovery that failed reads as an edit
        row(
            "try | edit s_trunc/.png | catch | endtry | edit! s_trunc/.png",
            "r",
            false,
            true,
            4,
            None,
        ),
        row("edit s_cut/.png", "r", false, true, 2, None),
        row("edit s_same/.png", "r", false, true, 2, None),
        row("edit s_swap/.png", "!raise?o", false, true, 2, None),
        // `:e!` asks again after an Open Read-Only answer
        row(
            r#"edit s_swap/.png | let g:choice = "e" | edit! s_swap/.png"#,
            "o",
            false,
            true,
            4,
            None,
        ),
        RequestRow {
            residual: Residual::ViewAgain,
            ..row(
                "edit s_plain/.png | view! s_plain/.png",
                "o",
                false,
                false,
                4,
                None,
            )
        },
        RequestRow {
            residual: Residual::ViewAgain,
            ..row(
                "edit s_swap/.png | view! s_swap/.png",
                "o",
                false,
                true,
                4,
                None,
            )
        },
        RequestRow {
            residual: Residual::ViewAgain,
            ..row(
                "edit s_swap/.png | view s_swap/.png",
                "o",
                false,
                true,
                4,
                None,
            )
        },
        RequestRow {
            residual: Residual::Attention,
            ..row(
                "try | edit s_swap/.png | catch | call add(g:ev, v:exception) | endtry",
                "?o",
                false,
                true,
                2,
                None,
            )
        },
    ] {
        request_row(&reading, &request);
    }
    reading.nothing_handed_over();
}

#[test]
fn a_background_load_of_a_held_file_fails_as_nvims_does() {
    let reading = Reading::new("load");
    let _holders = reading.held();
    // a background load of a file a running nvim holds gives no prompt to
    // answer, and its attention message waits for a key: nvim's once the
    // load has returned and the hand-off's while it runs, as the chunk doc
    // names, so the events are compared across both
    let load = |(engine, pump): (&Engine, &DamagePump)| {
        lua(engine, "prepare('', 'FocusLost')");
        messages_shown(pump);
        let (fields, current) = answering_looking(
            engine,
            "return loaded('s_live/.png')",
            Some(" "),
            "expand('%:.')",
        );
        let mut fields = fields.as_array().unwrap().clone();
        let drawn = messages_shown(pump);
        let later = lua(engine, "return settled()");
        let mut events = fields.pop().unwrap().as_array().unwrap().clone();
        events.extend(later.as_array().unwrap().iter().cloned());
        ((fields, events), current, drawn)
    };
    let [nvim, view] = reading.engines();
    let ((want, want_current, want_drawn), (got, got_current, got_drawn)) =
        (load(nvim), load(view));
    // nvim waits once the load has returned, and the hand-off's while it
    // runs in the load's autocommand window, as the chunk doc names
    assert_eq!(
        (want_current, got_current),
        (
            Some(Value::from("")),
            Some(Value::from(format!(
                "s_live{}.png",
                std::path::MAIN_SEPARATOR
            )))
        ),
        "bufload: `%` while the attention message waits"
    );
    assert_eq!(got_drawn.len(), 1, "bufload: drawn {got_drawn:?}");
    assert_eq!(
        first_lines(&got_drawn),
        first_lines(&want_drawn),
        "bufload: drawn"
    );
    // typed, nvim shows `E325` before the attention message and the
    // hand-off after its key, under the name of its autocommand
    let typed = |(engine, pump): (&Engine, &DamagePump)| {
        lua(engine, "prepare('', 'FocusLost')");
        messages_shown(pump);
        let keys = ":call bufload(bufadd('s_live/.png'))<CR>";
        timed(engine, "nvim_input", vec![Value::from(keys)]);
        let mut drawn = Vec::new();
        let deadline = common::rpc_poll_deadline();
        loop {
            let now = mode(engine);
            drawn.extend(first_lines(&messages_shown(pump)));
            if now.starts_with('r') {
                drawn.push(format!("the key, at {now}"));
                // what a request served while the message waits sets
                // `v:errmsg` to stands after it
                lua(engine, "vim.v.errmsg = 'set at the prompt'");
                timed(engine, "nvim_input", vec![Value::from(" ")]);
            } else if now == "n" {
                break;
            }
            assert!(Instant::now() < deadline, "{keys}: still at {now}");
            std::thread::sleep(Duration::from_millis(10));
        }
        let said = eval(engine, "[v:errmsg, execute('messages')]");
        lua(engine, "return settled()");
        (drawn, said)
    };
    let ((mut want_drawn, want_said), (got_drawn, got_said)) = (typed(nvim), typed(view));
    let source = "Error in BufReadCmd Autocommands for \"*.[pP][nN][gG]\":";
    let attention = want_drawn.remove(0);
    assert_eq!(attention, "emsg: E325: ATTENTION", "typed bufload: drawn");
    want_drawn.push(format!("emsg: {source}"));
    assert_eq!(got_drawn, want_drawn, "typed bufload: drawn");
    assert_eq!(
        got_said,
        Value::Array(vec![
            Value::from("set at the prompt"),
            Value::from(format!("\n{source}\nE325: ATTENTION")),
        ]),
        "typed bufload: `v:errmsg` and `:messages`"
    );
    assert_eq!(
        want_said,
        Value::Array(vec![
            Value::from("set at the prompt"),
            Value::from("\nE325: ATTENTION"),
        ]),
        "typed bufload: nvim's `v:errmsg` and `:messages`"
    );
    assert_eq!(
        (got.0[0].clone(), got.0[4].clone()),
        (Value::from(false), Value::from("E325: ATTENTION")),
        "bufload: the error"
    );
    assert_eq!(got, want, "bufload");
    reading.nothing_handed_over();
}

/// The screen nvim shows at each prompt it stops at before `done` holds
/// and it is back in Normal mode, typing Enter at each, and the screen it
/// shows then, with the swap directory written as nvim's and every number
/// as `#`. `grid` follows what `pump` holds, which nvim draws on one grid
/// without `ext_multigrid`.
fn prompts(
    (engine, pump): (&Engine, &DamagePump),
    grid: &mut Grid,
    case: &str,
    done: impl Fn() -> bool,
) -> Vec<String> {
    let mut shown = Vec::new();
    let mut ended = false;
    let deadline = common::rpc_poll_deadline();
    loop {
        // nvim draws a prompt before it waits, and the mode is answered
        // after what it drew
        let now = mode(engine);
        for event in pump.take_damage() {
            grid.apply(match event {
                UiEvent::GridResize { width, height, .. } => GridOp::Resize {
                    width: u16::try_from(width).unwrap(),
                    height: u16::try_from(height).unwrap(),
                },
                UiEvent::GridClear { .. } => GridOp::Clear,
                UiEvent::GridLine {
                    row,
                    col_start,
                    cells,
                    ..
                } => GridOp::PutLine {
                    row: u16::try_from(row).unwrap(),
                    col_start: u16::try_from(col_start).unwrap(),
                    cells: cells
                        .into_iter()
                        .map(|cell| (cell.text, cell.hl_id, cell.repeat))
                        .collect(),
                },
                UiEvent::GridScroll {
                    top,
                    bot,
                    left,
                    right,
                    rows,
                    ..
                } => GridOp::Scroll {
                    top: u16::try_from(top).unwrap(),
                    bot: u16::try_from(bot).unwrap(),
                    left: u16::try_from(left).unwrap(),
                    right: u16::try_from(right).unwrap(),
                    rows: i32::try_from(rows).unwrap(),
                },
                _ => continue,
            });
        }
        if now.starts_with('r') || ended {
            let mut screen = String::new();
            for row in 0..grid.size().1 {
                // a process id is one `#` whatever its length, so the
                // padding after it is not compared
                let text = grid.row_text(row).replace("swp-view", "swp-nvim");
                for c in text.trim_end().chars() {
                    if !c.is_ascii_digit() {
                        screen.push(c);
                    } else if !screen.ends_with('#') {
                        screen.push('#');
                    }
                }
                screen.push('\n');
            }
            assert!(screen.trim() != "", "{case}: nothing drawn at {now}");
            shown.push(screen);
            if ended {
                return shown;
            }
            timed(engine, "nvim_input", vec![Value::from("<CR>")]);
            // a request waits behind a prompt, so the key is given time to
            // be read
            std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(100)));
        } else if now == "n" && done() {
            // what the edit drew after its last prompt reaches the pump
            // before the answer to one more request does
            ended = true;
            continue;
        }
        assert!(Instant::now() < deadline, "{case}: still at {now}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Without `ext_messages`, nvim draws an error on the grid and asks for
/// Enter once it fills the screen. Inside a request the error fails the
/// request and draws nothing, so view's screen at every prompt and once
/// the request ends is nvim's.
/// Typed, view's first line naming the autocommand is longer than nvim's,
/// and on 80 columns it takes two rows, which asks for Enter once more
/// where the second row is the one that fills the screen: on 6 rows, and
/// on 12 for a recovery.
#[test]
fn without_ext_messages_an_error_is_drawn_as_nvim_draws_it() {
    for (columns, rows) in [(80u16, 6u16), (80, 12), (80, 40), (120, 6)] {
        let reading = Reading::attached("grid", &["ext_linegrid"], (columns, rows));
        let _holders = reading.held();
        let mut grids = [Grid::new(), Grid::new()];
        let mut screens = |at: usize, name: &str, choice: &str, typed: bool| {
            let (engine, pump) = reading.engines()[at];
            let grid = &mut grids[at];
            let (plant, keep) = reading.planting(name);
            let plant = if name == "s_live/.png" {
                String::new()
            } else {
                plant
            };
            lua(
                engine,
                &format!("vim.g.choice = '{choice}' vim.g.swap_keep = {keep}"),
            );
            let case =
                format!("{columns}x{rows} edit {name} (swap answer {choice}, typed {typed})");
            let shown = if typed {
                lua(engine, &format!("prepare('{plant}', 'FocusLost')"));
                timed(
                    engine,
                    "nvim_input",
                    vec![Value::from(format!(":edit {name}<CR>"))],
                );
                // a request sent behind the keys is answered once the
                // command they typed has run and its last prompt is
                // answered. The mode alone reads Normal before the keys
                // are read and between two prompts.
                let handle = engine.handle.clone();
                let worker = std::thread::spawn(move || {
                    handle.request_timeout(
                        "nvim_exec_lua",
                        vec![Value::from("return 1"), Value::Array(Vec::new())],
                        common::rpc_deadline_for(4),
                    )
                });
                let shown = prompts((engine, pump), grid, &case, || worker.is_finished());
                worker
                    .join()
                    .unwrap()
                    .unwrap_or_else(|err| panic!("{case}: {err:?}"));
                shown
            } else {
                let handle = engine.handle.clone();
                let call = format!("return probe('edit {name}', false, '{plant}', 'FocusLost')");
                let worker = std::thread::spawn(move || {
                    handle.request_timeout(
                        "nvim_exec_lua",
                        vec![Value::from(call), Value::Array(Vec::new())],
                        common::rpc_deadline_for(4),
                    )
                });
                let shown = prompts((engine, pump), grid, &case, || worker.is_finished());
                worker
                    .join()
                    .unwrap()
                    .unwrap_or_else(|err| panic!("{case}: {err:?}"));
                shown
            };
            lua(engine, "return settled()");
            (case, shown)
        };
        for (name, choice, typed) in [
            ("s_swap/.png", "r!raise", false),
            ("s_swap/.png", "o!raise", false),
            ("s_swap/.png", "raise", false),
            ("s_live/.png", "r!raise", false),
            ("s_swap/.png", "o!raise", true),
            ("s_swap/.png", "r!raise", true),
        ] {
            let (case, want) = screens(0, name, choice, typed);
            let (_, got) = screens(1, name, choice, typed);
            if typed {
                let more = usize::from(
                    columns == 80 && (rows == 6 || (rows == 12 && choice == "r!raise")),
                );
                assert_eq!(got.len(), want.len() + more, "{case}: Enter asked");
            } else {
                assert_eq!(got, want, "{case}: the screen at each prompt");
            }
        }
        reading.nothing_handed_over();
    }
}

/// The fields of a `shows()` row, by position.
const SHOWN_FIELDS: [&str; 9] = [
    "name",
    "lines",
    "readonly",
    "modified",
    "swap file",
    "v:errmsg",
    "messages",
    "events",
    "screen",
];

#[test]
fn a_typed_edit_over_a_swap_file_carries_on_as_nvims_does() {
    let reading = Reading::new("typed");
    // the error is shown and the edit carries on as the answer says
    for (edit, choice) in [
        ("edit s_swap/.png", "o!raise"),
        ("edit s_swap/.png", "e!raise"),
        ("edit s_swap/.png", "d!raise"),
        ("edit s_swap/.png", "raise"),
        ("edit s_swap/.png", "a"),
        ("edit s_swap/.png", "?a"),
        ("edit s_swap/.png", "a!raise"),
        ("edit s_swap/.png", "q"),
        ("edit s_swap/.png", "?q"),
        ("edit s_swap/.png", "q!raise"),
        ("silent! edit s_swap/.png", "o!raise"),
        ("edit s_swap/.png", "?o"),
        ("edit s_swap/.png", "!raise?o"),
        ("edit s_trunc/.png", "r"),
        ("edit s_trunc/.png | edit! s_trunc/.png", "r"),
        ("edit s_cut/.png", "r"),
        ("edit s_same/.png", "r"),
        (
            "try | edit s_stale/.png | catch | call add(g:ev, v:exception) | endtry",
            "r",
        ),
        // a mapping that runs the edit under `:normal` stops at the Abort
        (
            r#"<Cmd>exe "normal :edit s_swap/.png\r"<CR>ihello<Esc>"#,
            "a",
        ),
        ("edit s_swap/.png | view s_swap/.png", "o"),
        ("edit s_swap/.png | view! s_swap/.png", "o"),
        (
            "try | edit s_swap/.png | catch | call add(g:ev, v:exception) | endtry",
            "a!raise",
        ),
        (
            "try | edit s_swap/.png | catch | call add(g:ev, v:exception) | endtry",
            "?o",
        ),
    ] {
        typed_row(&reading, edit, choice, "");
    }
    reading.nothing_handed_over();
}

/// Replaces the `SwapExists` handler [`PROBE`] registers with one on
/// `pattern`: the same callback, a callback running the Lua after `lua> `
/// where `command` starts with it, or the Vimscript `command` where it is
/// not empty.
fn handling(engine: &Engine, pattern: &str, command: &str) {
    lua(
        engine,
        &format!(
            "local au = vim.api.nvim_get_autocmds({{ group = 'recorder',
              event = 'SwapExists' }})[1]
            _G.swap_handler = _G.swap_handler or au.callback
            vim.api.nvim_del_autocmd(au.id)
            local command = [[{command}]]
            local body = command:match('^lua> (.*)$')
            vim.api.nvim_create_autocmd('SwapExists', {{
              group = 'recorder',
              pattern = [[{pattern}]],
              command = command ~= '' and not body and command or nil,
              callback = body and assert(loadstring(body))
                or command == '' and _G.swap_handler or nil,
              desc = body,
            }})"
        ),
    );
}

/// A handler's error is shown as nvim shows it on every pattern the
/// handler may be registered on, including one with a `/` that matches the
/// name as typed alone, and one that names the buffer no more once the
/// handler has run. A handler that raises during a typed edit stops the
/// `SwapExists` autocommands after it, which nvim runs. The differences
/// are the ones the chunk doc names.
#[test]
fn a_handler_on_any_pattern_has_its_error_shown_as_nvims_is() {
    let reading = Reading::new("pattern");
    let row = RequestRow {
        edit: "edit s_swap/.png",
        choice: "o!raise",
        undofile: false,
        planted: true,
        ticks: 0,
        wrote: Some("E45"),
        residual: Residual::Same,
    };
    let handled = |pattern: &str, command: &str| handled(&reading, pattern, command);
    for pattern in ["*", "*.png", "*/s_swap/*", "s_swap/*", "s_swap/.png"] {
        handled(pattern, "");
        request_row(&reading, &row);
        typed_row(&reading, row.edit, row.choice, "");
    }

    // a name with a comma, which a pattern escapes
    let comma = RequestRow {
        edit: "edit s_a,b/.png",
        ..row
    };
    handled(r"s_a\,b/*", "");
    request_row(&reading, &comma);
    typed_row(&reading, comma.edit, comma.choice, "");
    let [nvim, view] = reading.engines();
    assert_eq!(
        raised(&reading, view.0, "s_a,b/.png"),
        raised(&reading, nvim.0, "s_a,b/.png"),
        "a request whose handler is on s_a\\,b/*"
    );

    // once the handler turns `'fileignorecase'` off its pattern names the
    // buffer no more, and the error is raised again under a name spelled
    // from the pattern
    for pattern in [
        "S_SWAP/*",
        "S_SWAP/{.png,x}",
        "S_SWAP/[.]png",
        "S_SWAP/[[:alpha:].]png",
        "S_SWAP/[]x.]png",
    ] {
        handled(
            pattern,
            "set nofileignorecase | let v:swapchoice = 'o' | echoerr 'the swap handler raised'",
        );
        let ignoring = || {
            for (engine, _) in reading.engines() {
                lua(engine, "vim.o.fileignorecase = true");
            }
        };
        ignoring();
        request_row(&reading, &row);
        ignoring();
        typed_row(&reading, row.edit, row.choice, "");
        ignoring();
        let [nvim, view] = reading.engines();
        assert_eq!(
            raised(&reading, view.0, "s_swap/.png"),
            raised(&reading, nvim.0, "s_swap/.png"),
            "a request whose handler on {pattern} names the buffer no more"
        );
    }

    handled("*", "");
    for (engine, _) in reading.engines() {
        lua(
            engine,
            "local later = vim.api.nvim_create_augroup('later', {})
            vim.api.nvim_create_autocmd('SwapExists', { group = later,
              pattern = '*', callback = function()
                vim.g.later = vim.g.later + 1
              end })
            vim.cmd('autocmd later SwapExists * let g:later += 1')",
        );
    }
    let later = |run: &dyn Fn()| {
        for (engine, _) in reading.engines() {
            lua(engine, "vim.g.later = 0");
        }
        run();
        reading.engines().map(|(engine, _)| eval(engine, "g:later"))
    };
    assert_eq!(
        later(&|| typed_row(&reading, row.edit, row.choice, "")),
        [Value::from(2), Value::from(0)],
        "typed: the handlers after the one that raised, nvim's and view's"
    );
    assert_eq!(
        later(&|| request_row(&reading, &row)),
        [Value::from(0), Value::from(0)],
        "in a request: the handlers after the one that raised"
    );
    reading.nothing_handed_over();
}

/// The pattern the `SwapExists` handler is registered on.
fn handled_on(engine: &Engine) -> String {
    lua(
        engine,
        "return vim.api.nvim_get_autocmds({ group = 'recorder',
          event = 'SwapExists' })[1].pattern",
    )
    .as_str()
    .unwrap()
    .to_owned()
}

/// The `SwapExists` handler's command, or `Lua` for its callback, and the
/// pattern it is registered on.
fn handler_of(engine: &Engine) -> String {
    let command = lua(
        engine,
        "local au = vim.api.nvim_get_autocmds({ group = 'recorder',
          event = 'SwapExists' })[1]
        return au.command ~= '' and au.command or au.desc",
    );
    let command = command.as_str().filter(|c| !c.is_empty()).unwrap_or("Lua");
    format!("`{command}` on {}", handled_on(engine))
}

/// Replaces the `SwapExists` handler in both engines, as [`handling`] does.
fn handled(reading: &Reading, pattern: &str, command: &str) {
    for (engine, _) in reading.engines() {
        handling(engine, pattern, command);
    }
}

/// The first line of the error a request's edit of `name` fails with, from
/// the `SwapExists` autocommand it names on.
fn raised(reading: &Reading, engine: &Engine, name: &str) -> Value {
    let (plant, keep) = reading.planting(name);
    let text = lua(
        engine,
        &format!(
            "vim.g.swap_keep = {keep}
            prepare('{plant}', 'FocusLost')
            local ok, err = pcall(vim.cmd, 'edit {name}')
            return tostring(err):match('SwapExists Autocommands for [^\\n]*')"
        ),
    );
    lua(engine, "return settled()");
    text
}

/// Defines in both engines functions that raise and throw, `User`
/// autocommands that do, and a Vimscript and a Lua user command.
fn failing(reading: &Reading) {
    for (engine, _) in reading.engines() {
        lua(
            engine,
            r#"vim.cmd([[
function! ViewRaises()
  echoerr 'the swap handler raised'
endfunction
function! ViewThrows()
  throw 'the swap handler raised'
endfunction
function! ViewDeeper()
  call ViewRaises()
endfunction
autocmd User ViewBoom echoerr 'the swap handler raised'
autocmd User ViewBang throw 'the swap handler raised'
command! ViewZap echo 1
]])
vim.api.nvim_create_user_command('ViewLuaZap', function()
  error('the swap handler raised')
end, {})"#,
        );
    }
}

/// Every way a Vimscript handler can fail is shown as nvim shows it, typed
/// and in a request. Below the handler, in a function it calls or an
/// autocommand it fires, nvim's header names that function or
/// autocommand and view's does not. A command with no expression to raise
/// from fails a request naming `:call` where nvim names the command. Both
/// are differences the chunk doc names.
#[test]
fn every_way_a_vimscript_handler_fails_is_shown_as_nvims_is() {
    let reading = Reading::new("failing");
    failing(&reading);
    let row = RequestRow {
        edit: "edit s_swap/.png",
        choice: "o!raise",
        undofile: false,
        planted: true,
        ticks: 0,
        wrote: Some("E45"),
        residual: Residual::Same,
    };
    // the handler's command, what nvim names below the handler, and the
    // command nvim names in a request where view names `:call`
    for (command, below, named) in [
        ("echoerr 'the swap handler raised'", "", None),
        ("throw 'the swap handler raised'", "", None),
        // `v:errmsg` keeps the first 1024 bytes of what nvim shows
        ("throw repeat('y', 2048)", "", None),
        ("throw 'Lua callback: spoof'", "", None),
        ("call NoSuch()", "", None),
        ("let g:raised = g:nosuch", "", None),
        ("const g:raised = g:nosuch", "", None),
        ("echo g:nosuch", "", None),
        ("echon g:nosuch", "", None),
        ("echomsg g:nosuch", "", None),
        ("execute g:nosuch", "", None),
        ("eval g:nosuch", "", None),
        ("if g:nosuch | endif", "", None),
        ("while g:nosuch | endwhile", "", None),
        ("for x in g:nosuch | endfor", "", None),
        ("lua error('the swap handler raised')", "", None),
        (
            r#"call luaeval('error("the swap handler raised")')"#,
            "",
            None,
        ),
        ("nosuchcommand", "", None),
        ("ViewZap x", "", None),
        ("ViewLuaZap", "", None),
        ("call ViewRaises()", "..function ViewRaises", None),
        ("call ViewThrows()", "..function ViewThrows", None),
        (
            "call ViewDeeper()",
            "..function ViewDeeper[1]..ViewRaises",
            None,
        ),
        (
            "doautocmd User ViewBoom",
            r#"..User Autocommands for "ViewBoom""#,
            None,
        ),
        (
            "doautocmd User ViewBang",
            r#"..User Autocommands for "ViewBang""#,
            None,
        ),
        ("set nosuch", "", Some("set")),
        ("lcd nosuchdir", "", Some("lcd")),
        (r#"normal! "zp"#, "", Some("normal")),
    ] {
        handled(
            &reading,
            "*",
            &format!("let v:swapchoice = 'o' | {command}"),
        );
        request_row(&reading, &row);
        typed_row(&reading, row.edit, row.choice, below);
        let [nvim, view] = reading.engines();
        let (want, got) = (
            raised(&reading, nvim.0, "s_swap/.png"),
            raised(&reading, view.0, "s_swap/.png"),
        );
        let want = want
            .as_str()
            .unwrap_or_else(|| panic!("`{command}`: nvim's request raised nothing"));
        let line = if below.contains("..function ") {
            ", line 1"
        } else {
            ""
        };
        let mut want = want.replace(&format!("{below}{line}:"), ":");
        if let Some(named) = named {
            want = want.replace(&format!("Vim({named}):"), "Vim(call):");
        }
        assert_eq!(
            got.as_str(),
            Some(want.as_str()),
            "a Vimscript handler's `{command}` in a request"
        );
    }

    // a command of the user's own keeps its body through a user command's
    // error raised again
    handled(&reading, "*", "let v:swapchoice = 'o' | nosuchcommand");
    let (plant, keep) = reading.planting("s_swap/.png");
    for (engine, _) in reading.engines() {
        lua(
            engine,
            "vim.api.nvim_create_augroup('mine', {})
            vim.api.nvim_create_autocmd('BufAdd', { group = 'mine',
              callback = function()
                for n = 0, 199 do
                  vim.cmd('command! -buffer ViewOpenRaised'
                    .. (n > 0 and n or '') .. ' let g:mine += 1')
                end
              end })",
        );
    }
    for typed in [false, true] {
        let kept = reading.engines().map(|(engine, _)| {
            lua(
                engine,
                &format!("vim.g.swap_keep = {keep} prepare('{plant}', 'FocusLost') vim.g.mine = 0"),
            );
            if typed {
                typing(engine, ":edit s_swap/.png<CR>", None);
            } else {
                lua(engine, "pcall(vim.cmd, 'edit s_swap/.png')");
            }
            let kept = lua(
                engine,
                "local kept = 0
                for n = 0, 199 do
                  local name = 'ViewOpenRaised' .. (n > 0 and n or '')
                  if vim.fn.exists(':' .. name) == 2 then
                    kept = kept + 1
                    vim.cmd(name)
                  end
                end
                return { kept, vim.g.mine }",
            );
            lua(engine, "return settled()");
            kept
        });
        let want = Value::Array(vec![Value::from(200), Value::from(200)]);
        assert_eq!(
            kept,
            [want.clone(), want],
            "typed {typed}: the user's own `ViewOpenRaised` commands in nvim and view"
        );
    }
    for (engine, _) in reading.engines() {
        lua(engine, "vim.api.nvim_del_augroup_by_name('mine')");
    }
    reading.nothing_handed_over();
}

/// Every way a Lua handler fails is shown as nvim shows it, typed and in a
/// request: an error it reports itself through `vim.notify`, `nvim_echo`
/// or `nvim_err_writeln`, more than one of them, one the history already
/// ends with, and a command it runs that fails.
#[test]
fn every_way_a_lua_handler_fails_is_shown_as_nvims_is() {
    let reading = Reading::new("lua");
    let once = "edit s_swap/.png";
    let twice = "edit s_swap/.png | bwipe! | edit s_swap/.png";
    let after = r#"echomsg "the swap handler raised" | edit s_swap/.png"#;
    let notify = "vim.notify('the swap handler raised', vim.log.levels.ERROR)";
    let echo = "vim.api.nvim_echo({ { 'the swap handler raised' } }, true, { err = true })";
    let writeln = "vim.api.nvim_err_writeln('the swap handler raised')";
    let unkept = "vim.api.nvim_echo({ { 'the swap handler raised' } }, false, { err = true })";
    let again = "vim.notify('and raised again', vim.log.levels.ERROR)";
    let writeln_again = "vim.api.nvim_err_writeln('and raised again')";
    for (edit, body) in [
        (once, notify),
        (once, echo),
        (once, writeln),
        (once, unkept),
        (once, &format!("{notify} {again}")),
        (once, &format!("{notify} {writeln_again}")),
        (once, &format!("{writeln} {again}")),
        (once, &format!("{writeln} {echo} {unkept}")),
        (once, &format!("{writeln} print('and printed')")),
        (
            once,
            &format!("{writeln} vim.api.nvim_echo({{ {{ 'and echoed' }} }}, true, {{}})"),
        ),
        (twice, echo),
        (twice, notify),
        (after, writeln),
        (after, echo),
        (once, r#"vim.cmd('echoerr "the swap handler raised"')"#),
        (once, r#"vim.cmd('throw "the swap handler raised"')"#),
        (once, "vim.cmd('nosuchcommand')"),
    ] {
        let row = RequestRow {
            edit,
            choice: "o!raise",
            undofile: false,
            planted: true,
            ticks: 0,
            wrote: Some("E45"),
            residual: Residual::Same,
        };
        handled(
            &reading,
            "*",
            &format!("lua> vim.v.swapchoice = 'o' {body}"),
        );
        request_row(&reading, &row);
        typed_row(&reading, row.edit, row.choice, "");
        let [nvim, view] = reading.engines();
        assert_eq!(
            raised(&reading, view.0, "s_swap/.png"),
            raised(&reading, nvim.0, "s_swap/.png"),
            "a Lua handler's `{body}` in a request"
        );
    }
    reading.nothing_handed_over();
}

/// Under `:silent!` an edit keeps in `:messages` and `v:errmsg` what nvim's
/// keeps, typed and in a request: the attention message of a swap file a
/// live process holds, an error a Lua handler reports through `vim.notify`,
/// and the `E325` of a prompt answered. A Vimscript handler's `:echomsg` is
/// left out, and inside a request a handler that raises with Quit fires
/// `BufWinEnter` after the first `BufEnter`, which the chunk doc names.
#[test]
fn under_silent_an_edit_keeps_what_nvims_keeps() {
    let reading = Reading::new("silent");
    let _holders = reading.held();
    let said = "the swap handler said";
    // the file, the handler, the probe's answer, the key typed at the
    // prompt, and whether the edit is typed
    for (name, handler, choice, key, typed) in [
        ("s_live/.png", "", "o", None, true),
        ("s_live/.png", "", "o", None, false),
        ("s_live/.png", "", "e", None, true),
        (
            "s_swap/.png",
            "lua> vim.v.swapchoice = 'o' vim.notify('the swap handler raised', vim.log.levels.ERROR)",
            "",
            None,
            true,
        ),
        (
            "s_swap/.png",
            "lua> vim.v.swapchoice = 'o' vim.notify('the swap handler raised', vim.log.levels.ERROR)",
            "",
            None,
            false,
        ),
        (
            "s_swap/.png",
            "let v:swapchoice = 'o' | echomsg 'the swap handler said'",
            "",
            None,
            true,
        ),
        (
            "s_swap/.png",
            "let v:swapchoice = 'o' | echomsg 'the swap handler said'",
            "",
            None,
            false,
        ),
        ("s_swap/.png", "", "", Some("q"), true),
        ("s_swap/.png", "", "", Some("o"), true),
        ("s_swap/.png", "", "q!raise", None, false),
    ] {
        handled(&reading, "*", handler);
        let (plant, keep) = reading.planting(name);
        let plant = if name == "s_live/.png" { "" } else { &plant };
        let [nvim, view] = reading.engines().map(|(engine, _)| {
            lua(
                engine,
                &format!(
                    "vim.g.choice = '{choice}' vim.g.swap_keep = {keep}
                    prepare('{plant}', 'FocusLost')"
                ),
            );
            if typed {
                typing(engine, &format!(":silent! edit {name}<CR>"), key);
            } else {
                lua(engine, &format!("pcall(vim.cmd, 'silent! edit {name}')"));
            }
            let shows = lua(engine, "return shows()");
            let shows = shows.as_array().unwrap();
            // the events across the next turn of the main loop, which the
            // `BufModifiedSet` the chunk doc names for a read runs on
            let mut events = shows[7].as_array().unwrap().clone();
            events.extend(
                lua(engine, "return settled()")
                    .as_array()
                    .unwrap()
                    .iter()
                    .cloned(),
            );
            Value::Array(vec![
                shows[6].clone(),
                shows[5].clone(),
                shows[2].clone(),
                shows[1].clone(),
                Value::Array(events),
            ])
        });
        let case =
            format!("silent! edit {name}, typed {typed}, `{handler}` answering {choice:?} {key:?}");
        // each engine's file is held by a process of its own
        let unheld = |row: Value| {
            let mut row = row.as_array().unwrap().clone();
            let messages = row[0].as_str().unwrap();
            row[0] = Value::from(match messages.split_once("Nvim process ") {
                Some((head, tail)) => {
                    let pid = tail
                        .find(|c: char| !c.is_ascii_digit())
                        .unwrap_or(tail.len());
                    format!("{head}Nvim process N{}", &tail[pid..])
                }
                None => messages.to_owned(),
            });
            row
        };
        let (mut want, got) = (unheld(nvim), unheld(view));
        if handler.contains("echomsg") {
            let messages = want[0].as_str().unwrap();
            assert!(
                messages.contains(said),
                "{case}: nvim's messages {messages:?}"
            );
            want[0] = Value::from(messages.replace(&format!("\n{said}"), ""));
        }
        let (bufname, full) = spelled(&reading.root, name);
        let mut events = want[4].as_array().unwrap().clone();
        let fired = |prefix: &str| {
            events
                .iter()
                .any(|e| e.as_str().is_some_and(|e| e.starts_with(prefix)))
        };
        if fired("BufReadPost ") && !fired("BufModifiedSet ") {
            events.push(Value::from(format!("BufModifiedSet <{bufname}> <{full}>")));
        }
        want[4] = Value::Array(events);
        // the window entered once more the chunk doc names for an edit given
        // up with Quit, and the `BufReadPre` of a Quit typed at the prompt
        if choice == "q!raise" || key == Some("q") {
            let entered = Value::from(format!("BufEnter <{bufname}> <{full}>"));
            let mut events = want[4].as_array().unwrap().clone();
            let at = events
                .iter()
                .position(|e| *e == entered)
                .unwrap_or_else(|| panic!("{case}: no BufEnter in {events:?}"));
            events.insert(
                at + 1,
                Value::from(format!("BufWinEnter <{bufname}> <{full}>")),
            );
            if key == Some("q") {
                events.insert(at, Value::from(format!("BufReadPre <{name}> <{full}>")));
            }
            want[4] = Value::Array(events);
        }
        for (at, field) in ["messages", "v:errmsg", "'readonly'", "the lines", "events"]
            .iter()
            .enumerate()
        {
            assert_eq!(got[at], want[at], "{case}: {field}");
        }
    }
    reading.nothing_handed_over();
}

/// A handler that raises stops at its error, typed as in a request, where
/// a typed edit in nvim runs it on to its end. The four shapes the chunk
/// doc names end differently typed and alike in a request.
#[test]
fn a_handler_stops_where_it_raised() {
    let reading = Reading::new("stops");
    for (engine, _) in reading.engines() {
        lua(
            engine,
            "vim.cmd([[
function! ViewThenQuit()
  echoerr 'the swap handler raised'
  let v:swapchoice = 'q'
endfunction
function! ViewThenEdit()
  echoerr 'the swap handler raised'
  let v:swapchoice = 'e'
endfunction
function! ViewAborts() abort
  echoerr 'the swap handler raised'
  let v:swapchoice = 'e'
endfunction
function! ViewTwice()
  echoerr 'the swap handler raised'
  echoerr 'and raised again'
endfunction
]])",
        );
    }
    let file = || Value::Array(vec![Value::from("s1")]);
    let given_up = || Value::Array(vec![Value::from("")]);
    // the handler, then what a typed edit leaves in nvim and in view: the
    // name, the lines, 'readonly' and `v:errmsg`
    for (handler, nvim_typed, view_typed) in [
        (
            "let v:swapchoice = 'o' | call ViewThenQuit()",
            ("", given_up(), false, "the swap handler raised"),
            ("s_swap/.png", file(), true, "the swap handler raised"),
        ),
        (
            "let v:swapchoice = 'o' | call ViewThenEdit()",
            ("s_swap/.png", file(), false, "the swap handler raised"),
            ("s_swap/.png", file(), true, "the swap handler raised"),
        ),
        (
            "let v:swapchoice = 'o' | call ViewAborts()",
            ("s_swap/.png", file(), false, "the swap handler raised"),
            ("s_swap/.png", file(), true, "the swap handler raised"),
        ),
        (
            "let v:swapchoice = 'o' | try | echoerr 'the swap handler raised' | endtry",
            ("s_swap/.png", given_up(), true, "the swap handler raised"),
            ("s_swap/.png", file(), true, "the swap handler raised"),
        ),
        (
            "let v:swapchoice = 'o' | try | call NoSuch() | finally | let g:fin = 1 | endtry",
            (
                "s_swap/.png",
                given_up(),
                true,
                "E117: Unknown function: NoSuch",
            ),
            (
                "s_swap/.png",
                file(),
                true,
                "E117: Unknown function: NoSuch",
            ),
        ),
        (
            "let v:swapchoice = 'o' | call ViewTwice()",
            ("s_swap/.png", file(), true, "and raised again"),
            ("s_swap/.png", file(), true, "the swap handler raised"),
        ),
    ] {
        handled(&reading, "*", handler);
        let (plant, keep) = reading.planting("s_swap/.png");
        let left = "return { vim.fn.expand('%:.'), vim.fn.getline(1, '$'), vim.bo.readonly,
          vim.v.errmsg }";
        let edit = |engine: &Engine, typed: bool| {
            lua(
                engine,
                &format!("vim.g.swap_keep = {keep} prepare('{plant}', 'FocusLost')"),
            );
            let ok = if typed {
                typing(engine, ":edit s_swap/.png<CR>", None);
                Value::Nil
            } else {
                lua(engine, "return pcall(vim.cmd, 'edit s_swap/.png')")
            };
            let left = lua(engine, left);
            lua(engine, "return settled()");
            (ok, left)
        };
        let [typed_nvim, typed_view] = reading.engines().map(|(engine, _)| edit(engine, true).1);
        for (got, (name, lines, readonly, errmsg), who) in [
            (typed_nvim, nvim_typed, "nvim"),
            (typed_view, view_typed, "view"),
        ] {
            assert_eq!(
                got,
                Value::Array(vec![
                    Value::from(native(name)),
                    lines,
                    Value::from(readonly),
                    Value::from(errmsg)
                ]),
                "`{handler}` typed in {who}: the name, the lines, 'readonly' and v:errmsg"
            );
        }
        let [request_nvim, request_view] = reading.engines().map(|(engine, _)| edit(engine, false));
        assert_eq!(
            request_view.1, request_nvim.1,
            "`{handler}` in a request: the name, the lines, 'readonly' and v:errmsg"
        );
        assert_eq!(
            request_view.0, request_nvim.0,
            "`{handler}` in a request: whether it failed"
        );
    }
    reading.nothing_handed_over();
}

/// Inside a request, a recovery from a swap file older than its file leaves
/// the buffer writable where `'eventignore'` or `'eventignorewin'` keeps nvim
/// from running a `BufReadPre` autocommand, or where none is registered, as
/// nvim's does, whether or not the handler raised. view's engine registers
/// none once its startup is over.
#[test]
fn a_recovery_nvim_runs_no_read_autocommand_for_stays_writable() {
    let reading = Reading::new("deaf");
    for deaf in [
        "prepare(plant, 'BufReadPre')",
        "prepare(plant, 'FocusLost') vim.wo.eventignorewin = 'BufReadPre'",
        "prepare(plant, 'FocusLost')
        vim.api.nvim_clear_autocmds({ group = 'recorder',
          event = 'BufReadPre' })",
    ] {
        for command in [
            "",
            "echoerr 'the swap handler raised'",
            "throw 'the swap handler raised'",
        ] {
            let (handler, choice) = if command.is_empty() {
                (String::new(), "r")
            } else {
                (format!("let v:swapchoice = 'r' | {command}"), "r!raise")
            };
            handled(&reading, "*", &handler);
            let [nvim, view] = reading.engines().map(|(engine, _)| {
                let (plant, keep) = reading.planting("s_stale/.png");
                let read = lua(
                    engine,
                    &format!(
                        "vim.g.choice = '{choice}' vim.g.swap_keep = {keep}
                        local plant = '{plant}'
                        {deaf}
                        local ok = pcall(vim.cmd, 'edit s_stale/.png')
                        return {{ ok, vim.bo.readonly, vim.bo.modified,
                          vim.fn.getline(1, '$'), vim.v.errmsg }}"
                    ),
                );
                lua(
                    engine,
                    "vim.o.eventignore = '' vim.wo.eventignorewin = '' return settled()",
                );
                read
            });
            assert_eq!(
                view, nvim,
                "`{deaf}` / `{handler}`: the request, 'readonly', 'modified', \
                 the lines and v:errmsg after the recovery, view's and nvim's"
            );
            assert_eq!(
                view[1],
                Value::from(false),
                "`{deaf}` / `{handler}`: 'readonly'"
            );
        }
    }
    reading.nothing_handed_over();
}

/// A handler that throws, or raises, after each answer leaves the edit as
/// nvim's does, typed and in a request: a value thrown and not caught
/// gives the read up whatever the answer, as any error does inside a
/// request, and under `:silent!` a typed edit reads the file as the answer
/// says.
#[test]
fn a_handler_that_throws_gives_the_read_up_as_nvims_does() {
    let reading = Reading::new("throws");
    for (edit, answer, wrote) in [
        ("edit s_swap/.png", "o", Some("E45")),
        ("edit s_swap/.png", "e", Some("E45")),
        ("edit s_swap/.png", "d", Some("E45")),
        ("edit s_swap/.png", "r", None),
        ("edit s_swap/.png", "q", Some("E32")),
        ("edit s_swap/.png", "a", Some("E32")),
        ("edit s_stale/.png", "r", None),
    ] {
        let choice = format!("{answer}!raise");
        for command in [
            "echoerr 'the swap handler raised'",
            "",
            "throw 'the swap handler raised'",
        ] {
            let handler = if command.is_empty() {
                String::new()
            } else {
                format!("let v:swapchoice = '{answer}' | {command}")
            };
            handled(&reading, "*", &handler);
            request_row(
                &reading,
                &RequestRow {
                    edit,
                    choice: &choice,
                    undofile: false,
                    planted: true,
                    ticks: 0,
                    wrote,
                    residual: Residual::Same,
                },
            );
            typed_row(&reading, edit, &choice, "");
        }
    }
    // under `:silent!` a value thrown and not caught gives nothing up, and
    // the edit reads the file as the answer says
    for answer in ["o", "e", "d", "r", "q", "a"] {
        let choice = format!("{answer}!raise");
        let edit = "silent! edit s_swap/.png";
        handled(
            &reading,
            "*",
            &format!("let v:swapchoice = '{answer}' | throw 'the swap handler raised'"),
        );
        request_row(
            &reading,
            &RequestRow {
                edit,
                choice: &choice,
                undofile: false,
                planted: true,
                ticks: 0,
                wrote: None,
                residual: Residual::Same,
            },
        );
        typed_row(&reading, edit, &choice, "");
    }
    // nvim leaves out the header of an error from the autocommand the last
    // error came from, which a value thrown names with the chain above it
    let (plant, keep) = reading.planting("s_swap/.png");
    let thrown = "throw 'the swap handler raised'";
    let echoed = "echoerr 'the swap handler raised'";
    let said = "the swap handler raised";
    let caught = format!("E605: Exception not caught: {said}");
    for (first, then, shown) in [
        (echoed, thrown, &caught),
        (thrown, echoed, &said.to_owned()),
    ] {
        for (engine, _) in reading.engines() {
            typing(engine, ":echoerr 'between rows'<CR>", None);
        }
        let mut last = Vec::new();
        for command in [first, then] {
            handled(
                &reading,
                "*",
                &format!("let v:swapchoice = 'o' | {command}"),
            );
            last = reading
                .engines()
                .map(|(engine, _)| {
                    lua(
                        engine,
                        &format!("vim.g.swap_keep = {keep} prepare('{plant}', 'FocusLost')"),
                    );
                    typing(engine, ":edit s_swap/.png<CR>", None);
                    let said = lua(engine, "return messages()");
                    lua(engine, "return settled()");
                    said
                })
                .to_vec();
        }
        assert_eq!(
            last,
            [
                Value::from(format!("\n{shown}")),
                Value::from(format!("\nError in an autocommand:\n{shown}"))
            ],
            "`{then}` typed after `{first}`, nvim's and view's `:messages`"
        );
    }
    reading.nothing_handed_over();
}

/// `messages` with each header line written as the `messages()` of
/// [`PROBE`] writes it.
fn headed(messages: &str) -> String {
    messages
        .split('\n')
        .map(|line| {
            if line.starts_with("Error in ")
                && line.ends_with("\":")
                && line.contains("Autocommands for \"")
            {
                "Error in an autocommand:"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Types `edit` as a command line, or, where it is a `<Cmd>` mapping, the
/// key mapped to it. `below` is the function or autocommand under the
/// handler that nvim's error header names and view's does not, which the
/// chunk doc names: `..function F` or `..User Autocommands for "P"`.
fn typed_row(reading: &Reading, edit: &str, choice: &str, below: &str) {
    let pattern = handled_on(&reading.nvim);
    let (choice, prompted) = prompting(choice);
    let name = edited(edit);
    let (plant, keep) = reading.planting(&name);
    let run = |(engine, pump): (&Engine, &DamagePump)| {
        // an error from no script or autocommand, since nvim leaves out
        // the header of an error from the one the last error came from
        typing(engine, ":echoerr 'between rows'<CR>", None);
        lua(
            engine,
            &format!(
                "vim.g.choice = '{choice}' vim.g.swap_keep = {keep}
                prepare('{plant}', 'FocusLost')"
            ),
        );
        messages_shown(pump);
        let keys = if edit.starts_with("<Cmd>") {
            lua(engine, &format!("vim.keymap.set('n', '<F6>', [[{edit}]])"));
            "<F6>".to_owned()
        } else {
            format!(":{edit}<CR>")
        };
        typing(engine, &keys, prompted);
        let shows = lua(engine, "return shows()");
        let mode = timed(engine, "nvim_get_mode", Vec::new());
        let drawn = messages_shown(pump);
        let later = lua(engine, "return settled()");
        if choice.starts_with('a') || prompted == Some("a") {
            interrupts(engine, edit);
        }
        (shows, mode, later, drawn)
    };
    let [nvim, view] = reading.engines();
    let (want, got) = (run(nvim), run(view));
    let case = format!(
        "typed {edit} (swap answer {choice}, typed {prompted:?}, handler {})",
        handler_of(&reading.nvim)
    );
    let fields = got.0.as_array().unwrap();
    // the handler's error is kept where it raised; an Abort, a `silent!`
    // edit, a prompt and an `nvim_echo` with no history keep nothing
    let silent = edit.starts_with("silent!");
    let shown = !fields[6].as_str().unwrap().is_empty();
    let handler = handler_of(&reading.nvim);
    let unkept = handler.contains("} }, false, {")
        && !["} }, true, {", "writeln", "notify"]
            .iter()
            .any(|kept| handler.contains(kept));
    if name == "s_swap/.png" {
        assert_eq!(
            shown,
            choice.ends_with("raise")
                && choice != "a!raise"
                && !silent
                && !unkept
                && prompted.is_none(),
            "{case}: {:?}",
            fields[6]
        );
    }
    // a `:view` of a buffer read before, which the chunk doc names as
    // checking the swap file once more and keeping it
    let again = edit.contains("| view");
    // a `try` around an Abort that raises, which the chunk doc names as
    // catching `Vim:Interrupt` where nvim's catches nothing
    let caught = edit.starts_with("try") && choice == "a!raise";
    // a `try` around an edit whose prompt was answered, which the chunk
    // doc names as catching nvim's `E325` and nothing of the hand-off's
    let attention = edit.starts_with("try") && prompted.is_some_and(|key| key != "a");
    // nvim's header with what it names below the handler taken out: a
    // function adds the line, on a line of its own in `:messages`, and a
    // value thrown names the chain once more before the handler's own
    let header = format!("Error in SwapExists Autocommands for \"{pattern}\":");
    let lacks = |text: &str, sep: &str| {
        if below.is_empty() {
            return text.to_owned();
        }
        let line = if below.contains("..function ") {
            format!(":{sep}line    1:")
        } else {
            ":".to_owned()
        };
        text.replace(&format!("{below}[1].."), "..")
            .replace(&format!("{below}.."), "..")
            .replace(&format!("{below}{line}"), ":")
    };
    let mut want_fields = want.0.as_array().unwrap().clone();
    if !below.is_empty() {
        want_fields[6] = Value::from(headed(&lacks(want_fields[6].as_str().unwrap(), "\n")));
    }
    assert_eq!(fields.len(), SHOWN_FIELDS.len(), "{case}");
    for ((field, got), want) in SHOWN_FIELDS.iter().zip(fields).zip(&want_fields) {
        let quiet = if *field == "messages" { "" } else { "earlier" };
        match *field {
            "events" => {}
            "swap file" if again => {
                assert!(
                    got.as_str().is_some_and(|ext| ext.starts_with("sw"))
                        && want.as_str() == Some(""),
                    "{case}: {field}: {got:?} {want:?}"
                );
            }
            // the `E325` the chunk doc names for a prompt answered, and the
            // error of a handler that raised before it
            "v:errmsg" | "messages" if prompted.is_some() && !attention => {
                let want = want.as_str().unwrap();
                assert_eq!(got.as_str(), Some(quiet), "{case}: {field}");
                assert!(want.ends_with("E325: ATTENTION"), "{case}: {field}: {want}");
                assert_eq!(
                    want.contains("the swap handler raised"),
                    choice == "!raise" && *field == "messages",
                    "{case}: {field}: {want}"
                );
            }
            // the error the chunk doc names a typed Abort that raises as
            // showing none of, which a `silent!` edit keeps out of
            // `:messages` under nvim as well
            "v:errmsg" | "messages"
                if choice == "a!raise" && !caught && !(silent && *field == "messages") =>
            {
                let want = want.as_str().unwrap();
                assert_eq!(got.as_str(), Some(quiet), "{case}: {field}");
                assert!(
                    want.contains("the swap handler raised"),
                    "{case}: {field}: {want}"
                );
            }
            // under ext_messages a message or a prompt is off the grid, so
            // the screen shows only the buffer; `v:errmsg`, `:messages` and
            // the mode carry the rest
            _ => assert_eq!(got, want, "{case}: {field}"),
        }
    }
    assert_eq!(got.1, want.1, "{case}: the mode");
    // what each engine draws, with the error's first line naming the
    // autocommand it was raised in as the chunk doc says; nvim's `E325` and
    // the error of a handler that raised before its prompt are drawn by
    // nvim alone, and a prompt's dates differ
    let drawn = |shown: &[String], source: &str| {
        shown
            .iter()
            .map(|m| {
                let m = m
                    .replace(source, "Error in an autocommand:")
                    .replace("swp-view", "swp-nvim");
                if m.starts_with("confirm: ") {
                    "confirm".to_owned()
                } else {
                    m
                }
            })
            .collect::<Vec<_>>()
    };
    let want_shown: Vec<String> = want.3.iter().map(|m| lacks(m, "")).collect();
    let mut want_drawn = drawn(&want_shown, &header);
    if prompted.is_some() || choice == "a!raise" {
        want_drawn
            .retain(|m| !m.contains("the swap handler raised") && m != "emsg: E325: ATTENTION");
    }
    let handoff = "Error in BufReadCmd Autocommands for \"*.[pP][nN][gG]\"";
    let got_shown: Vec<String> = got
        .3
        .iter()
        .map(|m| m.replace(&format!("{}..", &handoff["Error in ".len()..]), ""))
        .collect();
    let got_drawn: Vec<String> = drawn(&got_shown, &header)
        .iter()
        .map(|m| m.replace(&format!("{handoff}:"), "Error in an autocommand:"))
        .collect();
    assert_eq!(got_drawn, want_drawn, "{case}: what is drawn");
    // the `BufModifiedSet` the chunk doc names for a read runs before the
    // next typed key, so the events are compared across that turn
    let events = |row: &(Value, Value, Value, Vec<String>)| {
        let mut all = row.0.as_array().unwrap()[7].as_array().unwrap().clone();
        all.extend(row.2.as_array().unwrap().iter().cloned());
        all
    };
    let mut want_events = events(&want);
    if caught {
        let at = want.0.as_array().unwrap()[7].as_array().unwrap().len();
        want_events.insert(at, Value::from("Vim:Interrupt"));
    }
    if attention {
        let at = want_events
            .iter()
            .position(|e| e.as_str() == Some("Vim(edit):E325: ATTENTION"))
            .unwrap_or_else(|| panic!("{case}: nvim's `E325` caught: {want_events:?}"));
        want_events.remove(at);
    }
    let (bufname, full) = spelled(&reading.root, &name);
    let modified_set = |e: &Value| e.as_str().is_some_and(|e| e.starts_with("BufModifiedSet "));
    // nvim gives the read up where its `BufReadPost` does not fire
    let read = want_events
        .iter()
        .any(|e| e.as_str().is_some_and(|e| e.starts_with("BufReadPost ")));
    if read && !want_events.iter().any(modified_set) {
        want_events.push(Value::from(format!("BufModifiedSet <{bufname}> <{full}>")));
    }
    // the window entered once more the chunk doc names for an edit given
    // up with Quit where nvim has entered the buffer, and the `BufReadPre`
    // of a Quit typed at the prompt
    if choice.starts_with('q') || prompted == Some("q") {
        let at = want_events
            .iter()
            .position(|e| e.as_str().is_some_and(|e| e.starts_with("BufWinLeave ")))
            .unwrap_or_else(|| panic!("{case}: no BufWinLeave in {want_events:?}"));
        let entered = format!("BufEnter <{bufname}> <{full}>");
        if at > 0 && want_events[at - 1].as_str() == Some(entered.as_str()) {
            want_events.insert(at, Value::from(format!("BufWinEnter <{bufname}> <{full}>")));
            if prompted == Some("q") {
                want_events.insert(at - 1, Value::from(format!("BufReadPre <{name}> <{full}>")));
            }
        }
    }
    let mut got_events = events(&got);
    if again {
        let asks = |events: &mut Vec<Value>| {
            let before = events.len();
            events.retain(|e| !e.as_str().is_some_and(|e| e.starts_with("SwapExists ")));
            before - events.len()
        };
        let (got_asks, want_asks) = (asks(&mut got_events), asks(&mut want_events));
        assert_eq!(got_asks, want_asks + 1, "{case}: the swap file checked");
    }
    assert_eq!(got_events, want_events, "{case}: events");
}

/// The paths `line` hands over while a plugin of the group `plug` listens
/// on `event` for `pattern`, and how many times the plugin ran.
fn edit_with_plugin(
    engine: &Engine,
    rx: &Receiver<Msg>,
    event: &str,
    pattern: &str,
    line: &str,
) -> (Vec<PathBuf>, u64) {
    lua(
        engine,
        &format!(
            "vim.g.fired = 0
            vim.api.nvim_create_autocmd('{event}', {{
              group = vim.api.nvim_create_augroup('plug', {{}}),
              pattern = '{pattern}',
              callback = function() vim.g.fired = vim.g.fired + 1 end,
            }})"
        ),
    );
    command(engine, line);
    let paths = handed(rx, QUIET);
    let fired = eval(engine, "g:fired").as_u64().unwrap();
    lua(
        engine,
        "vim.api.nvim_del_augroup_by_name('plug')
        vim.cmd('edit A.txt')
        for _, b in ipairs(vim.api.nvim_list_bufs()) do
          local tail = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(b), ':t')
          if tail ~= 'A.txt' and tail ~= 'B.txt' then
            vim.api.nvim_buf_delete(b, { force = true })
          end
        end",
    );
    (paths, fired)
}

#[test]
fn a_pattern_names_a_file_as_nvim_matches_it() {
    let root = scratch_root("match");
    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::write(root.join("assets/a.png"), "not a picture\n").unwrap();
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    // the last column is the path handed over, or nothing where the
    // plugin keeps the file and runs once
    for (fileignorecase, event, pattern, typed, handed_over) in [
        (false, "BufWinEnter", "*.png", "SHOT.PNG", Some("SHOT.PNG")),
        (true, "BufWinEnter", "*.png", "SHOT.PNG", None),
        (false, "BufWinEnter", "assets/*.png", "assets/a.png", None),
        (
            false,
            "BufWinEnter",
            "assets/*.png",
            "./assets/a.png",
            Some("assets/a.png"),
        ),
        (false, "BufEnter", "*.png", "pic.png", None),
        (false, "BufReadPre", "assets/*.png", "assets/a.png", None),
        (false, "BufReadPost", "assets/*.png", "assets/a.png", None),
    ] {
        command(
            &engine,
            &format!(
                "set {}fileignorecase",
                if fileignorecase { "" } else { "no" }
            ),
        );
        let want = match handed_over {
            Some(name) => (vec![root.join(name)], 0),
            None => (Vec::new(), 1),
        };
        assert_eq!(
            edit_with_plugin(&engine, &rx, event, pattern, &format!("edit {typed}")),
            want,
            "{event} {pattern}, 'fileignorecase' {fileignorecase}: {typed}"
        );
    }
}

#[test]
fn a_plugin_loaded_on_the_first_picture_read_keeps_it() {
    let root = scratch_root("lazy");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    lua(
        &engine,
        "vim.g.loaded_pictures, vim.g.drawn = 0, 0
        vim.api.nvim_create_autocmd('BufReadPre', {
          group = vim.api.nvim_create_augroup('lazy_handler_event', {}),
          pattern = '*.png',
          once = true,
          callback = function()
            vim.g.loaded_pictures = 1
            vim.api.nvim_create_autocmd('BufWinEnter', {
              group = vim.api.nvim_create_augroup('pictures', {}),
              pattern = '*.png',
              callback = function() vim.g.drawn = vim.g.drawn + 1 end,
            })
          end,
        })",
    );
    command(&engine, "edit pic.png");
    let after = shown(&engine);
    assert!(
        handed(&rx, QUIET).is_empty(),
        "a plugin loads on BufReadPre *.png, yet pic.png was handed over"
    );
    assert_eq!(after.current, "pic.png");
    assert_eq!(
        eval(&engine, "[g:loaded_pictures, g:drawn]"),
        Value::Array(vec![Value::from(1), Value::from(1)]),
        "the plugin loaded, then drew pic.png once"
    );
}

#[test]
fn a_pattern_nothing_can_compile_is_logged_and_left_out() {
    let root = scratch_root("broken");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    lua(
        &engine,
        "for _, name in ipairs({ 'broken', 'broken_too' }) do
          vim.api.nvim_create_autocmd('BufWinEnter', {
            group = vim.api.nvim_create_augroup(name, {}),
            pattern = '[',
            callback = function() end,
          })
        end",
    );
    let skipped = |rx: &Receiver<Msg>| {
        let mut seen = Vec::new();
        let mut paths = Vec::new();
        while let Ok(msg) = rx.recv_timeout(view_test_support::host_deadline(QUIET)) {
            match msg {
                Msg::OpenPatternSkipped {
                    event,
                    pattern,
                    group,
                } => seen.push(format!("{event} {pattern} {group}")),
                Msg::OpenHandedOver { path, .. } => paths.push(path),
                _ => {}
            }
        }
        (seen, paths)
    };
    command(&engine, "edit pic.png");
    assert_eq!(
        skipped(&rx),
        (
            vec![
                "BufWinEnter [ broken".to_owned(),
                "BufWinEnter [ broken_too".to_owned()
            ],
            vec![root.join("pic.png")]
        ),
        "a pattern that cannot compile turned the hand-off off"
    );
    assert_eq!(
        edit_with_plugin(&engine, &rx, "BufWinEnter", "*.png", "edit pic.png"),
        (Vec::new(), 1),
        "a plugin beside the pattern that cannot compile lost pic.png"
    );
    command(&engine, "edit clip.mkv");
    assert_eq!(
        skipped(&rx),
        (Vec::new(), vec![root.join("clip.mkv")]),
        "the pattern was logged twice"
    );
}

/// A `:redir` capture open across a typed edit receives what nvim's
/// receives and what the chunk doc names beside it: the line the read
/// writes for the file, the header an error under `:silent!` adds, and
/// `:messages` where a Lua handler reported its own error.
#[test]
fn a_redirect_open_across_an_edit_receives_what_the_chunk_doc_names() {
    let reading = Reading::new("redir");
    let (_, full) = spelled(&reading.root, "s_swap/.png");
    let handoff = "BufReadCmd Autocommands for \"*.[pP][nN][gG]\"";
    let silenced = format!("\nError in script nvim_exec2() called at {handoff}:0:\nline    1:\n");
    for (handler, edit, before, after) in [
        ("let v:swapchoice = 'o'", "edit s_swap/.png", "", "\n"),
        (
            "let v:swapchoice = 'o' | throw 'the swap handler raised'",
            "silent! edit s_swap/.png",
            silenced.as_str(),
            "\r\n",
        ),
        (
            "let v:swapchoice = 'e' | throw 'the swap handler raised'",
            "silent! edit s_swap/.png",
            silenced.as_str(),
            "\r\n",
        ),
        (
            "lua> vim.v.swapchoice = 'o' \
             vim.notify('the swap handler raised', vim.log.levels.ERROR)",
            "edit s_swap/.png",
            "\n",
            "\n",
        ),
        (
            "lua> vim.v.swapchoice = 'o' \
             vim.api.nvim_err_writeln('the swap handler raised')",
            "edit s_swap/.png",
            "",
            "\n",
        ),
    ] {
        handled(&reading, "*", handler);
        let (plant, keep) = reading.planting("s_swap/.png");
        let [nvim, view] = reading.engines().map(|(engine, _)| {
            lua(
                engine,
                &format!(
                    "vim.g.choice = '' vim.g.swap_keep = {keep}
                    prepare('{plant}', 'FocusLost')
                    vim.cmd('echomsg \"before\"')"
                ),
            );
            typing(
                engine,
                &format!(":redir => g:cap | {edit} | redir END<CR>"),
                None,
            );
            let cap = lua(engine, "return { vim.g.cap, vim.bo.readonly }");
            lua(engine, "return settled()");
            cap
        });
        let ro = if nvim[1].as_bool() == Some(true) {
            "[readonly]"
        } else {
            ""
        };
        let tags = format!("{ro}{UNIX_FORMAT}");
        let tags = if tags.is_empty() {
            tags
        } else {
            format!(" {tags}")
        };
        let want = format!(
            "{before}{}{after}\"{full}\"{tags} 1L, 3B",
            nvim[0].as_str().unwrap()
        );
        assert_eq!(
            view[0]
                .as_str()
                .map(|cap| cap.replace(&format!("{handoff}.."), "")),
            Some(want),
            "`{handler}` / {edit}: the capture, view's and nvim's"
        );
    }
    reading.nothing_handed_over();
}

/// A typed edit of a picture reaches view as the hand-off, then nvim draws
/// the window with the edited buffer before its queued callback puts the
/// buffer it had back, and the callback says so once it has, with a flush
/// behind it that draws the window with that buffer. The flush between the
/// hand-off and the callback's word is the one view holds paint over.
///
/// Every message is taken off the channel only once nvim has gone quiet,
/// the way a loop that falls behind nvim takes them, and is then drained
/// the way `runtime::run`'s loop drains: each message through
/// `DamagePump::admit`, a wakeup through `take_damage_folded`, and one
/// more such drain once a message is applied. A loop that far behind
/// finds every frame staged at its first drain, so the order seen is the
/// order the drain keeps.
#[test]
fn a_typed_edit_says_when_the_window_has_its_buffer_back() {
    let root = scratch_root("settled");
    let (engine, rx, pump) = spawn_with(
        &root,
        Some((true, true)),
        view_engine::UI_EXT_OPTIONS,
        (80, 24),
    );
    // admitted as the loop admits them, so a barrier startup raised is
    // passed before the edit is typed
    while let Ok(msg) = rx.recv_timeout(view_test_support::host_deadline(QUIET)) {
        let _ = pump.admit(msg);
    }
    let _ = pump.take_damage();
    engine.handle.input(":edit pic.png<CR>").unwrap();
    let mut received = Vec::new();
    while let Ok(msg) = rx.recv_timeout(view_test_support::host_deadline(SETTLED)) {
        let settled = matches!(msg, Msg::OpenSettled { .. });
        received.push(msg);
        if settled {
            break;
        }
    }
    // the flush that draws the buffer back follows the callback's word
    while let Ok(msg) = rx.recv_timeout(view_test_support::host_deadline(QUIET)) {
        received.push(msg);
    }
    let flushes = |events: &[UiEvent]| events.iter().any(|e| matches!(e, UiEvent::Flush));
    let mut seen = Vec::new();
    for msg in received {
        let admitted = pump.admit(msg);
        if admitted.before.is_some_and(|(events, _)| flushes(&events)) {
            seen.push("flush");
        }
        match admitted.msg {
            Msg::OpenHandedOver { .. } => seen.push("open"),
            Msg::OpenSettled { .. } => seen.push("settled"),
            Msg::RedrawReady if flushes(&pump.take_damage_folded().0) => seen.push("flush"),
            _ => {}
        }
        if flushes(&pump.take_damage_folded().0) {
            seen.push("flush");
        }
    }
    let at = |what: &str| seen.iter().position(|name| *name == what);
    let (Some(open), Some(settled)) = (at("open"), at("settled")) else {
        panic!("{seen:?}");
    };
    assert!(open < settled, "{seen:?}");
    assert!(
        seen[open..settled].contains(&"flush"),
        "no frame drawn between the hand-off and the callback: {seen:?}"
    );
    assert!(
        seen[settled..].contains(&"flush"),
        "no frame drawn once the buffer is back: {seen:?}"
    );
    assert_eq!(shown(&engine), as_it_was());
}

/// The callback still says it is done when it raises on the way, here at
/// the call that puts the window's buffer back.
#[test]
fn a_hand_off_callback_that_raises_still_says_it_is_done() {
    let root = scratch_root("settled-raise");
    let (engine, rx) = spawn(&root, true, true);
    handed(&rx, QUIET);
    engine
        .handle
        .command(":lua vim.api.nvim_win_call = function() error('raised') end")
        .unwrap();
    engine.handle.input(":edit pic.png<CR>").unwrap();
    let mut settled = false;
    while let Ok(msg) = rx.recv_timeout(view_test_support::host_deadline(QUIET)) {
        settled |= matches!(msg, Msg::OpenSettled { .. });
    }
    assert!(settled, "the callback raised and said nothing");
}
