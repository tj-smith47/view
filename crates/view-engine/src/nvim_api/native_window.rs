//! The windows view opens for its own surfaces, and the scratch buffers
//! behind them.
//!
//! A windowed surface is an ordinary nvim window: nvim lays it out, `<C-w>`
//! reaches it, and a `:split` beside it makes room the way it would for any
//! buffer. What makes it view's is the buffer inside it, which holds
//! nothing and cannot be typed into, and the pane the compositor paints
//! over it once the handle comes back.

use std::time::Duration;

use rmpv::Value;

use crate::handle::EngineError;
use view_core::msg::{TabpageDestination, WinSplit};

/// How long [`EngineHandle::open_native_window_sync`] waits for nvim to
/// answer. The same five seconds every other blocking call in this crate
/// allows: an engine that has not answered a window open in that long is
/// wedged.
///
/// [`EngineHandle::open_native_window_sync`]: crate::handle::EngineHandle::open_native_window_sync
const OPEN_NATIVE_WINDOW_TIMEOUT: Duration = Duration::from_secs(5);

/// The three things both chunks have to agree on, as the Lua they are
/// built from: whether a window is still the surface's, how the size pins
/// come off, and how the look goes back. Written once and expanded into
/// each chunk, because a rule spelled twice drifts: the close chunk and
/// the open chunk's callback asked the same question in two different
/// ways once, and the weaker spelling let the next open enter a window
/// holding the person's file.
///
/// `is_ours` answers by identity: the buffer the open recorded is still
/// view's own scratch (`is_scratch`) and still the one the window shows.
/// `:edit` inside the window reuses the scratch buffer itself, since it
/// is unnamed and unmodified, which is nvim's own condition for reusing a
/// buffer, so the recorded number alone says nothing.
///
/// `hand_back_look` re-fires the buffer's `FileType` autocommands inside
/// the window after restoring the globals. `FileType` runs during
/// `BufReadPost`, before the window is handed back, so an ftplugin's
/// `setlocal number` had already been written and the restore from the
/// globals wiped it: the person read their file without the look their
/// own config gives that filetype. `modeline = false`, because a file's
/// own modeline has already been applied and applying it twice is not
/// what a hand-back owes.
macro_rules! native_window_helpers {
    () => {
        "\
local function is_scratch(buf)
  return vim.api.nvim_buf_is_valid(buf)
    and vim.api.nvim_get_option_value('buftype', { buf = buf }) == 'nofile'
end
local function is_ours(entry)
  return entry ~= nil
    and vim.api.nvim_win_is_valid(entry.win)
    and is_scratch(entry.buf)
    and vim.api.nvim_win_get_buf(entry.win) == entry.buf
end
local function unpin_size(win)
  for _, opt in ipairs({ 'winfixwidth', 'winfixheight' }) do
    vim.api.nvim_set_option_value(opt, false, { win = win, scope = 'local' })
  end
end
local function hand_back_look(win)
  unpin_size(win)
  local buf = vim.api.nvim_win_get_buf(win)
  for _, opt in ipairs({ 'number', 'relativenumber', 'signcolumn',
    'foldcolumn', 'wrap' }) do
    vim.api.nvim_set_option_value(opt,
      vim.api.nvim_get_option_value(opt, { scope = 'global' }),
      { win = win, scope = 'local' })
  end
  if vim.api.nvim_get_option_value('filetype', { buf = buf }) ~= '' then
    vim.api.nvim_win_call(win, function()
      vim.api.nvim_exec_autocmds('FileType',
        { buffer = buf, modeline = false })
    end)
  end
end
"
    };
}

/// The lua chunk [`EngineHandle::open_native_window`] runs inside nvim,
/// taking the surface id, the split word, the size in percent and view's
/// own channel id.
///
/// One window per surface, kept in a table on the module's own upvalue: a
/// second call for a surface that already has a live window enters that
/// window, which is what makes one message both "open it" and "go to it".
/// The table is written into `vim.g` because each `nvim_exec_lua` call is
/// its own chunk, and a Lua local dies with it.
///
/// Each entry carries the window and the buffer view put in it, and the
/// window counts as the surface's only while it still shows that buffer.
/// A window is a position and a buffer is an identity: anything outside
/// view can put a file in the window (a plugin autocommand, a quickfix
/// jump, `:sbuffer`), and a table that remembered the window alone would
/// have the next open take that file's window for the tree and the close
/// treat the file as view's to throw away.
///
/// The buffer is scratch and stays that way: `buftype = nofile` so nothing
/// writes it, `bufhidden = wipe` so closing the window takes the buffer
/// with it, `buflisted = false` so it never reaches the pill or a picker,
/// and `modifiable = false` with `readonly` set so a keystroke that reaches
/// nvim before view has claimed the window cannot put a character in it.
/// `winfixwidth` and `winfixheight` keep nvim's own layout from re-flowing
/// the sidebar when another window opens beside it.
///
/// Every window option is written with `scope = 'local'`. `vim.wo[win]`
/// and a bare `nvim_set_option_value` write the global value too, the way
/// `:set` does, so opening the tree took the person's own `number`,
/// `signcolumn` and `wrap` away from every window they opened afterwards
/// for the rest of the session.
///
/// The window stops being view's the moment `is_ours` stops answering for
/// it, which the `BufWinEnter` autocommand the open registers is what
/// notices. It reports the surface over the bridge as
/// `native_window_taken`, hands the window's look back, forgets the
/// surface's entry so a later close finds nothing to do, and deletes
/// itself, so one taken window costs one message. Without it view went on
/// painting the surface's rows over the file the person had just opened
/// there, and they could not see what they were editing until the next
/// toggle.
///
/// The callback's first question is whether the entry still names this
/// window, and it deletes itself when the answer is no: the close chunk
/// deletes the augroup, but a firing that reaches a window view has
/// already handed back would write the globals over the person's own
/// window-local look.
///
/// Every window the cursor leaves from the first open on is kept in
/// `_G.view_recent_wins`, latest first and at most 16, starting with the
/// window the open ran from. nvim's own `#` names one window back, so a
/// file chosen from a sidebar entered from another sidebar reads this list
/// to find the window last edited in.
///
/// The open ends by registering a one-shot `WinClosed` autocommand on the
/// window it made, in the same augroup, which sends `native_window_gone`
/// with the window handle on any close that runs `WinClosed`. A close under
/// `noautocmd`, with `WinClosed` in `eventignore`, or from inside another
/// window's `WinClosed` runs none and sends nothing. The notice is sent
/// after the open's answer, so it reaches the claim that answer took, and
/// it is how view hears of a window closed before nvim ever drew it, which
/// leaves no `win_pos` and no `win_close` on the wire. nvim runs
/// `WinClosed` while it can still refuse the close (where the buffer's
/// unload closes the only other window), so view acts on the notice only
/// for a window it never saw placed. `send` reads the channel
/// record when it fires, so a view reattached to the server on a new
/// channel hears it. A close of view's own deletes the augroup first, so
/// it sends nothing. An open that fails takes back the window's entry and
/// its augroup, so no autocommand of a failed open stays armed.
///
/// The window is made with `:split`. `nvim_open_win` allocates a second
/// grid under `ext_multigrid` and leaves it behind, and view then holds one
/// more grid than nvim has windows.
///
/// The returned value is the window handle, which the reply decodes into
/// `Msg::NativeWindowOpened`.
///
/// `enter` false is a ring step carrying an already-open surface to
/// `windowed`, a surface nobody asked to visit. The split, and every
/// option write and buffer swap it takes to make the window, run under
/// `eventignore` so none of the four `Win*` events or nvim's own `Buf*`
/// ones reach a user autocommand, and `curwin` and the `wincmd p` target
/// are restored to what they were before the chunk ran, in the same
/// chunk: the two-hop restore (leave through the window that was
/// previous, then arrive at the window that was current) is what makes
/// `nvim_set_current_win` -- which always overwrites the previous-window
/// record with the window it is leaving -- land on the original previous
/// window. Without this a windowed surface carried in by a ring step took
/// `curwin` on the next `:` or `/`: `:q` closed its scratch window, and a
/// search ran against its empty buffer.
///
/// The body runs under one `pcall` from the moment `eventignore` is
/// overridden to the moment it is put back, so a split that fails (no
/// room for the window, or `getcmdwintype()` catches the rarer case of
/// running from inside the command-line window) never leaves the option
/// set for the rest of the session; the scratch buffer it had already
/// created is deleted on that path too, since nothing else will ever
/// pick it up.
///
/// [`EngineHandle::open_native_window`]: super::EngineHandle::open_native_window
pub(crate) const OPEN_NATIVE_WINDOW_CHUNK: &str = concat!(
    "local id, split, pct, channel, enter = ...\n",
    view_send_lua!(),
    native_window_helpers!(),
    "\
-- the order a shared edge stacks in: named surfaces earlier here draw
-- closer to the edge, whichever one opened second -- design puts the
-- tree above the agent panel, a rule this table states once rather than
-- letting the open order of two `OpenNativeWindow` calls decide it
local stack_order = {
  tree = 1, agent = 2, notifications = 3, image = 4, media = 5,
  browser = 6,
}
local wins = vim.g.view_native_windows or {}
local live = wins[id]
if is_ours(live) then
  if enter then
    vim.api.nvim_set_current_win(live.win)
  end
  return live.win
end
-- a split issued from inside the command-line window raises E11 before
-- it ever reaches `eventignore`; refusing here rather than inside the
-- pcall below is one fewer error a caller has to decode
if vim.fn.getcmdwintype() ~= '' then
  return nil
end
local win_before = vim.api.nvim_get_current_win()
local prev_before = vim.fn.win_getid(vim.fn.winnr('#'))
local function left(gone)
  local kept = { gone }
  for _, other in ipairs(_G.view_recent_wins or {}) do
    if other ~= gone and #kept < 16 and vim.api.nvim_win_is_valid(other) then
      kept[#kept + 1] = other
    end
  end
  _G.view_recent_wins = kept
end
left(win_before)
vim.api.nvim_create_autocmd('WinLeave', {
  group = vim.api.nvim_create_augroup('view_recent_windows', { clear = true }),
  callback = function()
    left(vim.api.nvim_get_current_win())
  end,
})
local ei = vim.o.eventignore
-- `enter == false` is a ring step carrying an already-open surface to
-- `windowed`, a surface nobody asked to visit: the split, and the
-- restore below, must cost the user's own WinEnter/WinLeave/WinNew/
-- WinClosed and Buf* autocmds nothing, since from their side nothing
-- happened
if not enter then
  vim.o.eventignore =
    'WinEnter,WinLeave,WinNew,WinClosed,BufEnter,BufLeave,BufWinEnter'
end
-- the whole split-and-configure step runs under one pcall so a failure
-- partway through (no room for the window is the reachable one) still
-- restores `eventignore` below rather than leaving it set for the rest
-- of the session; `buf` and `win` are declared outside the closure so a
-- buffer or window a failed attempt already created can be cleaned up too
local buf = nil
local win = nil
-- the split enters the window it makes, which 'winwidth' and 'winheight'
-- widen before its size is set, and the set hands the cells back to one
-- neighbour alone; setting them again widens the current window, past
-- 'winfixwidth' too, so each is set from a window already that large on
-- its own axis, else from the one the open ran from. Both are lowered and
-- set again under `noautocmd`, since nvim's own split fires no `OptionSet`,
-- and set again only while they hold the lowered value, so a value a
-- config's own autocommand gives them during the split stands
local grow = { winwidth = vim.o.winwidth, winheight = vim.o.winheight }
local low = {}
local function regrow()
  for name, cells in pairs(grow) do
    if low[name] and vim.o[name] == low[name] and cells ~= low[name] then
      local size = name == 'winwidth' and vim.api.nvim_win_get_width
        or vim.api.nvim_win_get_height
      local from = nil
      for _, other in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
        if not from and other ~= win
          and vim.api.nvim_win_get_config(other).relative == ''
          and size(other) >= cells then
          from = other
        end
      end
      local set = 'noautocmd let &' .. name .. ' = ' .. cells
      if not pcall(vim.fn.win_execute, from or win_before, set) then
        vim.cmd(set)
      end
    end
  end
end
local ok, result = pcall(function()
  buf = vim.api.nvim_create_buf(false, true)
  vim.bo[buf].buftype = 'nofile'
  vim.bo[buf].bufhidden = 'wipe'
  vim.bo[buf].buflisted = false
  vim.bo[buf].swapfile = false
  vim.bo[buf].filetype = 'view-' .. id
  -- nvim labels a tabpage with its window's buffer, and an unnamed scratch
  -- buffer reads `[Scratch]`; `noautocmd` keeps the rename from the user's
  -- BufFile autocmds, and the pcall leaves the buffer unnamed where another
  -- buffer still holds the name
  pcall(vim.cmd, 'noautocmd lua vim.api.nvim_buf_set_name(' .. buf
    .. ', [[view://' .. id .. ']])')
  local vertical = split == 'left' or split == 'right'
  local total = vertical and vim.o.columns or vim.o.lines
  local cells = math.max(1, math.floor(total * pct / 100))
  local commands = {
    left = 'topleft vsplit',
    right = 'botright vsplit',
    above = 'topleft split',
    below = 'botright split',
  }
  -- a second surface anchored at an edge another already holds stacks
  -- under it instead of claiming a further column or row of its own:
  -- split the edge's own window, across the axis a shared column stacks
  -- on (rows for a left/right edge, columns for an above/below one).
  -- `pairs()` visits a table in no defined order, so with three surfaces
  -- already sharing an edge the first one it happens to yield is not
  -- necessarily this one's actual neighbor in `stack_order`; splitting
  -- against the nearest ranked neighbor instead (the closest sibling
  -- already before this one, or failing that the closest already after
  -- it) inserts this window at the right point in the stack regardless of
  -- which order the table gives them in
  local id_rank = stack_order[id] or 99
  local pred_win, pred_rank = nil, -1
  local succ_win, succ_rank = nil, 100
  for other, held in pairs(wins) do
    if other ~= id and held.edge == split and is_ours(held) then
      local rank = stack_order[other] or 99
      if rank < id_rank and rank > pred_rank then
        pred_win, pred_rank = held.win, rank
      end
      if rank > id_rank and rank < succ_rank then
        succ_win, succ_rank = held.win, rank
      end
    end
  end
  local stack_win = pred_win or succ_win
  low = {
    winwidth = math.max(vim.o.winminwidth, 1),
    winheight = math.max(vim.o.winminheight, 1),
  }
  for name, cells in pairs(low) do
    vim.cmd('noautocmd let &' .. name .. ' = ' .. cells)
  end
  if stack_win then
    vim.api.nvim_set_current_win(stack_win)
    local before = pred_win == nil
    local after_cmd = vertical and 'belowright split' or 'belowright vsplit'
    local before_cmd = vertical and 'aboveleft split' or 'aboveleft vsplit'
    vim.cmd(before and before_cmd or after_cmd)
  else
    vim.cmd(commands[split] or 'topleft vsplit')
  end
  win = vim.api.nvim_get_current_win()
  vim.api.nvim_win_set_buf(win, buf)
  if vertical then
    vim.api.nvim_win_set_width(win, cells)
  else
    vim.api.nvim_win_set_height(win, cells)
  end
  local look = {
    winfixwidth = true,
    winfixheight = true,
    number = false,
    relativenumber = false,
    signcolumn = 'no',
    foldcolumn = '0',
    wrap = false,
  }
  for opt, value in pairs(look) do
    vim.api.nvim_set_option_value(opt, value, { win = win, scope = 'local' })
  end
  regrow()
  -- with no zoom standing, the open widens the window it ran from to
  -- 'winwidth' where no other window is that large, which a zoom's end
  -- puts back from this note
  local zoom = vim.t.view_zoom
  if type(zoom) == 'table' then
    zoom.opened = { from = win_before, win = win, entered = enter }
    vim.t.view_zoom = zoom
  end
  vim.bo[buf].modifiable = false
  vim.bo[buf].readonly = true
  wins[id] = { win = win, buf = buf, edge = split, entered = enter }
  vim.g.view_native_windows = wins
  local group = vim.api.nvim_create_augroup(
    'view_native_' .. id, { clear = true })
  vim.api.nvim_create_autocmd('BufWinEnter', {
    group = group,
    callback = function()
      local held = vim.g.view_native_windows or {}
      local entry = held[id]
      if entry == nil or entry.win ~= win then
        return true
      end
      if vim.api.nvim_get_current_win() ~= win or is_ours(entry) then
        return
      end
      held[id] = nil
      vim.g.view_native_windows = held
      hand_back_look(win)
      if is_scratch(buf) and vim.fn.bufwinid(buf) == -1 then
        pcall(vim.api.nvim_buf_delete, buf, { force = true })
      end
      send('view_bridge', 'native_window_taken',
        id, win)
      return true
    end,
  })
  if not enter then
    if prev_before > 0 and prev_before ~= win_before
      and vim.api.nvim_win_is_valid(prev_before) then
      vim.api.nvim_set_current_win(prev_before)
    end
    vim.api.nvim_set_current_win(win_before)
  end
  -- an autocommand the open ran can have closed the window already, and
  -- an answer naming it would claim a window nvim never places
  if not vim.api.nvim_win_is_valid(win) then
    error('The window closed while it opened.')
  end
  vim.api.nvim_create_autocmd('WinClosed', {
    group = group,
    pattern = tostring(win),
    once = true,
    callback = function()
      pcall(function()
        send('view_bridge', 'native_window_gone', win)
      end)
    end,
  })
  return win
end)
local function forget()
  if win and wins[id] and wins[id].win == win then
    wins[id] = nil
    vim.g.view_native_windows = wins
    pcall(vim.api.nvim_del_augroup_by_name, 'view_native_' .. id)
  end
end
if not ok then
  forget()
  if win and vim.api.nvim_win_is_valid(win) then
    pcall(vim.api.nvim_win_close, win, true)
  end
  if buf then
    pcall(vim.api.nvim_buf_delete, buf, { force = true })
  end
  regrow()
  if not enter then
    vim.o.eventignore = ei
  end
  error(result)
end
if not enter then
  -- the restore runs `OptionSet` (`:noautocmd` puts back the value it
  -- found over the one it sets), and a config closing the window there
  -- has sent its closed notice ahead of this answer
  vim.o.eventignore = ei
  if not vim.api.nvim_win_is_valid(win) then
    forget()
    error('The window closed while it opened.')
  end
end
return result"
);

/// The lua chunk [`EngineHandle::close_native_window`] runs inside nvim,
/// taking the window handle and view's channel as its varargs. Whatever
/// the close did, refused or raised, it ends by telling that channel
/// `native_window_closed` with the window handle, so view knows nvim has
/// run it even when no `win_close` follows.
///
/// Guarded for the reason
/// [`SELECT_TAB_CHUNK`](super::buffers::SELECT_TAB_CHUNK) is: the window
/// can be gone by the time the key that closes it reaches nvim, and an
/// invalid handle raises.
///
/// The chunk touches nothing it did not open. It takes the buffer number
/// the open chunk recorded beside the window, and goes on only while that
/// buffer is still alive, still `buftype = nofile`, and still the one the
/// window shows; otherwise it drops the surface's entry and leaves the
/// window and its buffer where they are, because a window holding
/// somebody else's buffer is the person's, apart from its look, which the
/// tree put there and which goes back whichever way the close runs. A
/// buffer that arrives in a window takes the look the window is wearing,
/// so a file that landed in the tree's window is being read with no line
/// numbers, no sign column, no wrapping and the width the tree pinned;
/// none of that is the person's setting, because the window was the
/// tree's the whole time it was worn. That buffer number is the only
/// thing that says which buffer is view's: the scratch buffer is
/// `bufhidden = wipe`, so a file put into the window takes its place, and
/// a close that read the buffer out of the window would have
/// force-deleted the person's file with its unsaved edits in it. `force`
/// is set on the wipe because the buffer it names is view's own and has
/// nothing to lose.
///
/// The only window of the only tabpage cannot be closed at all -- `:only`
/// from inside the surface leaves the tree's window alone there and nvim
/// answers `nvim_win_close` with E444 -- so the chunk hands that window
/// back to the person: the alternate buffer if one is listed, else the
/// most recently used listed buffer, else an empty listed one, with the
/// scratch buffer wiped and the window options the open chunk set put
/// back. `nvim_create_buf`, since `:enew` reuses an unnamed unmodified
/// buffer and would leave the person typing into the scratch
/// buffer the tree was drawn over. Of the options the open chunk wrote,
/// only `winfixwidth` and `winfixheight` are put back: nvim remembers the
/// rest per buffer, so a buffer this window has not shown takes the
/// person's own value from the switch itself, and a buffer it has shown
/// takes what they left it at. Both counts are read here, since the
/// model's own reading would be a round trip old by the time the close
/// ran.
///
/// The last window of any other tabpage closes as `:q` would, taking the
/// tabpage with it.
///
/// The surface's entry in `vim.g.view_native_windows` goes whichever way
/// the close runs, and the `view_native_<id>` augroup the open registered
/// goes with it. A window that survives the close is nvim's again: a
/// later open that found the handle still listed would take the person's
/// window for the tree, and a `BufWinEnter` callback left armed would
/// rewrite their window-local look with the globals the next time they
/// opened a file there.
///
/// The whole body runs under one `pcall`, and the chunk runs as a
/// notification, whose error nvim reports to its log and not to the
/// screen. The echo puts a refusal from either arm back on the screen
/// through the same `msg_show` every other engine error reaches the
/// reader by, and the order of the hand-back leaves the scratch buffer
/// standing where the buffer it would be replaced by never arrived. The
/// wipe keeps a `pcall` of its own and no echo: the window already has
/// its buffer back by then, so a refusal there costs the person nothing
/// and a message would arrive after a close they watched succeed.
///
/// [`EngineHandle::close_native_window`]: super::EngineHandle::close_native_window
pub(crate) const CLOSE_NATIVE_WINDOW_CHUNK: &str = concat!(
    "local win, channel = ...\n",
    native_window_helpers!(),
    "\
local ok, err = pcall(function()
  local wins = vim.g.view_native_windows or {}
  local entry = nil
  for id, held in pairs(wins) do
    if held.win == win then
      entry = held
      wins[id] = nil
      pcall(vim.api.nvim_del_augroup_by_name, 'view_native_' .. id)
    end
  end
  vim.g.view_native_windows = wins
  if entry == nil or not vim.api.nvim_win_is_valid(win) then
    return
  end
  -- a window opened with `enter == false` was never a place the user's
  -- own autocmds saw the keyboard arrive, so its close must cost them
  -- nothing either
  local silent = entry.entered == false
  local ei = vim.o.eventignore
  if silent then
    vim.o.eventignore =
      'WinEnter,WinLeave,WinNew,WinClosed,BufEnter,BufLeave,BufWinEnter'
  end
  local function done()
    if silent then
      vim.o.eventignore = ei
    end
  end
  if not is_ours(entry) then
    hand_back_look(win)
    done()
    return
  end
  local scratch = entry.buf
  local tab = vim.api.nvim_win_get_tabpage(win)
  local alone = #vim.api.nvim_tabpage_list_wins(tab) == 1
    and #vim.api.nvim_list_tabpages() == 1
  if not alone then
    vim.api.nvim_win_close(win, true)
    done()
    return
  end
  local target = vim.fn.bufnr('#')
  if target < 1 or target == scratch or vim.fn.buflisted(target) == 0 then
    target = 0
    local newest = -1
    for _, info in ipairs(vim.fn.getbufinfo({ buflisted = 1 })) do
      if info.bufnr ~= scratch and info.lastused > newest then
        newest = info.lastused
        target = info.bufnr
      end
    end
    if target == 0 then
      target = vim.api.nvim_create_buf(true, false)
    end
  end
  unpin_size(win)
  if target ~= 0 then
    vim.api.nvim_win_set_buf(win, target)
  end
  if is_scratch(scratch) then
    pcall(vim.api.nvim_buf_delete, scratch, { force = true })
  end
  done()
end)
if not ok then
  vim.api.nvim_echo({ { tostring(err), 'ErrorMsg' } }, true, {})
end
pcall(vim.rpcnotify, channel, 'view_bridge', 'native_window_closed', win)"
);

