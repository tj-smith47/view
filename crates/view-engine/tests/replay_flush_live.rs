//! Live-nvim proof of what the answer to a branch replay's flush waits for:
//! a flush waits for the treesitter parse of every shown window and for the
//! highlighter to take it up, within its cap, and a settle waits for every
//! callback queued behind it and for the language servers of the shown
//! buffers to initialize. Each test attaches a UI, so the highlighter runs
//! its own parses beside the flush's.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rmpv::Value;
use view_core::msg::Msg;
use view_engine::process::{Engine, EngineConfig};

/// Opens a markdown buffer long enough that its parse outlasts one slice,
/// parses it and splits the window, scrolling one half far down. When the
/// argument is true, then edits the top line, which leaves the tree stale.
/// Records, at each answer to a flush, whether the highlighter was still
/// parsing and whether the tree was current.
const SPLIT: &str = "\
local edit = ...
local lines = {}
for i = 1, 20000 do
  lines[#lines + 1] = '# heading ' .. i
  lines[#lines + 1] = 'some *text* with `code` in it'
end
vim.api.nvim_buf_set_lines(0, 0, -1, false, lines)
vim.bo.filetype = 'markdown'
vim.treesitter.start(0, 'markdown')
vim.treesitter.get_parser(0):parse(true)
vim.cmd('split')
vim.cmd('normal! 30000Gzt')
if edit then
  vim.api.nvim_buf_set_lines(0, 0, 0, false, { 'a line replayed above' })
end
local hl = vim.treesitter.highlighter.active[vim.api.nvim_get_current_buf()]
_G.observe = function()
  return { hl.parsing, hl.tree:is_valid(true) }
end
return hl.tree:is_valid(true)";

/// Records `_G.observe()` at each answer to a flush, as nvim sends it.
const RECORD_AT_ANSWER: &str = "\
local notify = vim.rpcnotify
_G.at_answer = {}
vim.rpcnotify = function(channel, method, event, ...)
  if event == 'replay_flushed' then
    table.insert(_G.at_answer, _G.observe())
  end
  return notify(channel, method, event, ...)
end";

/// Marks the shown buffer's highlighter as parsing, with a parse in flight
/// on its tree, the way its own parse does, for `...` milliseconds. A
/// negative time leaves the parse in flight for good.
const HIGHLIGHTER_BUSY: &str = "\
local held = ...
local hl = vim.treesitter.highlighter.active[vim.api.nvim_get_current_buf()]
hl.parsing = true
hl.tree._ranges_being_parsed['view-test'] = true
if held >= 0 then
  vim.defer_fn(function()
    hl.tree._ranges_being_parsed['view-test'] = nil
    hl.parsing = false
  end, held)
end";

const AT_ANSWER: &str = "return _G.at_answer";

/// The longest a settle in these tests may wait.
const SETTLE_CAP: Duration = Duration::from_secs(3);

fn engine() -> (Engine, mpsc::Receiver<Msg>, view_engine::DamagePump) {
    let mut engine = Engine::spawn(EngineConfig::isolated()).expect("spawn engine");
    let (tx, rx) = mpsc::sync_channel(4096);
    let (pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS_MULTIGRID)
        .expect("attach a UI");
    (engine, rx, pump)
}

fn lua(engine: &Engine, chunk: &str, args: Vec<Value>) -> Value {
    engine
        .handle
        .request_timeout(
            "nvim_exec_lua",
            vec![Value::from(chunk), Value::Array(args)],
            common::rpc_deadline(),
        )
        .expect("the chunk runs")
}

/// Waits for the answer to flush `generation`, draining the redraws the
/// attached UI is sent meanwhile.
fn answered(rx: &mpsc::Receiver<Msg>, pump: &view_engine::DamagePump, generation: u64) -> bool {
    let deadline = Instant::now() + common::rpc_deadline_for(4);
    std::iter::from_fn(|| {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
    })
    .inspect(|msg| {
        if matches!(msg, Msg::RedrawReady) {
            let _ = pump.take_damage();
        }
    })
    .any(|msg| matches!(msg, Msg::ReplayFlushed { generation: g } if g == generation))
}

/// What `_G.observe()` returned at each answer, as `Value`s.
fn at_answer(engine: &Engine) -> Value {
    lua(engine, AT_ANSWER, Vec::new())
}

fn pairs(values: &[(bool, bool)]) -> Value {
    Value::Array(
        values
            .iter()
            .map(|(a, b)| Value::Array(vec![Value::from(*a), Value::from(*b)]))
            .collect(),
    )
}

#[test]
fn the_flush_answer_waits_for_every_shown_window_to_be_highlighted() {
    let (engine, rx, pump) = engine();
    assert_eq!(
        lua(&engine, SPLIT, vec![Value::from(true)]).as_bool(),
        Some(false),
        "the edit left the tree current, so this proves nothing"
    );
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    lua(&engine, HIGHLIGHTER_BUSY, vec![Value::from(300)]);
    engine.handle.flush_replay(7, None).expect("ask the flush");
    assert!(answered(&rx, &pump, 7), "the flush was never answered");
    assert_eq!(
        at_answer(&engine),
        pairs(&[(false, true)]),
        "the flush was answered while the highlighter was still parsing, \
         or over a stale tree"
    );
}

#[test]
fn a_highlighter_that_never_finishes_is_answered_inside_the_cap() {
    let (engine, rx, pump) = engine();
    lua(&engine, SPLIT, vec![Value::from(false)]);
    lua(&engine, "vim.o.redrawtime = 600000", Vec::new());
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    lua(&engine, HIGHLIGHTER_BUSY, vec![Value::from(-1)]);
    engine.handle.flush_replay(8, None).expect("ask the flush");
    assert!(
        answered(&rx, &pump, 8),
        "the flush waited out 'redrawtime' past view's own bound"
    );
    assert_eq!(
        at_answer(&engine),
        pairs(&[(true, true)]),
        "the highlighter finished, so the cap was never reached"
    );
}

/// A parse that fails leaves its highlighter marked parsing with no parse
/// in flight, and the flush answers without waiting for it.
#[test]
fn a_flush_does_not_wait_on_a_parse_that_failed() {
    let (engine, rx, pump) = engine();
    lua(&engine, SPLIT, vec![Value::from(false)]);
    lua(
        &engine,
        "vim.o.redrawtime = 600000
local hl = vim.treesitter.highlighter.active[vim.api.nvim_get_current_buf()]
hl.parsing = true
_G.observe = function()
  local idle = next(hl.tree._ranges_being_parsed) == nil
  return { (vim.uv.hrtime() - _G.asked) / 1e6, idle }
end",
        Vec::new(),
    );
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    lua(&engine, "_G.asked = vim.uv.hrtime()", Vec::new());
    engine.handle.flush_replay(16, None).expect("ask the flush");
    assert!(answered(&rx, &pump, 16), "the flush was never answered");
    let took = at_answer(&engine);
    let first = took.as_array().and_then(|a| a.first()?.as_array());
    let ms = first.and_then(|a| a.first()?.as_f64());
    let idle = first.and_then(|a| a.get(1)?.as_bool());
    assert_eq!(idle, Some(true), "a parse was in flight: {took:?}");
    assert!(
        ms.is_some_and(|ms| ms < 500.0),
        "the flush waited on a failed parse: {took:?} ms"
    );
}

#[test]
fn a_window_that_cannot_be_read_still_lets_the_flush_answer() {
    let (engine, rx, pump) = engine();
    lua(
        &engine,
        "setmetatable(vim.treesitter.highlighter.active, \
         { __index = function() error('unreadable') end })",
        Vec::new(),
    );
    engine.handle.flush_replay(9, None).expect("ask the flush");
    assert!(answered(&rx, &pump, 9), "the flush was never answered");
}

#[test]
fn a_flush_with_nothing_to_parse_redraws_nothing_and_arms_no_timer() {
    let (engine, rx, pump) = engine();
    lua(
        &engine,
        "_G.redraws, _G.timers = 0, 0
local redraw, defer = vim.api.nvim__redraw, vim.defer_fn
vim.api.nvim__redraw = function(...)
  _G.redraws = _G.redraws + 1
  return redraw(...)
end
vim.defer_fn = function(...)
  _G.timers = _G.timers + 1
  return defer(...)
end
_G.observe = function()
  return { _G.redraws, _G.timers }
end",
        Vec::new(),
    );
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    engine.handle.flush_replay(10, None).expect("ask the flush");
    assert!(answered(&rx, &pump, 10), "the flush was never answered");
    assert_eq!(
        at_answer(&engine),
        Value::Array(vec![Value::Array(vec![Value::from(0), Value::from(0)])]),
        "a flush that waited on no parse forced a redraw or armed a timer"
    );
}

#[test]
fn a_settle_answers_after_every_callback_queued_behind_it() {
    let (engine, rx, pump) = engine();
    lua(
        &engine,
        "_G.ran = 0
_G.observe = function()
  return _G.ran
end",
        Vec::new(),
    );
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    // long enough that the settle arrives while it still runs
    lua(
        &engine,
        "local function deferred(depth)
  vim.schedule(function()
    _G.ran = _G.ran + 1
    if depth > 1 then
      deferred(depth - 1)
    end
  end)
end
deferred(20000)",
        Vec::new(),
    );
    engine
        .handle
        .flush_replay(11, Some(SETTLE_CAP))
        .expect("ask the settle");
    assert!(answered(&rx, &pump, 11), "the settle was never answered");
    assert_eq!(
        at_answer(&engine),
        Value::Array(vec![Value::from(20000)]),
        "the settle answered ahead of deferred work"
    );
}

/// A `SafeState` handler registered ahead of the settle's own runs first at
/// the settle's first `SafeState`, and what it queues there has run by the
/// answer.
#[test]
fn a_settle_answers_after_work_a_safestate_handler_ahead_of_it_queues() {
    let (engine, rx, pump) = engine();
    lua(
        &engine,
        "_G.late = false
local queued = false
vim.api.nvim_create_autocmd('SafeState', {
  callback = function()
    local handlers = vim.api.nvim_get_autocmds({ event = 'SafeState' })
    if not queued and #handlers > 1 then
      queued = true
      vim.schedule(function()
        _G.late = true
      end)
    end
  end,
})
_G.observe = function()
  return _G.late
end",
        Vec::new(),
    );
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    engine
        .handle
        .flush_replay(12, Some(SETTLE_CAP))
        .expect("ask the settle");
    assert!(answered(&rx, &pump, 12), "the settle was never answered");
    assert_eq!(
        at_answer(&engine),
        Value::Array(vec![Value::from(true)]),
        "the settle answered ahead of work queued at its first SafeState"
    );
}

/// A language server attached to the shown buffer that answers
/// `initialize` late holds the settle until it has initialized.
#[test]
fn a_settle_waits_for_a_shown_buffers_language_server_to_initialize() {
    let (engine, rx, pump) = engine();
    lua(
        &engine,
        "local function server(dispatchers)
  local id = 0
  return {
    request = function(method, _, callback)
      id = id + 1
      if method == 'initialize' then
        vim.defer_fn(function()
          callback(nil, { capabilities = {} })
        end, 300)
      end
      return true, id
    end,
    notify = function()
      return true
    end,
    is_closing = function()
      return false
    end,
    terminate = function() end,
  }
end
local client = vim.lsp.start({ name = 'late', cmd = server })
_G.observe = function()
  return vim.lsp.get_client_by_id(client).initialized == true
end",
        Vec::new(),
    );
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    engine
        .handle
        .flush_replay(13, Some(SETTLE_CAP))
        .expect("ask the settle");
    assert!(answered(&rx, &pump, 13), "the settle was never answered");
    assert_eq!(
        at_answer(&engine),
        Value::Array(vec![Value::from(true)]),
        "the settle answered before the language server initialized"
    );
}

/// The settle says how long it took, ahead of its answer.
#[test]
fn a_settle_says_how_long_it_took() {
    let (engine, rx, pump) = engine();
    engine
        .handle
        .flush_replay(14, Some(SETTLE_CAP))
        .expect("ask the settle");
    let deadline = Instant::now() + common::rpc_deadline_for(4);
    let mut said = None;
    while let Ok(msg) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match msg {
            Msg::RedrawReady => drop(pump.take_damage()),
            Msg::EngineSettled { after, capped, .. } => said = Some((after, capped)),
            Msg::ReplayFlushed { generation: 14 } => break,
            _ => {}
        }
    }
    let (after, capped) = said.expect("the settle said nothing before its answer");
    assert!(after < SETTLE_CAP, "{after:?}");
    assert!(
        !capped,
        "a settle with no server to wait on said it was capped"
    );
}

/// A language server that never initializes holds the settle for half its
/// bound, and the settle says it stopped at that cap.
#[test]
fn a_settle_stops_waiting_on_a_server_at_half_its_bound_and_says_so() {
    let (engine, rx, pump) = engine();
    lua(
        &engine,
        "vim.lsp.start({ name = 'mute', cmd = function() return {
  request = function() return true, 1 end,
  notify = function() return true end,
  is_closing = function() return false end,
  terminate = function() end,
} end })",
        Vec::new(),
    );
    let bound = Duration::from_secs(2);
    engine
        .handle
        .flush_replay(18, Some(bound))
        .expect("ask the settle");
    let deadline = Instant::now() + common::rpc_deadline_for(4);
    let mut said = None;
    while let Ok(msg) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match msg {
            Msg::RedrawReady => drop(pump.take_damage()),
            Msg::EngineSettled { after, capped, .. } => said = Some((after, capped)),
            Msg::ReplayFlushed { generation: 18 } => break,
            _ => {}
        }
    }
    let (after, capped) = said.expect("the settle said nothing before its answer");
    assert!(capped, "the settle did not say it stopped at the cap");
    assert!(
        after >= bound / 2 && after < bound,
        "the server held the settle {after:?}, against a bound of {bound:?}"
    );
}

