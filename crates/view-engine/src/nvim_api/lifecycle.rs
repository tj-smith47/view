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
/// stops it. Re-running it replaces the group. `_G.view_orphan_arm()`
/// starts the timer where no UI is attached, and is what the leave hook
/// calls; the channel record calls it too when its last view is found gone
/// with no leave run for it.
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
local function arm()
  if #vim.api.nvim_call_function('nvim_list_uis', {}) == 0 then
    timer:start(wait, 0, function()
      vim.uv.kill(vim.uv.os_getpid(), 'sigkill')
    end)
  end
end
_G.view_orphan_arm = arm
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
    arm()
  end,
})";

/// Defines `send(...)`, which sends one notification to every view
/// `open_views()` answers, and to the chunk's `channel` local where no
/// record is set, and `send_own(...)`, which sends it to `channel` and, where
/// that send fails, as `send` does. Every send is `pcall`ed, so a view that
/// went away between the read and the send costs the hook nothing, and a
/// `view_invoke` that reaches no view raises an error.
macro_rules! view_send_lua {
    () => {
        concat!(
            channel_record_lua!(),
            "\
local function send(...)
  local reached = false
  for _, chan in ipairs(open_views() or { channel }) do
    reached = pcall(vim.rpcnotify, chan, ...) or reached
  end
  if not reached and ... == 'view_invoke' then
    error('No view is attached to run this.', 0)
  end
end
local function send_own(...)
  if not pcall(vim.rpcnotify, channel, ...) then
    send(...)
  end
end
"
        )
    };
}

/// Defines `channel_open(chan)`, whether nvim still holds the channel
/// `chan`. It asks for that one channel, so its cost does not grow with the
/// jobs, terminals and language servers the server runs.
macro_rules! channel_open_lua {
    () => {
        "\
local function channel_open(chan)
  return next(vim.api.nvim_get_chan_info(chan)) ~= nil
end
"
    };
}

/// Defines `shared`, whether `g:view_channels` names a live view channel
/// other than the chunk's `channel` local: a view alone on its server, or
/// with no record, is not sharing it.
macro_rules! view_shared_lua {
    () => {
        concat!(
            channel_open_lua!(),
            "\
local shared = false
for _, chan in ipairs(vim.g.view_channels or {}) do
  shared = shared or (chan ~= channel and channel_open(chan))
end
"
        )
    };
}