/// `put_rows(node, want)` sets each row under `node` that holds two or
/// more frames whose every window `want` gives one width whole from the
/// left, each frame to that width and the others taking the difference:
/// nvim spares only a single window holding its width when a set takes
/// cells, so the second of two held columns side by side takes its cells
/// from the first, where each set from the left takes from the frames to
/// its right. A row whose frames cannot take the difference, or with a
/// frame no window of which a set reaches, is left alone. Each window's
/// `winfixwidth` comes off for the sets and goes back on, under
/// `noautocmd`.
macro_rules! row_set_lua {
    () => {
        "\
local function put_rows(node, want)
  if node[1] == 'leaf' then
    return
  end
  for _, child in ipairs(node[2]) do
    put_rows(child, want)
  end
  if node[1] ~= 'row' then
    return
  end
  local kids, held, delta, leaves = {}, 0, 0, {}
  for _, child in ipairs(node[2]) do
    local rep = child[1] == 'leaf' and child[2] or nil
    for _, part in ipairs(child[1] == 'col' and child[2] or {}) do
      rep = rep or part[1] == 'leaf' and part[2] or nil
    end
    if not rep then
      return
    end
    local target
    for _, win in ipairs(vim.fn.flatten({ child })) do
      if type(win) == 'number' then
        leaves[#leaves + 1] = win
        local ok = want[win] and (target == nil or target == want[win])
        target = ok and want[win] or false
      end
    end
    local width = api.nvim_win_get_width(rep)
    if target then
      held = held + 1
      delta = delta + width - target
    end
    kids[#kids + 1] = {
      rep = rep, width = width, target = target, node = child,
    }
  end
  if held < 2 then
    return
  end
  local current = api.nvim_get_current_win()
  for _, kid in ipairs(kids) do
    if not kid.target then
      local least = vim.o.winminwidth
      for _, win in ipairs(vim.fn.flatten({ kid.node })) do
        least = win == current and math.max(least, vim.o.winwidth) or least
      end
      kid.target = math.max(least, kid.width + delta)
      delta = delta - (kid.target - kid.width)
    end
  end
  if delta ~= 0 then
    return
  end
  local fixed = {}
  for _, win in ipairs(leaves) do
    fixed[win] = vim.wo[win].winfixwidth
    api.nvim_win_call(win, function()
      vim.cmd('noautocmd setlocal nowinfixwidth')
    end)
  end
  for i = 1, #kids - 1 do
    api.nvim_win_set_width(kids[i].rep, kids[i].target)
  end
  for win, was in pairs(fixed) do
    if was then
      api.nvim_win_call(win, function()
        vim.cmd('noautocmd setlocal winfixwidth')
      end)
    end
  end
end
"
    };
}

/// The Lua [`SPREAD_WINDOW_SIZE_CHUNK`] shares a row's or column's cells
/// with, kept apart so its tests run it alone.
///
/// `row_kids(node, kind, fixed, held, cells, weigh, cursor, least, wanted)`
/// reads the children of a `winlayout()` row (`kind` `'row'`, for widths)
/// or column (`'col'`, for heights) as kids, and returns them with the
/// index of the kid holding the `cursor`'s window. Each kid carries its
/// `weight` (`cells` for the `held` child, `weigh(child)` for the others),
/// the number of `windows` it holds across the axis, its `floor` (the
/// smallest size nvim lets it take under `least`, `'winminwidth'` or
/// `'winminheight'`, a window bar included), and whether it is `fixed`: the
/// held child, a window holding `fixed` (`winfixwidth` or `winfixheight`),
/// a frame across the axis holding such a window, or a frame along the axis
/// whose every child is fixed, as nvim's `frame_fixed_width()` reads them.
/// The kid holding the cursor's window, unless it is the held child, also
/// carries the `extra` cells `wanted` (`'winwidth'` or `'winheight'`) adds
/// to its floor on the path through the cursor's window, which is less than
/// `wanted - least` where the cursor's window does not stand on the kid's
/// widest path, and the `sep` it stands beside on its far side, 1 or 0. That
/// kid is the `current` one unless it is fixed.
///
/// `shares(kids, free, least, current, wanted, cursor, roomy)` gives each kid
/// its size, in order, out of `free` cells, every window holding one cell or
/// more. Each fixed kid, the held one among them, keeps its weight in the
/// row's order while the other kids' floors still fit, and gives up what does
/// not, as `win_equal_rec()` shrinks a fixed frame the row has no room for. A
/// fixed kid holding the cursor's window, other than the held one, widens
/// first until it and its `sep` take `wanted`, as `win_equal_rec()` widens a
/// fixed frame holding the window it evens from. The other kids, standing at
/// the sizes nvim's `<C-w>=` gives them run from the cursor's window or from
/// one beside the kids, share as `win_equal_rec()` shares: by the number of
/// windows, over what their floors leave, the `current` kid first taking the
/// share `wanted` gives it where `cursor` says the share is the one `<C-w>=`
/// gives from the cursor's window, where a fixed kid gave up cells, or where
/// the kids stand both as that share and as an even share from no window lay
/// them out. Other kids share in proportion to their weights. A kid given back
/// the cells the kids held keeps its weight. Where the floors and the
/// `current` kid's `extra` do not fit, that kid gives its `extra` back, and
/// each fixed kid stands at the size `roomy(node, next)`, where given, gives
/// its node and the node of the kid after it: the size nvim's own `<C-w>=`
/// lays it out at there, which `win_equal_rec()` takes from the frame's
/// `fr_newwidth`, the size its last even with room for it left. A fixed kid
/// keeps its weight where `roomy` is not given or gives nil, which it does for
/// a node that starts where the next one starts. A window left under one cell
/// is then given one, unless the minimum is 0, and the cells that adds are
/// taken from the largest kid.
macro_rules! spread_shares_lua {
    () => {
        "\
local function holds(node, which)
  if node[1] == 'leaf' then
    return node[2] == which
  end
  for _, child in ipairs(node[2]) do
    if holds(child, which) then
      return true
    end
  end
  return false
end
local function windows(node, kind)
  if node[1] == 'leaf' then
    return 1
  end
  local n = 0
  for _, child in ipairs(node[2]) do
    n = node[1] == kind and n + windows(child, kind)
      or math.max(n, windows(child, kind))
  end
  return n
end
local function pinned(node, kind, fixed)
  if node[1] == 'leaf' then
    return vim.wo[node[2]][fixed]
  end
  local any = node[1] ~= kind
  for _, child in ipairs(node[2]) do
    if pinned(child, kind, fixed) == any then
      return any
    end
  end
  return not any
end
local function minimum(node, kind, cursor, least, wanted)
  if node[1] == 'leaf' then
    local bar = kind == 'col' and vim.fn.getwininfo(node[2])[1].winbar or 0
    return (node[2] == cursor and wanted or least) + bar + 1
  end
  local most = 0
  for _, child in ipairs(node[2]) do
    local own = minimum(child, kind, cursor, least, wanted)
    most = node[1] == kind and most + own or math.max(most, own)
  end
  return most
end
local function trailing(node, kind)
  while node[1] ~= 'leaf' do
    node = node[2][node[1] == kind and #node[2] or 1]
  end
  -- getwininfo's sizes follow a grid size the UI requested, which multigrid
  -- lets differ from the window's own.
  local win = node[2]
  local at = vim.api.nvim_win_get_position(win)
  if kind == 'row' then
    return at[2] + vim.api.nvim_win_get_width(win) < vim.o.columns and 1 or 0
  end
  local bottom = vim.o.lines - vim.o.cmdheight
    - (vim.o.laststatus == 3 and 1 or 0)
  return at[1] + vim.fn.getwininfo(win)[1].winbar
      + vim.api.nvim_win_get_height(win) < bottom and 1 or 0
end
local function even(kids, free, least, current, wanted)
  local floor, room, left = {}, free, 0
  for at, kid in ipairs(kids) do
    floor[at] = kid.floor or kid.windows * (least + 1) - 1
    room = room - floor[at]
    left = left + kid.windows
  end
  if room < 0 then
    return nil
  end
  local bonus, extra = 0, 0
  if current then
    extra = kids[current].extra or wanted - least
    room = room - extra
    if room < 0 then
      bonus, room = wanted + room, 0
    elseif left > 1
      and math.floor((room + left - 2) / (left - 1)) > wanted then
      bonus = math.floor((room + wanted + (left - 1) * (least + 1)) / left)
      room = room - (bonus - wanted)
    else
      bonus = wanted
    end
    left = left - 1
  end
  local sizes = {}
  for at, kid in ipairs(kids) do
    local weight = kid.windows - (at == current and 1 or 0)
    local share = room
    if left > 0 then
      share = math.floor((room * weight + math.floor(left / 2)) / left)
    end
    room, left = room - share, left - weight
    sizes[at] = share + floor[at]
    if at == current then
      sizes[at] = sizes[at] + math.max(bonus - wanted + extra, 0)
    end
  end
  return sizes
end
local function spread(kids, free, least, current, wanted, cursor)
  local total = 0
  for _, kid in ipairs(kids) do
    total = total + kid.weight
  end
  local function stand(sizes)
    for at, kid in ipairs(kids) do
      if not sizes or sizes[at] ~= kid.weight then
        return false
      end
    end
    return true
  end
  local most, fewest = -math.huge, math.huge
  for _, kid in ipairs(kids) do
    local each = (kid.weight + 1) / kid.windows
    most, fewest = math.max(most, each), math.min(fewest, each)
  end
  local sizes
  local plain = stand(even(kids, total, least))
  local from_cursor = current and stand(even(kids, total, least, current,
    wanted))
  if free ~= total and (from_cursor or plain
    and (cursor or free < total and most - fewest <= 1)) then
    sizes = even(kids, free, least, current, wanted)
  end
  if not sizes then
    sizes = {}
    local room, left = free, total
    for at, kid in ipairs(kids) do
      local share = room
      if left > 0 then
        share = math.floor((room * kid.weight + math.floor(left / 2)) / left)
      end
      room, left = room - share, left - kid.weight
      sizes[at] = share
    end
    -- a shrink in proportion that leaves the cursor's window under its
    -- 'winwidth' or 'winheight' is one nvim's <C-w>= from that window
    -- never gives
    local kid = free < total and current and kids[current]
    if kid and sizes[current] < (kid.floor and kid.extra
      and kid.floor + kid.extra or wanted) then
      sizes = even(kids, free, least, current, wanted) or sizes
    end
  end
  local one = math.min(least, 1)
  for at in ipairs(kids) do
    if sizes[at] < one then
      local largest = at
      for other in ipairs(kids) do
        if sizes[other] > sizes[largest] then
          largest = other
        end
      end
      sizes[largest] = sizes[largest] - (one - sizes[at])
      sizes[at] = one
    end
  end
  return sizes
end
local function shares(kids, free, least, current, wanted, cursor, roomy)
  local room, whole = free, free
  for at, kid in ipairs(kids) do
    local floor = kid.floor or kid.windows * (least + 1) - 1
    if at == current or kid.extra then
      floor = floor + (kid.extra or wanted - least)
    end
    room = room - floor
  end
  local short = room < 0
  if short and current then
    room = room + (kids[current].extra or wanted - least)
  end
  local sizes, gave = {}, false
  for at, kid in ipairs(kids) do
    if kid.fixed then
      local size = short and roomy and roomy(kid.node, kids[at + 1]
        and kids[at + 1].node)
      if not size then
        size = kid.weight
        if kid.extra then
          room = room + wanted - least
          size = math.max(size, wanted - (kid.sep or 0))
        end
        room = room - (size - (kid.floor or kid.windows * (least + 1) - 1))
        size = size + math.min(room, 0)
        room = math.max(room, 0)
      end
      sizes[at] = size
      free = free - size
      gave = gave or size < kid.weight
    end
  end
  local rest, place, inner = {}, {}, nil
  for at, kid in ipairs(kids) do
    if not sizes[at] then
      rest[#rest + 1], place[#rest + 1] = kid, at
      if at == current then
        inner = #rest
      end
    end
  end
  local cramped = gave and inner and even(rest, free, least, inner, wanted)
  for at, size in ipairs(cramped
    or spread(rest, free, least, inner, wanted, cursor)) do
    sizes[place[at]] = size
  end
  local over = -whole
  for at, kid in ipairs(kids) do
    local one = math.min(least, 1)
    sizes[at] = math.max(sizes[at], kid.windows * (one + 1) - 1)
    over = over + sizes[at]
  end
  if over > 0 then
    local largest = 1
    for other in ipairs(kids) do
      if sizes[other] > sizes[largest] then
        largest = other
      end
    end
    sizes[largest] = sizes[largest] - over
  end
  return sizes
end
local function row_kids(node, kind, fixed, held, cells, weigh, cursor,
    least, wanted)
  local kids, current = {}, nil
  for at, child in ipairs(node[2]) do
    local kept = child == held or pinned(child, kind, fixed)
    kids[at] = {
      node = child,
      weight = child == held and cells or weigh(child),
      windows = windows(child, kind),
      held = child == held,
      fixed = kept,
      floor = minimum(child, kind, nil, least, wanted) - 1,
    }
    if child ~= held and holds(child, cursor) then
      current = not kept and at or nil
      kids[at].extra = minimum(child, kind, cursor, least, wanted)
        - kids[at].floor - 1
      kids[at].sep = at < #node[2] and 1 or trailing(child, kind)
    end
  end
  return kids, current
end
"
    };
}

/// The end both window-size chunks share: the set on each axis the request
/// names, through `spread_set` where it shares the cells, then the
/// generation and the layout report.
macro_rules! window_size_set_lua {
    () => {
        "\
local ok, err = pcall(function()
  if not api.nvim_win_is_valid(win) then
    return
  end
  if type(width) == 'number' and not spread_set(true, width) then
    api.nvim_win_set_width(win, width)
  end
  if type(height) == 'number' and not spread_set(false, height) then
    api.nvim_win_set_height(win, height)
  end
end)
vim.g.view_layout_generation = generation
pcall(report, true)
if not ok then
  error(err, 0)
end"
    };
}

/// The lua chunk [`EngineHandle::set_window_size`] runs inside nvim,
/// taking view's channel, the request's generation, the window handle, a
/// width and a height, either of which may be nil.
///
/// The axis a surface does not own is left alone, because nvim re-flows
/// the layout around every set, even one to the value it already holds.
/// Each axis is tested with `type(...) == 'number'`: msgpack's nil crosses
/// into Lua as `vim.NIL`, which is truthy, and a width of `vim.NIL` throws
/// before the height is set. Once the size is set, the generation is
/// stored and the layout is reported (`layout_report_lua!`), so view
/// knows which placements come after nvim ran the request. A bare set
/// takes all the cells from the window beside it.
///
/// [`EngineHandle::set_window_size`]: super::EngineHandle::set_window_size
pub(crate) const SET_WINDOW_SIZE_CHUNK: &str = concat!(
    "local channel, generation, win, width, height = ...\n",
    "local api = vim.api\n",
    layout_squeeze_lua!(),
    layout_report_lua!(),
    "local function spread_set()\n  return false\nend\n",
    window_size_set_lua!(),
);

/// The lua chunk [`EngineHandle::spread_window_size`] runs inside nvim, on
/// the arguments [`SET_WINDOW_SIZE_CHUNK`] takes, with the other windows of
/// the innermost row (for a width) or column (for a height) that holds the
/// window sharing what it leaves. It alone carries the shares
/// (`spread_shares_lua!`), so a bare set never compiles them.
///
/// A window holding `winfixwidth` or `winfixheight` on that axis, and a
/// frame nvim reads as holding it, keeps the size it had before the
/// terminal resized, a config that evened the windows out on the resize
/// included, while the windows beside it still fit at their minimums, each
/// at one cell or more under a minimum above 0, and gives up the cells
/// they need where they do not, one after another in nvim's order, the
/// window being set among them. A frame holding several such windows keeps
/// the sizes they were noted at. Such a window that a config set between
/// the resize and the spread, its own `VimResized` handler among them,
/// keeps the size it was set to, and one nvim moved to make room for a set
/// of another window keeps its noted size. The bridge names the window set
/// by `nvim_win_set_width` and `nvim_win_set_height`, and by a `:resize`,
/// `:wincmd |` or `:wincmd _` run through `vim.cmd`, `nvim_exec2`,
/// `nvim_command`, `nvim_cmd` or Lua's `vim.fn.win_execute`, the window a
/// `:resize` names by its number included. A call that moves a size and
/// names no window, Vimscript's own `win_execute()` and any other Ex
/// command among them, leaves the spread to read the sizes: a window
/// counts as set where nvim's own `<C-w>=` of the sizes nvim's resize gave,
/// sampled before any handler ran, would not have left it at its size. The
/// cursor window's `'winwidth'` and `'winheight'` are the ones noted before
/// the resize, so a handler that changes them shares by the values the
/// noted sizes stood under. Where the row cannot hold every window's
/// minimum and the cursor window's `'winwidth'` or `'winheight'`, each such window
/// stands at the size nvim's own `<C-w>=` lays it out at there: the size
/// nvim kept for its frame at the last even with room for it, the person's
/// own `<C-w>=` included. A frame no even with room ever gave a size
/// starts where the frame after it starts, and keeps the size it had. Each
/// spread runs nvim's `<C-w>=` on the axis to read those sizes, and once
/// more after its own sizes are set, so nvim keeps the sizes the spread
/// gave, and puts the layout back after each, and on a height each
/// window's view as well. Such a window holding the cursor, other than the
/// one being set, first widens to `'winwidth'` or `'winheight'`, as nvim's
/// `<C-w>=` widens it.
/// Windows standing as nvim's `<C-w>=` lays them out, run from the
/// cursor's window or from one beside them, share as it shares: by the
/// number of windows each holds across the axis, over what their minimum
/// sizes leave, the cursor's window first taking its `'winwidth'` or
/// `'winheight'` where they stand as `<C-w>=` from it lays them out. Where
/// the bridge noted no sizes, a config evened the windows out on the
/// resize from the window the cursor stands in, and that window takes the
/// share `<C-w>=` gives it there, the cells its `'winwidth'` or
/// `'winheight'` adds to the minimum of the frame it stands in. It takes
/// that share as well where the windows stand both as an even share and as
/// one from it, and where a fixed window beside them gave up cells. Other
/// windows share in proportion to their sizes, and windows given back the
/// cells they held keep their sizes. Either way
/// each window in turn takes its rounded share of the cells still left, so
/// a cell the rounding leaves over lands where nvim's `<C-w>=` puts it.
/// Every window keeps at least one cell, or none under a `'winminwidth'`
/// or `'winminheight'` of 0, and the cells that takes come from the
/// largest. The sizes are the ones the bridge noted before the
/// last terminal resize while the windows still stand as nvim's own resize
/// left them, since nvim hands every cell a resize adds or takes to one
/// window, and the sizes the windows stand at otherwise, as a config that
/// evened them out on the resize left them. A spread keeps, in
/// `_G.view_spread`, the weights it shared by and the sizes it left, and
/// the next spread on that tabpage shares by the same weights while every
/// window still stands at those sizes on the axis it shares, so a shrink
/// and a grow back return the layout exactly. A window moved in between on
/// that axis makes the sizes it was moved to the weights. Inside a window's
/// own frame the cells are shared the same way, and every window is then
/// set to its size twice over, as `winrestcmd()` does. With no other window
/// to share them, the set is a bare one. `cmdheight` is put back if setting
/// a height moved it.
///
/// [`EngineHandle::spread_window_size`]: super::EngineHandle::spread_window_size
pub(crate) const SPREAD_WINDOW_SIZE_CHUNK: &str = concat!(
    "local channel, generation, win, width, height = ...\n",
    "local api = vim.api\n",
    layout_squeeze_lua!(),
    layout_report_lua!(),
    spread_shares_lua!(),
    "\
local function contains(node, which)
  return holds(node, which or win)
end
local function holder(node, kind)
  if node[1] == 'leaf' then
    return nil
  end
  for at, child in ipairs(node[2]) do
    if contains(child) then
      local inner, inner_at = holder(child, kind)
      if inner then
        return inner, inner_at
      end
      if node[1] == kind then
        return node, at
      end
      return nil
    end
  end
end
local function before_resize()
  local tab = api.nvim_get_current_tabpage()
  local noted = (_G.view_resize or {})[tab]
  if not noted then
    return nil
  end
  _G.view_resize[tab] = nil
  for _, other in ipairs(api.nvim_tabpage_list_wins(tab)) do
    if not floating(other) then
      local raw, from = noted.raw[other], noted.from[other]
      if not raw or not from or raw[1] ~= api.nvim_win_get_width(other)
        or raw[2] ~= api.nvim_win_get_height(other) then
        return nil, noted.from, noted.sized or {}, noted.raw, noted.wanted,
          noted.unseen
      end
    end
  end
  return noted.from, noted.from, nil, nil, noted.wanted
end
local function spread_set(across, cells)
  local kind = across and 'row' or 'col'
  local fixed = across and 'winfixwidth' or 'winfixheight'
  local least = across and vim.o.winminwidth or vim.o.winminheight
  local get = across and api.nvim_win_get_width or api.nvim_win_get_height
  local put = across and api.nvim_win_set_width or api.nvim_win_set_height
  local from, before, by_hand, raw, then_wanted, unseen = before_resize()
  -- the spread shares by the 'winwidth' the noted sizes stood under, from
  -- before a config's own handler of the resize set it
  local wanted = then_wanted and then_wanted[across and 1 or 2]
    or (across and vim.o.winwidth or vim.o.winheight)
  local tab = api.nvim_get_current_tabpage()
  local kept = (_G.view_spread or {})[tab]
  if from and kept then
    local same, axis = true, across and 1 or 2
    for other, was in pairs(from) do
      local left = kept.sizes[other]
      if not left or left[axis] ~= was[axis] then
        same = false
      end
    end
    if same then
      from = kept.weights
    end
  end
  local function size(node, weigh, noted)
    noted = noted or from
    if node[1] == 'leaf' then
      if weigh and noted then
        return noted[node[2]][across and 1 or 2]
      end
      return across and api.nvim_win_get_width(node[2])
        or api.nvim_win_get_height(node[2])
    end
    local total = 0
    for at, child in ipairs(node[2]) do
      if node[1] == kind then
        total = total + size(child, weigh, noted) + (at > 1 and 1 or 0)
      else
        total = math.max(total, size(child, weigh, noted))
      end
    end
    return total
  end
  local parent, own = holder(vim.fn.winlayout(), kind)
  if not parent then
    return false
  end
  local others = false
  for at, child in ipairs(parent[2]) do
    others = others or at ~= own and not pinned(child, kind, fixed)
  end
  if not others then
    return false
  end
  local cmdheight = vim.o.cmdheight
  -- nvim's own <C-w>= on the axis writes each frame holding its width a
  -- size where its row has room (fr_newwidth) and lays such a frame out
  -- at that size where the row runs short; the layout is then put back,
  -- and on the height axis each view too, which 'splitkeep' scrolls on
  -- every height change
  local function evened()
    local tiled, was, sizes, views = {}, {}, {}, {}
    for _, other in ipairs(api.nvim_tabpage_list_wins(0)) do
      if not floating(other) then
        tiled[#tiled + 1] = other
        was[other] = get(other)
        if not across then
          views[other] = api.nvim_win_call(other, vim.fn.winsaveview)
        end
      end
    end
    vim.cmd(across and 'horizontal wincmd =' or 'vertical wincmd =')
    for _, other in ipairs(tiled) do
      local at = api.nvim_win_get_position(other)
      sizes[other] = {
        api.nvim_win_get_width(other),
        api.nvim_win_get_height(other),
        at[2],
        at[1],
      }
    end
    for _ = 1, 2 do
      for _, other in ipairs(tiled) do
        put(other, was[other])
      end
    end
    for other, view in pairs(views) do
      api.nvim_win_call(other, function()
        vim.fn.winrestview(view)
      end)
    end
    return sizes
  end
  local laid = evened()
  -- a frame nvim never evened with room for it holds no size, separator
  -- included, so the frame after it starts where it starts, and it keeps
  -- its weight; a window standing at no cells beside its separator is
  -- laid there
  local function start(node)
    while node[1] ~= 'leaf' do
      node = node[2][1]
    end
    return laid[node[2]][across and 3 or 4]
  end
  local function roomy(node, after)
    if after and start(node) == start(after) then
      return nil
    end
    return size(node, true, laid)
  end
  local function plan(target, weigh, cursor, record)
    local targets = {}
    local function assign(node, size_of, held)
      if node[1] == 'leaf' then
        local one = math.min(least, 1)
        targets[#targets + 1] = { node[2], math.max(one, size_of) }
        return
      end
      if node[1] ~= kind then
        for _, child in ipairs(node[2]) do
          assign(child, size_of)
        end
        return
      end
      local kids, current = row_kids(node, kind, fixed, held, target, weigh,
        api.nvim_get_current_win(), least, wanted)
      local sizes = shares(kids, size_of - (#node[2] - 1), least, current,
        wanted, cursor, record)
      for at, kid in ipairs(kids) do
        assign(kid.node, sizes[at])
      end
    end
    assign(parent, size(parent), parent[2][own])
    return targets
  end
  -- a set no call named reads by the dry run of <C-w>=
  if by_hand and (unseen or next(by_hand) == nil) and raw then
    local whole = raw[win]
    for _, leaf in ipairs(vim.fn.flatten({ parent })) do
      whole = whole and (type(leaf) ~= 'number' or raw[leaf] ~= nil)
    end
    if whole then
      local evened = plan(raw[win][across and 1 or 2], function(child)
        return size(child, true, raw)
      end, true, roomy)
      for _, target in ipairs(evened) do
        by_hand[target[1]] = by_hand[target[1]]
          or target[2] ~= size({ 'leaf', target[1] })
      end
    end
  end
  local function weight(child)
    if not from and before and pinned(child, kind, fixed) then
      local noted = true
      for _, leaf in ipairs(vim.fn.flatten({ child })) do
        noted = noted and (type(leaf) ~= 'number'
          or before[leaf] ~= nil and not by_hand[leaf])
      end
      if noted then
        return size(child, true, before)
      end
    end
    return size(child, true)
  end
  local targets = plan(cells, weight, not from, roomy)
  for _ = 1, 2 do
    for _, target in ipairs(targets) do
      put(target[1], target[2])
    end
  end
  evened()
  if vim.o.cmdheight ~= cmdheight then
    vim.o.cmdheight = cmdheight
  end
  if from then
    local sizes = {}
    for other in pairs(from) do
      if api.nvim_win_is_valid(other) then
        sizes[other] = {
          api.nvim_win_get_width(other),
          api.nvim_win_get_height(other),
        }
      end
    end
    _G.view_spread = _G.view_spread or {}
    for gone in pairs(_G.view_spread) do
      if not api.nvim_tabpage_is_valid(gone) then
        _G.view_spread[gone] = nil
      end
    end
    _G.view_spread[tab] = { sizes = sizes, weights = from }
  end
  return true
end\n",
    window_size_set_lua!(),
);

/// The lua chunk [`EngineHandle::zoom_window`] runs inside nvim, taking
/// view's channel, the request's generation, whether it puts the layout
/// back, a list of `{ win, width, height }`, either size of which may be
/// nil, and whether the zoom ended outside the press
/// ([`EngineHandle::even_out_zoom`]).
///
/// The zoom fills the tabpage with the current window and keeps, in
/// `vim.t.view_zoom`, the zoomed window, the tabpage's `winlayout()`, each
/// tiled window's width and height before the zoom by its id, and the same
/// after it. A zoom that moves no window finds the layout already zoomed, by
/// hand or by a plugin, keeps nothing and evens the layout out instead. Put
/// back, each saved window is set to its size when `winlayout()` still reads
/// the same, every window that came since standing where a saved window that
/// has gone stood, as a surface closed and opened again leaves them. A window
/// that came is matched to a gone one by where it stands in the layout. That
/// brings every window back to its size, a plugin's own pinned sidebar and the
/// horizontal splits included. Each pass sets the height and then the width of
/// every window, twice over, as `winrestcmd()` does, because a window set early
/// is moved again by a neighbour set after it. Where a window came, the
/// cursor's window then widens to `'winwidth'` and heightens to `'winheight'`
/// on each axis it does not hold, as nvim widens the window a surface's open
/// enters again. Floats are outside `winlayout()`, so one opened or closed in
/// between changes nothing and none is ever resized. Where the tabline took
/// rows or gave them back since the zoom, shown or hidden on its own or as a
/// second tabpage opened or the last but one closed with the screen's columns
/// kept, the windows along the bottom of the layout take the difference, the
/// last of each column not holding its height, which is where nvim takes it
/// from, and every other window keeps its rows from before the zoom. Where one
/// column has every window holding its height, nvim takes the rows with no
/// window holding it, from the last window of each column, and so does the
/// press. A row a status line took or gave back with 'laststatus' comes off the
/// last window of each column whether it holds its height or not, as nvim gives
/// it.
///
/// A window listed in `sizes` at the zoom that has gone, with fewer or no
/// windows come and the rest laid out as the same closes leave them, is put
/// back as nvim's own closes lay them out: each window at its size and the
/// cells each close handed it. Each gone window, in the order it closed, which
/// a `WinClosed` autocommand notes while the zoom stands (a close never noted
/// goes after them, in the order of its id), hands its cells on its parent's
/// axis to the frame beside it that nvim's close picks, or, where that window
/// holds the axis, to the nearest one that does not. Each window it hands to
/// gets the cells the zoom took from the gone window on top of what nvim
/// handed it, and the cells an earlier close handed the gone window go on
/// with them. The separator a close leaves is the same either way: the
/// window taking the cells takes it, unless the gone window is
/// the last of its row or column and its cells go past the one beside it.
/// There the one beside it takes a freed column, and a freed row goes to the
/// window taking the cells, or to the one beside it where 'laststatus' is 0
/// or 3. Under 3 nvim keeps that row as a separator no window shows, which no
/// window size gives; the press leaves it so by splitting under that window
/// and closing the split again, as nvim's own close did. A window come in
/// that column takes the row back. Rows the screen gained since the zoom go
/// to the windows along the foot of the layout the closes ahead of the
/// resize left, the last of each column not holding its height, as nvim's
/// resize gives them, and a later close there hands them on; rows it lost
/// come off the window that takes the rest.
/// With windows come, the closes are laid out from the sizes before the zoom
/// and each window come, the latest first, takes its cells from the window
/// nvim's open of it takes them from, at the size `sizes` lists for it where
/// it lists one, and stands for a gone window only at that window's size.
/// Under 'equalalways' a window come at another size stands for it all the
/// same where those closes and opens cannot be laid out from the sizes
/// before the zoom, and the open of the latest window evens its axis over the
/// tabpage from that window, which then takes its size from the frame beside
/// it, as nvim's open does. A window that shrank with no window come was
/// evened out after the close, as 'equalalways' does. Where every close hands
/// one axis, the other axis is set to its sizes and that axis alone is
/// evened, as nvim evens after such a close: within the parent frame of the
/// last window gone where the current window stands in that frame, and over
/// the tabpage where it does not. Otherwise the tabpage is evened out.
///
/// One window come by a split, with none gone, the split made from the window
/// beside it, which a `WinNew` autocommand notes while the zoom stands, is put
/// back as nvim's own split of the layout before the zoom: the new window
/// floats while the sizes from before the zoom are set, and nvim's split of the
/// window it was split from, to the same side, is made and closed again to read
/// the sizes it gives under 'equalalways', the held axes, a winbar and the room
/// a window needs. The new window then goes back beside that window and is set
/// to those sizes. The window the keys left the cursor in is entered last, so
/// 'winwidth' and 'winheight' size it as the split's own entry did. The new
/// window's winbar is set again after the move, which sets its 'scroll' as the
/// split's own did, and a window with no winbar of its own is left following
/// the global one. Its top line is the one nvim's split
/// gives. Where nvim refuses that split for want of room, the new window goes
/// back under 'equalalways' and the rest of the press lays the tabpage out.
/// Where that is refused too, the new window is closed, as nvim alone refuses
/// to make it, and the sizes from before the zoom are set.
///
/// Surfaces opened again while the zoom stood, each listed in `sizes` with
/// a size on one axis and the same axis for all, are put back as their own
/// open lays the rest out: the tabpage is evened out and every other window
/// is set back on the other axis to its size before the zoom.
///
/// Any other window opened, closed or moved since gives a different
/// `winlayout()`, and a zoom the bridge marked `ended`, or one view found
/// ended, was undone by `<C-w>=`, a resize or a config that evened the
/// tabpage out.
/// Either way no saved size fits the windows as they stand, so the tabpage
/// is evened out. Before that, each saved window still open that holds
/// `winfixheight` or `winfixwidth` is set to its size on that axis, since
/// evening out leaves it at the size the zoom squeezed it to. nvim spares
/// only a single window holding its width when a set takes cells, so a
/// row holding two or more such frames side by side, columns of held
/// windows among them, is set whole from the left, each frame to its size
/// and the windows free to move taking the difference. A window
/// listed in `sizes` is left to evening out, which sets it to its listed
/// size. Setting a height can push the command line taller when nothing
/// below the window can give, so `cmdheight` is put back to what it was
/// before the sizes were set. A terminal resize since the zoom (`screen`,
/// the size it was made at) scales every saved size to the screen as it
/// is now, and each listed window takes its own size from `sizes`.
///
/// Evening out spreads the tabpage with `wincmd =` and sets each listed
/// window to its size. Each listed window holds `winfixwidth` and
/// `winfixheight`, which `wincmd =` leaves alone, so they come off for one
/// `wincmd =` that spreads the whole tabpage, each window is set to its
/// size, and they go back on. A column of windows that all hold the
/// axis, standing beside a window free to take the cells, is set back to
/// the size the first `wincmd =` left it at, since setting a listed window
/// beside it takes its cells; a row of two or more such frames is set whole
/// from the left. That put-back is skipped where a surface opened again in
/// a window of its own ended the zoom, since nvim's own open hands such a
/// column the cells. A second `wincmd =` then spreads what the sizes left.
/// The pins go off and on under `noautocmd`, so no `OptionSet` handler sees
/// a window lose its pin.
///
/// A layout put back exactly is evened once with `wincmd =` and set back to
/// the sizes it was put back at, twice over, since nvim's own `<C-w>=`
/// writes each frame the size it keeps for it where a later resize runs
/// short.
///
/// Whatever the press did, the generation is stored and the layout is
/// reported last (`layout_report_lua!`): that report, carrying the
/// generation and the window `t:view_zoom` now holds, is nvim's answer to
/// the press.
///
/// [`EngineHandle::zoom_window`]: super::EngineHandle::zoom_window
/// [`EngineHandle::even_out_zoom`]: super::EngineHandle::even_out_zoom
pub(crate) const ZOOM_WINDOW_CHUNK: &str = concat!(
    "local channel, generation, restore, sizes, ended = ...\n",
    "local api = vim.api\n",
    layout_squeeze_lua!(),
    layout_report_lua!(),
    row_set_lua!(),
    "\
-- each close of a window the zoom laid out noted with the screen's rows, in
-- the order they ran while the zoom stands: nvim's closes hand their cells on
-- in that order, and rows the screen gained go to the layout as it stood
-- then; returns true, which deletes the autocmd, once no tabpage holds a zoom
local function note_zoom_close(win)
  local ok, tab = pcall(vim.api.nvim_win_get_tabpage, win)
  if not ok then
    return
  end
  local zoom = vim.t[tab].view_zoom
  if type(zoom) ~= 'table' then
    for _, other in ipairs(vim.api.nvim_list_tabpages()) do
      if type(vim.t[other].view_zoom) == 'table' then
        return
      end
    end
    return true
  end
  local listed = false
  for _, size in ipairs(zoom.sizes or {}) do
    listed = listed or size[1] == win
  end
  -- a window opened while the zoom stands is forgotten at its close, which
  -- keeps the record, and the write each open makes of it, the size of the
  -- windows still open
  if not listed then
    local key = tostring(win)
    if (zoom.from or {})[key] or (zoom.inner or {})[key] then
      zoom.from[key] = nil
      if zoom.inner then
        zoom.inner[key] = nil
      end
      vim.t[tab].view_zoom = zoom
    end
    return
  end
  zoom.closes = zoom.closes or {}
  zoom.closes[#zoom.closes + 1] = { win, vim.o.lines }
  vim.t[tab].view_zoom = zoom
end
-- the window each split made while the zoom stands was split from, since the
-- keys after it can leave the cursor anywhere and a window between two
-- others reads the same entered from either, and whether it was made short
-- of the far edge, which tells a window moved there from one opened there;
-- returns true, as the close note does
local function note_zoom_split()
  local zoom = vim.t.view_zoom
  if type(zoom) ~= 'table' then
    return note_zoom_close(vim.api.nvim_get_current_win())
  end
  local new = vim.api.nvim_get_current_win()
  zoom.from = zoom.from or {}
  zoom.from[tostring(new)] = vim.fn.win_getid(vim.fn.winnr('#'))
  local top = vim.fn.winlayout()
  local kids = top[1] == 'leaf' and {} or top[2]
  local first, last = kids[1] or {}, kids[#kids] or {}
  if first[2] ~= new and last[2] ~= new then
    zoom.inner = zoom.inner or {}
    zoom.inner[tostring(new)] = true
  end
  vim.t.view_zoom = zoom
end
local function tiled()
  local wins = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    if not floating(win) then
      wins[#wins + 1] = {
        win,
        api.nvim_win_get_width(win),
        api.nvim_win_get_height(win),
      }
    end
  end
  return wins
end
-- nvim's <C-w>= lays the frames out past the top of the screen, every
-- window left with no rows, where the cursor's 'winheight' asks more than
-- the frames holding their height leave it; a spread that does so is
-- undone, as nvim's own split and close never give it
local function equalize(cmd)
  local undo = vim.fn.winrestcmd()
  vim.cmd(cmd)
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    local at = api.nvim_win_get_position(win)
    if not floating(win) and (at[1] < 0 or at[2] < 0) then
      vim.cmd(undo)
      return
    end
  end
end
local function extent()
  local top, left, bottom, right = math.huge, math.huge, 0, 0
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    if not floating(win) then
      local at = api.nvim_win_get_position(win)
      top, left = math.min(top, at[1]), math.min(left, at[2])
      bottom = math.max(bottom, at[1] + api.nvim_win_get_height(win))
      right = math.max(right, at[2] + api.nvim_win_get_width(win))
    end
  end
  -- under a global status line the window a close left last of its column
  -- keeps the separator row above the gone window, which no window shows
  if vim.o.laststatus == 3 then
    bottom = math.max(bottom, vim.o.lines - vim.o.cmdheight - 1)
  end
  return { right - left, bottom - top }
end
-- under a global status line nvim's close of the last window of a column
-- keeps the separator row above it, which no window shows and any height
-- set then gives to a window: the window at the foot of the column a window
-- of `heights` stands one row over its height in
local function kept_row(heights)
  if vim.o.laststatus ~= 3 then
    return nil
  end
  local foot = vim.o.lines - vim.o.cmdheight - 1
  local over = nil
  for _, size in ipairs(heights) do
    local win = size[1]
    if api.nvim_win_is_valid(win)
        and api.nvim_win_get_height(win) == size[3] + 1 then
      over = win
    end
  end
  if not over then
    return nil
  end
  local col = api.nvim_win_get_position(over)[2]
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    local at = api.nvim_win_get_position(win)
    if not floating(win) and at[1] + api.nvim_win_get_height(win) == foot
        and at[2] <= col and col < at[2] + api.nvim_win_get_width(win) then
      return win
    end
  end
  return nil
end
-- a split under the window `kept_row` found, closed again, leaves the row
-- a separator no window shows, as nvim's own close did; the close gives the
-- split's rows back to that window, so every other height stands
local function keep_row(low)
  local extra = api.nvim_open_win(api.nvim_win_get_buf(low), false,
    { split = 'below', win = low, noautocmd = true })
  vim.cmd(('noautocmd call nvim_win_close(%d, v:true)'):format(extra))
end
local function shape(node, swapped)
  if node[1] == 'leaf' then
    return { 'leaf', swapped[node[2]] or node[2] }
  end
  local kids = {}
  for i, kid in ipairs(node[2]) do
    kids[i] = shape(kid, swapped)
  end
  return { node[1], kids }
end
local function prune(node, gone)
  if node[1] == 'leaf' then
    return not gone[node[2]] and node or nil
  end
  local kids = {}
  for _, kid in ipairs(node[2]) do
    local left = prune(kid, gone)
    if left and left[1] == node[1] then
      vim.list_extend(kids, left[2])
    elseif left then
      kids[#kids + 1] = left
    end
  end
  if #kids < 2 then
    return kids[1]
  end
  return { node[1], kids }
end
local function fixed(node, axis)
  if node[1] == 'leaf' then
    -- a gone window was a surface's, and a surface holds both axes
    return not api.nvim_win_is_valid(node[2])
      or vim.wo[node[2]][axis == 2 and 'winfixwidth' or 'winfixheight']
  end
  local any, all = false, true
  for _, kid in ipairs(node[2]) do
    local held = fixed(kid, axis)
    any, all = any or held, all and held
  end
  return node[1] == (axis == 2 and 'row' or 'col') and all or any
end
local function bottom(node, out, held)
  if node[1] == 'leaf' then
    out[node[2]] = true
  elseif node[1] == 'col' then
    local kids = node[2]
    local last = #kids
    while held and last > 0 and fixed(kids[last], 3) do
      last = last - 1
    end
    -- one column with every window holding its height has nvim lay the
    -- whole screen out again with no window holding it
    if last == 0 then
      out.gave_up = true
      return out
    end
    bottom(kids[last], out, held)
  else
    for _, kid in ipairs(node[2]) do
      bottom(kid, out, held)
    end
  end
  return out
end
local function parent_of(node, win)
  if node[1] == 'leaf' then
    return nil
  end
  for i, kid in ipairs(node[2]) do
    if kid[1] == 'leaf' and kid[2] == win then
      return node, i
    end
    local parent, at = parent_of(kid, win)
    if parent then
      return parent, at
    end
  end
end
local function takers(node, axis, first, out)
  if node[1] == 'leaf' then
    out[#out + 1] = node[2]
  elseif node[1] == (axis == 2 and 'row' or 'col') then
    takers(node[2][first and 1 or #node[2]], axis, first, out)
  else
    for _, kid in ipairs(node[2]) do
      takers(kid, axis, first, out)
    end
  end
  return out
end
-- the frame nvim's close of `win` hands its cells to (win_altframe and
-- winframe_find_altwin), and whether it stood after `win`
local function taker(node, win)
  local parent, i = parent_of(node, win)
  if not parent then
    return nil
  end
  local kids = parent[2]
  local axis = parent[1] == 'row' and 2 or 3
  local target = kids[i == 1 and 2 or i - 1]
  if i > 1 and i < #kids then
    local other = kids[i - 1]
    target = kids[i + 1]
    if vim.o[axis == 2 and 'splitright' or 'splitbelow'] then
      target, other = other, target
    end
    if fixed(target, axis) and not fixed(other, axis) then
      target = other
    end
  end
  if target[1] == 'leaf' and fixed(target, axis) then
    local back, ahead = i - 1, i + 1
    while back >= 1 or ahead <= #kids do
      if back >= 1 then
        if not fixed(kids[back], axis) then
          target = kids[back]
          break
        end
        back = back - 1
      end
      if ahead <= #kids then
        if kids[ahead][1] == 'leaf' and not fixed(kids[ahead], axis) then
          target = kids[ahead]
          break
        end
        ahead = ahead + 1
      end
    end
  end
  return target, axis, target == kids[i + 1]
end
-- the windows of `gone` in the order they closed while the zoom stood,
-- since each close hands its cells to the layout the earlier ones left,
-- and the screen's rows at each close; a close the zoom never noted goes
-- last, by id, with no rows
local function close_order(saved, gone)
  local order, rows, rest = {}, {}, {}
  local closes = type(saved.closes) == 'table' and saved.closes or {}
  for _, close in ipairs(closes) do
    if gone[close[1]] then
      order[#order + 1] = close[1]
      rows[close[1]] = close[2]
    end
  end
  for win in pairs(gone) do
    if not vim.tbl_contains(order, win) then
      rest[#rest + 1] = win
    end
  end
  table.sort(rest)
  return vim.list_extend(order, rest), rows
end
-- the cells nvim's close of each window of `gone` with no zoom hands to
-- the windows it gives them to, the separator it leaves included
local function handed(saved, gone, opening)
  local before, more, node = {}, {}, saved.layout
  local freed = false
  for _, size in ipairs(saved.sizes) do
    before[size[1]] = size
  end
  -- rows the area gained since the zoom went to the windows along the foot
  -- of the layout the closes ahead of the resize left, the last of each
  -- column not holding its height, as nvim's resize gives them: a window
  -- still open keeps them and a later close hands them on
  local gain = type(saved.area) == 'table' and extent()[2] - saved.area[2] or 0
  local lines = type(saved.screen) == 'table' and saved.screen[2] or vim.o.lines
  local function grow(rows)
    rows = math.min(rows, gain)
    if rows <= 0 then
      return
    end
    gain = gain - rows
    local out = bottom(node, {}, true)
    if out.gave_up then
      out = bottom(node, {}, false)
    end
    out.gave_up = nil
    for win in pairs(out) do
      local size = before[win]
      if gone[win] and size then
        before[win] = { size[1], size[2], size[3] + rows }
      elseif not gone[win] then
        more[win] = more[win] or { 0, 0, 0 }
        more[win][3] = more[win][3] + rows
      end
    end
  end
  local order, rows = close_order(saved, gone)
  for _, win in ipairs(order) do
    grow((rows[win] or vim.o.lines) - lines)
    lines = rows[win] or vim.o.lines
    local from = before[win]
    local target, axis, first = taker(node, win)
    if from and target then
      local parent, i = parent_of(node, win)
      local beside = parent[2][i - 1]
      -- the last window of a row or column has no separator of its own,
      -- so where its cells go past the one beside it, that one's own
      -- separator is what the close frees there
      local apart = i == #parent[2] and beside ~= target
      local cells = from[axis] + ((more[win] or {})[axis] or 0)
      local kept = vim.o.laststatus == 0 or vim.o.laststatus == 3
      if not apart or axis == 3 and not kept then
        cells = cells + 1
      end
      local function hand(frame, at, count)
        for _, taken in ipairs(takers(frame, axis, at, {})) do
          more[taken] = more[taken] or { 0, 0, 0 }
          more[taken][axis] = more[taken][axis] + count
        end
      end
      hand(target, first, cells)
      -- a global status line keeps the row as a separator no window
      -- shows, which becomes the window's own where a window opens again
      -- in the gone one's place
      if apart and (axis == 2 or vim.o.laststatus == 0
          or (opening or {})[win] and vim.o.laststatus == 3) then
        hand(beside, false, 1)
        freed = true
      end
    end
    node = prune(node, { [win] = true })
  end
  grow(gain)
  return more, freed
end
-- the sizes nvim's closes of the gone windows with no zoom leave, `more`
-- the cells each hands on, and then the opens of the windows of `came`,
-- latest first, each taking its cells and separator from the frame its
-- close would hand them to
local function opened_sizes(before, more, came, own)
  local at, out = {}, {}
  for _, size in ipairs(tiled()) do
    local win, from = size[1], before[size[1]]
    if came[win] then
      -- a window opened while the zoom stands is squeezed with the rest,
      -- so the size it opens at is the one listed for it
      local given = own[win] or {}
      at[win] = { win, type(given[2]) == 'number' and given[2] or size[2],
        type(given[3]) == 'number' and given[3] or size[3] }
    elseif not from then
      return nil
    else
      local add = more[win] or { 0, 0, 0 }
      at[win] = { win, from[2] + add[2], from[3] + add[3] }
    end
    out[#out + 1] = at[win]
  end
  local node = vim.fn.winlayout()
  local order = vim.tbl_keys(came)
  table.sort(order)
  for i = #order, 1, -1 do
    local win = order[i]
    local target, axis, first = taker(node, win)
    if target then
      -- an open past what the frame beside it can give takes the rest
      -- from the frames further on, as nvim's resize of it does
      local parent, i = parent_of(node, win)
      local kids, j = parent[2], i
      for k, kid in ipairs(kids) do
        j = rawequal(kid, target) and k or j
      end
      local step = j > i and 1 or -1
      local floor = axis == 2 and vim.o.winminwidth or vim.o.winminheight
      local need = at[win][axis] + 1
      while need > 0 and kids[j] do
        local list = {}
        for _, taken in ipairs(takers(kids[j], axis, first, {})) do
          if not came[taken] then
            list[#list + 1] = taken
          end
        end
        local room = need
        if kids[j + step] then
          for _, taken in ipairs(list) do
            room = math.max(0, math.min(room, at[taken][axis] - floor))
          end
        end
        for _, taken in ipairs(list) do
          at[taken][axis] = at[taken][axis] - room
        end
        need, j = need - room, j + step
      end
    end
    node = prune(node, { [win] = true })
  end
  for _, size in ipairs(out) do
    for axis = 2, 3 do
      if size[axis] < math.min(axis == 2 and vim.o.winminwidth
          or vim.o.winminheight, 1) then
        return nil
      end
    end
  end
  return out
end
-- under 'equalalways' the open of the latest window come evens its axis
-- over the tabpage from the new window, which holds neither size yet, under
-- the 'winwidth' and 'winheight' the open lowers; the window then takes its
-- size from the frame beside it
local function opened_evened(out, came)
  local order = vim.tbl_keys(came)
  table.sort(order)
  local last = order[#order]
  local _, axis = taker(vim.fn.winlayout(), last)
  if not axis then
    return nil
  end
  -- the other axis is left to the rows and columns the press sets after,
  -- which reach the screen as it is now
  local set_size = axis == 2 and api.nvim_win_set_width
    or api.nvim_win_set_height
  local at = nil
  for _ = 1, 2 do
    for _, size in ipairs(out) do
      if api.nvim_win_is_valid(size[1]) then
        set_size(size[1], size[axis])
      end
      at = size[1] == last and size or at
    end
  end
  local held = { winwidth = vim.o.winwidth, winheight = vim.o.winheight,
    winfixwidth = vim.wo[last].winfixwidth,
    winfixheight = vim.wo[last].winfixheight }
  local function set(values)
    for _, name in ipairs({ 'winwidth', 'winheight' }) do
      vim.cmd('noautocmd let &' .. name .. ' = ' .. values[name])
    end
    api.nvim_win_call(last, function()
      for _, name in ipairs({ 'winfixwidth', 'winfixheight' }) do
        vim.cmd('noautocmd setlocal ' .. (values[name] and '' or 'no') .. name)
      end
    end)
  end
  set({ winwidth = math.max(vim.o.winminwidth, 1),
    winheight = math.max(vim.o.winminheight, 1) })
  local ok, err = pcall(api.nvim_win_call, last, function()
    equalize((axis == 2 and 'horizontal' or 'vertical') .. ' wincmd =')
  end)
  set(held)
  if not ok then
    error(err, 0)
  end
  set_size(last, at[axis])
  local evened = tiled()
  for _, size in ipairs(evened) do
    for _, want in ipairs(out) do
      if want[1] == size[1] then
        size[5 - axis] = want[5 - axis]
      end
    end
  end
  return evened
end
-- evens the columns (`columns`) or the rows of the windows in `inside`
-- alone: every other window not holding that axis holds it for the
-- `wincmd =`
local function even_within(inside, columns)
  local option = columns and 'winfixwidth' or 'winfixheight'
  local pinned = {}
  for _, size in ipairs(tiled()) do
    if not inside[size[1]] and not vim.wo[size[1]][option] then
      pinned[#pinned + 1] = size[1]
      vim.wo[size[1]][option] = true
    end
  end
  local ok, err = pcall(equalize, (columns and 'horizontal' or 'vertical')
    .. ' wincmd =')
  for _, win in ipairs(pinned) do
    vim.wo[win][option] = false
  end
  return ok, err
end
local function closed_sizes(saved, gone, came, own, lost)
  local zoomed, before = {}, {}
  for _, size in ipairs(saved.zoomed) do
    zoomed[size[1]] = size
  end
  for _, size in ipairs(saved.sizes) do
    before[size[1]] = size
  end
  -- the zoomed sizes hold the cells a window come took, from whichever
  -- window its open took them
  if next(came) then
    local out = opened_sizes(before, handed(saved, gone), came, own)
    if out and vim.o.equalalways then
      return opened_evened(out, came)
    end
    return out
  end
  -- each close hands the window that takes its cells the gone window's
  -- zoomed size, where the same close with no zoom hands its size from
  -- before; the separator it leaves is the same either way
  local more, hands = {}, {}
  local node = saved.layout
  local order = close_order(saved, gone)
  for _, win in ipairs(order) do
    local was, from = zoomed[win], before[win]
    local target, axis, first = taker(node, win)
    if not was or not from or not target then
      return nil
    end
    hands[axis] = true
    local cells = from[axis] - was[axis] + ((more[win] or {})[axis] or 0)
    for _, taken in ipairs(takers(target, axis, first, {})) do
      more[taken] = more[taken] or { 0, 0, 0 }
      more[taken][axis] = more[taken][axis] + cells
    end
    node = prune(node, { [win] = true })
  end
  local out, evened = {}, nil
  for _, size in ipairs(tiled()) do
    local win = size[1]
    local was, from = zoomed[win], before[win]
    if not was or not from then
      return nil
    end
    local target = { win, 0, 0 }
    for axis = 2, 3 do
      -- a close hands cells out and takes none, so a window that shrank
      -- was evened out after the close, which 'equalalways' does on the
      -- axis the close hands, unless the rows the screen lost since took
      -- them
      if size[axis] < was[axis]
          and not (axis == 3 and was[axis] - size[axis] <= lost) then
        if not vim.o.equalalways or evened and evened ~= axis then
          return nil
        end
        evened = axis
      end
      target[axis] = from[axis] + size[axis] - was[axis]
        + (more[win] or { 0, 0, 0 })[axis]
      if axis ~= evened and target[axis] < math.min(axis == 2
          and vim.o.winminwidth or vim.o.winminheight, 1) then
        return nil
      end
    end
    out[#out + 1] = target
  end
  if evened then
    if not hands[evened] or vim.tbl_count(hands) > 1 then
      return nil
    end
    local other = 5 - evened
    for _ = 1, 2 do
      for _, size in ipairs(out) do
        if other == 3 then
          api.nvim_win_set_height(size[1], size[3])
        else
          api.nvim_win_set_width(size[1], size[2])
        end
      end
    end
    -- nvim evens after a close only the frame the gone window stood in
    -- where the cursor's window stands in it, and the tabpage otherwise
    local layout, current = vim.fn.winlayout(), api.nvim_get_current_win()
    local mine = parent_of(layout, current)
    local scope = layout
    for _, win in ipairs(order) do
      local rest = prune(parent_of(saved.layout, win) or {}, gone)
      scope = rest and mine and vim.deep_equal(rest, mine) and mine or layout
    end
    local inside = {}
    for _, leaf in ipairs(vim.fn.flatten({ scope })) do
      inside[leaf] = true
    end
    local ok, err = even_within(inside, evened == 2)
    if not ok then
      error(err, 0)
    end
    return tiled()
  end
  return out
end
-- the windows of `gone`, `count` fewer, whose close leaves the layout as
-- it stands, the windows that came standing for the rest; or every one of
-- them, where the windows that came opened elsewhere in the layout their
-- closes left and 'equalalways' evens nothing after the opens
local function unreplaced(from, layout, gone, count, swapped)
  local list = vim.tbl_keys(gone)
  table.sort(list)
  local want = #list - count
  local function pick(first, picked, n)
    if n == want then
      return vim.deep_equal(shape(prune(from, picked), swapped),
        shape(layout, swapped)) and picked or nil
    end
    for i = first, #list do
      picked[list[i]] = true
      if pick(i + 1, picked, n + 1) then
        return picked
      end
      picked[list[i]] = nil
    end
  end
  local picked = pick(1, {}, 0)
  if picked or count == 0 then
    return picked
  end
  local came = {}
  for win in pairs(swapped) do
    if not gone[win] then
      came[win] = true
    end
  end
  if not vim.o.equalalways
    and vim.deep_equal(prune(from, gone), prune(layout, came)) then
    return vim.tbl_extend('force', {}, gone)
  end
  return nil
end
local function even_out(reopened)
  local held = {}
  for _, size in ipairs(sizes) do
    if api.nvim_win_is_valid(size[1]) then
      held[#held + 1] = size
    end
  end
  local function pin(on)
    local set = on and 'noautocmd setlocal winfixwidth winfixheight'
      or 'noautocmd setlocal nowinfixwidth nowinfixheight'
    for _, size in ipairs(held) do
      api.nvim_win_call(size[1], function()
        vim.cmd(set)
      end)
    end
  end
  pin(false)
  local kept = {}
  local ok, err = pcall(function()
    equalize('wincmd =')
    kept = tiled()
    for _, size in ipairs(held) do
      if type(size[2]) == 'number' then
        api.nvim_win_set_width(size[1], size[2])
      end
      if type(size[3]) == 'number' then
        api.nvim_win_set_height(size[1], size[3])
      end
    end
  end)
  pin(true)
  if not ok then
    error(err, 0)
  end
  -- nvim spares only a single window holding its width the cells a set
  -- beside it hands over, so a column of them standing beside a window
  -- that can take the cells is set back to its size
  local listed, back = {}, {}
  for _, size in ipairs(held) do
    listed[size[1]] = true
  end
  local function every(node, test)
    if node[1] == 'leaf' then
      return test(node[2])
    end
    for _, child in ipairs(node[2]) do
      if not every(child, test) then
        return false
      end
    end
    return true
  end
  local function walk(node)
    if node[1] == 'leaf' then
      return
    end
    local axis = node[1] == 'row' and 2 or 3
    local fixed = axis == 2 and 'winfixwidth' or 'winfixheight'
    local function pinned(win)
      return vim.wo[win][fixed] and not listed[win]
    end
    local function unlisted(win)
      return not listed[win]
    end
    local free = false
    for _, child in ipairs(node[2]) do
      free = free or every(child, unlisted) and not every(child, pinned)
    end
    for _, child in ipairs(node[2]) do
      if free and child[1] ~= 'leaf' and every(child, pinned) then
        for _, leaf in ipairs(vim.fn.flatten({ child })) do
          if type(leaf) == 'number' then
            back[leaf] = back[leaf] or {}
            back[leaf][axis] = true
          end
        end
      end
      walk(child)
    end
  end
  if not reopened then
    walk(vim.fn.winlayout())
  end
  local want = {}
  for _, size in ipairs(held) do
    want[size[1]] = type(size[2]) == 'number' and size[2] or nil
  end
  for _ = 1, 2 do
    for _, size in ipairs(kept) do
      local win = back[size[1]]
      if win and api.nvim_win_is_valid(size[1]) then
        if win[2] then
          want[size[1]] = size[2]
          api.nvim_win_set_width(size[1], size[2])
        end
        if win[3] then
          api.nvim_win_set_height(size[1], size[3])
        end
      end
    end
  end
  put_rows(vim.fn.winlayout(), want)
  equalize('wincmd =')
end
-- the one window a split opened while the zoom stood floats while the
-- layout from before the zoom is put back; nvim's own split of the window
-- the split was made from is then
-- made and closed again to read the sizes it gives, and the new window is
-- moved back into a split there and set to them. A split nvim refuses
-- there is no split of the layout before the zoom, so the window is moved
-- back under 'equalalways', which finds it the room, and the layout is
-- left to the press
local function resplit(win, back, noted)
  local frame, at = parent_of(vim.fn.winlayout(), win)
  if not frame then
    return false
  end
  local before, behind = frame[2][at - 1], frame[2][at + 1]
  local function side_of(leaf)
    if before and before[1] == 'leaf' and before[2] == leaf then
      return true
    elseif behind and behind[1] == 'leaf' and behind[2] == leaf then
      return false
    end
  end
  -- the window noted at the split, else, where an exchange or a move left
  -- the new window elsewhere, the window the keys went back to or came from
  local entered = api.nvim_get_current_win()
  local alt = vim.fn.win_getid(vim.fn.winnr('#'))
  local from = (noted or {})[tostring(win)]
  local after = side_of(from)
  if after == nil then
    from = entered == win and alt or alt == win and entered or nil
    after = side_of(from)
  end
  if after == nil then
    return false
  end
  local across = frame[1] == 'row'
  -- setting the window's winbar again once it is back in a split sets
  -- 'scroll' as the split's own did
  local bar = vim.wo[win].winbar
  local own =
    api.nvim_get_option_value('winbar', { scope = 'local', win = win })
  -- the top line nvim's own scroll gives the current window when the cursor
  -- is taken to where it stands now from the view `first` shows
  local function jumped(first)
    local view = vim.fn.winsaveview()
    vim.fn.winrestview({ topline = first[1], lnum = first[2], col = 0 })
    api.nvim_win_set_cursor(0, { view.lnum, view.col })
    local line = vim.fn.line('w0')
    vim.fn.winrestview(view)
    return line
  end
  local function settle(line)
    vim.fn.winrestview({ topline = line })
  end
  -- the split's own top line is read from the window it was made from,
  -- which an exchange can have moved away from the new window, and the keys
  -- after it scrolled from that view, or from the top of another buffer
  local shown = api.nvim_win_get_buf(win)
  local source = (noted or {})[tostring(win)]
  if not (source and api.nvim_win_is_valid(source) and not floating(source)
    and api.nvim_win_get_tabpage(source) == api.nvim_get_current_tabpage()) then
    source = from
  end
  local same = shown == api.nvim_win_get_buf(source)
  local start = same and api.nvim_win_call(source, function()
    return { vim.fn.line('w0'), vim.fn.line('.') }
  end) or { 1, 1 }
  -- a float of one row scrolls the window to its cursor line, so the view
  -- the keys left is read before the move
  local top, row, high, at, leap = unpack(api.nvim_win_call(win, function()
    return { vim.fn.line('w0'), vim.fn.winline() - 1,
      api.nvim_win_get_height(0), vim.fn.line('.'), jumped(start) }
  end))
  local zoomed = top
  local still, first = false, { 1, 1 }
  -- reads the split just made: a window the keys left where the split put
  -- its cursor keeps the split's top line, and one they moved scrolls from
  -- the split's view at this height
  local function read_split()
    top = vim.fn.line('w0')
    still = api.nvim_get_current_buf() == shown
      and (vim.fn.line('.') == at or same and vim.o.splitkeep ~= 'cursor')
    if same then
      first = { top, vim.fn.line('.') }
    end
  end
  api.nvim_win_set_config(win, { relative = 'editor', row = 0, col = 0,
    width = 1, height = 1 })
  -- nvim's zoom under a winbar can leave the frames a row taller than the
  -- screen, which no set reaches and an even-out lays out again
  for pass = 1, 3 do
    if pass == 2 and not vim.deep_equal(tiled(), back) then
      equalize('wincmd =')
    end
    for _, size in ipairs(back) do
      if api.nvim_win_is_valid(size[1]) then
        api.nvim_win_set_height(size[1], size[3])
        api.nvim_win_set_width(size[1], size[2])
      end
    end
  end
  vim.cmd('noautocmd call win_gotoid(' .. from .. ')')
  local put = tiled()
  local side = (across and 'vertical ' or '')
    .. (after and 'belowright' or 'aboveleft')
  local made = pcall(vim.cmd, 'noautocmd ' .. side .. ' split')
  local want = {}
  if made then
    local probe = api.nvim_get_current_win()
    read_split()
    want = tiled()
    for _, size in ipairs(want) do
      if size[1] == probe then
        size[1] = win
      end
    end
    vim.cmd('noautocmd close')
    vim.cmd('noautocmd call win_gotoid(' .. from .. ')')
    for _ = 1, 2 do
      for _, size in ipairs(put) do
        api.nvim_win_set_height(size[1], size[3])
        api.nvim_win_set_width(size[1], size[2])
      end
    end
    if source ~= from then
      vim.cmd('noautocmd call win_gotoid(' .. source .. ')')
      if pcall(vim.cmd, 'noautocmd ' .. side .. ' split') then
        read_split()
        vim.cmd('noautocmd close')
        for _ = 1, 2 do
          for _, size in ipairs(put) do
            api.nvim_win_set_height(size[1], size[3])
            api.nvim_win_set_width(size[1], size[2])
          end
        end
      end
      vim.cmd('noautocmd call win_gotoid(' .. from .. ')')
    end
  end
  local how = { win = from, split = across
    and (after and 'right' or 'left') or (after and 'below' or 'above') }
  if not pcall(api.nvim_win_set_config, win, how) then
    local equal = vim.o.equalalways
    vim.cmd('noautocmd set equalalways')
    local moved = pcall(api.nvim_win_set_config, win, how)
    vim.cmd('noautocmd let &equalalways = ' .. (equal and 1 or 0))
    -- no room on either path is a split nvim alone refuses to make, so the
    -- window is closed, unless its close would hide changed text or a
    -- running job or unload its buffer: such a window is kept, at whichever
    -- edge of the tabpage has room, and the press lays the rest out; under
    -- 'nohidden' the close unloads a buffer that hides nothing, and the text
    -- of one no file holds goes with it
    local buf = api.nvim_win_get_buf(win)
    local hidden = vim.bo[buf].bufhidden
    local kind = vim.bo[buf].buftype
    if not moved and #vim.fn.win_findbuf(buf) == 1
      and (vim.bo[buf].modified or kind == 'terminal'
        or hidden == 'wipe' or hidden == 'delete' or hidden == 'unload'
        or hidden == '' and not vim.o.hidden
          and (kind == 'nofile' or kind == 'prompt')) then
      vim.cmd('noautocmd set equalalways')
      for _, edge in ipairs({ 'right', 'below', 'left', 'above' }) do
        moved = moved
          or pcall(api.nvim_win_set_config, win, { win = -1, split = edge })
      end
      vim.cmd('noautocmd let &equalalways = ' .. (equal and 1 or 0))
    end
    if not moved then
      api.nvim_win_close(win, true)
      for _ = 1, 2 do
        for _, size in ipairs(back) do
          if api.nvim_win_is_valid(size[1]) then
            api.nvim_win_set_height(size[1], size[3])
            api.nvim_win_set_width(size[1], size[2])
          end
        end
      end
      return true
    end
  end
  if bar ~= '' then
    pcall(vim.cmd, 'noautocmd call setwinvar(' .. win .. [[, '&winbar', ]]
      .. vim.fn.string(bar) .. ')')
  end
  -- the set reaches 'scroll' through the effective bar, and a window that
  -- had none of its own keeps following the global one
  if bar ~= '' and own == '' then
    pcall(vim.cmd, 'noautocmd call setwinvar(' .. win .. [[, '&winbar', '')]])
  end
  vim.cmd('noautocmd call win_gotoid(' .. win .. ')')
  -- the window the keys left the cursor in is entered from the alternate
  -- they left, so <C-w>p goes where it went with no zoom. A close of the
  -- current window leaves that window its own alternate, and so does a
  -- float closed while current
  if alt == entered then
    vim.cmd('noautocmd call win_gotoid(' .. entered .. ')')
    -- the close of a float steps past a preview or quickfix window, so the
    -- window is neither while the float closes
    local preview, kind = vim.wo.previewwindow, vim.bo.buftype
    vim.cmd('noautocmd setlocal nopreviewwindow')
    if kind == 'quickfix' then
      vim.cmd('noautocmd setlocal buftype=')
    end
    local gone = api.nvim_open_win(api.nvim_get_current_buf(), true, {
      relative = 'editor', row = 0, col = 0, width = 1, height = 1,
      focusable = false, noautocmd = true })
    vim.cmd('noautocmd call nvim_win_close(' .. gone .. ', v:true)')
    if preview then
      vim.cmd('noautocmd setlocal previewwindow')
    end
    if kind == 'quickfix' then
      vim.cmd('noautocmd setlocal buftype=quickfix')
    end
  else
    vim.cmd('noautocmd call win_gotoid(' .. alt .. ')')
    vim.cmd('noautocmd call win_gotoid(' .. entered .. ')')
  end
  -- entering the new window sets 'winheight' and 'winwidth' as the split's
  -- own entry did, which can squeeze a window below the size a set reaches,
  -- so the sizes read are set only where the move gave others
  if made and not vim.deep_equal(tiled(), want) then
    for _ = 1, 2 do
      for _, size in ipairs(want) do
        api.nvim_win_set_height(size[1], size[3])
        api.nvim_win_set_width(size[1], size[2])
      end
    end
  end
  -- a view the jump explains is scrolled to again at this height; one the
  -- keys scrolled by hand keeps the cursor at the same share of the window,
  -- as nvim's own change of height does
  api.nvim_win_call(win, function()
    if not made or still then
      settle(top)
    elseif zoomed == leap then
      settle(jumped(first))
    else
      local aim = math.floor(row * api.nvim_win_get_height(0) / high)
      local line = at
      settle(line)
      while line > 1 and vim.fn.winline() - 1 < aim do
        line = line - 1
        settle(line)
      end
      if vim.fn.winline() - 1 > aim and line < at then
        settle(line + 1)
      end
    end
  end)
  return made
end
local function replayed(saved, came, gone, back, own)
  local fresh = {}
  for _, win in ipairs(came) do
    fresh[win] = true
  end
  local layout = vim.fn.winlayout()
  if not vim.deep_equal(prune(layout, fresh), prune(saved.layout, gone)) then
    return false
  end
  -- each window opened takes its cells from the frame its close would hand
  -- them to, which keeps its size on the other axis alone, and each window
  -- gone hands its cells on as nvim's close does
  local split, kind, current = {}, nil, api.nvim_get_current_win()
  local whole, edge = false, false
  for _, win in ipairs(came) do
    local target, axis, first = taker(layout, win)
    if not target then
      return false
    end
    kind = axis == 2 and 'row' or 'col'
    local parent, at = parent_of(layout, win)
    -- a window moved to the far edge takes its cells from the whole
    -- tabpage, which nvim evens on that axis from the moved window whatever
    -- 'equalalways' says
    if (saved.inner or {})[tostring(win)]
      and parent == layout and (at == 1 or at == #layout[2])
      and target[1] == 'leaf' then
      edge = win
      for _, leaf in ipairs(vim.fn.flatten({ layout })) do
        if type(leaf) == 'number' and not fixed({ 'leaf', leaf }, axis) then
          split[leaf] = axis
        end
      end
    else
      for _, taken in ipairs(takers(target, axis, first, {})) do
        split[taken] = axis
      end
    end
  end
  for win in pairs(gone) do
    local frame = parent_of(saved.layout, win)
    if not frame then
      return false
    end
    kind = frame[1]
    local rest = prune(frame, gone)
    local mine = parent_of(layout, current)
    whole = not (rest and mine and vim.deep_equal(rest, mine))
  end
  local more = handed(saved, gone)
  local cmdheight = vim.o.cmdheight
  for _ = 1, 2 do
    for _, size in ipairs(back) do
      local win = size[1]
      if api.nvim_win_is_valid(win) and not fresh[win] then
        local mine, add = own[win] or {}, more[win] or { 0, 0, 0 }
        if split[win] ~= 3 then
          api.nvim_win_set_height(win, (type(mine[3]) == 'number' and mine[3]
            or size[3]) + add[3])
        end
        if split[win] ~= 2 then
          api.nvim_win_set_width(win, (type(mine[2]) == 'number' and mine[2]
            or size[2]) + add[2])
        end
      end
    end
  end
  local want = {}
  for _, size in ipairs(back) do
    local win = size[1]
    if api.nvim_win_is_valid(win) and not fresh[win] and split[win] ~= 2
      and vim.wo[win].winfixwidth then
      local mine = own[win] or {}
      want[win] = (type(mine[2]) == 'number' and mine[2] or size[2])
        + (more[win] or { 0, 0, 0 })[2]
    end
  end
  put_rows(vim.fn.winlayout(), want)
  -- nvim evens a split or a close out on its axis alone, and where the top
  -- frame runs across that axis and the cursor's frame is the one that
  -- changed, only within the part holding the cursor
  local across = kind == 'col'
  local inside = {}
  local scope = layout
  if not whole and layout[1] == (across and 'row' or 'col') then
    for _, kid in ipairs(layout[2]) do
      if vim.tbl_contains(vim.fn.flatten({ kid }), current) then
        scope = kid
      end
    end
  end
  for _, leaf in ipairs(vim.fn.flatten({ scope })) do
    if type(leaf) == 'number' then
      inside[leaf] = true
    end
  end
  -- under 'noequalalways' a split shares the cells of the window it split
  -- and moves no other, and a close evens nothing
  if not vim.o.equalalways and not edge then
    inside = vim.tbl_extend('force', {}, fresh)
    for win in pairs(fresh[current] and split or {}) do
      inside[win] = true
    end
  end
  local ok, err = true, nil
  if next(inside) and edge then
    ok, err = unpack(api.nvim_win_call(edge, function()
      return { even_within(inside, not across) }
    end))
  elseif next(inside) then
    ok, err = even_within(inside, not across)
  end
  -- the close of the window the cursor was in enters another, which
  -- heightens it to 'winheight' and widens it to 'winwidth'
  if ok and next(gone) then
    if not vim.wo[current].winfixheight
      and api.nvim_win_get_height(current) < vim.o.winheight then
      ok, err = pcall(api.nvim_win_set_height, current, vim.o.winheight)
    end
    if ok and not vim.wo[current].winfixwidth
      and api.nvim_win_get_width(current) < vim.o.winwidth then
      ok, err = pcall(api.nvim_win_set_width, current, vim.o.winwidth)
    end
  end
  if vim.o.cmdheight ~= cmdheight then
    vim.o.cmdheight = cmdheight
  end
  if not ok then
    error(err, 0)
  end
  return true
end
local function press()
  local reopened = false
  local saved = vim.t.view_zoom
  vim.t.view_zoom = nil
  if not restore then
    local before = tiled()
    vim.cmd('wincmd _')
    vim.cmd('wincmd |')
    if not vim.deep_equal(before, tiled()) then
      local screen = { vim.o.columns, vim.o.lines }
      vim.t.view_zoom = {
        win = api.nvim_get_current_win(),
        layout = vim.fn.winlayout(),
        sizes = before,
        zoomed = tiled(),
        surfaces = vim.tbl_map(function(size)
          return size[1]
        end, sizes),
        screen = screen,
        tabs = #api.nvim_list_tabpages(),
        laststatus = vim.o.laststatus,
        filled = tiled_area(),
        area = extent(),
      }
      local group =
        api.nvim_create_augroup('view_zoom_closes', { clear = true })
      api.nvim_create_autocmd('WinClosed', {
        group = group,
        callback = function(args)
          return note_zoom_close(tonumber(args.match))
        end,
      })
      api.nvim_create_autocmd('WinNew', {
        group = group,
        callback = note_zoom_split,
      })
      return
    end
  elseif type(saved) == 'table' then
    local back = saved.sizes
    local screen = { vim.o.columns, vim.o.lines }
    local own = {}
    for _, size in ipairs(sizes) do
      own[size[1]] = size
    end
    if not vim.deep_equal(saved.screen, screen) then
      local function scaled(size, axis)
        local given = (own[size[1]] or {})[axis]
        if type(given) == 'number' then
          return given
        end
        local cells = size[axis] * screen[axis - 1] / saved.screen[axis - 1]
        local one = math.min(axis == 2 and vim.o.winminwidth
          or vim.o.winminheight, 1)
        return math.max(one, math.floor(cells + 0.5))
      end
      back = {}
      for i, size in ipairs(saved.sizes) do
        back[i] = { size[1], scaled(size, 2), scaled(size, 3) }
      end
    end
    local swapped, kept, gone, came = {}, {}, {}, {}
    for _, size in ipairs(saved.sizes) do
      kept[size[1]] = true
      if not api.nvim_win_is_valid(size[1]) then
        swapped[size[1]] = 0
        gone[size[1]] = true
      end
    end
    local arrived = {}
    for _, size in ipairs(tiled()) do
      if not kept[size[1]] then
        came[#came + 1] = size[1]
        arrived[size[1]] = true
      end
    end
    local layout = vim.fn.winlayout()
    local closed = nil
    if #came <= vim.tbl_count(gone) then
      for _, win in ipairs(came) do
        swapped[win] = 0
      end
      closed = unreplaced(saved.layout, layout, gone, #came, swapped)
    end
    local standing = not ended and not saved.ended
    local exact = standing and closed ~= nil and next(closed) == nil
    -- a surface opened where another closed stands for it only at the
    -- size the closed one had
    local was = {}
    for _, size in ipairs(saved.sizes) do
      was[size[1]] = size
    end
    local held = exact
    for _, win in ipairs(exact and came or {}) do
      for axis = 2, 3 do
        local given = (own[win] or {})[axis]
        local kept = type(given) ~= 'number'
        for other in pairs(gone) do
          kept = kept or (was[other] or {})[axis] == given
        end
        exact = exact and kept
      end
    end
    local same = vim.deep_equal(saved.screen, screen)
    local tabline = saved.screen[1] == screen[1]
      and type(saved.tabs) == 'number'
      and (saved.tabs == 1) ~= (#api.nvim_list_tabpages() == 1)
    local surface = {}
    for _, win in ipairs(saved.surfaces or {}) do
      surface[win] = true
    end
    local closed_only = next(gone) ~= nil
    for win in pairs(gone) do
      closed_only = closed_only and surface[win] == true
    end
    local area = extent()
    local rows_only = not same and saved.screen[1] == screen[1]
      and type(saved.area) == 'table' and saved.area[1] == area[1]
      and saved.area[2] - area[2] == saved.screen[2] - screen[2]
    local reshaped = false
    if not exact and standing and (same or rows_only) and closed_only
      and closed and type(saved.zoomed) == 'table'
      and (rows_only or vim.deep_equal(saved.area, area)) then
      local lost = rows_only and math.max(0, saved.area[2] - area[2]) or 0
      local sizes_closed = closed_sizes(saved, gone, arrived, own, lost)
      if sizes_closed then
        back, exact, reshaped = sizes_closed, true, rows_only
      end
    end
    -- under 'equalalways' nvim evens the layout after the open, which the
    -- sizes before the zoom stand for where the close and open cannot be
    -- laid out from them
    if held and not exact and vim.o.equalalways then
      exact = true
    end
    -- a window come where a gone one stood last of its row or column, the
    -- gone one's cells handed past the window beside it, leaves that one
    -- the separator the close freed, as nvim's close and open do
    if exact and same and #came > 0 then
      -- only a gone window a come one stands for gives up its kept row;
      -- the rest stay closed and keep it hidden
      local stood = {}
      for win in pairs(gone) do
        stood[win] = not (closed or {})[win] or nil
      end
      local more, freed = handed(saved, gone, stood)
      local opened = freed and opened_sizes(was, more, arrived, own)
      if opened then
        back = opened
      end
    end
    local free, rows = {}, {}
    if exact and (same or tabline or reshaped) and type(saved.area) == 'table'
      and saved.area[2] ~= extent()[2] then
      free = bottom(layout, {}, saved.laststatus == vim.o.laststatus)
      if free.gave_up then
        free = bottom(layout, {}, false)
      end
      free.gave_up = nil
      for _, size in ipairs(reshaped and back or saved.sizes) do
        if type((own[size[1]] or {})[3]) ~= 'number' then
          rows[size[1]] = size[3]
        end
      end
    end
    -- a 'laststatus' change that moves no row in or out of the layout
    -- still moves rows inside it, which nvim moved with the zoom standing
    -- in every window the zoom left at its height
    if exact and same and next(rows) == nil and type(saved.zoomed) == 'table'
      and saved.laststatus ~= vim.o.laststatus then
      local zoomed = {}
      for _, size in ipairs(saved.zoomed) do
        zoomed[size[1]] = size[3]
      end
      for _, size in ipairs(saved.sizes) do
        if zoomed[size[1]] == size[3] and api.nvim_win_is_valid(size[1]) then
          rows[size[1]] = api.nvim_win_get_height(size[1])
        end
      end
    end
    local cmdheight = vim.o.cmdheight
    -- a window holding its size takes the cells of a close beside it as
    -- nvim's close with no zoom hands them over
    local more = exact and {} or handed(saved, gone)
    local function given(win, axis)
      return (more[win] or { 0, 0, 0 })[axis]
    end
    for _ = 1, 2 do
      for _, size in ipairs(back) do
        local win = size[1]
        if api.nvim_win_is_valid(win) and (exact or not own[win]) then
          if exact and not free[win]
            or not exact and vim.wo[win].winfixheight then
            api.nvim_win_set_height(win, (rows[win] or size[3])
              + given(win, 3))
          end
          if exact or vim.wo[win].winfixwidth then
            api.nvim_win_set_width(win, size[2] + given(win, 2))
          end
        end
      end
    end
    if not exact then
      local want = {}
      for _, size in ipairs(back) do
        local win = size[1]
        if api.nvim_win_is_valid(win) and not own[win]
          and vim.wo[win].winfixwidth then
          want[win] = size[2] + given(win, 2)
        end
      end
      put_rows(vim.fn.winlayout(), want)
    end
    -- a surface's open enters the window it was opened from again, which
    -- widens that window to 'winwidth' and heightens it to 'winheight';
    -- an open that keeps the cursor in its own window does either only
    -- where no other window is already that large on that axis
    local wide = api.nvim_get_current_win()
    local tall = wide
    local opened = type(saved.opened) == 'table' and saved.opened or {}
    if type(opened.from) == 'number' and api.nvim_win_is_valid(opened.from) then
      wide, tall = opened.from, opened.from
      for _, size in ipairs(opened.entered and tiled() or {}) do
        if size[1] ~= opened.win then
          wide = size[2] < vim.o.winwidth and wide or nil
          tall = size[3] < vim.o.winheight and tall or nil
        end
      end
    end
    if exact and #came > 0 then
      if wide and not vim.wo[wide].winfixwidth
        and api.nvim_win_get_width(wide) < vim.o.winwidth then
        api.nvim_win_set_width(wide, vim.o.winwidth)
      end
      if tall and not vim.wo[tall].winfixheight
        and api.nvim_win_get_height(tall) < vim.o.winheight then
        api.nvim_win_set_height(tall, vim.o.winheight)
      end
    end
    -- nvim's own <C-w>= writes each frame the size it keeps for it where
    -- a later resize runs short, so the layout put back is evened once and
    -- put back again
    if exact then
      local put = tiled()
      equalize('wincmd =')
      for _ = 1, 2 do
        for _, size in ipairs(put) do
          api.nvim_win_set_height(size[1], size[3])
          api.nvim_win_set_width(size[1], size[2])
        end
      end
      -- the rows a 'laststatus' change moved are among the heights put back
      local heights = {}
      for _, size in ipairs(back) do
        heights[#heights + 1] = { size[1], size[2], rows[size[1]] or size[3] }
      end
      local low = kept_row(heights)
      if low then
        keep_row(low)
      end
    end
    if vim.o.cmdheight ~= cmdheight then
      vim.o.cmdheight = cmdheight
    end
    if exact then
      return
    end
    -- a surface opened again in a window of its own lays the rest out as
    -- nvim's own open does, which hands a held column the cells
    for _, win in ipairs(came) do
      reopened = reopened or own[win] ~= nil
    end
    if not reopened and same and #came == 1 and next(gone) == nil
      and resplit(came[1], back, saved.from) then
      return
    end
    -- a close of another window leaves the zoom to the press, which evens
    -- the layout as nvim's <C-w>= after that close does
    if not reopened and same and (#came > 0) ~= (next(gone) ~= nil)
      and (#came > 0 or gone[saved.win])
      and replayed(saved, came, gone, back, own) then
      return
    end
    -- a surface's own open at an edge evens the windows on its own axis
    -- alone, so every other window keeps its size on the other axis
    local kept_axis = nil
    for _, win in ipairs(reopened and same and came or {}) do
      local mine = own[win] or {}
      local axis = type(mine[2]) ~= 'number' and 2
        or type(mine[3]) ~= 'number' and 3
      kept_axis = (kept_axis == nil or kept_axis == axis) and axis or false
    end
    if kept_axis then
      even_out(true)
      for _ = 1, 2 do
        for _, size in ipairs(back) do
          if api.nvim_win_is_valid(size[1]) and not arrived[size[1]] then
            if kept_axis == 2 then
              api.nvim_win_set_width(size[1], size[2])
            else
              api.nvim_win_set_height(size[1], size[3])
            end
          end
        end
      end
      if vim.o.cmdheight ~= cmdheight then
        vim.o.cmdheight = cmdheight
      end
      return
    end
  end
  even_out(reopened)
end
local ok, err = pcall(press)
vim.g.view_layout_generation = generation
pcall(report, true)
if not ok then
  error(err, 0)
end"
);

/// The lua chunk [`EngineHandle::forget_zoom`] runs inside nvim, taking
/// the window a zoom was made around. Clears the layout that zoom saved on
/// whichever tabpage holds it.
///
/// [`EngineHandle::forget_zoom`]: super::EngineHandle::forget_zoom
pub(crate) const FORGET_ZOOM_CHUNK: &str = "\
local win = ...
for _, tab in ipairs(vim.api.nvim_list_tabpages()) do
  local zoom = vim.t[tab].view_zoom
  if type(zoom) == 'table' and zoom.win == win then
    vim.t[tab].view_zoom = nil
  end
end";

/// The lua chunk [`EngineHandle::forget_resize`] runs inside nvim, taking
/// the screen size the resize left. Clears the current tabpage's note of
/// the sizes ahead of that resize, and keeps a note a later resize took at
/// another size.
///
/// [`EngineHandle::forget_resize`]: super::EngineHandle::forget_resize
pub(crate) const FORGET_RESIZE_CHUNK: &str = "\
local width, height = ...
local notes = _G.view_resize
local tab = vim.api.nvim_get_current_tabpage()
local noted = notes and notes[tab]
if noted and noted.size and noted.size[1] == width
  and noted.size[2] == height then
  notes[tab] = nil
end";

/// The lua chunk [`EngineHandle::focus_previous_window`] runs inside nvim.
///
/// `wincmd p` and not a stored handle: nvim keeps the previous window per
/// tabpage and updates it on every window change, so a handle view
/// remembered would be stale the moment the user moved on their own.
///
/// [`EngineHandle::focus_previous_window`]: super::EngineHandle::focus_previous_window
pub(crate) const FOCUS_PREVIOUS_WINDOW_CHUNK: &str = "\
pcall(vim.cmd, 'wincmd p')";

/// The method [`EngineHandle::confirm_window_leave`] calls. It is not
/// `api-fast`, so nvim runs it behind the keys and calls sent ahead of it.
///
/// [`EngineHandle::confirm_window_leave`]: super::EngineHandle::confirm_window_leave
const CURRENT_WINDOW: &str = "nvim_get_current_win";

/// The lua chunk [`EngineHandle::move_window_to_tabpage`] runs inside nvim,
/// for `:View window to_tabpage <N>` and a windowed surface's `<C-w>T`.
///
/// The window itself moves (`nvim_win_set_config` with a `win`), so its
/// handle, buffer and cursor go with it, and a window of view's own stays
/// claimed by its surface. nvim refuses to move the last docked window of
/// a tabpage, so a lone window first gets a placeholder beside it, closed
/// once the window has moved, which closes the source tabpage. The
/// destination is read against `tabpagenr('$')` before that close
/// renumbers anything. A `destination` of 0 is a new tabpage, opened after
/// the source tabpage when `before` is 0 and before tabpage `before`
/// otherwise, as `<C-w>T` and `<C-w>{N}T` place it, and past the last
/// tabpage the window goes to a new one at the end. In a new tabpage the
/// window stands alone. The destination window's own width and
/// height decide the split the way `window new` decides one: a wide window
/// splits beside itself, a tall one below, on the side `'splitright'` and
/// `'splitbelow'` name. The scroll view is restored after the move.
///
/// [`EngineHandle::move_window_to_tabpage`]: super::EngineHandle::move_window_to_tabpage
pub(crate) const MOVE_WINDOW_TO_TABPAGE_CHUNK: &str = "\
local win, destination, before = ...
if not vim.api.nvim_win_is_valid(win) then
  return
end
local ok, err = pcall(function()
  local view = vim.api.nvim_win_call(win, vim.fn.winsaveview)
  local function docked(w)
    return vim.api.nvim_win_get_config(w).relative == ''
  end
  local source = vim.api.nvim_win_get_tabpage(win)
  local placeholder = nil
  if #vim.tbl_filter(docked, vim.api.nvim_tabpage_list_wins(source)) == 1 then
    local buf = vim.api.nvim_create_buf(false, true)
    vim.bo[buf].bufhidden = 'wipe'
    placeholder = vim.api.nvim_open_win(buf, false,
      { win = win, split = 'left' })
  end
  local after = nil
  if destination == 0 and before == 0 then
    after = vim.api.nvim_tabpage_get_number(source)
  elseif destination == 0 then
    after = math.min(before - 1, vim.fn.tabpagenr('$'))
  elseif destination > vim.fn.tabpagenr('$') then
    after = '$'
  end
  local fresh = nil
  if after ~= nil then
    vim.cmd(after .. 'tabnew')
    fresh = vim.api.nvim_get_current_win()
    vim.bo[vim.api.nvim_win_get_buf(fresh)].bufhidden = 'wipe'
  else
    vim.cmd(destination .. 'tabnext')
  end
  local base = vim.api.nvim_get_current_win()
  local split
  if vim.api.nvim_win_get_width(base) >= vim.api.nvim_win_get_height(base) then
    split = vim.o.splitright and 'right' or 'left'
  else
    split = vim.o.splitbelow and 'below' or 'above'
  end
  vim.api.nvim_win_set_config(win, { win = base, split = split })
  vim.api.nvim_set_current_win(win)
  if fresh ~= nil then
    vim.api.nvim_win_close(fresh, true)
  end
  if placeholder ~= nil then
    vim.api.nvim_win_close(placeholder, true)
  end
  vim.api.nvim_win_call(win, function()
    vim.fn.winrestview(view)
  end)
end)
if not ok then
  vim.notify(
    'view: window to_tabpage failed: ' .. tostring(err),
    vim.log.levels.ERROR
  )
end";

impl super::EngineHandle {
    /// Opens a window for `surface`, or enters the one it already has, and
    /// routes the handle back as `Msg::NativeWindowOpened` tagged with
    /// `generation`.
    ///
    /// Async by construction, like
    /// [`list_buffers`](Self::list_buffers): the key that opens a surface
    /// is dispatched from the runtime loop, which never blocks on a reply.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn open_native_window(
        &self,
        surface: view_core::native::geometry::NativeSurface,
        split: WinSplit,
        size: u16,
        generation: u64,
        enter: bool,
    ) -> Result<(), EngineError> {
        self.request_native_window(
            "nvim_exec_lua",
            vec![
                Value::from(OPEN_NATIVE_WINDOW_CHUNK),
                Value::Array(vec![
                    Value::from(surface.id()),
                    Value::from(split.word()),
                    Value::from(size),
                    Value::from(self.channel_id),
                    Value::from(enter),
                ]),
            ],
            generation,
            surface,
        )
    }

    /// Opens `surface`'s window and waits for the handle, for a caller
    /// with no pump to route the async reply through.
    ///
    /// The differential oracle is that caller: it drives `update()` from a
    /// list of effects with no live loop, so an answer that
    /// comes back through the connection's pump reaches nothing. Every
    /// other caller uses
    /// [`open_native_window`](Self::open_native_window), which never
    /// blocks.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed,
    /// or a timeout error if nvim does not answer within
    /// `OPEN_NATIVE_WINDOW_TIMEOUT`.
    pub fn open_native_window_sync(
        &self,
        surface: view_core::native::geometry::NativeSurface,
        split: WinSplit,
        size: u16,
        enter: bool,
    ) -> Result<Option<view_core::events::WinHandle>, EngineError> {
        let reply = self.request_timeout(
            "nvim_exec_lua",
            vec![
                Value::from(OPEN_NATIVE_WINDOW_CHUNK),
                Value::Array(vec![
                    Value::from(surface.id()),
                    Value::from(split.word()),
                    Value::from(size),
                    Value::from(self.channel_id),
                    Value::from(enter),
                ]),
            ],
            OPEN_NATIVE_WINDOW_TIMEOUT,
        )?;
        Ok(decode_native_window_reply(&reply))
    }

    /// Closes a window view opened for a surface of its own. A notify on
    /// [`select_tab`](Self::select_tab)'s terms: the answer a caller wants
    /// is the `win_close` nvim sends, and `Msg::NativeWindowClosed` once
    /// the close has run whatever it did.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn close_native_window(&self, win: u64) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(CLOSE_NATIVE_WINDOW_CHUNK),
                Value::Array(vec![Value::from(win), Value::from(self.channel_id)]),
            ],
        )
    }

    /// Sets `win`'s width, its height, or both, then reports the layout
    /// with `generation` as nvim's answer (`SET_WINDOW_SIZE_CHUNK`). A
    /// notify on [`close_native_window`](Self::close_native_window)'s terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn set_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(SET_WINDOW_SIZE_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(win),
                    width.map_or(Value::Nil, Value::from),
                    height.map_or(Value::Nil, Value::from),
                ]),
            ],
        )
    }

    /// [`set_window_size`](Self::set_window_size), with the cells the
    /// window gains or gives up shared over the other windows of its row
    /// or column as `SPREAD_WINDOW_SIZE_CHUNK` shares them: by count as
    /// nvim's `<C-w>=` shares them where they stand as it lays them out,
    /// and in proportion to their sizes otherwise.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn spread_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(SPREAD_WINDOW_SIZE_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(win),
                    width.map_or(Value::Nil, Value::from),
                    height.map_or(Value::Nil, Value::from),
                ]),
            ],
        )
    }

    /// Ends a zoom that ended outside the press: evens the tabpage out
    /// with each of `sizes` set to its size, a window holding
    /// `winfixwidth` or `winfixheight` back at the size the zoom saved, and
    /// never the saved layout itself (`ZOOM_WINDOW_CHUNK`). A notify on
    /// [`close_native_window`](Self::close_native_window)'s terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn even_out_zoom(
        &self,
        generation: u64,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(ZOOM_WINDOW_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(true),
                    zoom_sizes(sizes),
                    Value::from(true),
                ]),
            ],
        )
    }

    /// Zooms the current window to fill its tabpage, or, with `restore`,
    /// puts the tabpage's layout back. A layout already zoomed, one the
    /// saved layout no longer fits, or one whose zoom ended, is evened out
    /// with each of `sizes` (a surface window, its columns and its rows)
    /// set to its size. The layout is then reported with `generation` as
    /// nvim's answer (`ZOOM_WINDOW_CHUNK`). A notify on
    /// [`close_native_window`](Self::close_native_window)'s terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn zoom_window(
        &self,
        generation: u64,
        restore: bool,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(ZOOM_WINDOW_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(restore),
                    zoom_sizes(sizes),
                ]),
            ],
        )
    }

    /// Drops the layout a zoom around `win` saved, so a later second press
    /// never puts back a layout from before a zoom that already ended. A
    /// notify on [`close_native_window`](Self::close_native_window)'s
    /// terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn forget_zoom(&self, win: u64) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FORGET_ZOOM_CHUNK),
                Value::Array(vec![Value::from(win)]),
            ],
        )
    }

    /// Drops the note nvim keeps of the current tabpage's sizes ahead of a
    /// resize to `width` by `height`, once no spread follows to read it.
    /// A notify on [`close_native_window`](Self::close_native_window)'s
    /// terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn forget_resize(&self, width: u16, height: u16) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FORGET_RESIZE_CHUNK),
                Value::Array(vec![Value::from(width), Value::from(height)]),
            ],
        )
    }

    /// Moves the cursor back to the window it was in before this one. A
    /// notify on [`close_native_window`](Self::close_native_window)'s
    /// terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn focus_previous_window(&self) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FOCUS_PREVIOUS_WINDOW_CHUNK),
                Value::Array(Vec::new()),
            ],
        )
    }

    /// Asks nvim which window its cursor is in once every call sent ahead
    /// of this one has run, and routes the answer back as
    /// `Msg::WindowLeft` carrying `seq`. Sent behind a request that may
    /// move the cursor out of one of view's own windows, it tells a move
    /// from one that moved nothing, which nvim's redraw cannot.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn confirm_window_leave(&self, seq: u64) -> Result<(), EngineError> {
        self.request_async(
            CURRENT_WINDOW,
            Vec::new(),
            crate::handle::Waiter::WindowLeft { seq },
        )
    }

    /// [`confirm_window_leave`](Self::confirm_window_leave) blocking for
    /// its answer, for a driver with no pump to route it through.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed,
    /// or a timeout error if nvim does not answer within
    /// `OPEN_NATIVE_WINDOW_TIMEOUT`.
    pub fn confirm_window_leave_sync(
        &self,
    ) -> Result<Option<view_core::events::WinHandle>, EngineError> {
        let reply = self.request_timeout(CURRENT_WINDOW, Vec::new(), OPEN_NATIVE_WINDOW_TIMEOUT)?;
        Ok(decode_window_handle(&reply))
    }

    /// Moves `win` to `destination`, splitting an existing tabpage along
    /// its longer side and keeping the window's buffer, cursor and scroll
    /// view. A notify on
    /// [`close_native_window`](Self::close_native_window)'s terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn move_window_to_tabpage(
        &self,
        win: u64,
        destination: TabpageDestination,
    ) -> Result<(), EngineError> {
        let (tabpage, before) = match destination {
            TabpageDestination::Tabpage(tabpage) => (tabpage.max(1), 0),
            TabpageDestination::NewAfterCurrent => (0, 0),
            TabpageDestination::NewBefore(before) => (0, before.max(1)),
        };
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(MOVE_WINDOW_TO_TABPAGE_CHUNK),
                Value::Array(vec![
                    Value::from(win),
                    Value::from(tabpage),
                    Value::from(before),
                ]),
            ],
        )
    }
}

