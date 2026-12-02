//! What view runs on an engine it attaches to after the engine started.

use super::{EngineError, EngineHandle};
use rmpv::Value;

/// How long a server the orphan fuse guards waits for a UI after the last
/// one left, in milliseconds.
pub const ORPHAN_FUSE_MS: u64 = 2000;

/// Stops a server view did not spawn once no UI is left on it: when the
/// last UI leaves, a timer of the vararg's milliseconds starts, and when it
/// fires the server kills itself. A kill leaves the swap files on disk,
/// where a recovery finds the unsaved text. One timer serves the server: a
/// later leave restarts it, and a UI arriving or a re-run of the chunk
/// stops it. Re-running it replaces the group.
///
/// The timer's callback calls nothing but `vim.uv`: a libuv callback may not
/// call the API, and a callback scheduled onto the main loop never runs
/// while that loop waits at a prompt. The UIs are counted through the
/// vimscript `nvim_list_uis()`, which answers for the UIs attached, because
/// the startup argument view spawns with replaces the Lua `nvim_list_uis`
/// with one that never answers none.
pub const ORPHAN_FUSE_CHUNK: &str = "\
local wait = ...
local timer = _G.view_orphan_fuse
if timer then
  timer:stop()
else
  timer = vim.uv.new_timer()
  _G.view_orphan_fuse = timer
end
local group = vim.api.nvim_create_augroup('view_orphan_fuse', { clear = true })
vim.api.nvim_create_autocmd('UIEnter', {
  group = group,
  callback = function()
    timer:stop()
  end,
})
vim.api.nvim_create_autocmd('UILeave', {
  group = group,
  callback = function()
    if #vim.api.nvim_call_function('nvim_list_uis', {}) == 0 then
      timer:start(wait, 0, function()
        vim.uv.kill(vim.uv.os_getpid(), 'sigkill')
      end)
    end
  end,
})";

/// Undoes what view installs on a server once view's channel, the vararg,
/// leaves it as a UI: the keys view took map to what they mapped to before,
/// `g:view` is unset, and the groups the bridge and the key registration
/// create are deleted, so the server's own keys and events call no channel
/// that is gone. Re-running it replaces the hook, and the hook removes
/// itself once it has run. A later attach installs everything again.
pub const CHANNEL_LEAVE_CHUNK: &str = "\
local channel = ...
local group = vim.api.nvim_create_augroup('view_channel_leave',
  { clear = true })
vim.api.nvim_create_autocmd('UILeave', {
  group = group,
  callback = function()
    if vim.v.event.chan ~= channel then return end
    for lhs, saved in pairs(vim.g.view_registered_keys or {}) do
      if type(saved) == 'table' and next(saved) ~= nil then
        pcall(vim.fn.mapset, 'n', false, saved)
      else
        pcall(vim.keymap.del, 'n', lhs)
      end
    end
    vim.g.view_registered_keys = nil
    vim.g.view = nil
    for _, name in ipairs({ 'view_window_status', 'view_buffers',
      'view_colon_map', 'view_bridge' }) do
      pcall(vim.api.nvim_del_augroup_by_name, name)
    end
    return true
  end,
})";

/// Marks the engine as view's, records view's channel, the vararg, in
/// `g:view_channel` for the startup arguments a restarted server runs once
/// the UI attaches, and sends `view_vim_enter` on that channel from the
/// engine's loop, the way a spawn's `VimEnter` hook does. Run after the
/// bridge is registered on that channel.
pub const REATTACH_CHUNK: &str = "\
local channel = ...
vim.g.view = 1
vim.g.view_channel = channel
vim.schedule(function()
  vim.rpcrequest(channel, 'view_vim_enter', vim.g.mapleader)
end)";

impl EngineHandle {
    /// Arms `ORPHAN_FUSE_CHUNK` on this engine with [`ORPHAN_FUSE_MS`].
    ///
    /// # Errors
    ///
    /// `EngineError::Closed` once the connection's writer has exited.
    pub fn arm_orphan_fuse(&self) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(ORPHAN_FUSE_CHUNK),
                Value::Array(vec![Value::from(ORPHAN_FUSE_MS)]),
            ],
        )
    }

    /// Readies an engine this connection attached to after it started:
    /// registers the bridge on `channel_id`, this connection's own, then
    /// runs `REATTACH_CHUNK`, whose `view_vim_enter` request takes the path
    /// a spawn's `VimEnter` takes.
    ///
    /// # Errors
    ///
    /// `EngineError::Closed` once the connection's writer has exited.
    pub fn reattach(&self, channel_id: u64) -> Result<(), EngineError> {
        self.register_bridge(channel_id)?;
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(REATTACH_CHUNK),
                Value::Array(vec![Value::from(channel_id)]),
            ],
        )
    }
}