/// Defines the functions that keep `g:view_channels`, the record of every
/// view channel attached to the server:
///
/// - `view_channels(record, add)` answers the channels of `record` nvim
///   still holds, with `add` appended once.
/// - `tell_views(record)` sends every channel of `record` the
///   `views_attached` bridge event carrying how many there are.
/// - `forget(chan)` removes what the view on `chan` installed for itself:
///   its groups, its key watcher, its running far search and preview, and
///   the review it drew (`_G.view_review_forget`, which `REVIEW_SHOW_CHUNK`
///   defines).
/// - `view_left(chan)` is everything a view's leave does. It forgets `chan`
///   and every other channel of the record nvim no longer holds, cuts them
///   from the record and tells the views left how many remain. Where none
///   is left, what view installs once for every view goes: the keys view
///   took map to what they mapped to before, view's `g:clipboard` is
///   removed, `g:view` and `g:view_channels` are unset, and the orphan fuse,
///   where one is armed and idle, starts. Running it again for a channel
///   already gone changes nothing.
/// - `open_views()` answers the channels of the record nvim still holds, or
///   `nil` with no record. A channel it finds gone is passed to
///   `view_left` first.
///
/// nvim removes a UI whose channel closes inside an autocommand that
/// reaches the event loop and runs no `UILeave` for it, so a view's leave
/// is also run from the reads that find its channel gone.
macro_rules! channel_record_lua {
    () => {
        concat!(
            channel_open_lua!(),
            "\
local function view_channels(record, add)
  local kept = {}
  for _, chan in ipairs(record or {}) do
    if chan ~= add and channel_open(chan) then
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
local function forget(chan)
  for _, name in ipairs({ 'view_bridge_', 'view_window_status_',
    'view_buffers_', 'view_colon_map_', 'view_notify_sink_', 'view_join_',
    'view_fit_', 'view_channel_leave_' }) do
    pcall(vim.api.nvim_del_augroup_by_name, name .. chan)
  end
  vim.on_key(nil, vim.api.nvim_create_namespace('view_bridge_' .. chan))
  local searches = rawget(_G, 'view_far_grep')
  if searches and searches[chan] then
    pcall(searches[chan])
    searches[chan] = nil
  end
  local previews = rawget(_G, 'view_far_preview')
  if previews then
    previews[chan] = nil
  end
  local review = rawget(_G, 'view_review_forget')
  if review then
    pcall(review, chan)
  end
end
local function view_left(chan)
  local record = vim.g.view_channels
  local left = {}
  forget(chan)
  for _, id in ipairs(record or {}) do
    if id ~= chan then
      if channel_open(id) then
        left[#left + 1] = id
      else
        forget(id)
      end
    end
  end
  if #left > 0 then
    if #left < #record then
      vim.g.view_channels = left
      tell_views(left)
    end
    return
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
  pcall(vim.api.nvim_del_augroup_by_name, 'view_channels_check')
  local fuse = rawget(_G, 'view_orphan_fuse')
  local arm = rawget(_G, 'view_orphan_arm')
  if arm and not fuse:is_active() then
    arm()
  end
end
local function open_views()
  local record = vim.g.view_channels
  if record == nil then
    return nil
  end
  for _, chan in ipairs(record) do
    if not channel_open(chan) then
      view_left(chan)
      return vim.g.view_channels or {}
    end
  end
  return record
end
"
        )
    };
}

/// Undoes what view installs on a server once view's channel, the vararg,
/// leaves it as a UI: its `UILeave` hook runs `view_left` for it (see
/// `channel_record_lua!`), which removes the hook with the channel's other
/// groups. A later attach installs everything again.
///
/// nvim runs no `UILeave` for a UI whose channel closes inside an
/// autocommand that reaches the event loop, so the chunk also checks the
/// record on `SafeState`, the event nvim fires each time it waits for a key
/// in normal mode, insert mode and on the command line with nothing
/// pending: every channel of the record nvim no longer holds is passed to
/// `view_left` there. The check reads `g:view_channels` and asks nvim for
/// each of its channels, one per attached view, and does nothing more while
/// all of them are open. Re-running the chunk replaces the hook and the
/// check.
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
    view_left(channel)
  end,
})
vim.api.nvim_create_autocmd('SafeState', {
  group = vim.api.nvim_create_augroup('view_channels_check', { clear = true }),
  callback = function()
    local record = vim.g.view_channels
    if record == nil then
      return
    end
    for _, chan in ipairs(record) do
      if not channel_open(chan) then
        view_left(chan)
        return
      end
    end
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
for _, chan in ipairs(record or {}) do
  if not channel_open(chan) then
    forget(chan)
  end
end
vim.g.view = 1
vim.g.view_channels = view_channels(record, channel)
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

/// Marks the far editor view started with `g:view_far_engine`, then points
/// the standard streams that share its standard error at `/dev/null`.
///
/// nvim refuses a `:restart` over unsaved text after it has announced it, and
/// the address it announces is then this editor's own. The mark is what tells
/// a stop meant for a restarted server that it reached the editor holding the
/// session's text. It is set ahead of everything that can fail, and a server
/// a `:restart` starts does not carry it.
///
/// nvim puts its standard error on descriptors 0 and 1 too once `--embed`
/// has taken them for RPC, and the server a `:restart` starts inherits all
/// three. sshd ends a connection's output only once no process holds its
/// standard error, so an editor that left through `:restart`, `:detach` or
/// `:connect` would never read as gone. A descriptor that is not the standard
/// error is left alone, since it may carry the RPC stream. Nothing is changed
/// where `/dev/null` cannot be opened.
pub const RELEASE_STDERR_CHUNK: &str = "\
vim.g.view_far_engine = 1
local uv = vim.uv or vim.loop
local null = uv.fs_open('/dev/null', 'r+', 0)
if not null then return end
-- dup2 leaves the descriptor open across an exec, where a libuv open closes
-- it, and a program `os.execute` starts needs all three
local has_ffi, ffi = pcall(require, 'ffi')
has_ffi = has_ffi and pcall(ffi.cdef, 'int dup2(int, int);')
local err = uv.fs_fstat(2)
for fd = 0, 2 do
  local at = uv.fs_fstat(fd)
  if err and at and at.dev == err.dev and at.ino == err.ino then
    if has_ffi then
      ffi.C.dup2(null, fd)
    else
      -- an open takes the lowest free descriptor, which is the one closed
      uv.fs_close(fd)
      uv.fs_open('/dev/null', 'r+', 0)
    end
  end
end
if null > 2 then uv.fs_close(null) end";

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
  if vim.fn.getbufvar(buf.bufnr, '&modified') == 1 then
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

    /// Runs `RELEASE_STDERR_CHUNK`, so the connection of a far editor ends
    /// when the editor leaves it, and the editor is known as the one this
    /// connection started. Nothing the editor writes to its standard
    /// error is read after this.
    ///
    /// # Errors
    ///
    /// `EngineError::Closed` once the connection's writer has exited.
    pub(crate) fn release_stderr(&self) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![Value::from(RELEASE_STDERR_CHUNK), Value::Array(vec![])],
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

    /// Runs `body` after `chunk` with only the channel ids `open` held by
    /// nvim, and answers what `body` writes followed by every `rpcnotify`
    /// made, each as `channel event count`, comma-joined after a `|`. A
    /// notify to channel 9 raises once it is logged, as a channel that
    /// closed and is not yet freed does.
    fn with_open(chunk: &str, open: &str, body: &str) -> String {
        run_lua(&format!(
            "local open, log = {{}}, {{}}\n\
             for _, id in ipairs({{ {open} }}) do open[id] = true end\n\
             vim.api.nvim_get_chan_info = function(chan)\n\
               return (open[chan] or chan == 9) and {{ id = chan }} or {{}}\n\
             end\n\
             vim.rpcnotify = function(chan, _, event, count)\n\
               log[#log + 1] = chan .. ' ' .. event .. ' ' .. tostring(count)\n\
               if chan == 9 then error('closed') end\n\
             end\n\
             {chunk}\n{body}\n\
             io.write('|', table.concat(log, ','))"
        ))
    }

    /// Runs `view_channels` on `record` with only `open` held by nvim,
    /// adding `add`, and answers the record it returns as the ids joined by
    /// spaces.
    fn record(record: &str, open: &str, add: &str) -> String {
        with_open(
            channel_record_lua!(),
            open,
            &format!("io.write(table.concat(view_channels({{ {record} }}, {add}), ' '))"),
        )
    }

    #[test]
    fn a_channel_added_to_the_record_is_listed_once() {
        assert_eq!(record("3", "3, 5", "5"), "3 5|");
        assert_eq!(record("3, 5", "3, 5", "5"), "3 5|");
    }

    #[test]
    fn a_channel_no_longer_open_is_pruned_from_the_record() {
        assert_eq!(record("3, 5", "5", "nil"), "5|");
        assert_eq!(record("3", "", "nil"), "|");
    }

    /// What `view_left` leaves of the record, view's key and `g:view`, and
    /// whether the channel's groups are gone, after `setup`.
    const LEFT: &str = "io.write(vim.fn.string(vim.g.view_channels or 0), ' ', \
         vim.fn.maparg('Q', 'n'), ' ', tostring(vim.g.view), ' ', \
         vim.fn.exists('#view_bridge_5'), vim.fn.exists('#view_bridge_7'))";

    /// Sets up the record `record`, view's key `Q` over the person's own,
    /// `g:view`, and bridge groups for channels 5 and 7.
    fn setup(record: &str) -> String {
        format!(
            "vim.keymap.set('n', 'Q', 'mine')\n\
             vim.g.view_registered_keys =\n\
               {{ Q = vim.fn.maparg('Q', 'n', false, true) }}\n\
             vim.keymap.set('n', 'Q', 'views')\n\
             vim.g.view = 1\n\
             vim.g.view_channels = {{ {record} }}\n\
             vim.api.nvim_create_augroup('view_bridge_5', {{}})\n\
             vim.api.nvim_create_augroup('view_bridge_7', {{}})\n"
        )
    }

    #[test]
    fn a_view_leaving_is_cut_from_the_record_and_the_views_left_told() {
        let body = format!("{}view_left(5)\n{LEFT}", setup("3, 5, 7"));
        assert_eq!(
            with_open(channel_record_lua!(), "3, 5, 7", &body),
            "[3, 7] views 1 01|3 views_attached 2,7 views_attached 2"
        );
    }

    /// The leave of one channel also forgets every other channel of the
    /// record nvim no longer holds, and running it again changes nothing.
    #[test]
    fn a_leave_forgets_every_channel_gone_and_runs_once() {
        let body = format!("{}view_left(5)\nview_left(5)\n{LEFT}", setup("3, 5, 7"));
        assert_eq!(
            with_open(channel_record_lua!(), "3", &body),
            "[3] views 1 00|3 views_attached 1"
        );
    }

    /// The last view's leave puts back the person's key and unsets
    /// `g:view` and the record, and a second run finds nothing to undo.
    #[test]
    fn the_last_views_leave_undoes_what_view_installed_once() {
        let body = format!("{}view_left(5)\nview_left(5)\n{LEFT}", setup("5"));
        assert_eq!(
            with_open(channel_record_lua!(), "", &body),
            "0 mine nil 01|"
        );
    }

    /// `open_views` passes a channel it finds gone to the leave before it
    /// answers, and answers an empty list once no view is left.
    #[test]
    fn open_views_runs_the_leave_of_a_channel_it_finds_gone() {
        let body = format!(
            "{}io.write(table.concat(open_views(), ' '), ';')\n\
             vim.g.view_channels = {{ 7 }}\n\
             io.write(#open_views(), ' ', tostring(vim.g.view_channels),\n\
               ';')\n{LEFT}",
            setup("3, 5")
        );
        assert_eq!(
            with_open(channel_record_lua!(), "3", &body),
            "3;0 nil;0 mine nil 00|3 views_attached 1"
        );
    }

    /// `send_own` falls back to every view in the record when its own
    /// channel takes no notify, as one closed and not yet freed does.
    #[test]
    fn send_own_reaches_the_views_left_when_its_channel_refuses() {
        let chunk = concat!("local channel = 9\n", view_send_lua!());
        let body = "vim.g.view_channels = { 3, 9 }\nsend_own('view_bridge', 'x', 1)";
        assert_eq!(with_open(chunk, "3", body), "|9 x 1,3 x 1,9 x 1");
    }

    /// Whether descriptor 2 is `/dev/null` after the release chunk ran
    /// behind `setup`, whether `os.execute` still starts a program that
    /// writes there, and the mark.
    #[cfg(unix)]
    fn released(setup: &str) -> String {
        run_lua(&format!(
            "local null = vim.uv.fs_stat('/dev/null').ino\n\
             local open, stat = vim.uv.fs_open, vim.uv.fs_fstat\n\
             {setup}\n\
             assert(loadstring([[{RELEASE_STDERR_CHUNK}]]))()\n\
             io.write(tostring(stat(2).ino == null), ' ',\n\
               os.execute('echo x >&2'), ' ', vim.g.view_far_engine)"
        ))
    }

    #[cfg(unix)]
    #[test]
    fn a_released_editor_still_starts_programs_that_write_to_standard_error() {
        assert_eq!(released(""), "true 0 1");
        assert_eq!(released("vim.loop, vim.uv = vim.uv, nil"), "true 0 1");
    }

    /// An editor built without LuaJIT has no `ffi`, and its standard error is
    /// released with an open, which a program it starts does not inherit.
    #[cfg(unix)]
    #[test]
    fn an_editor_without_ffi_is_released_with_an_open() {
        let seen = released(
            "package.loaded.ffi = nil\n\
             package.preload.ffi = function() error('no ffi') end",
        );
        assert!(seen.starts_with("true ") && seen.ends_with(" 1"), "{seen}");
    }

    #[cfg(unix)]
    #[test]
    fn an_editor_that_cannot_open_the_null_device_keeps_its_descriptors() {
        let refused = "vim.uv.fs_open = function() return nil, 'ENOENT' end";
        assert_eq!(released(refused), "false 0 1");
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
            CHANNEL_LEAVE_CHUNK,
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
        assert_eq!(named, 8, "one group per chunk is named by its channel");
    }
}