/// `sizes` as [`ZOOM_WINDOW_CHUNK`] reads them: a list of
/// `{ win, width, height }`, nil for an axis left alone.
fn zoom_sizes(sizes: &[(u64, Option<u16>, Option<u16>)]) -> Value {
    Value::Array(
        sizes
            .iter()
            .map(|&(win, width, height)| {
                Value::Array(vec![
                    Value::from(win),
                    width.map_or(Value::Nil, Value::from),
                    height.map_or(Value::Nil, Value::from),
                ])
            })
            .collect(),
    )
}

/// The window handle the open chunk's reply carries, or `None` for a
/// reply that named none.
///
/// A reply view cannot read degrades to no handle, the same safe default
/// `decode_buffer_list_reply` takes: the surface then draws nothing, and
/// no pane is bound to a window that may not exist.
#[must_use]
pub(crate) fn decode_native_window_reply(result: &Value) -> Option<view_core::events::WinHandle> {
    match result {
        Value::Integer(n) => n.as_u64().map(view_core::events::WinHandle),
        _ => None,
    }
}

/// The window a `RpcCall::ConfirmWindowLeave` reply names.
///
/// An error reply reads as no window, which gives the keys back to the
/// window left: a hand-off kept on a reply nobody could read would leave
/// them with nvim behind a window that still looks focused.
#[must_use]
pub(crate) fn decode_window_left_reply(
    error: &Value,
    result: &Value,
) -> Option<view_core::events::WinHandle> {
    if *error == Value::Nil {
        decode_window_handle(result)
    } else {
        None
    }
}