/// nvim says whether it is blocked on a prompt, and a pending character
/// argument is one.
#[test]
fn nvim_says_whether_it_is_blocked_on_a_prompt() {
    let (engine, rx, pump) = engine();
    let asked = |generation: u64| {
        engine
            .handle
            .replay_blocking(generation)
            .expect("ask whether nvim is blocked");
        let deadline = Instant::now() + common::rpc_deadline_for(4);
        while let Ok(msg) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            match msg {
                Msg::RedrawReady => drop(pump.take_damage()),
                Msg::ReplayBlocking {
                    generation: g,
                    blocking,
                } if g == generation => return Some(blocking),
                _ => {}
            }
        }
        None
    };
    assert_eq!(asked(19), Some(false), "an idle nvim");
    engine.handle.input("f").expect("send the input");
    assert_eq!(asked(20), Some(true), "nvim waiting for the character of f");
}

/// A highlighter kept parsing is polled on a timer, so the flush queues a
/// handful of callbacks while it waits.
#[test]
fn a_flush_waiting_on_a_parse_polls_on_a_timer() {
    let (engine, rx, pump) = engine();
    lua(&engine, SPLIT, vec![Value::from(false)]);
    lua(
        &engine,
        "_G.schedules = 0
local schedule = vim.schedule
vim.schedule = function(...)
  _G.schedules = _G.schedules + 1
  return schedule(...)
end
_G.observe = function()
  return _G.schedules
end",
        Vec::new(),
    );
    lua(&engine, RECORD_AT_ANSWER, Vec::new());
    lua(&engine, HIGHLIGHTER_BUSY, vec![Value::from(300)]);
    engine.handle.flush_replay(15, None).expect("ask the flush");
    assert!(answered(&rx, &pump, 15), "the flush was never answered");
    let scheduled = at_answer(&engine);
    let count = scheduled.as_array().and_then(|a| a.first()?.as_u64());
    assert!(
        count.is_some_and(|n| n < 50),
        "the flush spun on callbacks while the parse ran: {scheduled:?}"
    );
}

