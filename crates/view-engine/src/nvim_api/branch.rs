//! What a DVR branch asks of the engine it replaces and of the one that
//! replays into: the swaps of the unsaved text, written out first, and
//! the answer that says the replay has run.

use rmpv::Value;

use crate::handle::{EngineError, EngineHandle};

/// Answers a branch's flush once nvim has run every input sent ahead of it
/// and every callback that input scheduled. The flush's own callback says
/// it has started, then redraws, which has the highlighter of every shown
/// buffer parse the shown lines in slices across later callbacks, and
/// polls on a short timer until no such highlighter is parsing, through a
/// redraw that leaves none parsing, for `'redrawtime'` or the cap at most.
/// A highlighter counts as parsing only while its tree has a parse in
/// flight: a failed parse leaves the highlighter's own mark set for good.
/// The screen view shows on the answer is then fully highlighted. A flush
/// with no highlighter to wait on answers with no redraw.
///
/// The flush starts no parse of its own: two parses of one tree over
/// different lines in flight at once build an injected tree over another
/// injection's text, and that tree stays wrong until its text is edited.
///
/// A settle runs once the engine's startup has: at once, or from the
/// `VimEnter` of an engine attached ahead of its startup. It says it has
/// started running (`Msg::SettleStarted`). Until then it reads the
/// engine's mode every 10 ms whenever the startup lets events run, and
/// says once (`Msg::StartupPrompt`) the first time that startup stops at
/// a prompt: `input()`, a confirm such as the `exrc` trust question, a
/// hit-enter or more prompt, or a wait for a key. It answers at the first
/// `SafeState` after a callback it scheduled from an earlier one has run:
/// every callback the startup queued has run, including one queued by a
/// `SafeState` handler that ran ahead of this one. While a language server
/// attached to a shown buffer has not initialized, and the cap has not
/// passed, it polls on the same timer and waits for the next such
/// `SafeState`. Before it answers, it says how long that took, whether it
/// stopped waiting on a server at the cap, and the kind of prompt the
/// startup stopped at (`Msg::EngineSettled`). Work started by a timer, a
/// job or a language server reply after that point is not waited for.
///
/// Takes view's channel id, the flush's generation, the cap in
/// milliseconds and whether it is a settle.
const REPLAY_FLUSH_CHUNK: &str = "\
local channel, generation, cap, settle = ...
local function notify(event)
  pcall(vim.rpcnotify, channel, 'view_bridge', event, generation)
end
local function answer_parsed()
  local expired = false
  local shown = {}
  pcall(function()
    for _, win in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
      local buf = vim.api.nvim_win_get_buf(win)
      shown[buf] = vim.treesitter.highlighter.active[buf]
    end
  end)
  local function busy()
    for _, hl in pairs(shown) do
      local ranges = hl.tree and hl.tree._ranges_being_parsed
      if hl.parsing and (ranges == nil or next(ranges) ~= nil) then
        return true
      end
    end
    return false
  end
  local function answer()
    if not expired and busy() then
      return vim.defer_fn(answer, 10)
    end
    if next(shown) then
      pcall(vim.api.nvim__redraw, { valid = false, flush = true })
      if not expired and busy() then
        return vim.defer_fn(answer, 10)
      end
    end
    notify('replay_flushed')
  end
  if next(shown) then
    vim.defer_fn(function()
      expired = true
    end, math.min(vim.o.redrawtime, cap))
  end
  answer()
end
if not settle then
  vim.schedule(function()
    notify('replay_ran')
    answer_parsed()
  end)
  return
end
local prompted = false
local function initializing()
  local lsp = rawget(vim, 'lsp')
  if not lsp then
    return false
  end
  local ok, waiting = pcall(function()
    for _, win in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
      local buf = vim.api.nvim_win_get_buf(win)
      local clients = lsp.get_clients({ bufnr = buf, _uninitialized = true })
      for _, client in ipairs(clients) do
        if not client.initialized then
          return true
        end
      end
    end
    return false
  end)
  return ok and waiting
end
local function settle_now()
  notify('settle_started')
  local started = vim.uv.hrtime()
  local probe = nil
  vim.api.nvim_create_autocmd('SafeState', {
    callback = function()
      if probe == nil then
        probe = false
        vim.schedule(function()
          probe = true
        end)
      elseif probe == true then
        local took = (vim.uv.hrtime() - started) / 1e6
        local waiting = initializing()
        if took < cap and waiting then
          probe = 'polling'
          vim.defer_fn(function()
            probe = nil
          end, 10)
          return
        end
        pcall(vim.rpcnotify, channel, 'view_bridge', 'settled',
          math.floor(took), waiting, prompted)
        notify('replay_flushed')
        return true
      end
    end,
  })