/// The window an API method answers with, a msgpack `Window` extension.
fn decode_window_handle(result: &Value) -> Option<view_core::events::WinHandle> {
    crate::ui_events::decode_ext_handle(result).map(view_core::events::WinHandle)
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// The helpers as both chunks carry them, for the walks below.
    const NATIVE_WINDOW_HELPERS: &str = native_window_helpers!();

    /// The buffer behind a windowed surface holds nothing and takes no
    /// text. A keystroke reaches nvim before view has claimed the window,
    /// and a writable scratch buffer would take it.
    #[test]
    fn the_scratch_buffer_is_opened_unwritable() {
        for line in [
            "vim.bo[buf].modifiable = false",
            "vim.bo[buf].readonly = true",
            "vim.bo[buf].buftype = 'nofile'",
            "vim.bo[buf].bufhidden = 'wipe'",
            "vim.bo[buf].buflisted = false",
        ] {
            assert!(
                OPEN_NATIVE_WINDOW_CHUNK.contains(line),
                "the chunk no longer sets {line}"
            );
        }
        let modifiable = OPEN_NATIVE_WINDOW_CHUNK
            .find("vim.bo[buf].modifiable = false")
            .expect("the chunk sets modifiable");
        let open = OPEN_NATIVE_WINDOW_CHUNK
            .find("nvim_win_set_buf")
            .expect("the chunk puts the buffer in a window");
        assert!(
            modifiable > open,
            "modifiable is cleared before the buffer reaches a window, \
             which the window's own buffer setup would undo"
        );
    }

    /// A tree whose window is the last one on its tabpage cannot be
    /// closed, and dropping the surface without doing anything else left
    /// the person looking at an unnamed scratch window. Both arms are
    /// named here because only one of them runs per close, so a chunk
    /// that lost the fallback would still pass every test the close path
    /// has against a tabpage with two windows in it.
    #[test]
    fn the_close_chunk_hands_back_a_window_it_cannot_close() {
        for call in [
            "nvim_tabpage_list_wins",
            "nvim_list_tabpages",
            "nvim_win_close",
            "nvim_win_set_buf",
            "nvim_create_buf",
            "nvim_buf_delete",
            "nvim_buf_is_valid",
        ] {
            assert!(
                CLOSE_NATIVE_WINDOW_CHUNK.contains(call),
                "the chunk no longer calls {call}"
            );
        }
        for line in [
            "for _, opt in ipairs({ 'winfixwidth', 'winfixheight' }) do",
            "vim.api.nvim_set_option_value(opt, false, { win = win, scope = 'local' })",
        ] {
            assert!(
                CLOSE_NATIVE_WINDOW_CHUNK.contains(line),
                "a window handed back keeps the width the tree pinned it \
                 to: {line}"
            );
        }
        assert!(
            !CLOSE_NATIVE_WINDOW_CHUNK.contains("vim.wo["),
            "a window option written through `vim.wo` writes nvim's global \
             value too, so the hand-back would take the person's own look \
             away from every window they open next"
        );
        let opened = CLOSE_NATIVE_WINDOW_CHUNK
            .find("{ win = win, scope = 'local' })")
            .expect("the chunk writes the window's options");
        let switched = CLOSE_NATIVE_WINDOW_CHUNK
            .find("nvim_win_set_buf")
            .expect("the chunk puts a buffer back in the window");
        assert!(
            opened < switched,
            "the options are written after the buffer switch, which is \
             where the autocommands it fires have the last word"
        );
        let body = CLOSE_NATIVE_WINDOW_CHUNK
            .find("local ok, err = pcall(function()")
            .expect("the whole body runs under one pcall");
        let echo = CLOSE_NATIVE_WINDOW_CHUNK
            .find("vim.api.nvim_echo({ { tostring(err), 'ErrorMsg' } }, true, {})")
            .expect("a refusal reaches the screen");
        assert!(
            body < echo && CLOSE_NATIVE_WINDOW_CHUNK.matches("pcall(").count() == 4,
            "an arm outside the body's pcall reports its refusal to nvim's \
             log alone, which is where this chunk's errors are invisible, \
             the wipe and the augroup delete keep one each so a refusal \
             there says nothing after a close the person watched succeed, \
             and the word to view that the close ran keeps one so a channel \
             gone raises nothing"
        );
        let told = CLOSE_NATIVE_WINDOW_CHUNK
            .rfind("pcall(vim.rpcnotify, channel, 'view_bridge', 'native_window_closed', win)")
            .expect("the close tells view it ran");
        assert!(
            told > echo,
            "the word that the close ran is skipped by a close that raised"
        );
        assert!(
            CLOSE_NATIVE_WINDOW_CHUNK
                .contains("pcall(vim.api.nvim_buf_delete, scratch, { force = true })"),
            "the wipe no longer names the buffer the open chunk recorded"
        );
        for line in [
            "local scratch = entry.buf",
            "if not is_ours(entry) then",
            "if entry == nil or not vim.api.nvim_win_is_valid(win) then",
        ] {
            assert!(
                CLOSE_NATIVE_WINDOW_CHUNK.contains(line),
                "the chunk reaches a buffer it did not open, and a file \
                 somebody else put in the window is force-deleted with its \
                 unsaved edits in it: {line}"
            );
        }
        assert!(
            CLOSE_NATIVE_WINDOW_CHUNK
                .contains("pcall(vim.api.nvim_del_augroup_by_name, 'view_native_' .. id)"),
            "the callback the open armed outlives the close, and the next \
             file the person opens in their own window is read with the \
             globals written over their window-local look"
        );
        let dropped = CLOSE_NATIVE_WINDOW_CHUNK
            .find("pcall(vim.api.nvim_del_augroup_by_name")
            .expect("the chunk deletes the surface's augroup");
        let arms = CLOSE_NATIVE_WINDOW_CHUNK
            .find("if not is_ours(entry) then")
            .expect("the chunk asks whether the window is still view's");
        assert!(
            dropped < arms,
            "an arm that returns before the augroup goes leaves the \
             callback armed on a window view has handed back"
        );
        let listed = CLOSE_NATIVE_WINDOW_CHUNK
            .find("wins[id] = nil")
            .expect("the chunk forgets the surface's window");
        let close = CLOSE_NATIVE_WINDOW_CHUNK
            .find("nvim_tabpage_list_wins")
            .expect("the chunk reads the tabpage's windows");
        assert!(
            listed < close,
            "a window that survives the close stays in the table the open \
             chunk enters, which gives the person's own window to the tree"
        );
    }

    /// The tree's window wears a look of its own, and nvim writes the
    /// global value of a window option alongside the local one unless the
    /// write names `scope = 'local'`. Opening the tree took the person's
    /// `number`, `signcolumn` and `wrap` away from every window they
    /// opened for the rest of the session.
    #[test]
    fn the_open_chunk_writes_the_windows_look_and_no_global() {
        assert!(
            !OPEN_NATIVE_WINDOW_CHUNK.contains("vim.wo["),
            "a window option written through `vim.wo` writes nvim's global \
             value too"
        );
        assert!(
            OPEN_NATIVE_WINDOW_CHUNK.contains(
                "vim.api.nvim_set_option_value(opt, value, { win = win, scope = 'local' })"
            ),
            "the chunk no longer writes the window's look locally"
        );
        for opt in [
            "winfixwidth",
            "winfixheight",
            "number",
            "relativenumber",
            "signcolumn",
            "foldcolumn",
            "wrap",
        ] {
            assert!(
                OPEN_NATIVE_WINDOW_CHUNK.contains(opt),
                "the tree's window no longer takes {opt}"
            );
        }
        for line in [
            "wins[id] = { win = win, buf = buf, edge = split, entered = enter }",
            "if is_ours(live) then",
        ] {
            assert!(
                OPEN_NATIVE_WINDOW_CHUNK.contains(line),
                "a window is the surface's by position alone, so a file \
                 somebody else put in it is entered as the tree: {line}"
            );
        }
    }

    /// The window is the surface's only while it holds the surface's own
    /// buffer, and nvim names no event for the moment that stops being
    /// true. The open registers one, and the report, the hand-back and
    /// the entry it drops all belong to the same firing: a chunk that
    /// reported without dropping the entry would have the next close act
    /// on a window that is the person's.
    #[test]
    fn the_open_chunk_reports_a_window_nvim_gives_to_something_else() {
        for line in [
            "vim.api.nvim_create_autocmd('BufWinEnter', {",
            "if entry == nil or entry.win ~= win then",
            "if vim.api.nvim_get_current_win() ~= win or is_ours(entry) then",
            "held[id] = nil",
            "if is_scratch(buf) and vim.fn.bufwinid(buf) == -1 then",
            "send('view_bridge', 'native_window_taken',\n        id, win)",
            "return true",
        ] {
            assert!(
                OPEN_NATIVE_WINDOW_CHUNK.contains(line),
                "the window nvim gave to a file goes on painting the \
                 surface over it: {line}"
            );
        }
        assert!(
            OPEN_NATIVE_WINDOW_CHUNK.starts_with("local id, split, pct, channel, enter = ..."),
            "the chunk takes no channel to report the window on"
        );
        let dropped = OPEN_NATIVE_WINDOW_CHUNK
            .find("held[id] = nil")
            .expect("the callback drops the surface's entry");
        let reported = OPEN_NATIVE_WINDOW_CHUNK
            .find("'native_window_taken'")
            .expect("the callback reports the window");
        assert!(
            dropped < reported,
            "the entry outlives the report, so a close that follows acts \
             on a window that is the person's"
        );
    }

    /// One spelling of "is this window still the surface's", expanded
    /// into both chunks and read at all three sites. The open chunk's
    /// re-entry guard tested the recorded buffer number alone, which a
    /// `:edit` with autocommands suppressed turns into the person's own
    /// file, and the next open then entered their window and painted the
    /// tree over it.
    #[test]
    fn one_identity_rule_answers_for_every_window_view_opened() {
        for chunk in [OPEN_NATIVE_WINDOW_CHUNK, CLOSE_NATIVE_WINDOW_CHUNK] {
            assert_eq!(
                chunk.matches("local function is_ours(entry)").count(),
                1,
                "a chunk carrying the rule twice can carry two of them"
            );
            assert!(
                chunk.contains(NATIVE_WINDOW_HELPERS),
                "a chunk spelling the rule its own way drifts from the other"
            );
        }
        assert_eq!(
            OPEN_NATIVE_WINDOW_CHUNK.matches("is_ours(").count()
                + CLOSE_NATIVE_WINDOW_CHUNK.matches("is_ours(").count(),
            6,
            "the rule is defined twice and asked at four sites: the \
             re-entry guard, the shared-edge stacking scan, the \
             `BufWinEnter` callback and the close chunk's own arm"
        );
        assert!(
            NATIVE_WINDOW_HELPERS.contains("vim.api.nvim_exec_autocmds('FileType',"),
            "the hand-back writes the globals over an ftplugin's own \
             `setlocal`, and the person reads their file without the look \
             their config gives that filetype"
        );
        let restored = NATIVE_WINDOW_HELPERS
            .find("{ scope = 'global' }")
            .expect("the hand-back restores the globals");
        let refired = NATIVE_WINDOW_HELPERS
            .find("nvim_exec_autocmds('FileType',")
            .expect("the hand-back re-fires the buffer's FileType");
        assert!(
            restored < refired,
            "the globals are written after the filetype's own values, \
             which is the overwrite this re-fire exists to undo"
        );
        for chunk in [OPEN_NATIVE_WINDOW_CHUNK, CLOSE_NATIVE_WINDOW_CHUNK] {
            assert!(
                chunk.contains("hand_back_look(win)"),
                "a hand-back arm that writes the look itself is a second \
                 spelling of the rule"
            );
        }
    }

    /// A split nvim refuses (no room, or an `E11` from inside the
    /// command-line window) used to leave `eventignore` set for the rest
    /// of the session, since the option was written before the `vim.cmd`
    /// that could raise and restored only on the path where it did not.
    /// The whole split-and-configure step now runs under one `pcall`
    /// between the write and the restore, and a refusal deletes the
    /// scratch buffer it had already created, which nothing would ever
    /// open. The failure branch's own close and delete run before its own
    /// restore, so the window it undoes still closes under the same ignore
    /// its (never-fired) open would have -- restoring first left a real
    /// `WinClosed` autocmd firing for a window whose `WinNew` had been
    /// suppressed.
    #[test]
    fn a_refused_open_restores_eventignore_and_deletes_its_own_buffer() {
        let guard = OPEN_NATIVE_WINDOW_CHUNK
            .find("if vim.fn.getcmdwintype() ~= '' then")
            .expect("the chunk refuses to split from inside the command-line window");
        let written = OPEN_NATIVE_WINDOW_CHUNK
            .find("local ei = vim.o.eventignore")
            .expect("the chunk still saves eventignore before overriding it");
        assert!(
            guard < written,
            "the command-line-window guard runs after eventignore is \
             already overridden, so the one caller it exists for still \
             pays for a value never restored"
        );
        let pcall_open = OPEN_NATIVE_WINDOW_CHUNK
            .find("local ok, result = pcall(function()")
            .expect("the split-and-configure step runs under one pcall");
        assert!(
            written < pcall_open,
            "eventignore is overridden outside the pcall it is meant to \
             be undone by"
        );
        assert!(
            OPEN_NATIVE_WINDOW_CHUNK.contains("if not ok then"),
            "the chunk no longer tells a failed open from a successful one"
        );
        let ok_check = OPEN_NATIVE_WINDOW_CHUNK
            .find("if not ok then")
            .expect("the chunk checks the pcall's own result");
        assert!(
            OPEN_NATIVE_WINDOW_CHUNK
                .contains("pcall(vim.api.nvim_buf_delete, buf, { force = true })")
                && OPEN_NATIVE_WINDOW_CHUNK
                    .matches("nvim_buf_delete, buf, { force = true })")
                    .count()
                    == 2,
            "a failed open no longer deletes the scratch buffer it had \
             already created -- one instance in the BufWinEnter callback's \
             own cleanup and one in the failure branch"
        );
        let win_close = OPEN_NATIVE_WINDOW_CHUNK
            .find("pcall(vim.api.nvim_win_close, win, true)")
            .expect(
                "a failed open no longer closes the split it had already \
                 made before the failure -- an option written on the new \
                 window after the split is the reachable case",
            );
        assert!(
            ok_check < win_close,
            "the window close runs before the chunk even knows the open \
             failed"
        );
        let restore_on_failure = OPEN_NATIVE_WINDOW_CHUNK
            .find("vim.o.eventignore = ei")
            .expect("the failure branch restores eventignore before re-raising");
        assert!(
            pcall_open < restore_on_failure,
            "the restore runs before the pcall it is supposed to follow"
        );
        assert!(
            win_close < restore_on_failure,
            "eventignore is restored before the failure branch closes the \
             window it just opened, so that close fires a WinClosed \
             autocmd for a window whose WinNew was ignored"
        );
        let error_call = OPEN_NATIVE_WINDOW_CHUNK
            .rfind("error(result)")
            .expect("a failed open still re-raises its own error");
        assert!(
            win_close < error_call,
            "the window close runs after the failure is already re-raised, \
             so it never runs at all"
        );
        assert!(
            restore_on_failure < error_call,
            "the failure is re-raised before eventignore is put back, so a \
             caller catching it still finds the override standing"
        );
        let restore_on_success = OPEN_NATIVE_WINDOW_CHUNK
            .rfind("vim.o.eventignore = ei")
            .expect("the success path restores eventignore too");
        assert!(
            error_call < restore_on_success,
            "the success-path restore is not its own statement past the \
             failure branch, so it never runs when the open actually \
             succeeded"
        );
    }

    /// Two surfaces anchored to the same edge split that edge's own window,
    /// so the tabpage gives up one column or row between them:
    /// the second one's open scans the table for a live window sharing its
    /// `edge` and, when it finds one, enters it and splits across the axis
    /// that puts the two windows one above the other on a vertical edge
    /// (`belowright split`) or side by side on a horizontal one
    /// (`belowright vsplit`).
    #[test]
    fn two_sidebars_on_one_edge_stack_vertically_when_windowed() {
        assert!(
            OPEN_NATIVE_WINDOW_CHUNK.contains("held.edge == split"),
            "the chunk no longer scans for a window sharing this edge"
        );
        assert!(
            OPEN_NATIVE_WINDOW_CHUNK
                .contains("wins[id] = { win = win, buf = buf, edge = split, entered = enter }"),
            "an opened window forgets which edge it was anchored to"
        );
        for line in ["'belowright split'", "'belowright vsplit'"] {
            assert!(
                OPEN_NATIVE_WINDOW_CHUNK.contains(line),
                "a shared-edge stack no longer splits with {line}"
            );
        }
        let scan = OPEN_NATIVE_WINDOW_CHUNK
            .find("for other, held in pairs(wins) do")
            .expect("the chunk scans the table for a shared edge");
        let split = OPEN_NATIVE_WINDOW_CHUNK
            .find("if stack_win then")
            .expect("the chunk branches on whether it found one");
        assert!(
            scan < split,
            "the split command runs before the scan that decides which one \
             to use, so a shared edge is never stacked"
        );
    }

    /// Every surface that opens a window of its own has a rank in the
    /// stacking table, so two sharing an edge stack by design and never by
    /// the order their opens ran in. The palette's band is no window that
    /// stacks.
    #[test]
    fn every_windowed_surface_has_a_stack_rank() {
        use view_core::native::geometry::NativeSurface;
        let start = OPEN_NATIVE_WINDOW_CHUNK
            .find("local stack_order = {")
            .expect("the chunk states the stacking table");
        let table = OPEN_NATIVE_WINDOW_CHUNK[start..]
            .split_once('}')
            .map(|(table, _)| table)
            .expect("the stacking table closes");
        for surface in NativeSurface::ALL {
            if surface == NativeSurface::Palette {
                continue;
            }
            assert!(
                table.contains(&format!(" {} = ", surface.id())),
                "{surface:?} has no rank in {table}"
            );
        }
    }

    /// A third surface sharing an edge with two already-open ones has to
    /// land at its own `stack_order` position among all of them, in
    /// whatever order `pairs()` (an unordered table walk) yields them: the
    /// scan keeps the nearest ranked neighbor on each side, walking past
    /// the first match, so the stack order is the same whatever Lua's own
    /// table iteration order.
    #[test]
    fn a_third_surface_on_one_edge_stacks_by_rank_not_table_order() {
        assert!(
            !OPEN_NATIVE_WINDOW_CHUNK.contains("      break\n"),
            "the scan still stops at the first sibling `pairs()` yields \
             instead of finding the nearest ranked neighbor"
        );
        for needle in ["pred_win", "succ_win", "pred_rank", "succ_rank"] {
            assert!(
                OPEN_NATIVE_WINDOW_CHUNK.contains(needle),
                "the chunk no longer tracks a nearest predecessor/successor \
                 by stack_order ({needle} missing)"
            );
        }
        assert!(
            OPEN_NATIVE_WINDOW_CHUNK.contains("local stack_win = pred_win or succ_win"),
            "the chosen neighbor no longer prefers a nearer-ranked \
             predecessor over an arbitrary sibling"
        );
    }

    /// An open sets `'winwidth'` and `'winheight'` to their minimum around
    /// its split and puts back the values the person set, whether or not
    /// it enters the window it made.
    #[test]
    fn an_open_leaves_winwidth_and_winheight_as_they_were() {
        for enter in [false, true] {
            let seen = run_lua(&format!(
                "vim.o.winwidth = 60
vim.o.winheight = 12
vim.cmd('vsplit')
local open = assert(loadstring([=====[{OPEN_NATIVE_WINDOW_CHUNK}]=====]))
assert(open('tree', 'left', 20, 0, {enter}))
io.write(vim.o.winwidth .. ' ' .. vim.o.winheight)"
            ));
            assert_eq!(seen, "60 12", "enter={enter}");
        }
    }

    /// An open sets 'winwidth' and 'winheight' back from a window already
    /// that large: with `B` 30 columns and holding its width beside `A`, the
    /// tree's open leaves `B` at 30, where setting them from the window the
    /// open ran from widens that window to 60 and takes `B`'s columns.
    #[test]
    fn an_open_sets_winwidth_back_from_a_window_already_that_wide() {
        let seen = run_lua(&format!(
            "vim.o.columns = 160
vim.o.winwidth = 60
vim.cmd('belowright 30vsplit')
vim.wo.winfixwidth = true
local function widths()
  local out = {{}}
  for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = vim.api.nvim_win_get_width(w)
  end
  return table.concat(out, ' ')
end
local before = widths()
local open = assert(loadstring([=====[{OPEN_NATIVE_WINDOW_CHUNK}]=====]))
assert(open('tree', 'left', 20, 0, false))
io.write(before .. ' -> ' .. widths() .. ' winwidth=' .. vim.o.winwidth)"
        ));
        assert_eq!(seen, "129 30 -> 32 96 30 winwidth=60");
    }

    /// A config's `OptionSet` handler for 'winwidth' and 'winheight' runs
    /// as often over an open as over nvim's own split, never, and a value a
    /// config's `WinEnter` or `WinNew` autocommand gives either during the
    /// split stands as it does after nvim's own split.
    #[test]
    fn an_open_leaves_a_configs_option_autocommands_as_nvims_own_split_does() {
        for enter in [false, true] {
            let script = |split: &str| {
                format!(
                    "vim.o.columns = 200
vim.o.winwidth, vim.o.winheight = 60, 12
vim.cmd('vsplit')
_G.sets = 0
vim.api.nvim_create_autocmd('OptionSet', {{ pattern = 'winwidth,winheight',
  callback = function() _G.sets = _G.sets + 1 end }})
vim.api.nvim_create_autocmd('WinEnter', {{ callback = function()
  vim.o.winwidth = 80 end }})
vim.api.nvim_create_autocmd('WinNew', {{ callback = function()
  vim.o.winheight = 15 end }})
local open = assert(loadstring([=====[{OPEN_NATIVE_WINDOW_CHUNK}]=====]))
local enter = {enter}
{split}
io.write(vim.o.winwidth .. ' ' .. vim.o.winheight .. ' sets=' .. _G.sets)"
                )
            };
            let own = if enter {
                "vim.cmd('topleft vsplit')"
            } else {
                "vim.cmd('noautocmd topleft vsplit')"
            };
            let seen = run_lua_entered(&script("assert(open('tree', 'left', 20, 0, enter))"));
            assert_eq!(seen, run_lua_entered(&script(own)), "enter={enter}");
            assert_eq!(
                seen,
                if enter {
                    "60 15 sets=0"
                } else {
                    "60 12 sets=0"
                },
                "enter={enter}"
            );
        }
    }

    #[test]
    fn a_reply_that_names_no_handle_binds_nothing() {
        assert_eq!(
            decode_native_window_reply(&Value::from(7_u64)),
            Some(view_core::events::WinHandle(7))
        );
        assert_eq!(decode_native_window_reply(&Value::Nil), None);
        assert_eq!(
            decode_native_window_reply(&Value::from("not a window")),
            None
        );
    }

    #[test]
    fn a_window_leave_reply_that_failed_names_no_window() {
        assert_eq!(
            decode_window_left_reply(&Value::Nil, &Value::Ext(1, vec![7])),
            Some(view_core::events::WinHandle(7))
        );
        assert_eq!(
            decode_window_left_reply(&Value::from("E5108"), &Value::Ext(1, vec![7])),
            None
        );
    }

    /// Runs `body` in a headless nvim after the chunk's `shares`, and
    /// returns what it wrote.
    fn run_shares(body: &str) -> String {
        run_lua(&format!("{}\n{body}", spread_shares_lua!()))
    }

    /// Runs `script` in a headless nvim and returns what it wrote.
    pub(crate) fn run_lua(script: &str) -> String {
        run_lua_from(script, false)
    }

    /// [`run_lua`] from `VimEnter`, nested, so the `OptionSet` handlers nvim
    /// holds back during startup run.
    fn run_lua_entered(script: &str) -> String {
        run_lua_from(script, true)
    }

    fn run_lua_from(script: &str, entered: bool) -> String {
        use std::io::Write;
        use std::process::{Command, Stdio};
        // the socket directory is held until the editor is reaped below,
        // so the default-address socket nvim would otherwise leave in the
        // runtime directory is never made
        let socket = crate::SocketDir::isolated();
        let mut command = Command::new("nvim");
        command.args(["--clean", "--headless"]);
        // no directory is made where the server is a named pipe, and the
        // editor then leaves no socket file to keep out
        if let Some(socket) = &socket {
            command.arg("--listen").arg(socket.socket());
        }
        let mut child = command
            // under `-l` a change to 'columns' or 'lines' resizes no window,
            // so the script runs from `-c`
            .args(if entered {
                [
                    // the script is read from Lua: `readfile('/dev/stdin')`
                    // fails with E484 on Windows and leaves nvim running
                    "-c",
                    "lua _G.view_test_script = io.read('*a')",
                    "-c",
                    "autocmd VimEnter * ++once ++nested lua \
                     local ok, err = pcall(function() assert(loadstring( \
                     _G.view_test_script))() end) \
                     if not ok then io.stderr:write(tostring(err)) \
                     vim.cmd('cquit') end vim.cmd('qall!')",
                ]
                .as_slice()
            } else {
                [
                    "-c",
                    "lua local ok, err = \
                     pcall(function() assert(loadstring(io.read('*a')))() end) \
                     if not ok then io.stderr:write(tostring(err)) \
                     vim.cmd('cquit') end",
                    "-c",
                    "qall!",
                ]
                .as_slice()
            })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("nvim runs");
        // checked once the editor is reaped, so a failed write leaves none
        let fed = child
            .stdin
            .take()
            .map(|mut stdin| stdin.write_all(script.as_bytes()));
        let out = wait_bounded(child, Duration::from_secs(60));
        fed.expect("piped stdin").expect("the script reaches nvim");
        drop(socket);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // Windows writes a script's `\n` to a pipe as `\r\n`
        String::from_utf8(out.stdout)
            .expect("utf-8")
            .replace("\r\n", "\n")
    }

    /// Waits for `child` to exit and returns its output, killing it once
    /// `limit` has passed, which leaves a status that is no success and a
    /// line saying so ahead of what it wrote to stderr.
    fn wait_bounded(mut child: std::process::Child, limit: Duration) -> std::process::Output {
        use std::io::Read;
        fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        }
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let deadline = std::time::Instant::now() + limit;
        let mut late = Vec::new();
        let status = loop {
            if let Some(status) = child.try_wait().expect("nvim's status") {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                late = format!("nvim still running after {limit:?}\n").into_bytes();
                break child.wait().expect("nvim's status");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        late.extend(stderr.join().expect("stderr reader"));
        std::process::Output {
            status,
            stdout: stdout.join().expect("stdout reader"),
            stderr: late,
        }
    }

    /// The sizes `shares` gives `(weight, windows)` kids sharing `free`
    /// cells at a minimum of one.
    fn shares(kids: &[(u32, u32)], free: u32) -> Vec<u32> {
        let kids: Vec<String> = kids
            .iter()
            .map(|(weight, windows)| format!("{{ weight = {weight}, windows = {windows} }}"))
            .collect();
        run_shares(&format!(
            "io.write(table.concat(shares({{ {} }}, {free}, 1), ' '))",
            kids.join(", ")
        ))
        .split(' ')
        .map(|size| size.parse().expect("a size"))
        .collect()
    }

    /// Builds each layout of the section its argument names, resizes the
    /// editor down from 200 columns and 80 rows, and reports the sizes it
    /// graded and every size where `shares` and nvim's held `<C-w>=` part.
    /// A size is graded only where the layout followed the editor's size.
    /// Every size, graded or not, is also reported where `shares` leaves a
    /// window under one cell or gives a row more or fewer cells than it
    /// holds. A layout built with `at` is resized to each size that list
    /// holds in turn, its held window keeping its width. Every layout
    /// carries the sizes `shares` noted from one size to the next, as the
    /// live spread carries them from one terminal resize to the next.
    macro_rules! shares_against_nvim_lua {
        () => {
            r"local api = vim.api
local only = ...
local lines, sections, order = {}, {}, {}
local function measure(node, kind, sized)
  if node[1] == 'leaf' then
    return sized(node[2])
  end
  local total = 0
  for at, child in ipairs(node[2]) do
    if node[1] == kind then
      total = total + measure(child, kind, sized) + (at > 1 and 1 or 0)
    else
      total = math.max(total, measure(child, kind, sized))
    end
  end
  return total
end
local function leaves(node, out)
  out = out or {}
  if node[1] == 'leaf' then
    out[#out + 1] = node[2]
  else
    for _, child in ipairs(node[2]) do
      leaves(child, out)
    end
  end
  return out
end
local function parent_of(node, which)
  if node[1] == 'leaf' then
    return nil
  end
  for _, child in ipairs(node[2]) do
    if child[1] == 'leaf' and child[2] == which then
      return node
    end
    local found = parent_of(child, which)
    if found then
      return found
    end
  end
end
local function compare(section, name, build)
  if section ~= only then
    return
  end
  vim.cmd('silent! only')
  vim.wo.winfixwidth, vim.wo.winfixheight = false, false
  local o = build.options or {}
  local row = build.row ~= false
  local kind = row and 'row' or 'col'
  local fixed = row and 'winfixwidth' or 'winfixheight'
  local axis = row and 'columns' or 'lines'
  local min = row and 'winminwidth' or 'winminheight'
  local option = row and 'winwidth' or 'winheight'
  local set = row and api.nvim_win_set_width or api.nvim_win_set_height
  local get = row and api.nvim_win_get_width or api.nvim_win_get_height
  vim.o.columns, vim.o.lines = 200, 80
  vim.o.laststatus = o.laststatus or 2
  vim.o.winbar = o.winbar or ''
  vim.o[min] = 0
  vim.o[option] = math.max(o.wanted or 1, o.least or 1)
  vim.o[min] = o.least or 1
  local least, wanted = vim.o[min], vim.o[option]
  local keep = build.at
  local held, cursor, pins, again = build.make()
  pins = pins or {}
  for win, cells in pairs(pins) do
    set(win, cells)
    vim.wo[win][fixed] = true
  end
  local start, hold = row and 200 or 80, row and 30 or 10
  set(held, hold)
  vim.wo[held][fixed] = true
  vim.fn.win_execute(cursor or held, 'wincmd =')
  if again then
    for win, cells in pairs(pins) do
      set(win, cells)
    end
    vim.fn.win_execute(held, 'wincmd =')
  end
  if again and get(cursor) ~= pins[cursor] then
    error(('%s: the cursor window stands at %d, not its pin')
      :format(name, get(cursor)))
  end
  local before = {}
  for _, win in ipairs(leaves(vim.fn.winlayout())) do
    before[win] = get(win)
  end
  local kept = {}
  for win in pairs(pins) do
    kept[win] = get(win)
  end
  local pre = {}
  local function weigh(child)
    return measure(child, kind, function(win)
      return keep and vim.wo[win][fixed] and pre[win] or before[win]
    end)
  end
  local graded, last = 0, measure(vim.fn.winlayout(), kind, get)
  local steps = keep
  if not steps then
    steps = {}
    for cells = start - 1, row and 40 or 20, -1 do
      steps[#steps + 1] = cells
    end
  end
  for _, cells in ipairs(steps) do
    if not pcall(function()
      vim.o[axis] = cells
    end) then
      break
    end
    local now = keep and hold or math.floor(hold * cells / start)
    for _ = 1, 2 do
      set(held, now)
      for win, was in pairs(kept) do
        set(win, was)
      end
    end
    for _, win in ipairs(leaves(vim.fn.winlayout())) do
      pre[win] = get(win)
    end
    vim.fn.win_execute(cursor or held, 'wincmd =')
    local layout = vim.fn.winlayout()
    local extent = measure(layout, kind, get)
    local moved = extent ~= last
    last = extent
    local got, faults = {}, {}
    local function assign(node, target)
      if node[1] == 'leaf' then
        if target < math.min(least, 1) then
          faults[#faults + 1] = 'leaves a window under a cell'
        end
        got[node[2]] = math.max(math.min(least, 1), target)
        return
      end
      if node[1] ~= kind then
        for _, child in ipairs(node[2]) do
          assign(child, target)
        end
        return
      end
      local kids, current = row_kids(node, kind, fixed, nil, nil, weigh,
        cursor, least, wanted)
      for _, kid in ipairs(kids) do
        if kid.node[1] == 'leaf' and kid.node[2] == held then
          kid.held, kid.fixed = true, true
          kid.weight = keep and pre[held] or get(held)
        end
      end
      local room, given = target - (#node[2] - 1), 0
      local sizes = shares(kids, room, least, current, wanted, cursor ~= nil,
        function(child)
          return measure(child, kind, get)
        end)
      for _, size in ipairs(sizes) do
        given = given + size
      end
      if given ~= room then
        faults[#faults + 1] = ('gives a row of %d cells %d'):format(room, given)
      end
      for at, kid in ipairs(kids) do
        assign(kid.node, sizes[at])
      end
    end
    assign(layout, measure(layout, kind, get))
    local want, have, fits, free, total = {}, {}, true, 0, 0
    for _, win in ipairs(leaves(layout)) do
      want[#want + 1], have[#have + 1] = get(win), got[win]
      fits = fits and get(win) >= math.max(1, least)
    end
    local parent = parent_of(layout, held)
    for _, child in ipairs(parent[2]) do
      if not (child[1] == 'leaf' and child[2] == held)
        and not pinned(child, kind, fixed) then
        free = free + measure(child, kind, get)
        total = total + weigh(child)
      end
    end
    local room = measure(parent, kind, get) - (#parent[2] - 1)
    for _, child in ipairs(parent[2]) do
      room = room - (minimum(child, kind, cursor, least, wanted) - 1)
    end
    for _, fault in ipairs(faults) do
      lines[#lines + 1] = ('%s: %s at %d: shares %s')
        :format(section, name, cells, fault)
    end
    if moved and fits and (keep or room >= 0 and free ~= total
      and (cursor or free < total)) then
      graded = graded + 1
      local w, h = table.concat(want, ' '), table.concat(have, ' ')
      if w ~= h then
        lines[#lines + 1] = ('%s: %s at %d differ: nvim %s, shares %s')
          :format(section, name, cells, w, h)
      end
    end
  end
  if not sections[section] then
    order[#order + 1] = section
  end
  sections[section] = (sections[section] or 0) + graded
end
local function open(win, dir)
  return api.nvim_open_win(0, false, { split = dir, win = win })
end
local function beside(count)
  local held = api.nvim_get_current_win()
  local wins, last = {}, held
  for at = 1, count do
    last = open(last, 'right')
    wins[at] = last
  end
  return held, wins
end
for _, wanted in ipairs({ 1, 20, 40 }) do
  for _, least in ipairs({ 0, 1, 3 }) do
    for count = 2, 6 do
      for pick = 1, count do
        compare('a row, the cursor in each window',
          ('%d windows, the cursor in %d, winwidth %d, least %d')
            :format(count, pick, wanted, least), {
          options = { wanted = wanted, least = least },
          make = function()
            local held, wins = beside(count)
            return held, wins[pick]
          end,
        })
      end
    end
  end
end
for _, least in ipairs({ 0, 1, 3 }) do
  for count = 2, 7 do
    compare('a row evened beside it', ('%d windows, least %d')
      :format(count, least), {
      options = { least = least },
      make = function()
        return (beside(count))
      end,
    })
  end
end
local function nested(shape)
  return function()
    local held, wins = beside(1)
    local a = wins[1]
    local b = open(a, 'right')
    local named = { A = a, B = b }
    if shape == 'l10' then
      named.C = open(b, 'below')
      named.D = open(b, 'right')
    elseif shape == 'l11' then
      named.C = open(b, 'below')
      named.D = open(named.C, 'right')
    else
      local e = open(b, 'right')
      named.C = open(b, 'below')
      named.D = open(named.C, 'right')
      named.E = e
    end
    return held, named
  end
end
local shapes = {
  { 'l10', 'tree | A | ((B | D) over C)' },
  { 'l11', 'tree | A | (B over (C | D))' },
  { 'p2', 'tree | A | (B over (C | D)) | E' },
}
for _, shape in ipairs(shapes) do
  for _, least in ipairs({ 0, 1, 3 }) do
    compare('a nested split evened beside it',
      ('%s, least %d'):format(shape[2], least), {
      options = { least = least },
      make = function()
        return (nested(shape[1])())
      end,
    })
    for _, wanted in ipairs({ 1, 20, 40 }) do
      for _, which in ipairs({ 'A', 'B', 'C', 'D', 'E' }) do
        if which ~= 'E' or shape[1] == 'p2' then
          compare('a nested split, the cursor in each window',
            ('%s, the cursor in %s, winwidth %d, least %d')
              :format(shape[2], which, wanted, least), {
            options = { wanted = wanted, least = least },
            make = function()
              local held, named = nested(shape[1])()
              return held, named[which]
            end,
          })
        end
      end
    end
  end
end
for _, least in ipairs({ 0, 1, 3 }) do
  for _, wanted in ipairs({ 1, 20 }) do
    for _, place in ipairs({ 1, 2, 3 }) do
      compare('a window holding its width',
        ('the window at %d of 3 held at 40, winwidth %d, least %d')
          :format(place, wanted, least), {
        options = { wanted = wanted, least = least },
        make = function()
          local held, wins = beside(3)
          return held, wanted > 1 and wins[place % 3 + 1] or nil,
            { [wins[place]] = 40 }
        end,
      })
    end
    for _, both in ipairs({ true, false }) do
      compare('a column holding a window that holds its width',
        ('the column over %s, winwidth %d, least %d'):format(
          both and 'two held windows' or 'one held window', wanted, least), {
        options = { wanted = wanted, least = least },
        make = function()
          local held, wins = beside(3)
          local under = open(wins[1], 'below')
          local pins = { [wins[1]] = 40 }
          if both then
            pins[under] = 40
          end
          return held, wanted > 1 and wins[2] or nil, pins
        end,
      })
    end
  end
end
local around = 'held and fixed windows anywhere in the row'
for _, least in ipairs({ 0, 1, 3 }) do
  for _, wanted in ipairs({ 1, 20 }) do
    local function shape(label, make)
      compare(around, ('%s, winwidth %d, least %d'):format(label, wanted,
        least), { options = { wanted = wanted, least = least }, make = make })
    end
    shape('held first, B pinned at 40', function()
      local held, wins = beside(2)
      return held, wanted > 1 and wins[2] or nil, { [wins[1]] = 40 }
    end)
    shape('B pinned at 40 before held', function()
      local b = api.nvim_get_current_win()
      local held = open(b, 'right')
      local c = open(held, 'right')
      return held, wanted > 1 and c or nil, { [b] = 40 }
    end)
    shape('a column of two pinned at 40 over a free one', function()
      local held, wins = beside(2)
      local under = open(wins[1], 'below')
      open(under, 'below')
      return held, wanted > 1 and wins[2] or nil,
        { [wins[1]] = 40, [under] = 40 }
    end)
    for _, again in ipairs({ false, true }) do
      shape(('the cursor in a window pinned at 12%s'):format(
        again and ', set to 12 again' or ''), function()
        local held, wins = beside(3)
        return held, wins[1], { [wins[1]] = 12 }, again
      end)
    end
    for pick = 0, wanted > 1 and 3 or 0 do
      shape(('held on the right, the cursor in %d'):format(pick), function()
        local first = api.nvim_get_current_win()
        local second = open(first, 'right')
        local third = open(second, 'right')
        local held = open(third, 'right')
        return held, ({ first, second, third })[pick]
      end)
    end
    shape('the cursor in a window below the row', function()
      local held = beside(3)
      return held, api.nvim_open_win(0, false, { split = 'below', win = -1 })
    end)
  end
end
local narrowed = 'a held window keeping its width as the row narrows'
local stepped, jumps = {}, { 70, 40, 60, 30, 70, 20, 50, 14, 66, 12 }
for size = 70, 12, -1 do
  stepped[#stepped + 1] = size
end
for _, least in ipairs({ 0, 1 }) do
  for _, wanted in ipairs({ 1, 20, 60 }) do
    local function shape(label, widths, pick)
      local function narrow(how, steps)
        compare(narrowed, ('%s, %s, winwidth %d, least %d'):format(label,
          how, wanted, least), {
          options = { wanted = wanted, least = least },
          at = steps,
          make = function()
            local held, wins = beside(#widths + 1)
            local pins = {}
            for at, cells in ipairs(widths) do
              if cells then
                pins[wins[at]] = cells
              end
            end
            return held, wins[pick == 'free' and #wins or pick], pins
          end,
        })
      end
      narrow('stepped', stepped)
      narrow('jumping', jumps)
      -- a size laid out alone is shared with no size noted, where nvim's
      -- last <C-w>= left each fixed window at its width
      for size = 70, 12, -1 do
        narrow('alone', { size })
      end
    end
    shape('the cursor in B pinned at 12', { 12 }, 1)
    shape('B and C pinned, the cursor in B', { 12, 10 }, 1)
    shape('B and C pinned, the cursor in C', { 12, 10 }, 2)
    shape('B pinned, the cursor in the free one', { 12 }, 'free')
    shape('nothing pinned, the cursor in the free one', {}, 'free')
    shape('C pinned at 12, the cursor in the free B', { false, 12 }, 1)
  end
end
for _, bar in ipairs({ '', '%f' }) do
  for _, status in ipairs({ 0, 2, 3 }) do
    for _, least in ipairs({ 0, 1, 3 }) do
      for count = 2, 5 do
        for pick = 0, count do
          compare(bar == '' and 'stacked windows' or 'stacked windows under a winbar',
            ('%d rows, the cursor in %d, laststatus %d, least %d')
              :format(count, pick, status, least), {
            row = false,
            options = { least = least, wanted = pick > 0 and 5 or 1,
              laststatus = status, winbar = bar },
            make = function()
              local held = api.nvim_get_current_win()
              local wins, last = {}, held
              for at = 1, count do
                last = open(last, 'above')
                wins[at] = last
              end
              return held, pick > 0 and wins[pick] or nil
            end,
          })
        end
      end
    end
  end
end
local out = {}
for _, section in ipairs(order) do
  out[#out + 1] = ('%s: %d graded'):format(section, sections[section])
end
for _, line in ipairs(lines) do
  out[#out + 1] = line
end
local checked = 0
for _, section in ipairs(order) do
  checked = checked + sections[section]
end
out[#out + 1] = ('%d of %d differ'):format(#lines, checked)
return table.concat(out, '\n')"
        };
    }

    /// Runs `shares_against_nvim_lua!` for `section` alone, in the
    /// `--embed` engine the editor starts, and returns its report. That
    /// engine moves its layout when `'lines'` is set, where `nvim -l` keeps
    /// it, so a column of windows is graded there with no UI attached.
    fn against_nvim(section: &str) -> String {
        use crate::process::{Engine, EngineConfig};
        let mut engine = Engine::spawn(EngineConfig::isolated()).expect("nvim runs");
        let (tx, rx) = std::sync::mpsc::sync_channel::<view_core::msg::Msg>(256);
        std::thread::spawn(move || while rx.recv().is_ok() {});
        let (_pump, _cutover) = engine.start_pump(tx);
        let chunk = concat!(spread_shares_lua!(), "\n", shares_against_nvim_lua!());
        let report = engine
            .handle
            .request_timeout(
                "nvim_exec_lua",
                vec![Value::from(chunk), Value::Array(vec![Value::from(section)])],
                Duration::from_secs(600),
            )
            .expect("the harness runs");
        report.as_str().expect("a report").to_owned()
    }

    /// Asserts that `section` graded at least one size and that `shares`
    /// gave every window of every graded size what nvim's held `<C-w>=`
    /// gave it.
    fn shares_as_nvim(section: &str) {
        let report = against_nvim(section);
        let graded = report
            .lines()
            .next()
            .and_then(|line| line.strip_prefix(section))
            .and_then(|line| line.strip_prefix(": "))
            .and_then(|line| line.strip_suffix(" graded"))
            .and_then(|count| count.parse::<u32>().ok());
        assert!(graded.is_some_and(|count| count > 0), "{report}");
        assert!(
            report
                .lines()
                .last()
                .is_some_and(|line| line.starts_with("0 of ")),
            "{report}"
        );
    }

    /// A row of two to six windows beside a held one, the cursor in each,
    /// at a `'winwidth'` of 1, 20 and 40.
    #[test]
    fn a_row_shares_as_nvim_evens_it_from_the_cursor() {
        shares_as_nvim("a row, the cursor in each window");
    }

    /// A row of two to seven level windows beside a held one.
    #[test]
    fn a_level_row_shares_as_nvims_own_even_split_shares() {
        shares_as_nvim("a row evened beside it");
    }

    /// A row holding a nested split, evened beside it.
    #[test]
    fn a_nested_split_shares_as_nvim_evens_it_beside_it() {
        shares_as_nvim("a nested split evened beside it");
    }

    /// A row holding a nested split, the cursor in each window of it. The
    /// cursor's kid widens by what the `'winwidth'` adds to the kid's own
    /// minimum, which a wider window beside the cursor's can already
    /// cover.
    #[test]
    fn a_nested_split_shares_as_nvim_evens_it_from_the_cursor() {
        shares_as_nvim("a nested split, the cursor in each window");
    }

    /// A row with a window holding its width keeps that width.
    #[test]
    fn a_window_holding_its_width_keeps_it_as_nvim_keeps_it() {
        shares_as_nvim("a window holding its width");
    }

    /// A column holding a window that holds its width keeps the column's
    /// width, as nvim reads a column holding any such window.
    #[test]
    fn a_column_holding_a_held_window_keeps_its_width_as_nvim_keeps_it() {
        shares_as_nvim("a column holding a window that holds its width");
    }

    /// A row with the held window on the right, windows holding their
    /// width before and after it, a column of them over a free window, the
    /// cursor in one of them, and the cursor in a window below the row.
    #[test]
    fn held_and_fixed_windows_anywhere_share_as_nvim_evens_them() {
        shares_as_nvim("held and fixed windows anywhere in the row");
    }

    /// A held window keeping its 30 columns while the row narrows to 12,
    /// a column at a time and in jumps between widths with room for the
    /// cursor window's `'winwidth'` and widths without it, beside windows
    /// holding their width and a free one, the cursor in each of them but
    /// the held one, at a `'winwidth'` of 1, 20 and 60.
    #[test]
    fn a_held_window_keeping_its_width_as_the_row_narrows_shares_as_nvim_evens_it() {
        shares_as_nvim("a held window keeping its width as the row narrows");
    }

    /// A column of windows above a held one, under `'laststatus'` 0, 2
    /// and 3, at every number of rows from 80 to 20.
    #[test]
    fn stacked_windows_share_as_nvim_evens_them() {
        shares_as_nvim("stacked windows");
    }

    /// Stacked windows under a winbar, which every window counts in its
    /// height and its minimum.
    #[test]
    fn stacked_windows_under_a_winbar_share_as_nvim_evens_them() {
        shares_as_nvim("stacked windows under a winbar");
    }

    /// The cursor's kid takes what the `'winwidth'` adds to its own
    /// minimum: a column of a two-window row over the cursor's window
    /// already needs 4 of the 21 cells the cursor's window needs.
    #[test]
    fn the_cursors_kid_widens_by_what_the_winwidth_adds_to_its_minimum() {
        let sizes = run_shares(
            "local kids = {
  { weight = 32, windows = 1, floor = 1 },
  { weight = 33, windows = 1, floor = 1 },
  { weight = 64, windows = 2, floor = 3, extra = 17 },
}
io.write(table.concat(shares(kids, 69, 1, 3, 20, true), ' '))",
        );
        assert_eq!(sizes, "17 17 35");
    }

    /// In a row too narrow for every window to keep its size, the window
    /// being set ahead of a window holding its width keeps its size, the
    /// one after it gives up what is short, and the others keep the
    /// minimum.
    #[test]
    fn a_cramped_row_shrinks_the_window_holding_its_width_first() {
        let sizes = run_shares(
            "local kids = {
  { weight = 30, windows = 1, held = true, fixed = true },
  { weight = 40, windows = 1, fixed = true },
  { weight = 50, windows = 1 },
}
io.write(table.concat(shares(kids, 60, 1), ' '))",
        );
        assert_eq!(sizes, "30 29 1");
    }

    /// A window holding its width that stands before the window being set
    /// keeps its size first, as nvim's `<C-w>=` keeps fixed frames in the
    /// row's order, and the window being set gives up what is short.
    #[test]
    fn a_fixed_window_before_the_window_being_set_keeps_its_size_first() {
        let sizes = run_shares(
            "local kids = {
  { weight = 40, windows = 1, fixed = true },
  { weight = 30, windows = 1, held = true, fixed = true },
  { weight = 50, windows = 1 },
}
io.write(table.concat(shares(kids, 60, 1), ' '))",
        );
        assert_eq!(sizes, "40 19 1");
    }

    /// Under a `'winminwidth'` of 0 a cramped row leaves windows at no
    /// columns, the free one first, as nvim's `<C-w>=` run from the held
    /// window lays them out.
    #[test]
    fn a_cramped_row_leaves_windows_at_nothing_at_no_minimum() {
        let sizes = run_shares(
            "local kids = {
  { weight = 30, windows = 1, held = true, fixed = true, floor = 0 },
  { weight = 40, windows = 1, fixed = true, floor = 0 },
  { weight = 50, windows = 1, floor = 0 },
}
io.write(table.concat(shares(kids, 31, 0), ' '))",
        );
        assert_eq!(sizes, "30 1 0");
    }

    /// A window holding its width with the cursor in it widens until it and
    /// its separator take the `'winwidth'`, before the others share, as
    /// nvim's `<C-w>=` widens it.
    #[test]
    fn a_fixed_window_holding_the_cursor_widens_to_the_winwidth() {
        let sizes = run_shares(
            "local kids = {
  { weight = 30, windows = 1, held = true, fixed = true },
  { weight = 12, windows = 1, fixed = true, extra = 19, sep = 1 },
  { weight = 40, windows = 1 },
  { weight = 40, windows = 1 },
}
io.write(table.concat(shares(kids, 100, 1, nil, 20, true), ' '))",
        );
        assert_eq!(sizes, "30 19 26 25");
    }

    /// A bare set of a window's size compiles none of the sharing.
    #[test]
    fn a_bare_set_carries_none_of_the_sharing() {
        assert!(!SET_WINDOW_SIZE_CHUNK.contains("local function shares("));
        assert!(SPREAD_WINDOW_SIZE_CHUNK.contains("local function shares("));
    }

    /// A column holds its width when any window in it does, and a row only
    /// when every window in it does.
    #[test]
    fn a_column_holds_its_width_when_any_window_in_it_does() {
        let held = run_shares(
            "local top = vim.api.nvim_get_current_win()
vim.cmd('split')
local under = vim.api.nvim_get_current_win()
vim.wo[top].winfixwidth = true
local pair = { { 'leaf', top }, { 'leaf', under } }
io.write(tostring(pinned({ 'col', pair }, 'row', 'winfixwidth')), ' ',
  tostring(pinned({ 'row', pair }, 'row', 'winfixwidth')))",
        );
        assert_eq!(held, "true false");
    }

    /// Windows that are not as wide as each other share in proportion to
    /// their sizes, each in turn taking its rounded share of what is left.
    #[test]
    fn uneven_windows_share_in_proportion_to_their_sizes() {
        assert_eq!(shares(&[(30, 1), (28, 1), (29, 1)], 108), [37, 35, 36]);
        assert_eq!(shares(&[(30, 1), (28, 1), (29, 1)], 72), [25, 23, 24]);
    }

    /// A shrink of windows standing as nvim's `<C-w>=` leaves them shares
    /// by count; a grow of the same windows, and a shrink of windows a
    /// cell apart the other way round, share in proportion.
    #[test]
    fn only_a_shrink_of_level_windows_shares_by_count() {
        let level = [(21, 1), (21, 1), (21, 1), (22, 1), (21, 1)];
        assert_eq!(shares(&level, 49), [10, 10, 10, 10, 9]);
        assert_eq!(shares(&level, 137), [27, 27, 27, 29, 27]);
        assert_eq!(shares(&[(54, 1), (55, 1)], 81), [40, 41]);
    }

    /// Windows standing a cell apart share a shrink as nvim's `<C-w>=` run
    /// from the cursor's window shares it, that window first taking its
    /// `'winwidth'`.
    #[test]
    fn level_windows_share_a_shrink_as_evened_from_the_cursor() {
        let sizes = run_shares(
            "local kids = {}
for at = 1, 5 do
  kids[at] = { weight = at == 5 and 22 or 21, windows = 1 }
end
io.write(table.concat(shares(kids, 49, 1, 5, 20, false), ' '))",
        );
        assert_eq!(sizes, "7 7 8 7 20");
    }

    /// Windows standing both as an even share and as one from the cursor's
    /// window share a narrowing as nvim's `<C-w>=` from that window does:
    /// it keeps its `'winwidth'`.
    #[test]
    fn windows_even_from_either_share_a_narrowing_from_the_cursor() {
        let sizes = run_shares(
            "local kids = {
  { weight = 35, windows = 1 },
  { weight = 35, windows = 1 },
}
io.write(table.concat(shares(kids, 31, 1, 2, 20, false), ' '))",
        );
        assert_eq!(sizes, "11 20");
    }

    /// Uneven windows in a row too short for the widths its fixed windows
    /// keep share what is left as nvim's `<C-w>=` from the cursor's window
    /// does: it keeps its `'winwidth'`.
    #[test]
    fn a_row_its_fixed_windows_run_short_shares_from_the_cursor() {
        let sizes = run_shares(
            "local kids = {
  { weight = 21, windows = 1 },
  { weight = 31, windows = 1, fixed = true },
  { weight = 18, windows = 1, fixed = true, held = true },
  { weight = 31, windows = 1 },
}
io.write(table.concat(shares(kids, 58, 1, 4, 20, false), ' '))",
        );
        assert_eq!(sizes, "1 31 6 20");
    }

    /// A resize back to the cells the windows held before returns each
    /// its own size, the level ones included, which an even split by
    /// count would move.
    #[test]
    fn a_resize_back_returns_every_window_its_size() {
        let level = [(22, 1), (21, 1), (21, 1), (21, 1), (21, 1)];
        assert_eq!(shares(&level, 106), [22, 21, 21, 21, 21]);
        assert_eq!(shares(&[(30, 1), (28, 1), (29, 1)], 87), [30, 28, 29]);
    }

    /// Where a config evened the windows out from the window the cursor
    /// stands in, that window takes the share its `'winwidth'` gives it
    /// and the others share what is left, as `<C-w>=` run there does.
    #[test]
    fn the_cursors_window_takes_the_share_its_winwidth_gives() {
        let sizes = |current: u32| {
            run_shares(&format!(
                "local kids = {{}}
for at = 1, 5 do
  kids[at] = {{ weight = 25, windows = 1 }}
end
io.write(table.concat(shares(kids, 106, 1, {current}, 20, true), ' '))"
            ))
        };
        assert_eq!(sizes(1), "22 21 21 21 21");
        assert_eq!(sizes(3), "21 21 22 21 21");
    }

    /// Windows standing as `<C-w>=` from the cursor's window laid them
    /// out, its `'winwidth'` widening that window past an even share, or
    /// standing level, are laid out from that window at the new size, that
    /// window first taking its `'winwidth'`.
    #[test]
    fn a_layout_evened_from_the_cursors_window_is_evened_from_it_again() {
        let sizes = |weights: [u32; 2], free: u32| {
            run_shares(&format!(
                "local kids = {{ {{ weight = {}, windows = 1 }},
  {{ weight = {}, windows = 1 }} }}
io.write(table.concat(shares(kids, {free}, 1, 1, 60, false), ' '))",
                weights[0], weights[1]
            ))
        };
        assert_eq!(sizes([60, 51], 61), "60 1");
        assert_eq!(sizes([60, 1], 111), "60 51");
        assert_eq!(sizes([56, 55], 61), "60 1");
    }

    /// A window holding `winfixwidth` keeps the width the bridge noted
    /// before a terminal resize that a config evened out, so a shrink that
    /// took its columns and a resize back return it, as a resize no config
    /// evens returns it. The tree is set to its share at each size, as
    /// view sets it once it hears the resize.
    #[test]
    fn a_held_window_keeps_its_width_through_a_resize_a_config_evens() {
        let script = HELD_THROUGH_EVENED_RESIZE
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK);
        assert_eq!(
            run_lua(&script),
            "47 79 30 | 47 20 28 | 28 37 30 | 47 79 30"
        );
        let unevened = script.replace("vim.cmd('wincmd =')", "");
        assert_eq!(
            run_lua(&unevened),
            "47 79 30 | 47 18 30 | 28 37 30 | 47 79 30"
        );
    }

    /// A column of two windows holding `winfixwidth` keeps the width the
    /// bridge noted before a terminal resize a config evened out, as a
    /// single window holding its width keeps it.
    #[test]
    fn a_held_column_keeps_its_width_through_a_resize_a_config_evens() {
        let script = HELD_THROUGH_EVENED_RESIZE
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK)
            .replace(
                "vim.wo[held].winfixwidth = true\n",
                "vim.wo[held].winfixwidth = true\n\
                 vim.api.nvim_set_current_win(held)\n\
                 vim.cmd('split')\nvim.wo.winfixwidth = true\n",
            );
        assert_eq!(
            run_lua(&script),
            "47 79 30 30 | 47 20 28 28 | 28 37 30 30 | 47 79 30 30"
        );
    }

    /// A window holding `winfixwidth` that the config's own `VimResized`
    /// handler sets to a width of its own keeps that width through view's
    /// set of the tree, as it keeps it in nvim with no view.
    #[test]
    fn a_held_window_a_config_sizes_on_the_resize_keeps_that_width() {
        let script = HELD_THROUGH_EVENED_RESIZE
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK)
            .replace(
                "vim.cmd('wincmd =')",
                "vim.api.nvim_win_set_width(held, 35)",
            )
            // one VimResized for each resize, as a terminal's resize sends,
            // and the WinResized nvim sends once a layout is drawn and after
            // view's set of the tree, which a headless nvim never sends
            .replace(
                "local seen = { widths() }\n",
                "vim.api.nvim_exec_autocmds('WinResized', {})\nlocal seen = { widths() }\n",
            )
            .replace("vim.o.columns, vim.o.lines = 97, 26", "vim.o.columns = 97")
            .replace(
                "seen[3] = widths()\n",
                "seen[3] = widths()\nvim.api.nvim_exec_autocmds('WinResized', {})\n",
            )
            .replace(
                "vim.o.columns, vim.o.lines = 158, 30\nset(",
                "vim.o.columns = 158\nset(",
            );
        assert_eq!(
            run_lua(&script),
            "47 79 30 | 47 13 35 | 28 32 35 | 47 74 35"
        );
    }

    /// A window holding `winfixwidth` that nvim widens to make room for
    /// the config's own `VimResized` handler narrowing the window beside
    /// it keeps its noted width through view's set of the tree: the sizes
    /// alone read the same as a handler widening the held window itself.
    #[test]
    fn a_held_window_nvim_moves_for_a_set_of_another_keeps_its_noted_width() {
        let script = HELD_THROUGH_EVENED_RESIZE
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK)
            .replace(
                "vim.cmd('wincmd =')",
                "vim.api.nvim_win_set_width(vim.fn.win_getid(2), 40)",
            )
            .replace(
                "local seen = { widths() }\n",
                "vim.api.nvim_exec_autocmds('WinResized', {})\nlocal seen = { widths() }\n",
            )
            .replace("vim.o.columns, vim.o.lines = 97, 26", "vim.o.columns = 97")
            .replace(
                "seen[3] = widths()\n",
                "seen[3] = widths()\nvim.api.nvim_exec_autocmds('WinResized', {})\n",
            )
            .replace(
                "vim.o.columns, vim.o.lines = 158, 30\nset(",
                "vim.o.columns = 158\nset(",
            );
        assert_eq!(
            run_lua(&script),
            "47 79 30 | 25 40 30 | 28 37 30 | 47 79 30"
        );
    }

    /// A config's `VimResized` handler that sets a window holding
    /// `winfixwidth`, or one beside it, through the API or through an Ex
    /// command run in that window or naming it by its number, a call that
    /// moves no size beside it: the window it set keeps the size it set,
    /// and one nvim moved to make room keeps its noted size, through view's
    /// set of the tree at each size. A handler that raises `'winwidth'`
    /// leaves the spread sharing by the `'winwidth'` from before it ran.
    #[test]
    fn a_window_a_handler_sizes_is_read_by_every_spelling_of_the_set() {
        let run = |handler: &str| {
            run_lua(
                &HANDLER_SPELLINGS
                    .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
                    .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK)
                    .replace("@HANDLER@", handler),
            )
        };
        let held = "47 79 30 | 47 25 23 | 28 44 23 | 28 98 30 | 47 79 30";
        let free = "47 79 30 | 25 40 30 | 28 37 30 | 28 40 88 | 47 79 30";
        for (handler, expected) in [
            ("vim.api.nvim_win_set_width(held, n())", held),
            ("vim.fn.win_execute(held, 'vertical resize ' .. n())", held),
            (
                "vim.api.nvim_win_call(held, function() vim.cmd(n() .. 'wincmd |') end)",
                held,
            ),
            (
                "vim.api.nvim_win_call(held, function() \
                 vim.cmd.resize({ n(), mods = { vertical = true } }) end)",
                held,
            ),
            ("vim.cmd('vertical 3resize ' .. n())", held),
            (
                "vim.api.nvim_win_call(a, vim.fn.winsaveview) \
                 vim.cmd('vertical 3resize ' .. n())",
                held,
            ),
            ("vim.fn.win_execute(a, 'vertical 3resize ' .. n())", held),
            (
                "vim.api.nvim_win_call(a, function() \
                 vim.cmd('vertical 3resize ' .. n()) end)",
                held,
            ),
            ("vim.api.nvim_win_set_width(a, 40)", free),
            (
                "vim.api.nvim_win_call(a, vim.fn.winsaveview) \
                 vim.api.nvim_win_set_width(a, 40)",
                free,
            ),
            ("vim.cmd('vertical resize 40')", free),
            ("vim.fn.win_execute(a, 'vertical resize 40')", free),
            (
                "vim.api.nvim_win_call(a, function() vim.cmd('40wincmd |') end)",
                free,
            ),
        ] {
            assert_eq!(run(handler), expected, "{handler}");
        }
        for mixed in [
            "vim.api.nvim_win_set_width(a, 40) vim.cmd('vertical 3resize ' .. n())",
            "vim.api.nvim_win_set_width(a, 40) \
             vim.fn.win_execute(a, 'exe \"vertical 3resize \" .. ' .. n())",
        ] {
            assert_eq!(
                run(mixed),
                "47 79 30 | 25 47 23 | 28 44 23 | 28 98 30 | 47 79 30",
                "{mixed}"
            );
        }
        assert_eq!(
            run("vim.o.winwidth = 40"),
            "47 79 30 | 25 40 30 | 28 37 30 | 28 98 30 | 47 79 30"
        );
        // an Ex command run through `:execute` is parsed by no wrap, so the
        // set reads by the sizes, as Vimscript's own win_execute() reads
        assert_eq!(
            run("vim.fn.win_execute(a, 'exe \"vertical resize 40\"')"),
            "47 79 30 | 25 40 30 | 28 37 30 | 28 40 88 | 47 21 88"
        );
    }

    /// A spread with room, a window holding `winfixwidth` set wider by
    /// hand, then a spread where the row runs short: the tree keeps its
    /// share and the held window stands at the width the spread with room
    /// left it, and nvim's own `<C-w>=` there keeps the tree at the share
    /// the spread gave, as nvim keeps the sizes a spread sets.
    #[test]
    fn a_held_window_stands_where_the_last_spread_with_room_left_it() {
        let script = HELD_THROUGH_EVENED_RESIZE
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK)
            .replace("set_width(held, 30)", "set_width(held, 6)")
            .replace("vim.o.columns, vim.o.lines = 97, 26", "vim.o.columns = 34")
            .replace(
                "set(0, 1, tree, 28, vim.NIL)",
                "set(0, 1, tree, 3, vim.NIL)",
            )
            .replace(
                "vim.o.columns, vim.o.lines = 158, 30\n\
                 set(0, 2, tree, 47, vim.NIL)\nseen[4] = widths()\n",
                "vim.api.nvim_win_set_width(held, 10)\nseen[4] = widths()\n\
                 vim.o.columns = 23\nset(0, 2, tree, 3, vim.NIL)\n\
                 seen[5] = widths()\nvim.cmd('wincmd =')\nseen[6] = widths()\n",
            );
        assert_eq!(
            run_lua(&script),
            "47 103 6 | 11 20 1 | 3 28 1 | 3 19 10 | 3 17 1 | 3 19 0"
        );
    }

    /// A window holding `winfixwidth` that nvim never evened with room for
    /// it keeps the width it stood at, less the cells the row lacks, where
    /// the row runs short, since nvim keeps no size for its frame to lay it
    /// out at.
    #[test]
    fn a_held_window_nvim_never_evened_keeps_its_width_where_the_row_runs_short() {
        let script = HELD_THROUGH_EVENED_RESIZE
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK)
            .replace("  vim.cmd('wincmd =')\n", "")
            .replace("set_width(held, 30)", "set_width(held, 6)")
            .replace("vim.o.columns, vim.o.lines = 97, 26", "vim.o.columns = 23")
            .replace(
                "set(0, 1, tree, 28, vim.NIL)",
                "set(0, 1, tree, 3, vim.NIL)",
            )
            .replace(
                "vim.o.columns, vim.o.lines = 158, 30\n\
                 set(0, 2, tree, 47, vim.NIL)\nseen[4] = widths()\n",
                "",
            );
        assert_eq!(run_lua(&script), "47 103 6 | 19 1 1 | 3 15 3");
    }

    /// A window holding `winfixwidth` that nvim lays out at no columns
    /// where the row runs short stands as nvim's own `<C-w>=` lays it out
    /// there: at one cell as the last window of the row given what the row
    /// leaves, and at none under a `'winminwidth'` of 0.
    #[test]
    fn a_held_window_nvim_lays_out_at_nothing_stands_as_nvim_lays_it_out() {
        let laid = |at: &str| {
            run_lua(
                &HELD_LAID_AT_NOTHING
                    .replace("@AT@", at)
                    .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
                    .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK),
            )
        };
        assert_eq!(laid("60, 22, 2, 1, 3, 2, 30"), "2 46 10 | 2 17 1 | 2 18 0");
        assert_eq!(laid("27, 21, 5, 0, 2, 3, 10"), "5 0 20 | 5 0 14 | 5 0 14");
    }

    /// A tree held at `share` columns, a window holding `winfixwidth` at
    /// 10 as window `held`, the cursor in window `cursor`, under a
    /// `'winminwidth'` of `least`: a spread of the tree with room at `wide`
    /// columns, the held window set to `by_hand`, then a spread at
    /// `narrow`, where the row runs short; writes the widths after each
    /// spread and after nvim's own `<C-w>=`.
    const HELD_LAID_AT_NOTHING: &str = "\
local wide, narrow, share, least, held, cursor, by_hand = @AT@
local function widths()
  local out = {}
  for n = 1, vim.fn.winnr('$') do
    out[n] = vim.fn.winwidth(n)
  end
  return table.concat(out, ' ')
end
vim.o.columns, vim.o.lines = wide, 30
vim.o.winminwidth = least
assert(loadstring([==[@BRIDGE@]==]))(0, 0)
local set = assert(loadstring([==[@SPREAD@]==]))
vim.cmd('vsplit | vsplit')
local tree = vim.fn.win_getid(1)
held = vim.fn.win_getid(held)
vim.wo[tree].winfixwidth = true
vim.wo[held].winfixwidth = true
for _ = 1, 2 do
  vim.api.nvim_win_set_width(tree, share)
  vim.api.nvim_win_set_width(held, 10)
end
vim.cmd(cursor .. 'wincmd w')
local seen = {}
set(0, 1, tree, share, vim.NIL)
seen[1] = widths()
vim.api.nvim_win_set_width(held, by_hand)
vim.o.columns = narrow
set(0, 2, tree, share, vim.NIL)
seen[2] = widths()
vim.cmd('wincmd =')
seen[3] = widths()
io.write(table.concat(seen, ' | '))";

    /// Under `splitkeep=screen` a spread on the height axis moves the
    /// cursor and the top line of the other windows only as its own sets
    /// move them: nvim's `<C-w>=` that reads the sizes, and the layout put
    /// back after it, leave every window's view where it stood.
    #[test]
    fn a_height_spread_under_splitkeep_screen_scrolls_only_as_its_sets_do() {
        let script = SCROLLED_SPREAD
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK);
        assert_eq!(
            run_lua(&script),
            "h9 top107 cur110 | h11 top208 cur210 | h6 top309 cur310\n\
             h12 top107 cur110 | h16 top211 cur213 | h8 top307 cur310\n\
             h5 top107 cur110 | h12 top204 cur212 | h5 top310 cur310\n\
             h24 top107 cur110 | h4 top223 cur226 | h8 top307 cur310\n"
        );
    }

    /// Three windows stacked over a long buffer under `splitkeep=screen`,
    /// the bottom one holding `winfixheight`, each scrolled to its own
    /// place, and a spread of that window to a fifth of the rows after
    /// each terminal resize; writes each window's height, top line and
    /// cursor line after each spread.
    const SCROLLED_SPREAD: &str = "\
vim.o.columns, vim.o.lines = 160, 40
vim.o.splitkeep = 'screen'
assert(loadstring([==[@BRIDGE@]==]))(0, 0)
local set = assert(loadstring([==[@SPREAD@]==]))
local lines = {}
for i = 1, 1000 do
  lines[i] = 'line ' .. i