/// Opens markdown with a link on every third line under a highlighter and
/// shortens the treesitter parse slice to `...` nanoseconds, so a parse of
/// the shown lines runs across many slices. `_G.reparse()` drops every
/// tree and redraws, which starts the highlighter's own parse of the shown
/// lines. `_G.mismatched()` lists each inline tree built over text other
/// than the region it is kept for.
const LINKED: &str = "\
local slice = ...
local lines = {}
for i = 1, 300 do
  lines[#lines + 1] = '# heading ' .. i
  lines[#lines + 1] = 'see [link ' .. i .. '](https://example.com/' .. i .. ')'
  lines[#lines + 1] = ''
end
vim.api.nvim_buf_set_lines(0, 0, -1, false, lines)
vim.bo.filetype = 'markdown'
vim.treesitter.start(0, 'markdown')
local tree = require('vim.treesitter.languagetree')
local i = 1
while debug.getupvalue(tree._async_parse, i) do
  if debug.getupvalue(tree._async_parse, i) == 'default_parse_timeout_ns' then
    debug.setupvalue(tree._async_parse, i, slice)
  end
  i = i + 1
end
local parser = vim.treesitter.get_parser(0)
_G.reparse = function()
  parser:invalidate(true)
  vim.api.nvim__redraw({ valid = false, flush = true })
end
_G.mismatched = function()
  local bad = {}
  local inline = parser:children().markdown_inline
  local trees = inline and inline:trees() or {}
  for index, regions in pairs(inline and inline:included_regions() or {}) do
    local built = trees[index] and trees[index]:included_ranges(false)[1]
    if built and (built[1] ~= regions[1][1] or built[2] ~= regions[1][2]) then
      bad[#bad + 1] = regions[1][1] .. ' built over ' .. built[1]
    end
  end
  return bad
end";

/// A resize between the replay and its flush moves the shown lines while
/// the highlighter parses the ones shown before it, and every inline tree
/// is still built over its own text once the flush answers.
#[test]
fn a_resize_before_the_flush_leaves_every_injected_tree_over_its_own_text() {
    let (engine, rx, pump) = engine();
    lua(&engine, LINKED, vec![Value::from(1_000_000)]);
    let mut wrong = Vec::new();
    for (trial, height) in (0..60u64).zip([30, 20].into_iter().cycle()) {
        lua(&engine, "_G.reparse()", Vec::new());
        engine
            .handle
            .try_resize(80, height)
            .expect("resize the grid");
        let generation = 30 + trial;
        engine
            .handle
            .flush_replay(generation, None)
            .expect("ask the flush");
        assert!(
            answered(&rx, &pump, generation),
            "the flush was never answered"
        );
        let bad = lua(&engine, "return _G.mismatched()", Vec::new());
        if bad.as_array().is_some_and(|rows| !rows.is_empty()) {
            wrong.push(format!("trial {trial}: {bad}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "inline trees built over another region's text: {wrong:?}"
    );
}

/// The flush's callback says it has started once the input ahead of it
/// has run, however long that took, and before it answers.
#[test]
fn a_flush_says_it_started_after_slow_input_and_before_its_answer() {
    let (engine, rx, pump) = engine();
    engine
        .handle
        .input(":lua vim.uv.sleep(1500)<CR>")
        .expect("send the input");
    let sent = Instant::now();
    engine.handle.flush_replay(17, None).expect("ask the flush");
    let deadline = Instant::now() + common::rpc_deadline_for(4);
    let mut ran = None;
    while let Ok(msg) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match msg {
            Msg::RedrawReady => drop(pump.take_damage()),
            Msg::ReplayRan { generation: 17 } => ran = Some(sent.elapsed()),
            Msg::ReplayFlushed { generation: 17 } => break,
            _ => {}
        }
    }
    let ran = ran.expect("the callback never said it started before the answer");
    assert!(ran >= Duration::from_millis(1400), "{ran:?}");
}
