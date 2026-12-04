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

/// Defines `send(...)`, which sends one notification to every view in
/// `g:view_channels`, read at the call, and to the chunk's `channel` local
/// where no record is set, and `send_own(...)`, which sends it to
/// `channel` while that channel is open and as `send` does once it is
/// gone. Every send is `pcall`ed, so a view that went away between the
/// read and the send costs the hook nothing.
macro_rules! view_send_lua {
    () => {
        "\
local function send(...)
  local record = vim.g.view_channels
  if record == nil then
    pcall(vim.rpcnotify, channel, ...)
    return
  end
  for _, chan in ipairs(record) do
    pcall(vim.rpcnotify, chan, ...)
  end
end
local function send_own(...)
  if next(vim.api.nvim_get_chan_info(channel)) ~= nil then
    pcall(vim.rpcnotify, channel, ...)
    return
  end
  send(...)
end
"
    };
}

/// Defines `shared`, whether `g:view_channels` names a live view channel
/// other than the chunk's `channel` local: a view alone on its server, or
/// with no record, is not sharing it.
macro_rules! view_shared_lua {
    () => {
        "\
local shared = false
for _, chan in ipairs(vim.g.view_channels or {}) do
  shared = shared or (chan ~= channel
    and next(vim.api.nvim_get_chan_info(chan)) ~= nil)
end
"
    };
}