end
vim.api.nvim_buf_set_lines(0, 0, -1, false, lines)
vim.cmd('split | split')
local wins = vim.api.nvim_tabpage_list_wins(0)
local panel = wins[3]
vim.wo[panel].winfixheight = true
for _ = 1, 2 do
  for at, size in ipairs({ 8, 20, 8 }) do
    vim.api.nvim_win_set_height(wins[at], size)
  end
end
for at, w in ipairs(wins) do
  vim.api.nvim_win_set_cursor(w, { 100 * at + 7, 0 })
  vim.api.nvim_win_call(w, function()
    vim.cmd('normal! zt3j')
  end)
end
vim.cmd('2wincmd w | redraw')
for step, rows in ipairs({ 30, 40, 26, 40 }) do
  vim.o.lines = rows
  vim.cmd('redraw')
  set(0, step, panel, vim.NIL, math.floor(rows * 0.2))
  vim.cmd('redraw')
  local out = {}
  for _, w in ipairs(wins) do
    local info = vim.fn.getwininfo(w)[1]
    out[#out + 1] = string.format('h%d top%d cur%d', info.height,
      info.topline, vim.api.nvim_win_get_cursor(w)[1])
  end
  io.write(table.concat(out, ' | ') .. '\\n')
end";

    /// A spread that leaves every window at its height, under the default
    /// `splitkeep`, leaves every window's view where it stood: nvim's
    /// `<C-w>=` that reads the sizes, and the layout put back after it,
    /// scroll no window the spread does not resize.
    #[test]
    fn a_height_spread_leaving_every_height_scrolls_no_window() {
        let script = UNMOVED_SPREAD
            .replace("@BRIDGE@", crate::nvim_api::REGISTER_BRIDGE_CHUNK)
            .replace("@SPREAD@", SPREAD_WINDOW_SIZE_CHUNK);
        assert_eq!(
            run_lua(&script),
            "h8 top150 cur150 | h20 top250 cur250 | h8 top350 cur350"
        );
    }

    /// Three windows stacked over a long buffer under the default
    /// `splitkeep`, the bottom one holding `winfixheight` at 8, each
    /// scrolled so its cursor stands on its top line, and a spread of that
    /// window to the 8 rows it holds; writes each window's height, top line
    /// and cursor line.
    const UNMOVED_SPREAD: &str = "\
vim.o.columns, vim.o.lines = 160, 40
vim.o.swapfile = false
assert(loadstring([==[@BRIDGE@]==]))(0, 0)
local set = assert(loadstring([==[@SPREAD@]==]))
local lines = {}
for i = 1, 1000 do
  lines[i] = 'line ' .. i