end
if vim.v.vim_did_enter == 1 then
  settle_now()
  return
end
local kinds = { c = 'input', ['r?'] = 'confirm', rm = 'more', r = 'hit-enter' }
local function watch()
  if vim.v.vim_did_enter == 1 then
    return
  end
  local ok, mode = pcall(vim.api.nvim_get_mode)
  local kind = ok and (kinds[mode.mode] or kinds[mode.mode:sub(1, 1)]
    or (mode.blocking and 'getchar'))
  if kind then
    prompted = kind
    pcall(vim.rpcnotify, channel, 'view_bridge', 'startup_prompt', generation,
      kind)
    return
  end
  vim.defer_fn(watch, 10)
end
vim.api.nvim_create_autocmd('VimEnter', { once = true, callback = settle_now })
watch()";

/// Writes the swap of every loaded buffer with unsaved changes, since
/// `:preserve` writes the current buffer's alone.
const PRESERVE_CHANGED_CHUNK: &str = "\
for _, buf in ipairs(vim.api.nvim_list_bufs()) do
  if vim.api.nvim_buf_is_loaded(buf)
    and vim.fn.getbufvar(buf, '&modified') == 1 then
    vim.api.nvim_buf_call(buf, function()
      vim.cmd('silent! preserve')
    end)
  end
end";

impl EngineHandle {
    /// Asks nvim to answer once it has run every input sent ahead of this
    /// request and every callback that input scheduled. nvim reads pending
    /// input before it takes a request that is not `fast`, and runs this
    /// request's own callback behind those already queued. That callback
    /// says it has started (`Msg::ReplayRan`), and the answer comes inside
    /// half of [`view_core::native::dvr::REPLAY_ANSWER_BOUND`] of it. A
    /// `settle` runs once the engine's startup has, saying so
    /// (`Msg::SettleStarted`), and says first if that startup stopped at
    /// a prompt (`Msg::StartupPrompt`). It answers once every callback
    /// queued meanwhile has run and the language servers of the shown
    /// buffers have initialized, waiting on a server for half the bound it
    /// carries at most, after saying how long that took, whether it
    /// stopped at that cap and the prompt it saw (`Msg::EngineSettled`).
    /// The answer crosses back as `Msg::ReplayFlushed` tagged
    /// `generation`, as does a request nvim
    /// refuses. Async: the caller is the runtime loop.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn flush_replay(
        &self,
        generation: u64,
        settle: Option<std::time::Duration>,
    ) -> Result<(), EngineError> {
        let waiter = crate::handle::Waiter::ReplayFlush { generation };
        let cap = settle.unwrap_or(view_core::native::dvr::REPLAY_ANSWER_BOUND) / 2;
        let args = vec![
            Value::from(self.channel_id),
            Value::from(generation),
            Value::from(u64::try_from(cap.as_millis()).unwrap_or(u64::MAX)),
            Value::from(settle.is_some()),
        ];
        self.request_async(
            "nvim_exec_lua",
            vec![Value::from(REPLAY_FLUSH_CHUNK), Value::Array(args)],
            waiter,
        )
    }

    /// Asks whether nvim is blocked on a prompt, through `nvim_get_mode`,
    /// which nvim answers even then. The answer crosses back as
    /// `Msg::ReplayBlocking` tagged `generation`; an error reply sends
    /// nothing. Async: the caller is the runtime loop.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn replay_blocking(&self, generation: u64) -> Result<(), EngineError> {
        let waiter = crate::handle::Waiter::ReplayBlocking { generation };
        self.request_async("nvim_get_mode", Vec::new(), waiter)
    }

    /// Writes the swap file of every loaded buffer with unsaved changes,
    /// waiting for nvim to finish.
    ///
    /// # Errors
    ///
    /// Returns the `EngineError` of the request: a closed connection, a
    /// Lua error, or no reply within the eval timeout.
    pub fn preserve_changed(&self) -> Result<(), EngineError> {
        self.request_timeout(
            "nvim_exec_lua",
            vec![Value::from(PRESERVE_CHANGED_CHUNK), Value::Array(vec![])],
            super::EVAL_TIMEOUT,
        )?;
        Ok(())
    }
}

/// The `blocking` flag of an `nvim_get_mode` reply, or `None` for an error
/// reply or one of another shape.
pub(crate) fn decode_blocking(error: &Value, result: &Value) -> Option<bool> {
    if *error != Value::Nil {
        return None;
    }
    let Value::Map(pairs) = result else {
        return None;
    };
    pairs
        .iter()
        .find(|(key, _)| key.as_str() == Some("blocking"))
        .and_then(|(_, value)| value.as_bool())
}