/// Defines `view_channels(record, open, add, drop)`, which answers the
/// channels of `record` that the channel list `open` (as
/// `nvim_list_chans()` gives it) still holds, less `drop`, with `add`
/// appended once. `g:view_channels` is the record: every view channel
/// attached to the server, so a channel whose view died without its leave
/// hook running is dropped at the next read. Defines `tell_views(record)`
/// beside it, which sends every channel of `record` the `views_attached`
/// bridge event carrying how many there are.
macro_rules! channel_record_lua {
    () => {
        "\
local function view_channels(record, open, add, drop)
  local live, kept = {}, {}
  for _, chan in ipairs(open) do
    live[chan.id] = true
  end
  for _, chan in ipairs(record or {}) do
    if live[chan] and chan ~= add and chan ~= drop then
      kept[#kept + 1] = chan
    end
  end
  kept[#kept + 1] = add
  return kept
end
local function tell_views(record)
  for _, chan in ipairs(record) do
    pcall(vim.rpcnotify, chan, 'view_bridge', 'views_attached', #record)
  end
end
"
    };
}

/// Undoes what view installs on a server once view's channel, the vararg,
/// leaves it as a UI. What that channel's view installed for itself goes
/// at once: its groups and its key watcher, and its entry in
/// `g:view_channels`, and every view left is told how many remain. What
/// view installs once for every view goes only when no other view channel
/// is left: the keys view took map to what they mapped to before, view's
/// `g:clipboard` is removed, and `g:view` and `g:view_channels` are unset,
/// so the server's own keys and events call no channel that is gone.
/// Re-running it replaces the hook, and the hook removes itself once it
/// has run. A later attach installs everything again.
pub const CHANNEL_LEAVE_CHUNK: &str = concat!(
    "local channel = ...\n",
    channel_record_lua!(),
    "\
local group = vim.api.nvim_create_augroup('view_channel_leave_' .. channel,
  { clear = true })
vim.api.nvim_create_autocmd('UILeave', {
  group = group,
  callback = function()
    if vim.v.event.chan ~= channel then return end
    for _, name in ipairs({ 'view_bridge_', 'view_window_status_',
      'view_buffers_', 'view_colon_map_', 'view_notify_sink_',
      'view_join_', 'view_fit_' }) do
      pcall(vim.api.nvim_del_augroup_by_name, name .. channel)
    end
    vim.on_key(nil, vim.api.nvim_create_namespace('view_bridge_' .. channel))
    local left = view_channels(vim.g.view_channels, vim.api.nvim_list_chans(),
      nil, channel)
    if #left > 0 then
      vim.g.view_channels = left
      tell_views(left)
      return true
    end
    for lhs, saved in pairs(vim.g.view_registered_keys or {}) do
      if type(saved) == 'table' and next(saved) ~= nil then
        pcall(vim.fn.mapset, 'n', false, saved)
      else
        pcall(vim.keymap.del, 'n', lhs)
      end
    end
    vim.g.view_registered_keys = nil
    local clipboard = vim.g.clipboard
    if type(clipboard) == 'table' and clipboard.name == 'view' then
      vim.g.clipboard = nil
    end
    vim.g.view = nil
    vim.g.view_channels = nil
    return true
  end,
})"
);

/// Sends every window of the current tab page whole, and its place, to
/// every UI attached. A server sends a multigrid UI only the window cells
/// that changed since the UIs already attached saw them, so a UI that
/// joins one is sent no window. `nodelta` makes a redraw send every cell it
/// draws, and a `winrestview` that changes nothing marks the window's place
/// as moved. A UI already attached is sent the cells and places it holds.
/// `redrawdebug` is set and put back with no autocommand, and put back
/// before a window's failure is raised again.
pub const JOIN_REPAINT_CHUNK: &str = "\
local rdb = vim.o.redrawdebug
vim.cmd([[noautocmd let &redrawdebug = 'nodelta']])
local ok, err = pcall(function()
  for _, win in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    vim.api.nvim_win_call(win, function()
      vim.fn.winrestview(vim.empty_dict())
    end)
    vim.api.nvim__redraw({ win = win, valid = false, flush = true })
  end
end)
vim.cmd('noautocmd let &redrawdebug = ' .. vim.fn.string(rdb))
if not ok then
  error(err, 0)
end";

/// Marks the engine as view's, adds view's channel, the first vararg, to
/// `g:view_channels`, which the startup arguments a restarted server runs
/// once the UI attaches read it from, and tells every view in it how many
/// share the server. A server view already runs with no record, the editor
/// of a view that spawned it, is given one first: every open channel that
/// owns a `view_bridge_<channel>` group. Then it sends `view_vim_enter` on
/// that channel from the engine's loop, the way a spawn's `VimEnter` hook does,
/// on a server past its `VimEnter`; one still starting sends it from that hook.
/// When view's UI attaches on that channel beside another UI, the second
/// vararg, [`JOIN_REPAINT_CHUNK`], runs once for the current tab page and
/// once for each other tab page the first time it is entered, after the
/// screen is resized to its own size: a server sends a UI the size of a
/// window's grid only when the window or the screen is resized, and a tab
/// page's windows on a switch only as changes. Run after the bridge is
/// registered on that channel.
pub const REATTACH_CHUNK: &str = concat!(
    "local channel, repaint = ...\n",
    channel_record_lua!(),
    "\
local record = vim.g.view_channels
if record == nil and vim.g.view == 1 then
  -- a view with its own editor keeps no record, and its bridge group
  -- names its channel
  record = {}
  for _, chan in ipairs(vim.api.nvim_list_chans()) do
    if vim.fn.exists('#view_bridge_' .. chan.id) == 1 then
      record[#record + 1] = chan.id
    end
  end
end
vim.g.view = 1
vim.g.view_channels = view_channels(record, vim.api.nvim_list_chans(),
  channel)
tell_views(vim.g.view_channels)
local group = vim.api.nvim_create_augroup('view_join_' .. channel,
  { clear = true })
vim.api.nvim_create_autocmd('UIEnter', {
  group = group,
  callback = function()
    if vim.v.event.chan ~= channel then return end
    if #vim.api.nvim_call_function('nvim_list_uis', {}) < 2 then
      return true
    end
    vim.schedule(assert(load(repaint)))
    local unseen = {}
    for _, tab in ipairs(vim.api.nvim_list_tabpages()) do
      unseen[tab] = true
    end
    unseen[vim.api.nvim_get_current_tabpage()] = nil
    if next(unseen) then
      vim.api.nvim_create_autocmd('TabEnter', {
        group = group,
        callback = function()
          local tab = vim.api.nvim_get_current_tabpage()
          if unseen[tab] then
            unseen[tab] = nil
            vim.schedule(function()
              -- a grid's size is sent only when the screen is resized, so
              -- the joining UI has none for a window it has not seen
              vim.cmd('noautocmd winsize ' .. vim.o.columns .. ' '
                .. vim.o.lines)
              assert(load(repaint))()
            end)
          end
          for left in pairs(unseen) do
            if vim.api.nvim_tabpage_is_valid(left) then return end
          end
          return true
        end,
      })
    end
    return true
  end,
})
-- a restarted server is still starting, and its own VimEnter hook asks
-- once its config is loaded; a takeover ahead of that is undone by it
if vim.v.vim_did_enter == 1 then
  vim.schedule(function()
    pcall(vim.rpcrequest, channel, 'view_vim_enter', vim.g.mapleader)
  end)
end"
);

/// What a session's server reports about itself: a table of its `pid`, its
/// global working directory `cwd`, the names of the modified buffers `:qa`
/// refuses to quit over in `unsaved` (relative to that directory,
/// `[No Name]` for a buffer with none) and the number of UIs attached in `uis`. The UIs are counted
/// through the vimscript `nvim_list_uis()`, as [`ORPHAN_FUSE_CHUNK`]
/// counts them.
pub const SESSION_INFO_LUA: &str = "\
local unsaved = {}
for _, buf in ipairs(vim.fn.getbufinfo({ bufmodified = 1 })) do
  -- `getbufinfo` counts a changed `nofile`, `nowrite` or terminal buffer,
  -- which `'modified'` and `:qa` both pass over
  if vim.bo[buf.bufnr].modified then
    local name = buf.name == '' and '[No Name]'
      or vim.fn.fnamemodify(buf.name, ':~:.')
    table.insert(unsaved, name)
  end
end
return {
  pid = vim.fn.getpid(),
  cwd = vim.fn.getcwd(-1, -1),
  unsaved = unsaved,
  uis = #vim.api.nvim_call_function('nvim_list_uis', {}),
}";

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
                Value::Array(vec![
                    Value::from(channel_id),
                    Value::from(JOIN_REPAINT_CHUNK),
                ]),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::native_window::tests::run_lua;
    use super::*;

    /// Runs `view_channels` on `record` against the open channel ids
    /// `open`, adding `add` and dropping `drop`, and answers the record it
    /// returns as the ids joined by spaces.
    fn record(record: &str, open: &str, add: &str, drop: &str) -> String {
        run_lua(&format!(
            "{}\nlocal open = {{}}\n\
             for _, id in ipairs({{ {open} }}) do\n\
               open[#open + 1] = {{ id = id }}\n\
             end\n\
             local kept = view_channels({{ {record} }}, open, {add}, {drop})\n\
             io.write(table.concat(kept, ' '))",
            channel_record_lua!()
        ))
    }

    #[test]
    fn a_channel_added_to_the_record_is_listed_once() {
        assert_eq!(record("3", "3, 5", "5", "nil"), "3 5");
        assert_eq!(record("3, 5", "3, 5", "5", "nil"), "3 5");
    }

    #[test]
    fn a_channel_dropped_from_the_record_is_gone_and_the_others_kept() {
        assert_eq!(record("3, 5, 7", "3, 5, 7", "nil", "5"), "3 7");
        assert_eq!(record("5", "5", "nil", "5"), "");
    }

    #[test]
    fn a_channel_no_longer_open_is_pruned_from_the_record() {
        assert_eq!(record("3, 5", "5", "nil", "nil"), "5");
        assert_eq!(record("3", "", "nil", "nil"), "");
    }

    /// Every group a chunk names by its channel is one the channel's leave
    /// deletes.
    #[test]
    fn the_leave_deletes_every_group_named_by_its_channel() {
        let chunks = [
            super::super::bridge::REGISTER_BRIDGE_CHUNK,
            super::super::REGISTER_WINDOW_STATUS_CHUNK,
            super::super::REGISTER_BUFFERS_CHUNK,
            super::super::mappings::REGISTER_MAPPINGS_CHUNK,
            super::super::NOTIFY_SINK_CHUNK,
            super::super::fit::FIT_CHUNK,
            REATTACH_CHUNK,
        ];
        let mut named = 0;
        for chunk in chunks {
            for (at, _) in chunk.match_indices("nvim_create_augroup(") {
                let call = &chunk[at..];
                let Some(prefix) = call
                    .split_once('\'')
                    .and_then(|(_, rest)| rest.split_once("' .. channel"))
                    .map(|(prefix, _)| prefix)
                    .filter(|prefix| !prefix.contains('\n'))
                else {
                    continue;
                };
                named += 1;
                assert!(
                    CHANNEL_LEAVE_CHUNK.contains(&format!("'{prefix}'")),
                    "the leave keeps the group {prefix}<channel>"
                );
            }
        }
        assert_eq!(named, 7, "one group per chunk is named by its channel");
    }
}