end
vim.api.nvim_buf_set_lines(0, 0, -1, false, lines)
vim.cmd('split | split')
local wins = vim.api.nvim_tabpage_list_wins(0)
vim.wo[wins[3]].winfixheight = true
for _ = 1, 2 do
  for at, size in ipairs({ 8, 20, 8 }) do
    vim.api.nvim_win_set_height(wins[at], size)
  end
end
for at, w in ipairs(wins) do
  vim.api.nvim_win_set_cursor(w, { 100 * at + 50, 0 })
  vim.api.nvim_win_call(w, function()
    vim.cmd('normal! zt')
  end)
end
vim.cmd('2wincmd w | redraw')
set(0, 1, wins[3], vim.NIL, 8)
vim.cmd('redraw')
local out = {}
for _, w in ipairs(wins) do
  local info = vim.fn.getwininfo(w)[1]
  out[#out + 1] = string.format('h%d top%d cur%d', info.height,
    info.topline, vim.api.nvim_win_get_cursor(w)[1])
end
io.write(table.concat(out, ' | '))";

    /// Lays out a tree held at 47 columns, a window beside it and one
    /// holding `winfixwidth` at 30, under the bridge and then a
    /// `VimResized` handler that evens the windows out, and writes the
    /// widths before, after nvim's own shrink to 97 columns and the
    /// handler, after view's set of the tree, and after a resize back.
    const HELD_THROUGH_EVENED_RESIZE: &str = "\
local function widths()
  local out = {}
  for n = 1, vim.fn.winnr('$') do
    out[n] = vim.fn.winwidth(n)
  end
  return table.concat(out, ' ')
