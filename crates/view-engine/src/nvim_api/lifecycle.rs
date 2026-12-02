//! What view runs on an engine it attaches to after the engine started.

use super::{EngineError, EngineHandle};
use rmpv::Value;

/// How long a server the orphan fuse guards waits for a UI after the last
/// one left, in milliseconds.
pub const ORPHAN_FUSE_MS: u64 = 2000;

/// Stops a server view did not spawn once no UI is left on it: when a UI
/// leaves, a timer of the vararg's milliseconds starts, and if no UI is
/// attached when it fires the server kills itself. A kill leaves the swap
/// files on disk, where a recovery finds the unsaved text. One timer serves
/// the server: a later leave restarts it, and a UI arriving or a re-run of
/// the chunk stops it. Re-running it replaces the group.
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
    timer:start(wait, 0, vim.schedule_wrap(function()
      if #vim.api.nvim_list_uis() == 0 then
        vim.uv.kill(vim.uv.os_getpid(), 'sigkill')
      end
    end))
  end,
})";

/// Marks the engine as view's and sends `view_vim_enter` on view's channel,
/// the vararg, from the engine's loop, the way a spawn's `VimEnter`
/// hook does. Run after the bridge is registered on that channel.
pub const REATTACH_CHUNK: &str = "\
local channel = ...
vim.g.view = 1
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