end
vim.o.columns, vim.o.lines = 158, 30
assert(loadstring([==[@BRIDGE@]==]))(0, 0)
vim.cmd('vsplit')
vim.cmd('vsplit')
local tree, held = vim.fn.win_getid(1), vim.fn.win_getid(3)
vim.api.nvim_win_set_width(tree, 47)
vim.wo[tree].winfixwidth = true
vim.api.nvim_win_set_width(held, 30)
vim.wo[held].winfixwidth = true
vim.cmd('2wincmd w')
vim.api.nvim_create_autocmd('VimResized', { callback = function()
  vim.cmd('wincmd =')
end })
local set = assert(loadstring([==[@SPREAD@]==]))
local seen = { widths() }
vim.o.columns, vim.o.lines = 97, 26
seen[2] = widths()
set(0, 1, tree, 28, vim.NIL)
seen[3] = widths()
vim.o.columns, vim.o.lines = 158, 30
set(0, 2, tree, 47, vim.NIL)
seen[4] = widths()
io.write(table.concat(seen, ' | '))";

    /// Lays out a tree held at 47 columns, `a` beside it and `held`
    /// holding `winfixwidth` at 30, under the bridge and then a
    /// `VimResized` handler `@HANDLER@`, where `n()` is 30 less one for each
    /// 8 columns lost, and writes the widths before, after nvim's own
    /// shrink to 97 columns and the handler, after view's set of the tree,
    /// after a resize back and after view's set of the tree there. Each
    /// terminal resize sends one `WinResized`, which a headless nvim never
    /// sends.
    const HANDLER_SPELLINGS: &str = "\
local function widths()
  local out = {}
  for n = 1, vim.fn.winnr('$') do
    out[n] = vim.fn.winwidth(n)
  end
  return table.concat(out, ' ')
end
vim.o.columns, vim.o.lines = 158, 30
assert(loadstring([==[@BRIDGE@]==]))(0, 0)
vim.cmd('vsplit')
vim.cmd('vsplit')
local tree, a = vim.fn.win_getid(1), vim.fn.win_getid(2)
local held = vim.fn.win_getid(3)
vim.api.nvim_win_set_width(tree, 47)
vim.wo[tree].winfixwidth = true
vim.api.nvim_win_set_width(held, 30)
vim.wo[held].winfixwidth = true
vim.cmd('2wincmd w')
local function n()
  return 30 - math.floor((158 - vim.o.columns) / 8)
end
vim.api.nvim_create_autocmd('VimResized', { callback = function()
  @HANDLER@
end })
local set = assert(loadstring([==[@SPREAD@]==]))
vim.api.nvim_exec_autocmds('WinResized', {})
local seen = { widths() }
vim.o.columns = 97
seen[2] = widths()
vim.api.nvim_exec_autocmds('WinResized', {})
set(0, 1, tree, 28, vim.NIL)
seen[3] = widths()
vim.api.nvim_exec_autocmds('WinResized', {})
vim.o.columns = 158
seen[4] = widths()
vim.api.nvim_exec_autocmds('WinResized', {})
set(0, 2, tree, 47, vim.NIL)
seen[5] = widths()
io.write(table.concat(seen, ' | '))";

    /// A window the rounding leaves no cell keeps one, taken from the
    /// largest.
    #[test]
    fn a_window_rounded_to_nothing_takes_a_cell_from_the_largest() {
        assert_eq!(shares(&[(100, 1), (1, 1), (1, 1)], 10), [8, 1, 1]);
    }

    /// `tree | A | B` under `noequalalways`, `A` zoomed, then the tree
    /// closed and opened again in a new window: the second press, listing
    /// that window, reads it as the tree's and puts every window back at
    /// the width it had before the zoom.
    #[test]
    fn the_press_puts_the_layout_back_over_a_tree_opened_again() {
        assert_eq!(
            reopened_tree("press(0, 2, true, { { again, 30 } }, false)"),
            "30 29 59 | 1 116 1 | 30 87 1 | 30 29 59"
        );
    }
    /// The widths of `tree | A | B` under `noequalalways` before the zoom
    /// of `A`, zoomed, with the tree closed and opened again in a new window
    /// (`again`), and after `press`, the Lua of the second press.
    fn reopened_tree(press: &str) -> String {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
vim.o.equalalways = false
local function widths()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_width(win)
  end
  return table.concat(out, ' ')
end
local function tree()
  vim.cmd('topleft vertical new')
  local win = api.nvim_get_current_win()
  api.nvim_win_set_width(win, 30)
  vim.wo[win].winfixwidth = true
  return win
end
vim.cmd('vsplit')
api.nvim_win_set_width(0, 60)
local first = tree()
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { widths() }
press(0, 1, false, { { first, 30 } }, false)
seen[2] = widths()
api.nvim_win_close(first, true)
local again = tree()
seen[3] = widths()
@PRESS@
seen[4] = widths()
io.write(table.concat(seen, ' | '))"
            .replace("@PRESS@", press)
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        run_lua(&script)
    }

    /// The windows of the tree (holding both axes) beside what `build`
    /// makes from `A` (a `build` may close the tree), after `opts`, then
    /// `keys` from the window `build` leaves the cursor in: zoomed first and
    /// the zoom put back as a split ends it where `zoom` is set, the same
    /// keys alone where it is not.
    /// Each window reads `id:columnsxrows`, `F` for a float, its window-local
    /// winbar in brackets and its top line after `@`; then the current and
    /// the alternate window, the global winbar, `cmdheight`, the current
    /// window's `scroll`, `previewwindow` and `buftype`, `equalalways`, and
    /// the errors the keys and the
    /// press raised. `long()` makes every seventh line of the buffer longer
    /// than the screen is wide.
    fn split_after(opts: &str, build: &str, keys: &str, zoom: bool) -> String {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 160, 30
local function sizes()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    local bar = api.nvim_get_option_value('winbar', { scope = 'local', win = win })
    out[#out + 1] = win .. (api.nvim_win_get_config(win).relative == ''
      and '' or 'F') .. ':' .. api.nvim_win_get_width(win) .. 'x'
      .. api.nvim_win_get_height(win) .. (bar == '' and '' or '[' .. bar .. ']')
      .. '@' .. vim.fn.line('w0', win)
  end
  return table.concat(out, ' ') .. ' cur=' .. api.nvim_get_current_win()
    .. ' alt=' .. vim.fn.win_getid(vim.fn.winnr('#')) .. ' winbar='
    .. vim.go.winbar .. ' ch=' .. vim.o.cmdheight .. ' scroll=' .. vim.wo.scroll
    .. ' pvw=' .. tostring(vim.wo.previewwindow) .. ' bt=' .. vim.bo.buftype
    .. ' ea=' .. tostring(vim.o.equalalways)
end
vim.cmd('topleft vertical new')
local tree = api.nvim_get_current_win()
api.nvim_win_set_width(tree, 47)
vim.wo[tree].winfixwidth = true
vim.wo[tree].winfixheight = true
vim.cmd('wincmd l')
api.nvim_buf_set_lines(0, 0, -1, false, vim.split(string.rep('line\n', 60), '\n'))
vim.cmd('normal! 40G')
local function long()
  for i = 7, 60, 7 do
    api.nvim_buf_set_lines(0, i - 1, i, false, { string.rep('long ', 60) })
  end
end
@BUILD@
@OPTS@
local press = assert(loadstring([==[@ZOOM@]==]))
local surfaces = api.nvim_win_is_valid(tree) and { { tree, 47 } } or {}
if @ZOOMED@ then
  press(0, 1, false, surfaces, false)
end
local ok, err = pcall(vim.cmd, [==[@KEYS@]==])
local pressed, failed = true, nil
if @ZOOMED@ then
  pressed, failed = pcall(press, 0, 2, true, surfaces, true)
end
io.write(sizes() .. (ok and '' or ' ' .. tostring(err):match('E%d+'))
  .. (pressed and '' or ' press ' .. tostring(failed)))"
            .replace("@BUILD@", build)
            .replace("@OPTS@", opts)
            .replace("@ZOOMED@", if zoom { "true" } else { "false" })
            .replace("@KEYS@", keys)
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        run_lua(&script)
    }

    /// A split that ends a zoom is put back as the same split of the
    /// layout before the zoom: under each option nvim's split reads, from
    /// the zoomed window and from a window entered while the zoom stood,
    /// split to either side whatever `splitright` and `splitbelow` say,
    /// windows holding their width, a quickfix list holding its height, a
    /// global winbar, a winbar of the window's own, a tabpage with no
    /// surface, long lines under 'nowrap', the cursor taken past the new
    /// window and the new window moved to the far edge among them, another
    /// buffer or a short one in the new window, scrolled there by hand, an
    /// exchange that moves it from the window it was split from, the window
    /// split from floated or moved to another tabpage, `'splitkeep'`, and a
    /// close that leaves the cursor in a preview or quickfix window. Each
    /// window's own winbar, the alternate window, the top lines, the global
    /// winbar, `cmdheight` and `scroll` come out as the split alone leaves
    /// them. A split nvim alone refuses for want of room is closed, unless
    /// its close would hide changed text or a running job or unload its
    /// buffer, where it is kept and tiled.
    #[test]
    fn the_put_back_after_a_split_lays_out_as_the_same_split_with_no_zoom() {
        const ROW: &str = "vim.cmd('vsplit | vsplit | wincmd l | wincmd l | wincmd h | wincmd h')";
        const COL: &str = "vim.cmd('split | split | wincmd j | wincmd j | wincmd k')";
        const NOWRAP_COL: &str = "vim.wo.wrap = false long() vim.cmd('normal! 40G') \
                                  vim.cmd('split | split | wincmd j | wincmd j | wincmd k')";
        const NOWRAP_ROW: &str = "vim.wo.wrap = false long() vim.cmd('normal! 40G') \
                                  vim.cmd('vsplit | vsplit | wincmd l | wincmd l | wincmd h | wincmd h')";
        const NO_TREE: &str = "api.nvim_win_close(tree, true) \
                               vim.cmd('vsplit | split | wincmd l | vsplit')";
        const HELD: &str = "vim.cmd('rightbelow vsplit | vertical resize 30') \
                            vim.wo.winfixwidth = true vim.cmd('split') \
                            vim.wo.winfixwidth = true vim.cmd('wincmd h')";
        const LIST: &str = "vim.cmd('botright copen 3 | wincmd t | wincmd l')";
        const OTHER_ROW: &str = "local other = api.nvim_create_buf(true, false) \
                                 local text = {} for i = 1, 80 do \
                                 text[i] = 'other ' .. i .. string.rep(' long', i % 5 == 0 and 60 or 0) \
                                 end api.nvim_buf_set_lines(other, 0, -1, false, text) \
                                 api.nvim_buf_set_name(other, 'other') \
                                 local short = api.nvim_create_buf(true, false) \
                                 api.nvim_buf_set_lines(short, 0, -1, false, { 'a', 'b', 'c', 'd', 'e' }) \
                                 api.nvim_buf_set_name(short, 'short') \
                                 vim.cmd('vsplit | vsplit | wincmd l | wincmd l | wincmd h | wincmd h')";
        const NOEA: &str = "vim.o.equalalways = false";
        const NESTED_COL: &str = "vim.cmd('vsplit | split | split') vim.wo.winfixheight = true \
                                  vim.cmd('resize 3 | wincmd j')";
        let other_col = OTHER_ROW.replace(ROW, COL);
        let rows: &[(&str, &str, &str, &str)] = &[
            ("base vsplit", "", ROW, "vsplit"),
            ("base split", "", ROW, "split"),
            (
                "noequalalways vsplit",
                "vim.o.equalalways = false",
                ROW,
                "vsplit",
            ),
            (
                "noequalalways split",
                "vim.o.equalalways = false",
                ROW,
                "split",
            ),
            (
                "winwidth split entered",
                "vim.o.winwidth = 60",
                ROW,
                "wincmd l | split",
            ),
            (
                "splitright vsplit",
                "vim.o.splitright = true",
                ROW,
                "vsplit",
            ),
            ("held vsplit entered", "", HELD, "wincmd l | vsplit"),
            ("winbar split", "vim.o.winbar = '%f'", ROW, "split"),
            ("winbar vsplit", "vim.o.winbar = '%f'", COL, "vsplit"),
            ("own winbar split", "vim.wo.winbar = 'L'", ROW, "split"),
            (
                "own winbar split in a column",
                "vim.wo.winbar = 'L'",
                COL,
                "split",
            ),
            ("own winbar vsplit", "vim.wo.winbar = 'L'", ROW, "vsplit"),
            (
                "winbar set after the split",
                "",
                ROW,
                "split | setlocal winbar=L",
            ),
            (
                "winfixheight set after the split",
                "",
                COL,
                "split | setlocal winfixheight",
            ),
            ("rightbelow vsplit", "", ROW, "rightbelow vsplit"),
            ("belowright split", "", COL, "belowright split"),
            (
                "leftabove vsplit under splitright",
                "vim.o.splitright = true",
                ROW,
                "leftabove vsplit",
            ),
            (
                "aboveleft split under splitbelow",
                "vim.o.splitbelow = true",
                COL,
                "aboveleft split",
            ),
            (
                "noequalalways rightbelow vsplit",
                "vim.o.equalalways = false",
                ROW,
                "rightbelow vsplit",
            ),
            ("botright vsplit", "", ROW, "botright vsplit"),
            (
                "back in the window split from",
                "",
                ROW,
                "vsplit | wincmd p",
            ),
            ("cmdheight 2 split", "vim.o.cmdheight = 2", COL, "split"),
            ("no tree vsplit", "", NO_TREE, "vsplit"),
            ("no tree split", "", NO_TREE, "split"),
            (
                "no tree noequalalways split",
                "vim.o.equalalways = false",
                NO_TREE,
                "split",
            ),
            (
                "winheight split from the list",
                "vim.o.winheight = 999",
                LIST,
                "wincmd b | split",
            ),
            ("nowrap split", "", NOWRAP_COL, "split"),
            ("nowrap vsplit", "", NOWRAP_COL, "vsplit"),
            (
                "nowrap cmdheight 2 split",
                "vim.o.cmdheight = 2",
                NOWRAP_COL,
                "split",
            ),
            (
                "nowrap cmdheight 2 vsplit",
                "vim.o.cmdheight = 2",
                NOWRAP_COL,
                "vsplit",
            ),
            (
                "noequalalways split then the window above",
                "vim.o.equalalways = false",
                COL,
                "split | wincmd k",
            ),
            (
                "winbar vsplit of a window of one row",
                "vim.o.winbar = '%f'",
                "vim.o.equalalways = false vim.cmd('split | resize 1')",
                "vsplit",
            ),
            (
                "splitright vsplit exchanged",
                "vim.o.splitright = true",
                ROW,
                "vsplit | wincmd x",
            ),
            ("vsplit moved to the far left", "", COL, "vsplit | wincmd H"),
            (
                "noequalalways vsplit moved to the far left",
                "vim.o.equalalways = false",
                COL,
                "vsplit | wincmd H",
            ),
            (
                "noequalalways split, the cursor two windows on",
                NOEA,
                COL,
                "split | wincmd j | wincmd j",
            ),
            (
                "noequalalways vsplit moved to the far right",
                NOEA,
                ROW,
                "vsplit | wincmd L",
            ),
            (
                "noequalalways split moved to the far left",
                NOEA,
                ROW,
                "split | wincmd H",
            ),
            (
                "noequalalways botright vsplit",
                NOEA,
                ROW,
                "botright vsplit",
            ),
            (
                "vsplit moved to the far left, back in the window split from",
                "",
                COL,
                "vsplit | wincmd H | wincmd p",
            ),
            (
                "noequalalways vsplit moved to the far left, back in the window split from",
                NOEA,
                COL,
                "vsplit | wincmd H | wincmd p",
            ),
            (
                "noequalalways split above by the api, the cursor left",
                NOEA,
                COL,
                "lua vim.api.nvim_open_win(0, false, { split = 'above', win = 0 })",
            ),
            (
                "another buffer in the new window, a line far down",
                "",
                OTHER_ROW,
                "vsplit | buffer other | normal! 70G",
            ),
            (
                "another buffer in the new window, a line far down at the top",
                "",
                OTHER_ROW,
                "split | buffer other | normal! 70Gzt",
            ),
            (
                "a short buffer in the new window at its last line",
                "",
                &other_col,
                "split | buffer short | normal! G",
            ),
            (
                "another buffer in the new window of a column, a line near the top",
                "",
                &other_col,
                "split | buffer other | normal! 3G",
            ),
            (
                "another buffer in a vsplit of a column, a line far down",
                "",
                &other_col,
                "vsplit | buffer other | normal! 70G",
            ),
            (
                "split exchanged with the window above, in a nested column",
                "",
                NESTED_COL,
                "split | wincmd k | wincmd x",
            ),
            (
                "split of long lines, wrapped after the build",
                "vim.wo.wrap = true",
                NOWRAP_COL,
                "split",
            ),
            (
                "split of long lines under a global winbar",
                "vim.o.winbar = '%f'",
                NOWRAP_COL,
                "split | wincmd p",
            ),
            (
                "split, the cursor a few lines down",
                "",
                ROW,
                "split | normal! 10j",
            ),
            (
                "split in a column, the cursor a few lines down",
                "",
                COL,
                "split | normal! 8j",
            ),
            (
                "another buffer, a line far down, then back to the window split from",
                "",
                OTHER_ROW,
                "split | buffer other | exe \"normal! 70G\" | wincmd p",
            ),
            (
                "a vsplit of the new window closed again",
                "",
                ROW,
                "split | vsplit | close",
            ),
            (
                "split, the last window, then back to the new one",
                "",
                COL,
                "split | wincmd b | wincmd p",
            ),
            (
                "split, the last window under 'scrolloff', then back",
                "vim.o.scrolloff = 5",
                COL,
                "split | wincmd b | wincmd p",
            ),
            (
                "split, then the alternate window closed",
                "",
                COL,
                "split | wincmd k | wincmd b | lua vim.api.nvim_win_close( \
                 vim.fn.win_getid(vim.fn.winnr('#')), true)",
            ),
            (
                "a vsplit of the new window closed, then made the preview window",
                "",
                ROW,
                "split | vsplit | close | setlocal previewwindow",
            ),
            (
                "a vsplit of the new window closed, then its buffer a quickfix list",
                "",
                NOWRAP_COL,
                "split | vsplit | close | setlocal buftype=quickfix",
            ),
            (
                "split of long lines wrapped after the build, the cursor moved",
                "vim.wo.wrap = true",
                NOWRAP_COL,
                "split | normal! 39G",
            ),
            (
                "another buffer in the new window, a line in the middle",
                "",
                OTHER_ROW,
                "split | buffer other | normal! 40G",
            ),
            (
                "split under splitkeep=topline",
                "vim.o.splitkeep = 'topline'",
                NOWRAP_COL,
                "split",
            ),
            (
                "split under splitkeep=topline, then back to the window split from",
                "vim.o.splitkeep = 'topline'",
                NOWRAP_COL,
                "split | wincmd p",
            ),
            (
                "split, the window split from moved to another tabpage",
                "",
                NOWRAP_ROW,
                "split | wincmd p | let g:s = win_getid() | wincmd p | tabnew \
                 | let g:t = win_getid() | tabprevious \
                 | call nvim_win_set_config(g:s, {'win': g:t, \
                 'split': 'left'}) | wincmd h | wincmd p",
            ),
        ];
        let mut wrong = Vec::new();
        for &(name, opts, build, keys) in rows {
            let zoomed = split_after(opts, build, keys, true);
            let alone = split_after(opts, build, keys, false);
            if zoomed != alone {
                wrong.push(format!(
                    "{name}: {zoomed} where the split alone gives {alone}"
                ));
            }
        }
        // a window floated while zoomed is laid out again by the press, so
        // these rows read every tiled window and leave the float out
        let float = "call nvim_win_set_config(0, {'relative': 'editor', \
                     'row': 1, 'col': 1, 'width': 30, 'height': 8})";
        let tiled_only = |out: &str| {
            out.split(' ')
                .filter(|w| !w.contains("F:"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        for (build, keys) in [
            (
                ROW,
                format!("split | wincmd p | {float} | wincmd p | wincmd h | wincmd p"),
            ),
            (
                COL,
                format!("vsplit | wincmd p | {float} | wincmd p | wincmd k | wincmd p"),
            ),
        ] {
            let zoomed = split_after("", build, &keys, true);
            let alone = split_after("", build, &keys, false);
            if tiled_only(&zoomed) != tiled_only(&alone) {
                wrong.push(format!(
                    "{keys}: {zoomed} where the split alone gives {alone}"
                ));
            }
        }
        // nvim alone refuses these splits for want of room, and the put-back
        // leaves no float, every window tiled and the global winbar as it was
        let tiny = "vim.o.equalalways = false vim.cmd('split | resize 1')";
        let refused: &[(&str, &str, &str, &str)] = &[
            ("tiny rows split", "", tiny, "split"),
            ("tiny rows new", "", tiny, "new"),
            (
                "tiny rows winbar split",
                "vim.o.winbar = '%f'",
                tiny,
                "split",
            ),
        ];
        for &(name, opts, build, keys) in refused {
            let zoomed = split_after(opts, build, keys, true);
            let windows = zoomed.split(' ').filter(|w| w.contains(':')).count();
            if zoomed.contains("F:")
                || windows != 4
                || !zoomed.contains("ea=false")
                || !zoomed.contains(&format!(
                    "winbar={}",
                    if opts.is_empty() { "" } else { "%f" }
                ))
            {
                wrong.push(format!("{name}: {zoomed}"));
            }
        }
        // with no room under 'equalalways' either the new window is closed and
        // the windows are laid out as the refused split alone leaves them
        let cramped = "vim.o.equalalways = false vim.cmd('vsplit | vertical resize 1')";
        let rowless = "vim.o.winminheight = 0 vim.cmd('resize 0')";
        let unhidden = "vim.o.winminheight = 0 vim.cmd('resize 0') vim.o.hidden = false";
        for (opts, keys) in [
            (rowless, "split"),
            (rowless, "new"),
            (rowless, "split | wincmd p"),
            (rowless, "split | call setline(1, 'typed')"),
            (unhidden, "new | setlocal buftype=nofile bufhidden=hide"),
        ] {
            let zoomed = split_after(opts, cramped, keys, true);
            let alone = split_after(opts, cramped, keys, false);
            let windows = |out: &str| out.split(" cur=").next().unwrap_or("").to_owned();
            if windows(&zoomed) != windows(&alone) || !zoomed.contains("ea=false") {
                wrong.push(format!(
                    "no room {keys}: {zoomed} where the split alone gives {alone}"
                ));
            }
        }
        // a window whose close would hide changed text or a running job, or
        // unload its buffer, is kept and tiled, with no error and
        // 'equalalways' as it was
        let tiled = |out: &str| {
            out.split(" cur=")
                .next()
                .unwrap_or("")
                .split(' ')
                .filter(|w| w.contains(':'))
                .count()
        };
        let equal = |out: &str| {
            out.split(" ea=")
                .nth(1)
                .and_then(|s| s.split(' ').next())
                .map(str::to_owned)
        };
        let barred = "vim.o.winminheight = 0 vim.cmd('resize 0') vim.o.winbar = 'G'";
        for (opts, keys) in [
            (rowless, "new | call setline(1, 'typed')"),
            (rowless, "split | terminal"),
            (rowless, "new | setlocal bufhidden=wipe"),
            (rowless, "new | setlocal bufhidden=delete"),
            (rowless, "new | setlocal bufhidden=unload"),
            (
                rowless,
                "new | call setline(1, 'typed') | setlocal winbar=X",
            ),
            (
                unhidden,
                "new | setlocal buftype=nofile | call setline(1, 'typed') | setlocal nomodified",
            ),
            (unhidden, "new | setlocal buftype=prompt"),
            (barred, "new | call setline(1, 'typed')"),
        ] {
            let zoomed = split_after(opts, cramped, keys, true);
            let alone = split_after(opts, cramped, keys, false);
            if zoomed.contains("F:")
                || zoomed.contains(" press ")
                || tiled(&zoomed) != tiled(&alone) + 1
                || equal(&zoomed) != equal(&alone)
            {
                wrong.push(format!(
                    "kept {keys}: {zoomed} where the split alone gives {alone}"
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The widths and rows of `(F over G) | tree | A` under `winheight=999`,
    /// F and G holding their width, after the tree is closed and opened
    /// again at the far left edge: from a zoom of `A` and the second press
    /// where `zoom` is set, alone where it is not.
    fn tree_back_at_the_edge(zoom: bool) -> String {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 160, 30
local function sizes()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_width(win) .. 'x' .. api.nvim_win_get_height(win)
  end
  return table.concat(out, ' ')
end
local function tree()
  vim.o.winheight = 1
  vim.cmd('topleft vertical new')
  local win = api.nvim_get_current_win()
  api.nvim_win_set_width(win, 47)
  vim.wo[win].winfixwidth = true
  vim.wo[win].winfixheight = true
  vim.cmd('wincmd p')
  vim.o.winheight = 999
  return win
end
local a = api.nvim_get_current_win()
local first = tree()
vim.cmd('topleft vertical new')
api.nvim_win_set_width(0, 30)
vim.wo.winfixwidth = true
vim.cmd('split')
vim.wo.winfixwidth = true
api.nvim_set_current_win(a)
vim.o.winheight = 999
local press = assert(loadstring([==[@ZOOM@]==]))
if @ZOOMED@ then
  press(0, 1, false, { { first, 47 } }, false)
end
api.nvim_win_close(first, true)
local again = tree()
if @ZOOMED@ then
  press(0, 2, true, { { again, 47 } }, false)
end
io.write(sizes())"
            .replace("@ZOOMED@", if zoom { "true" } else { "false" })
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        run_lua(&script)
    }

    /// A surface opened again at its edge while the zoom stood is put back
    /// as its own open lays the rest out, which evens the columns alone:
    /// F and G keep their rows.
    #[test]
    fn the_press_over_a_surface_opened_again_keeps_the_rows_its_open_keeps() {
        assert_eq!(tree_back_at_the_edge(true), tree_back_at_the_edge(false));
    }

    /// The second press listing no window, over a tree opened again while
    /// the zoom stood: the window that came is read as the one that went,
    /// since as many came as went.
    #[test]
    fn the_press_reads_a_window_it_was_not_told_of_as_the_one_that_went() {
        assert_eq!(
            reopened_tree("press(0, 2, true, {}, false)"),
            "30 29 59 | 1 116 1 | 30 87 1 | 30 29 59"
        );
    }

    /// `tree | A | B | agent`, `A` zoomed, both
    /// surfaces closed and opened again, and the press listing both new
    /// windows with no size: every window comes back at its width, under
    /// `equalalways` and under `noequalalways`.
    #[test]
    fn the_press_puts_the_layout_back_over_two_surfaces_opened_again() {
        for equalalways in [true, false] {
            let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
vim.o.equalalways = @EQ@
local function widths()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_width(win)
  end
  return table.concat(out, ' ')
end
local function side(cmd, width)
  vim.cmd(cmd)
  local win = api.nvim_get_current_win()
  api.nvim_win_set_width(win, width)
  vim.wo[win].winfixwidth = true
  return win
end
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
local agent = side('botright vertical new', 20)
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { widths() }
press(0, 1, false, { { tree, 30 }, { agent, 20 } }, false)
seen[2] = widths()
api.nvim_win_close(tree, true)
api.nvim_win_close(agent, true)
vim.cmd('2wincmd w')
side('topleft vertical new', 30)
side('botright vertical new', 20)
vim.cmd('2wincmd w')
press(0, 2, true, { { vim.fn.win_getid(1) }, { vim.fn.win_getid(4) } }, false)
seen[3] = widths()
io.write(table.concat(seen, ' | '))"
                .replace("@EQ@", if equalalways { "true" } else { "false" })
                .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
            assert_eq!(
                run_lua(&script),
                "30 29 38 20 | 1 114 1 1 | 30 29 38 20",
                "equalalways={equalalways}"
            );
        }
    }

    /// `tree | A | B` under `noequalalways`, `A` zoomed and the tree closed:
    /// the second press lays the windows out as the same close with no zoom
    /// does, `A` taking the tree's columns and its separator.
    #[test]
    fn the_press_after_the_tree_closed_lays_out_as_the_close_alone() {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
vim.o.equalalways = false
local function widths()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_width(win)
  end
  return table.concat(out, ' ')
end
vim.cmd('vsplit')
api.nvim_win_set_width(0, 51)
vim.cmd('topleft vertical new')
local tree = api.nvim_get_current_win()
api.nvim_win_set_width(tree, 30)
vim.wo[tree].winfixwidth = true
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { widths() }
press(0, 1, false, { { tree, 30 } }, false)
seen[2] = widths()
api.nvim_win_close(tree, true)
seen[3] = widths()
press(0, 2, true, {}, false)
seen[4] = widths()
io.write(table.concat(seen, ' | '))"
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        assert_eq!(run_lua(&script), "30 20 68 | 1 116 1 | 118 1 | 51 68");
    }

    /// `A | F | tree`, `F` holding its width: the close hands a cell of the
    /// tree's to `F` as well as to `A`, and the press lays out as the same
    /// close with no zoom.
    #[test]
    fn the_press_after_the_tree_closed_keeps_the_cell_it_handed_a_window_holding_its_width() {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 160, 30
vim.o.equalalways = false
local function widths()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_width(win)
  end
  return table.concat(out, ' ')
end
local function build()
  vim.cmd('vsplit')
  vim.cmd('wincmd l')
  api.nvim_win_set_width(0, 30)
  vim.wo.winfixwidth = true
  vim.cmd('botright vertical new')
  local tree = api.nvim_get_current_win()
  api.nvim_win_set_width(tree, 47)
  vim.wo[tree].winfixwidth = true
  vim.cmd('1wincmd w')
  return tree
end
local press = assert(loadstring([==[@ZOOM@]==]))
local tree = build()
press(0, 1, false, { { tree, 47 } }, false)
api.nvim_win_close(tree, true)
local closed = widths()
press(0, 2, true, {}, false)
local after = widths()
vim.cmd('tabnew')
api.nvim_win_close(build(), true)
io.write(closed, ' | ', after, ' | ', widths())"
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        let seen = run_lua(&script);
        let parts: Vec<&str> = seen.split(" | ").collect();
        assert_eq!(parts.len(), 3, "{seen}");
        assert_ne!(parts[0], parts[1], "the press left the zoom: {seen}");
        assert_eq!(parts[1], parts[2], "{seen}");
    }

    /// `tree | (A over B)`, `A` zoomed, then the tabline shown and the
    /// second press: the tabline's row comes off the bottom window, as nvim
    /// takes it with no zoom.
    #[test]
    fn the_press_takes_a_row_the_tabline_took_from_the_bottom_window() {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
local function heights()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_height(win)
  end
  return table.concat(out, ' ')
end
vim.cmd('split')
api.nvim_win_set_height(0, 14)
vim.cmd('topleft vertical new')
local tree = api.nvim_get_current_win()
api.nvim_win_set_width(tree, 30)
vim.wo[tree].winfixwidth = true
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { heights() }
press(0, 1, false, { { tree, 30 } }, false)
vim.o.showtabline = 2
press(0, 2, true, { { tree, 30 } }, false)
seen[2] = heights()
press(0, 3, false, { { tree, 30 } }, false)
vim.o.showtabline = 1
press(0, 4, true, { { tree, 30 } }, false)
seen[3] = heights()
io.write(table.concat(seen, ' | '))"
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        assert_eq!(run_lua(&script), "28 14 13 | 27 14 12 | 28 14 13");
    }

    /// `tree | (A over B)`, `A` zoomed, then a second tabpage and a row
    /// fewer on the screen, as a tabline drawn outside nvim takes it: the
    /// row comes off the bottom window and `A` keeps its rows.
    #[test]
    fn the_press_takes_a_row_a_tabline_drawn_outside_took_from_the_bottom() {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
vim.o.showtabline = 0
local function heights()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_height(win)
  end
  return table.concat(out, ' ')
end
vim.cmd('split')
api.nvim_win_set_height(0, 17)
vim.cmd('leftabove vertical new')
local tree = api.nvim_get_current_win()
api.nvim_win_set_width(tree, 30)
vim.wo[tree].winfixwidth = true
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { heights() }
press(0, 1, false, { { tree, 30 } }, false)
vim.cmd('tabnew')
vim.cmd('tabprevious')
vim.o.lines = 29
press(0, 2, true, { { tree, 30 } }, false)
seen[2] = heights()
io.write(table.concat(seen, ' | '))"
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        assert_eq!(run_lua(&script), "17 17 10 | 17 17 9");
    }

    /// `tree | (A over B)`, `B` holding its height: the row the tabline
    /// takes comes off `A`, the last window of the column that does not.
    #[test]
    fn the_press_takes_a_row_from_the_last_window_not_holding_its_height() {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
local function heights()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_height(win)
  end
  return table.concat(out, ' ')
end
vim.cmd('split')
api.nvim_win_set_height(0, 14)
vim.wo[vim.fn.win_getid(2)].winfixheight = true
vim.cmd('topleft vertical new')
local tree = api.nvim_get_current_win()
api.nvim_win_set_width(tree, 30)
vim.wo[tree].winfixwidth = true
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { heights() }
press(0, 1, false, { { tree, 30 } }, false)
vim.o.showtabline = 2
press(0, 2, true, { { tree, 30 } }, false)
seen[2] = heights()
io.write(table.concat(seen, ' | '))"
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        assert_eq!(run_lua(&script), "28 14 13 | 27 13 13");
    }

    /// `tree | (A over B)`, `B` holding its height, then 'laststatus' set
    /// to 0: the row the status line gives back goes to `B`, the last
    /// window, as nvim gives it whether the window holds its height or not.
    #[test]
    fn the_press_gives_a_status_line_row_to_the_last_window_holding_or_not() {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
vim.o.laststatus = 2
local function heights()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_height(win)
  end
  return table.concat(out, ' ')
end
vim.cmd('split')
api.nvim_win_set_height(0, 14)
vim.wo[vim.fn.win_getid(2)].winfixheight = true
vim.cmd('topleft vertical new')
local tree = api.nvim_get_current_win()
api.nvim_win_set_width(tree, 30)
vim.wo[tree].winfixwidth = true
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { heights() }
press(0, 1, false, { { tree, 30 } }, false)
vim.o.laststatus = 0
press(0, 2, true, { { tree, 30 } }, false)
seen[2] = heights()
io.write(table.concat(seen, ' | '))"
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        assert_eq!(run_lua(&script), "28 14 13 | 29 14 14");
    }

    /// `(tree | A) over B`, the tree and `B` both holding their height: no
    /// window of the column is free to take the tabline's row, so it comes
    /// off `B`, the last, as nvim takes it.
    #[test]
    fn the_press_takes_a_row_from_the_last_window_where_every_one_holds() {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
local function heights()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_height(win)
  end
  return table.concat(out, ' ')
end
vim.cmd('split')
api.nvim_win_set_height(0, 17)
vim.wo[vim.fn.win_getid(2)].winfixheight = true
vim.cmd('leftabove vertical new')
local tree = api.nvim_get_current_win()
api.nvim_win_set_width(tree, 30)
vim.wo[tree].winfixwidth = true
vim.wo[tree].winfixheight = true
vim.cmd('2wincmd w')
local press = assert(loadstring([==[@ZOOM@]==]))
local seen = { heights() }
press(0, 1, false, { { tree, 30 } }, false)
vim.o.showtabline = 2
press(0, 2, true, { { tree, 30 } }, false)
seen[2] = heights()
io.write(table.concat(seen, ' | '))"
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        assert_eq!(run_lua(&script), "17 17 10 | 17 17 9");
    }

    /// The widths and heights of every window, the zoom chunk loaded as
    /// `press` and `side` opening a window holding its width, then `body`.
    /// The `label|view|nvim` lines a [`sized`] body writes, one per case
    /// it runs with the press and then with the same toggles and no zoom.
    fn paired(body: &str) -> Vec<(String, String, String)> {
        sized(&format!(
            "{body}
for _, c in ipairs(cases) do
  io.write(c[1] .. '|' .. c[2](true) .. '|' .. c[2](false) .. '\\n')
end"
        ))
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('|').map(str::to_owned);
            Some((parts.next()?, parts.next()?, parts.next()?))
        })
        .collect()
    }

    /// `tree | A | B | agent`, a window zoomed, both surfaces closed and
    /// one opened again: under 'equalalways' and 'noequalalways' alike the
    /// second press lays the windows out as the same toggles with no zoom.
    /// Under 'equalalways' the open evens the columns from the new window.
    #[test]
    fn the_press_after_both_surfaces_closed_and_one_opened_lays_out_as_the_toggles() {
        let rows = paired(
            "local cases = {}
for _, eq in ipairs({ false, true }) do
  for _, c in ipairs({
    { 'a', 2, 'botright vertical new', 20, 20 },
    { 'b', 3, 'topleft vertical new', 30, 30 },
    { 'c', 2, 'botright vertical new', 30, 30 },
    { 'squeezed', 2, 'botright vertical new', 1, 20 },
  }) do
    cases[#cases + 1] = { 'ea=' .. tostring(eq) .. ' ' .. c[1], function(zoom)
      vim.cmd('tabnew')
      vim.o.equalalways = eq
      vim.cmd('vsplit')
      local tree = side('topleft vertical new', 30)
      local agent = side('botright vertical new', 20)
      local named = vim.fn.win_getid(c[2])
      api.nvim_set_current_win(named)
      if zoom then
        press(0, 1, false, { { tree, 30 }, { agent, 20 } }, false)
      end
      api.nvim_win_close(tree, true)
      api.nvim_win_close(agent, true)
      local again = side(c[3], zoom and c[4] or c[5])
      api.nvim_set_current_win(named)
      if zoom then press(0, 2, true, { { again, c[5] } }, false) end
      local seen = sizes()
      vim.cmd('tabclose')
      return seen
    end }
  end
end",
        );
        assert_eq!(rows.len(), 8);
        for (label, view, nvim) in rows {
            assert_eq!(view, nvim, "{label}");
        }
    }

    /// `X over F over P`, `F` holding its height and `P` a panel along the
    /// bottom, `X` zoomed and `P` closed, then nothing, `P` or a tree beside
    /// the column opened again, under every 'laststatus' and 'showtabline':
    /// the press lays the windows out as the toggles with no zoom do, under
    /// 'laststatus' 3 the row `P`'s separator stood on included, which nvim
    /// keeps as a separator no window shows until the next split, and with
    /// the window autocommands the toggles fire and no more.
    #[test]
    fn the_press_after_a_bottom_panel_closed_past_a_held_window_lays_out_as_the_toggles() {
        let rows = paired(
            "local function hside(cmd, height)
  vim.cmd(cmd)
  local win = api.nvim_get_current_win()
  api.nvim_win_set_height(win, height)
  vim.wo[win].winfixheight = true
  return win
end
local cases = {}
for _, variant in ipairs({ 'closed', 'P back', 'tree back' }) do
  for ls = 0, 3 do
    for stal = 0, 2 do
      local label = variant .. ' ls=' .. ls .. ' stal=' .. stal
      cases[#cases + 1] = { label, function(zoom)
        vim.o.laststatus, vim.o.showtabline = ls, stal
        vim.cmd('tabnew')
        vim.o.equalalways = false
        local opened = 0
        api.nvim_create_autocmd('WinNew', {
          group = api.nvim_create_augroup('opened', { clear = true }),
          callback = function()
            opened = opened + 1
          end,
        })
        local x = api.nvim_get_current_win()
        local tree = variant == 'tree back'
          and side('topleft vertical new', 30) or nil
        api.nvim_set_current_win(x)
        local f = hside('belowright split', 6)
        api.nvim_set_current_win(x)
        local p = hside('botright split', 6)
        if tree then
          api.nvim_win_close(p, true)
          api.nvim_set_current_win(f)
          p = hside('belowright split', 6)
        end
        api.nvim_set_current_win(x)
        local listed = { { p, vim.NIL, 6 } }
        if tree then listed[2] = { tree, 30 } end
        if zoom then press(0, 1, false, listed, false) end
        api.nvim_win_close(p, true)
        if tree then api.nvim_win_close(tree, true) end
        local again = {}
        if variant == 'P back' then
          again = { { hside('botright split', 6), vim.NIL, 6 } }
        elseif variant == 'tree back' then
          again = { { side('topleft vertical new', 30), 30 } }
        end
        api.nvim_set_current_win(x)
        if zoom then press(0, 2, true, again, false) end
        local seen = sizes() .. ' alt=' .. vim.fn.winnr('#')
          .. ' opened=' .. opened
        api.nvim_del_augroup_by_name('opened')
        vim.cmd('tabclose')
        vim.o.laststatus, vim.o.showtabline = 2, 1
        return seen
      end }
    end
  end
end",
        );
        assert_eq!(rows.len(), 36);
        for (label, view, nvim) in rows {
            assert_eq!(view, nvim, "{label}");
        }
    }

    /// `tree | (X over F)` over `P`, a panel along the bottom, the tree
    /// holding both sizes as a surface does and `F` holding its height or
    /// absent, `X` zoomed, the tree and `P` closed in either
    /// order with the screen grown a row before, between or after the
    /// closes, then the tree opened again or not: the press lays the windows
    /// out as the same steps with no zoom, where the grown row went to the
    /// windows along the foot and a close there handed it on.
    #[test]
    fn the_press_after_the_screen_grew_and_the_foot_window_closed_lays_out_as_the_steps() {
        let rows = paired(
            "local cases = {}
for _, variant in ipairs({ 'closed', 'tree back' }) do
  for _, ls in ipairs({ 2, 3 }) do
    for _, eq in ipairs({ false, true }) do
      for _, held in ipairs({ false, true }) do
      for _, first in ipairs({ 'tree', 'P' }) do
      for grown = 0, 2 do
        cases[#cases + 1] = { variant .. ' ls=' .. ls .. ' ea=' .. tostring(eq)
          .. ' held=' .. tostring(held) .. ' ' .. first .. ' first'
          .. ' grown=' .. grown,
          function(zoom)
          vim.o.laststatus = ls
          vim.cmd('tabnew')
          vim.o.equalalways = eq
          local x = api.nvim_get_current_win()
          if held then
            vim.cmd('belowright 10split')
            vim.wo.winfixheight = true
            api.nvim_set_current_win(x)
          end
          local tree = side('topleft vertical new', 30)
          vim.wo[tree].winfixheight = true
          vim.cmd('botright split')
          local p = api.nvim_get_current_win()
          api.nvim_win_set_height(p, 8)
          vim.wo[p].winfixheight = true
          api.nvim_set_current_win(x)
          if zoom then
            press(0, 1, false, { { tree, 30 }, { p, vim.NIL, 8 } }, false)
          end
          local closes = first == 'tree' and { tree, p } or { p, tree }
          for i, win in ipairs(closes) do
            if grown == i - 1 then vim.o.lines = 31 end
            api.nvim_win_close(win, true)
          end
          if grown == 2 then vim.o.lines = 31 end
          local again = {}
          if variant == 'tree back' then
            local back = side('topleft vertical new', 30)
            vim.wo[back].winfixheight = true
            again = { { back, 30 } }
          end
          api.nvim_set_current_win(x)
          if zoom then press(0, 2, true, again, false) end
          local seen = sizes()
          vim.cmd('tabclose')
          vim.o.lines, vim.o.laststatus = 30, 2
          return seen
        end }
      end
      end
      end
    end
  end
end",
        );
        assert_eq!(rows.len(), 96);
        let apart: Vec<_> = rows.iter().filter(|(_, view, nvim)| view != nvim).collect();
        assert!(apart.is_empty(), "{apart:#?}");
    }

    /// `tree | (X over F)` over `P`, `X` zoomed and the tree and `P`
    /// closed in either order from another tabpage, or with `WinClosed`
    /// unannounced where the order of the ids is the order of the closes:
    /// the press lays the windows out as the closes with no zoom. A close
    /// nvim does not announce in another order is laid out in the order of
    /// the ids.
    #[test]
    fn the_press_after_closes_from_another_tab_or_unannounced_lays_out_as_the_closes() {
        let rows = paired(
            "local cases = {}
local hows = { 'plain', 'from another tab', 'noautocmd', 'eventignore' }
for _, how in ipairs(hows) do
  for _, held in ipairs({ false, true }) do
    for _, first in ipairs({ 'tree', 'P' }) do
      local unannounced = how == 'noautocmd' or how == 'eventignore'
      if not unannounced or first == 'tree' then
      local label = how .. ' held=' .. tostring(held) .. ' ' .. first
        .. ' first'
      cases[#cases + 1] = { label,
        function(zoom)
        vim.cmd('tabnew')
        vim.o.equalalways = false
        local x = api.nvim_get_current_win()
        if held then
          vim.cmd('belowright 10split')
          vim.wo.winfixheight = true
          api.nvim_set_current_win(x)
        end
        local tree = side('topleft vertical new', 30)
        vim.cmd('botright split')
        local p = api.nvim_get_current_win()
        api.nvim_win_set_height(p, 8)
        vim.wo[p].winfixheight = true
        api.nvim_set_current_win(x)
        if zoom then
          press(0, 1, false, { { tree, 30 }, { p, vim.NIL, 8 } }, false)
        end
        local closes = first == 'tree' and { tree, p } or { p, tree }
        local here = api.nvim_get_current_tabpage()
        if how == 'from another tab' then vim.cmd('tabnew') end
        for _, win in ipairs(closes) do
          if how == 'noautocmd' then
            vim.cmd(('noautocmd call nvim_win_close(%d, v:true)'):format(win))
          elseif how == 'eventignore' then
            vim.o.eventignore = 'WinClosed'
            api.nvim_win_close(win, true)
            vim.o.eventignore = ''
          else
            api.nvim_win_close(win, true)
          end
        end
        if how == 'from another tab' then
          vim.cmd('tabclose')
          api.nvim_set_current_tabpage(here)
        end
        api.nvim_set_current_win(x)
        if zoom then press(0, 2, true, {}, false) end
        local seen = sizes() .. ' err=' .. vim.v.errmsg
        vim.cmd('tabclose')
        return seen
      end }
      end
    end
  end
end",
        );
        assert_eq!(rows.len(), 12);
        for (label, view, nvim) in rows {
            assert_eq!(view, nvim, "{label}");
        }
    }

    /// A zoom notes the closes of the windows it laid out and no other,
    /// floats included, forgets a window opened while it stands at that
    /// window's close, and its `WinClosed` autocommand is gone after the
    /// first close once no tabpage holds a zoom, whether the zoom ended at
    /// the press or with its tabpage. A zoom standing on another tabpage
    /// keeps it.
    #[test]
    fn the_zoom_notes_only_its_own_windows_and_drops_its_autocmd_once_none_stands() {
        let seen = sized(
            "local function count()
  local ok, list = pcall(api.nvim_get_autocmds, { group = 'view_zoom_closes' })
  return ok and #list or 0
end
local function closes()
  return #((vim.t.view_zoom or {}).closes or {})
end
local function opened()
  local zoom = vim.t.view_zoom or {}
  return vim.tbl_count(zoom.from or {}) + vim.tbl_count(zoom.inner or {})
end
local function cycle(float)
  local buf = api.nvim_create_buf(false, true)
  local config = float
      and { relative = 'editor', row = 1, col = 1, width = 5, height = 2 }
    or { split = 'below' }
  api.nvim_win_close(api.nvim_open_win(buf, false, config), true)
end
local out = {}
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
vim.cmd('wincmd l')
out[#out + 1] = 'before ' .. count()
press(0, 1, false, { { tree, 30 } }, false)
cycle(true)
cycle(false)
out[#out + 1] = 'standing ' .. count() .. ' closes=' .. closes()
  .. ' opened=' .. opened()
press(0, 2, true, { { tree, 30 } }, false)
out[#out + 1] = 'ended ' .. count()
cycle(true)
out[#out + 1] = 'closed after ' .. count()
press(0, 3, false, { { tree, 30 } }, false)
local home = api.nvim_get_current_tabpage()
vim.cmd('tabnew')
vim.cmd('vsplit')
local other = side('topleft vertical new', 30)
vim.cmd('wincmd l')
press(0, 4, false, { { other, 30 } }, false)
press(0, 5, true, { { other, 30 } }, false)
cycle(false)
out[#out + 1] = 'other ended ' .. count()
vim.cmd('tabclose')
api.nvim_set_current_tabpage(home)
api.nvim_win_close(tree, true)
out[#out + 1] = 'noted ' .. closes()
vim.cmd('tabnew')
vim.cmd('tabprevious')
vim.cmd('tabclose')
cycle(false)
out[#out + 1] = 'tab closed ' .. count()
io.write(table.concat(out, ', '))",
        );
        assert_eq!(
            seen,
            "before 0, standing 2 closes=0 opened=0, ended 2, closed after 0, \
             other ended 2, noted 1, tab closed 0"
        );
    }

    /// The fit chunk's `entered` operation leaves the current window as it
    /// is while a zoom stands on its tabpage and fits it once the zoom has
    /// ended, as the fit on window entry does.
    #[test]
    fn the_fit_on_entry_run_for_the_current_window_skips_it_while_a_zoom_stands() {
        let seen = sized(
            "local fit = assert(loadstring([==[@FIT@]==]))
local out = {}
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
vim.cmd('wincmd l')
press(0, 1, false, { { tree, 30 } }, false)
out[1] = sizes()
fit('entered', 0)
out[2] = sizes()
press(0, 2, true, { { tree, 30 } }, false)
out[3] = sizes()
fit('entered', 0)
out[4] = sizes()
io.write(table.concat(out, ' | '))"
                .replace("@FIT@", crate::nvim_api::fit::FIT_CHUNK)
                .as_str(),
        );
        let steps: Vec<&str> = seen.split(" | ").collect();
        assert_eq!(steps.len(), 4, "{seen}");
        assert_eq!(steps[1], steps[0], "the zoomed window was fitted: {seen}");
        assert_ne!(
            steps[3], steps[2],
            "the window was not fitted after the zoom: {seen}"
        );
        assert!(
            steps[3]
                .split(' ')
                .nth(1)
                .is_some_and(|w| w.starts_with("20x")),
            "the window was fitted other than to 'winwidth': {seen}"
        );
    }

    /// `A | F | P`, `P` a side panel and `F` holding its width or not, `A`
    /// zoomed, `P` closed and opened again: the press lays the windows out
    /// as the toggles with no zoom, `F` keeping the separator column `P`'s
    /// close left it.
    #[test]
    fn the_press_after_a_side_panel_closed_and_opened_past_a_held_window_lays_out_as_the_toggles() {
        let rows = paired(
            "local cases = {}
for _, held in ipairs({ true, false }) do
  cases[#cases + 1] = { 'held=' .. tostring(held), function(zoom)
    vim.cmd('tabnew')
    vim.o.equalalways = false
    local a = api.nvim_get_current_win()
    vim.cmd('vsplit')
    vim.wo[vim.fn.win_getid(2)].winfixwidth = held
    local p = side('botright vertical new', 20)
    api.nvim_set_current_win(a)
    if zoom then press(0, 1, false, { { p, 20 } }, false) end
    api.nvim_win_close(p, true)
    local w = side('botright vertical new', 20)
    api.nvim_set_current_win(a)
    if zoom then press(0, 2, true, { { w, 20 } }, false) end
    local seen = sizes()
    vim.cmd('tabclose')
    return seen
  end }
end",
        );
        assert_eq!(rows.len(), 2);
        for (label, view, nvim) in rows {
            assert_eq!(view, nvim, "{label}");
        }
    }

    /// `(tree | A | A2) over (X | Y)`, `X` narrowed, `A` zoomed and the tree
    /// closed under 'equalalways': nvim evens only the row the tree closed
    /// in, since the cursor window stands in it, and the press does too,
    /// leaving `X` at 30 columns.
    #[test]
    fn the_press_after_a_close_under_equalalways_evens_the_closed_windows_row_alone() {
        let rows = paired(
            "local cases = { { 'row3', function(zoom)
  vim.cmd('tabnew')
  vim.o.equalalways = true
  local a = api.nvim_get_current_win()
  vim.cmd('botright split')
  vim.cmd('vsplit')
  api.nvim_win_set_width(0, 30)
  api.nvim_set_current_win(a)
  vim.cmd('vsplit')
  api.nvim_set_current_win(a)
  local tree = side('aboveleft vertical new', 30)
  api.nvim_set_current_win(a)
  if zoom then press(0, 1, false, { { tree, 30 } }, false) end
  api.nvim_win_close(tree, true)
  api.nvim_set_current_win(a)
  if zoom then press(0, 2, true, {}, false) end
  local seen = sizes()
  vim.cmd('tabclose')
  return seen
end } }",
        );
        assert_eq!(
            rows,
            [(
                "row3".to_owned(),
                "59x13 60x13 30x13 89x13".to_owned(),
                "59x13 60x13 30x13 89x13".to_owned()
            )]
        );
    }

    /// `X over Y over P`, `X over P over Y` and `X over P`, `Y` and `P`
    /// holding their height, `X` zoomed, `P` closed and the screen grown or
    /// shrunk by four rows under every 'laststatus': the press lays the
    /// windows out as the close and the resize with no zoom do, from the
    /// sizes the close left, `Y` keeping its rows.
    #[test]
    fn the_press_after_a_close_and_a_rows_resize_lays_out_from_the_sizes_the_close_left() {
        let rows = paired(
            "local function hside(cmd, height)
  vim.cmd(cmd)
  local win = api.nvim_get_current_win()
  api.nvim_win_set_height(win, height)
  vim.wo[win].winfixheight = true
  return win
end
local cases = {}
for _, c in ipairs({
  { 'P last', 'botright split', true },
  { 'P between', 'belowright split', true },
  { 'P alone', 'botright split', false },
}) do
  for _, lines in ipairs({ 26, 34 }) do
    for _, ls in ipairs({ 0, 2, 3 }) do
      local label = c[1] .. ' lines=' .. lines .. ' ls=' .. ls
      cases[#cases + 1] = { label, function(zoom)
        vim.o.lines, vim.o.laststatus = 30, ls
        vim.cmd('tabnew')
        vim.o.equalalways = false
        local x = api.nvim_get_current_win()
        if c[3] then hside('belowright split', 5) end
        api.nvim_set_current_win(x)
        local p = hside(c[2], 6)
        api.nvim_set_current_win(x)
        if zoom then press(0, 1, false, { { p, vim.NIL, 6 } }, false) end
        api.nvim_win_close(p, true)
        vim.o.lines = lines
        api.nvim_set_current_win(x)
        if zoom then press(0, 2, true, {}, false) end
        local seen = sizes()
        vim.cmd('tabclose')
        vim.o.lines, vim.o.laststatus = 30, 2
        return seen
      end }
    end
  end
end",
        );
        assert_eq!(rows.len(), 18);
        let apart: Vec<_> = rows.iter().filter(|(_, view, nvim)| view != nvim).collect();
        assert!(apart.is_empty(), "{apart:#?}");
    }

    fn sized(body: &str) -> String {
        let script = r"local api = vim.api
vim.o.columns, vim.o.lines = 120, 30
local function sizes()
  local out = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    out[#out + 1] = api.nvim_win_get_width(win) .. 'x'
      .. api.nvim_win_get_height(win)
  end
  return table.concat(out, ' ')
end
local function side(cmd, width)
  vim.cmd(cmd)
  local win = api.nvim_get_current_win()
  api.nvim_win_set_width(win, width)
  vim.wo[win].winfixwidth = true
  return win
end
local press = assert(loadstring([==[@ZOOM@]==]))
@BODY@"
            .replace("@BODY@", body)
            .replace("@ZOOM@", ZOOM_WINDOW_CHUNK);
        run_lua(&script)
    }

    /// `(A over B) | (C over D)`, `B`, `C` and `D` holding their height,
    /// `A` zoomed, then the tabline shown: no window of the second column is
    /// free to give the row, so nvim takes it with no window holding its
    /// height, from the bottom of each column, and the press does too.
    #[test]
    fn the_press_takes_the_tabline_row_as_nvim_does_when_a_column_holds_every_height() {
        let seen = sized(
            "vim.cmd('vsplit')
vim.cmd('split')
local a = api.nvim_get_current_win()
vim.cmd('wincmd j')
vim.wo.winfixheight = true
vim.cmd('wincmd l')
vim.cmd('split')
vim.wo.winfixheight = true
vim.cmd('wincmd j')
vim.wo.winfixheight = true
api.nvim_set_current_win(a)
local seen = { sizes() }
press(0, 1, false, {}, false)
vim.o.showtabline = 2
press(0, 2, true, {}, false)
seen[2] = sizes()
io.write(table.concat(seen, ' | '))",
        );
        assert_eq!(seen, "60x14 60x13 59x14 59x13 | 60x14 60x12 59x14 59x12");
    }

    /// `tree | A | B | agent` under `noequalalways`, `A` zoomed, then both
    /// surfaces closed: each close hands its cells to the window beside it,
    /// so the press gives `A` the tree's columns and `B` the agent's, as
    /// the two closes with no zoom do.
    #[test]
    fn the_press_after_two_surfaces_closed_lays_out_as_both_closes() {
        let seen = sized(
            "vim.o.equalalways = false
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
local agent = side('botright vertical new', 20)
vim.cmd('2wincmd w')
local seen = { sizes() }
press(0, 1, false, { { tree, 30 }, { agent, 20 } }, false)
api.nvim_win_close(tree, true)
api.nvim_win_close(agent, true)
vim.cmd('1wincmd w')
press(0, 2, true, {}, false)
seen[2] = sizes()
io.write(table.concat(seen, ' | '))",
        );
        assert_eq!(seen, "30x28 29x28 38x28 20x28 | 60x28 59x28");
    }

    /// `B | tree | agent | A`, `A` and `B` holding their width, `A` zoomed,
    /// then both surfaces closed: with every window beside it holding its
    /// width, the tree's close hands its cells to the agent, and the
    /// agent's close hands them on to `A` with its own, so the press gives
    /// `A` both, as the two closes with no zoom do.
    #[test]
    fn the_press_after_a_close_handed_on_by_the_next_lays_out_as_both_closes() {
        for (equalalways, want) in [(true, "44x28 75x28"), (false, "39x28 80x28")] {
            let seen = sized(&format!(
                "vim.o.equalalways = {equalalways}
vim.cmd('vsplit')
vim.wo.winfixwidth = true
vim.cmd('wincmd l')
vim.wo.winfixwidth = true
vim.cmd('wincmd h')
local tree = side('rightbelow vertical new', 30)
local agent = side('rightbelow vertical new', 20)
vim.cmd('4wincmd w')
press(0, 1, false, {{ {{ tree, 30 }}, {{ agent, 20 }} }}, false)
api.nvim_win_close(tree, true)
api.nvim_win_close(agent, true)
vim.cmd('2wincmd w')
press(0, 2, true, {{}}, false)
io.write(sizes())",
            ));
            assert_eq!(seen, want, "equalalways {equalalways}");
        }
    }

    /// `tree | A | B | agent` under `noequalalways`, `A` zoomed, both
    /// surfaces closed and the tree alone opened again: the new window
    /// stands for the tree, and the press lays the rest out as the agent's
    /// close alone, as the same toggles with no zoom do.
    #[test]
    fn the_press_after_two_surfaces_closed_and_one_opened_again_lays_out_as_the_toggles() {
        let seen = sized(
            "vim.o.equalalways = false
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
local agent = side('botright vertical new', 20)
vim.cmd('2wincmd w')
local seen = { sizes() }
press(0, 1, false, { { tree, 30 }, { agent, 20 } }, false)
api.nvim_win_close(tree, true)
api.nvim_win_close(agent, true)
vim.cmd('1wincmd w')
local again = side('topleft vertical new', 30)
vim.cmd('2wincmd w')
press(0, 2, true, { { again, 30 } }, false)
seen[2] = sizes()
io.write(table.concat(seen, ' | '))",
        );
        assert_eq!(seen, "30x28 29x28 38x28 20x28 | 30x28 29x28 59x28");
    }

    /// `tree | A | B`, `A` zoomed, the tree closed and another surface
    /// opened at 40 on the same side, the cursor back in `A`: the press
    /// puts the layout back with `A` at its `'winwidth'`, which nvim gives
    /// the window the cursor enters after the open, under `equalalways` and
    /// under `noequalalways`.
    #[test]
    fn the_press_over_another_surface_opened_where_one_closed_keeps_winwidth() {
        for (equalalways, want) in [
            (true, "30x28 49x28 39x28 | 40x28 39x28 39x28"),
            (false, "30x28 29x28 59x28 | 40x28 20x28 58x28"),
        ] {
            let seen = sized(&format!(
                "vim.o.equalalways = {equalalways}
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
vim.cmd('2wincmd w')
local seen = {{ sizes() }}
press(0, 1, false, {{ {{ tree, 30 }} }}, false)
api.nvim_win_close(tree, true)
vim.cmd('1wincmd w')
local agent = side('topleft vertical new', 40)
vim.cmd('2wincmd w')
press(0, 2, true, {{ {{ agent, 40 }} }}, false)
seen[2] = sizes()
io.write(table.concat(seen, ' | '))"
            ));
            assert_eq!(seen, want, "equalalways={equalalways}");
        }
    }

    /// `tree | A | B | agent` under `noequalalways`, both surfaces closed
    /// while one window was zoomed, then one window opened again: the
    /// press lays the rest out as the two closes and the open with no zoom
    /// do, the open taking its columns from the window beside it. `zoom`
    /// names the zoomed window, `open` the command that opens the new
    /// window and `width` its columns.
    fn fewer_came(zoom: &str, open: &str, width: u16, at: u16) -> String {
        sized(&format!(
            "vim.o.equalalways = false
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
local agent = side('botright vertical new', 20)
local named = {{ A = vim.fn.win_getid(2), B = vim.fn.win_getid(3) }}
api.nvim_set_current_win(named.{zoom})
press(0, 1, false, {{ {{ tree, 30 }}, {{ agent, 20 }} }}, false)
api.nvim_win_close(tree, true)
api.nvim_win_close(agent, true)
local again = side('{open}', {at})
api.nvim_set_current_win(named.{zoom})
press(0, 2, true, {{ {{ again, {width} }} }}, false)
io.write(sizes())"
        ))
    }

    /// The agent alone opened again, `A` zoomed: its columns come from `B`.
    #[test]
    fn the_press_after_two_surfaces_closed_and_the_agent_opened_again_lays_out_as_the_toggles() {
        assert_eq!(
            fewer_came("A", "botright vertical new", 20, 20),
            "60x28 38x28 20x28"
        );
    }

    /// The tree alone opened again, `B` zoomed: its columns come from `A`.
    #[test]
    fn the_press_from_b_after_two_surfaces_closed_and_the_tree_opened_again_lays_out_as_the_toggles(
    ) {
        assert_eq!(
            fewer_came("B", "topleft vertical new", 30, 30),
            "30x28 29x28 59x28"
        );
    }

    /// A 30-wide surface opened where the agent stood, `A` zoomed: its
    /// columns come from `B`.
    #[test]
    fn the_press_after_two_surfaces_closed_and_a_wider_one_opened_lays_out_as_the_toggles() {
        assert_eq!(
            fewer_came("A", "botright vertical new", 30, 30),
            "60x28 28x28 30x28"
        );
    }

    fn a_tree_closed_over_a_row(zoom: bool) -> String {
        sized(&format!(
            "local zoom = {zoom}
local a = api.nvim_get_current_win()
local tree = side('topleft vertical new', 30)
api.nvim_set_current_win(a)
vim.cmd('botright split')
vim.cmd('vsplit')
api.nvim_win_set_width(0, 1)
api.nvim_set_current_win(a)
if zoom then press(0, 1, false, {{ {{ tree, 30 }} }}, false) end
api.nvim_win_close(tree, true)
api.nvim_set_current_win(a)
if zoom then press(0, 2, true, {{}}, false) end
io.write(sizes())"
        ))
    }

    /// A close under 'equalalways' evens the widths it hands and leaves the
    /// heights, so a zoom ended by the tree's close over a row beside a
    /// window one column wide evens the widths alone, as the close does.
    #[test]
    fn the_press_after_the_tree_closed_over_a_row_evens_the_widths_alone() {
        let seen = a_tree_closed_over_a_row(true);
        assert_eq!(seen, a_tree_closed_over_a_row(false));
        assert_eq!(seen, "120x13 60x14 59x14");
    }

    /// The agent opened again while the zoom stands, squeezed to one column
    /// with the rest, and listed at its own size: it opens at that size.
    #[test]
    fn the_press_after_two_surfaces_closed_and_the_agent_opened_squeezed_lays_out_as_the_toggles() {
        assert_eq!(
            fewer_came("A", "botright vertical new", 20, 1),
            "60x28 38x28 20x28"
        );
    }

    /// `tree | A | F | agent`, `F` holding its width, under `noequalalways`,
    /// `A` zoomed, both surfaces closed and the tree opened again: the
    /// agent's close hands its columns past `F` to `A`, and `F` takes the
    /// separator column it no longer shows, as nvim's close does.
    #[test]
    fn the_press_after_a_close_past_a_held_window_gives_it_the_separator() {
        let seen = sized(
            "vim.o.equalalways = false
vim.cmd('vsplit')
local tree = side('topleft vertical new', 30)
local agent = side('botright vertical new', 20)
local a, f = vim.fn.win_getid(2), vim.fn.win_getid(3)
vim.wo[f].winfixwidth = true
api.nvim_set_current_win(a)
press(0, 1, false, { { tree, 30 }, { agent, 20 } }, false)
api.nvim_win_close(tree, true)
api.nvim_win_close(agent, true)
local again = side('topleft vertical new', 30)
api.nvim_set_current_win(a)
press(0, 2, true, { { again, 30 } }, false)
io.write(sizes())",
        );
        assert_eq!(seen, "30x28 49x28 39x28");
    }
}
