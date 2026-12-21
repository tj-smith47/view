//! The `view_bridge` autocommand group: every editor-state trigger view
//! listens to, registered once per engine.

/// The call view's `VimLeavePre` hook makes on the channel bound to
/// `channel`: a request carrying the exit status and the reason nvim gives.
macro_rules! leave_call_lua {
    () => {
        "pcall(vim.rpcrequest, channel, 'view_leaving', vim.v.exiting,
      vim.fn.eval([[get(v:, 'exitreason', '')]]))"
    };
}

/// The call [`REGISTER_BRIDGE_CHUNK`]'s `VimLeavePre` hook makes, for the
/// tests whose own nvim stands in for that hook, which bind `channel`
/// first. Gated behind `test-support` for the reason
/// [`super::HIDDEN_LOAD_CHUNK`] is.
#[cfg(any(test, feature = "test-support"))]
pub const LEAVE_CALL: &str = leave_call_lua!();

/// How long the bridge's branch read waits on git before it stops it and
/// reports no branch.
pub const BRANCH_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(3000);

/// How long the bridge's branch read waits on a git that has not exited
/// after it was stopped before it kills it, reports no branch and starts
/// the next read. Two such reads left unanswered end branch reads for the
/// session.
pub const BRANCH_READ_GIVE_UP: std::time::Duration = std::time::Duration::from_millis(6000);

/// The lua chunk [`EngineHandle::register_bridge`] runs inside nvim, taking
/// view's channel id as its single vararg. Constant by construction for the
/// same reason as [`FEED_KEYS_CHUNK`]: no caller data is interpolated into
/// the Lua source.
///
/// One augroup carrying every editor-state trigger view listens to, not one
/// registration per consumer. The registration is precisely what a restarted
/// engine loses, and three separate registrations are three chances for one
/// to be missed -- leaving its consumer quietly stale while the other two
/// keep working, a failure with no symptom at the point it happens. Created
/// with `clear = true` so re-issuing it replaces the group rather than
/// stacking a second copy of every autocommand.
///
/// `ColorScheme` forwards `args.match` (the scheme's name) and a reading of
/// the colours no redraw event carries: `Normal`'s, and the groups the
/// accent probe reads, by the probe's own Lua. nvim writes it before the
/// redraw that repaints the scheme, so view folds it into that redraw and
/// the repaint's frame has every colour at once. The reading costs the
/// autocommand ten `nvim_get_hl` calls, once per colorscheme load.
/// `VimEnter` sends the same reading as `launch_scheme`, so a config that
/// loads no scheme starts with one too, and registers the `ColorScheme`
/// hook again: autocommands run in the order they were defined, and the
/// hook defined ahead of `init.lua` would read before a `ColorScheme`
/// handler the config defines.
///
/// The statusline's three segment triggers each compute their own richer
/// payload instead of a bare match, because "the buffer's name" is not what
/// any of their consumers need:
///
/// - `DiagnosticChanged`'s callback calls `vim.diagnostic.count(0)` --
///   synchronous and already how nvim itself would answer `:call
///   diagnostic#count()`, so it costs the autocommand nothing a plain match
///   forward would not have.
/// - The git trigger group's callback calls `vim.system(...)`
///   asynchronously, off nvim's main loop, and only sends its `rpcnotify`
///   once that resolves -- never blocking the autocommand itself despite
///   shelling out. One read runs at a time: a trigger that fires while one
///   is running asks for one more after it, and the answer of the read it
///   replaces is dropped. A read is bounded by [`BRANCH_READ_TIMEOUT`] and
///   [`BRANCH_READ_GIVE_UP`]. A detached `HEAD` reads as its short hash. A
///   machine with no git refuses the spawn with an error; the read reports
///   no branch and keeps the reason in `_G.view_branch.error`.
/// - The new buffer trigger group's callback reads `vim.fn.expand('%:t')`
///   and `vim.bo.modified`, both plain synchronous option/API reads.
///
/// None of the three blocks nvim's main loop for longer than an ordinary
/// autocommand already would; only the git lookup does real I/O, and it is
/// the one callback that hands that off asynchronously rather than doing it
/// inline.
///
/// `BufEnter`, `DirChanged`, and `FocusGained` are the git triggers: the
/// repository a branch is read from changes when the active buffer changes
/// or the working directory moves, and the branch itself can change under a
/// backgrounded editor, which is what returning focus is the signal for.
/// None of them spawns `git` while nvim is starting: the fork and exec cost
/// about a millisecond, and the first `BufEnter` fires inside the segment
/// `--startuptime`'s `NVIM STARTED` closes. The first read is scheduled from
/// this chunk's `VimEnter` callback, which runs after the startup hook's
/// `vim.wait` has returned, so it lands on the first loop turn after
/// startup. A `vim.schedule` from the first `BufEnter` would run inside that
/// `vim.wait`. A chunk registered after startup reads on its triggers
/// straight away (`vim_did_enter`).
/// `BufEnter`, `BufFilePost`, `BufWritePost`, and `BufModifiedSet` are the
/// buffer triggers: the first three cover a new or renamed file landing in
/// the current window, and `BufModifiedSet` alone covers every actual
/// modified-flag transition without the per-keystroke flood
/// `TextChanged`/`TextChangedI` would add.
///
/// The float trigger is the one group that scans rather than forwards, and
/// `docs/surface-float-wire-capture.md` is why: there is no event to
/// forward. Every plugin measured there opens its floating window with
/// `noautocmd = true`, so `WinNew` fired zero times across the whole
/// capture, and a completion menu closes from inside its own non-nested
/// autocmd, so `WinClosed` never fires for that one either -- a watcher
/// built on either event observes nothing at all. So the callback arms a
/// throttled scan of `nvim_list_wins()` instead, and reports every float
/// it can see each time it runs.
///
/// The arrangement rests on these properties:
///
/// - **The events that arm it are transitions, never a poll.** A cmdline
///   float appears a debounce after the keystroke that summons it (the
///   menu's own debounce), and `CmdlineEnter`/`CmdlineChanged` are
///   what precede it; `ModeChanged`, `CursorHold`, `CursorHoldI` and
///   `WinEnter` cover the floats no cmdline brackets. None of them
///   re-fires because the scan ran, so an idle editor arms nothing and
///   costs nothing. `WinClosed` is in the set for the opposite direction:
///   it cannot carry the watcher (it is the event a completion menu's own
///   non-nested autocmd swallows), but the plugins that close a float the
///   ordinary way do fire it, and without it a float that goes away while
///   the user is not typing leaves the last scan's answer standing -- view
///   saying a plugin covers a surface that is clear again. `WinNew` joins
///   them on the same reasoning as `WinClosed`: it carries no watcher of
///   its own (every plugin measured opens `noautocmd`), and it costs one
///   arming for the plugins that do not. The `User ViewScanFloats` pattern
///   is the same door opened from view's side ([`SCAN_FLOATS_CHUNK`]), for
///   the floats that are already on screen when a reading finds a channel
///   held.
/// - **The throttle bounds the traffic, not the latency.** The first
///   arming event schedules one scan a throttle out and every event
///   inside that window is absorbed by it (`float_armed`), so a float
///   storm costs at most one window walk per throttle rather than one per
///   event, and the delay is longer than a menu's own debounce so the scan
///   that follows a keystroke sees the window that keystroke opened.
/// - **An absorbed event still owes a scan (`float_pending`).** The
///   absorbed keystroke's own float appears a debounce after it, which is
///   *after* the running window has closed for anything typed late enough
///   into it, and the leading edge has already fired. Without a trailing
///   scan the last keystroke of a burst is the one whose menu is never
///   reported -- a user who types `:e pre` and stops to read the menu gets
///   nothing at all. One trailing scan per window keeps the same
///   one-walk-per-[`view_core::update::FLOAT_SCAN_THROTTLE`] bound.
/// - **A hidden float is still a sighting, and says so.** `cfg.hide` rides
///   along as the last field rather than filtering the window out of the
///   walk. What a hidden float is *not* is a conflict to report
///   -- it draws nothing -- and that judgment is made in
///   `view_core::update::surface_conflict`, where the surface and the
///   `[native]` ownership are known, rather than in a chunk that knows
///   neither.
/// - **Every scan closes with `float_sweep`.** A float that closes emits
///   nothing (a completion menu's `WinClosed` never fires at all), so the only
///   evidence a window is gone is a walk that did not find it -- and a walk
///   that found nothing sends nothing, which is indistinguishable from no
///   walk having run. The end marker is what makes a scan's silence
///   readable, and it is what lets a notice about a covering float retire
///   when the float does (`update::surface_conflict`).
/// - **A scan reports what it sees, not what changed.** A per-window
///   suppression of the unmoved repeat looks like the cheaper wire, and it
///   is what makes the sweep above unreadable: a float reported once and
///   then never again is a float every later sweep would take for closed.
///   The repeat is what says "still there". Its cost is one comparison --
///   the receiver acts on news only
///   (`view_core::native::surfaces::SurfaceConflicts::record`).
///
/// The whole per-window body runs under one `pcall`, not just the config
/// read: a window can close at any point between the list and the notify,
/// and an error raised on the second of six floats would otherwise abort
/// the walk and lose the four behind it. It also covers the notify, which
/// is the chunk's only timer-driven one and so the only one that can land
/// after a channel teardown (an engine replaced after a hang). Window ids
/// are per-session and never persisted (see
/// [`view_core::native::surfaces::FloatSighting`]).
///
/// `layout` is nvim's report of its current tabpage's tiled windows
/// (`layout_report_lua!`), which the chunk's `WinResized` hook sends on each
/// resize nvim makes, a resize already reported excepted. The same hook
/// notes every tiled window's size, and `VimResized`, ahead of any handler
/// of the person's config, keeps the sizes noted before the terminal
/// resized beside the ones nvim's own resize gave, and the `'winwidth'` and
/// `'winheight'` they stood under.
/// [`SPREAD_WINDOW_SIZE_CHUNK`] shares a surface's cells by them. The sizes
/// nvim's own resize gave are sampled when `VimResized` fires, after nvim
/// resized the windows and before any handler of the config sizes them.
/// Until the spread reads them, the windows a config's handler sizes are
/// noted beside them as `sized`: the bridge wraps `nvim_win_set_width` and
/// `nvim_win_set_height`, which note the window they set, and `vim.cmd`'s
/// `nvim_exec2` and `nvim_cmd`, `nvim_command` and Lua's
/// `vim.fn.win_execute`, which note the window a single `:resize`,
/// `:wincmd |` or `:wincmd _` sets when the call moves a size: the window
/// the command runs in, or the one a `:resize` names by its number. A set
/// through one of them reads apart from nvim moving the windows beside it
/// to make room. A call that moves a size and notes no window, through
/// `nvim_win_call`, `win_execute` or `vim.cmd` running any other command,
/// marks the resize `unseen`. Vimscript's own `win_execute()`, `:windo` and
/// a handler written in Vimscript are seen by none of the wraps. Where a
/// call was `unseen` or nothing was noted, the spread reads the sizes the
/// way nvim's own `<C-w>=` would leave them to tell which windows the
/// handler set. nvim lays
/// out a tabpage that was not shown during a terminal resize only when it
/// is entered, so `TabEnter` keeps the sizes noted when the tabpage was
/// last shown beside the ones nvim gave it and reports the layout. A report
/// that finds a sidebar at its share clears the spread owed to it, so a
/// hand move after the return is left as the person made it.
///
/// [`SPREAD_WINDOW_SIZE_CHUNK`]: super::native_window::SPREAD_WINDOW_SIZE_CHUNK
///
/// Two hooks keep a zoom the `window zoom` verb made (`t:view_zoom`) in
/// step with what the person does:
///
/// - `VimResized`, `WinResized` and `TabEnter` fill the screen with the
///   zoomed window again once the area the tiled windows cover differs
///   from the one it was last filled at (`filled`): a terminal resize, or
///   a row the command line or the tabline takes or gives back, as the
///   command line under `cmdheight=0` does while a command runs, and the
///   row `laststatus` 0 and 2 move. nvim hands the cells that adds to a
///   window the zoom squeezed, which would read as the zoom ending. A
///   `:resize` of the zoomed window that hands its rows to the command
///   line changes the area too, so the zoom is filled again and the
///   command line keeps its height. A change of `laststatus` fills it
///   again whatever the area: a global status line leaves the area alone
///   and hands a squeezed window the row its own status line took. A
///   winbar leaves the area alone and raises a squeezed window's minimum,
///   and view reads a window still at its minimum as the zoom standing. A
///   config's own `VimResized` handler runs after this one and may even
///   the tabpage out, as LazyVim's does, so a check scheduled after every
///   handler has run marks the zoom `ended` and reports the layout when a
///   tiled window other than the zoomed one is no longer squeezed and no
///   window opened or closed since the fill.
/// - A `<C-w>=` nvim reads in normal mode, typed or put there by a mapping
///   that maps it to itself, marks the zoom `ended` and reports the
///   layout, which carries no zoom from then on. The layout the zoom saved
///   stays, for view to put back. The key reaches the hook after mappings
///   are applied (`vim.on_key`), so a mapping of `<C-w>=` to something
///   else is never read as one, and a count typed between the two keys is
///   skipped. Where nothing on the tabpage can move, nvim sends no
///   `WinResized` for it, and the zoom it ended would otherwise stand.
///   A `<C-w>` read as the argument of another key arms nothing: the
///   character after `f`, `t`, `r`, `m`, `q`, `@`, a register's `"` and
///   the like, a key typed in operator-pending mode, and the key after
///   `<C-w>g`. After `g'` and ``g` `` the mark name is one more argument.
///   `:wincmd =`, `<Cmd>wincmd =` and `<C-o><C-w>=` from insert mode never
///   pass through the hook as a window command, so where nothing on the
///   tabpage can move they leave the zoom standing, and view's record of
///   it with it.
///
/// The `vim.on_key` hook runs in every session from startup, for every
/// key nvim reads, whether or not a zoom stands. For a key that arms
/// nothing its body is two flag tests, one table lookup and a compare.
///
/// `ttimeout` is the one event the chunk sends before any autocommand
/// fires: view's own terminal reader waits that long for the rest of a key
/// code before reading what it holds as the Escape key, so a session whose
/// user has tuned the option must hear the value without waiting for a
/// change to it. Three relays, because no one of them covers the ways the
/// value arrives -- registration precedes the user's config, `OptionSet`
/// is documented as not firing during startup, and `VimEnter` is too late
/// for a value already in force when the reader takes its first key.
///
/// The payload is the effective wait in milliseconds as a string, resolved
/// exactly as `tui/input.c` resolves it: `ttimeout` off is a zero-length
/// wait rather than an unbounded one, and so is a negative `ttimeoutlen`.
/// Both mean the engine reads a run that stopped short on the pass that
/// read it, which is why neither reaches the wire as a sentinel.
///
/// `showtabline` rides the same three relays for the same reason: under
/// `panes = "nvim"` it decides whether view reserves the top row at all,
/// so a session that set it in its config must be heard without waiting
/// for the user to set it again. The payload is the option's own number,
/// floored at zero because nvim takes a negative value as "off".
///
/// [`EngineHandle::register_bridge`]: super::EngineHandle::register_bridge
/// [`FEED_KEYS_CHUNK`]: super::FEED_KEYS_CHUNK
/// [`SCAN_FLOATS_CHUNK`]: super::SCAN_FLOATS_CHUNK
pub(crate) const REGISTER_BRIDGE_CHUNK: &str = concat!(
    "local channel, float_throttle = ...\n",
    "local api = vim.api\n",
    layout_squeeze_lua!(),
    layout_report_lua!(),
    "\
local group = vim.api.nvim_create_augroup('view_bridge_' .. channel,
  { clear = true })
local seen = {}
-- nvim moves the windows beside one a config sets, so only the call says
-- which window the config sized between a resize and view's spread of it
if not _G.view_sized then
  _G.view_sized = {
    win_call = api.nvim_win_call,
    exec2 = api.nvim_exec2,
  }
  local function note(win)
    local ok, tab = pcall(api.nvim_win_get_tabpage, win)
    local noted = ok and _G.view_resize[tab]
    if noted then
      noted.sized = noted.sized or {}
      noted.sized[win] = true
      noted.marks = (noted.marks or 0) + 1
    end
  end
  local function sizes_of(tab)
    local out = {}
    for _, win in ipairs(api.nvim_tabpage_list_wins(tab)) do
      out[#out + 1] = win .. ':' .. api.nvim_win_get_width(win) .. 'x'
        .. api.nvim_win_get_height(win)
    end
    return table.concat(out, ' ')
  end
  -- the window a parsed Ex command run in `win` sets the size of: `:resize`
  -- names one by its number, and `:wincmd |` and `:wincmd _` size `win`
  local function set_by(parsed, win)
    if type(parsed) ~= 'table' then
      return nil
    end
    local args = parsed.args or {}
    if parsed.cmd == 'wincmd' and (args[1] == '|' or args[1] == '_') then
      return win
    end
    if parsed.cmd ~= 'resize' then
      return nil
    end
    local at = type(parsed.range) == 'table' and parsed.range[1]
    if not at then
      return win
    end
    local tab = vim.fn.win_id2tabwin(win)[1]
    local named = vim.fn.win_getid(at, tab)
    return named ~= 0 and named or nil
  end
  local function parse(cmd)
    if type(cmd) ~= 'string' or cmd:find('\\n') then
      return nil
    end
    local ok, parsed = pcall(api.nvim_parse_cmd, cmd, {})
    return ok and parsed.nextcmd == '' and parsed or nil
  end
  -- a call that moves a size notes the window its Ex command sets, and a
  -- move nothing inside the call noted marks the resize as read by sizes
  local function watched(call, run_in, sets)
    return function(...)
      if not (_G.view_resize and next(_G.view_resize)) then
        return call(...)
      end
      local win = run_in(...)
      win = win == 0 and api.nvim_get_current_win() or win
      local ok, tab = pcall(api.nvim_win_get_tabpage, win)
      local noted = ok and _G.view_resize[tab]
      if not noted then
        return call(...)
      end
      local was, marks = sizes_of(tab), noted.marks or 0
      local out = { pcall(call, ...) }
      noted = _G.view_resize[tab]
      if noted and api.nvim_tabpage_is_valid(tab) and was ~= sizes_of(tab) then
        local target = sets and sets(win, ...)
        if target then
          note(target)
        elseif (noted.marks or 0) == marks then
          noted.unseen = true
        end
      end
      if not out[1] then
        error(out[2], 0)
      end
      return unpack(out, 2, table.maxn(out))
    end
  end
  local function current()
    return api.nvim_get_current_win()
  end
  local function first(win)
    return win
  end
  for _, name in ipairs({ 'nvim_win_set_width', 'nvim_win_set_height' }) do
    local set = api[name]
    api[name] = function(win, ...)
      if _G.view_resize and next(_G.view_resize) then
        note(win == 0 and api.nvim_get_current_win() or win)
      end
      return set(win, ...)
    end
  end
  api.nvim_win_call = watched(api.nvim_win_call, first)
  vim.fn.win_execute = watched(vim.fn.win_execute, first, function(win, _, cmd)
    return set_by(parse(cmd), win)
  end)
  api.nvim_exec2 = watched(api.nvim_exec2, current, function(win, cmd)
    return set_by(parse(cmd), win)
  end)
  api.nvim_command = watched(api.nvim_command, current, function(win, cmd)
    return set_by(parse(cmd), win)
  end)
  api.nvim_cmd = watched(api.nvim_cmd, current, function(win, cmd)
    return set_by(cmd, win)
  end)
end
local function remember()
  local sizes = {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    if not floating(win) then
      sizes[win] = { api.nvim_win_get_width(win), api.nvim_win_get_height(win) }
    end
  end
  for tab in pairs(seen) do
    if not api.nvim_tabpage_is_valid(tab) then
      seen[tab] = nil
    end
  end
  seen[api.nvim_get_current_tabpage()] = sizes
end
vim.api.nvim_create_autocmd('VimResized', {
  group = group,
  callback = function()
    local tab = api.nvim_get_current_tabpage()
    local from = seen[tab]
    pcall(remember)
    _G.view_resize = _G.view_resize or {}
    _G.view_resize[tab] = from and {
      from = from,
      raw = seen[tab],
      wanted = { vim.o.winwidth, vim.o.winheight },
      size = { vim.o.columns, vim.o.lines },
    } or nil
  end,
})
vim.api.nvim_create_autocmd('TabClosed', {
  group = group,
  callback = function()
    for tab in pairs(_G.view_resize or {}) do
      if not api.nvim_tabpage_is_valid(tab) then
        _G.view_resize[tab] = nil
      end
    end
  end,
})
local function refill(force)
  local zoom = vim.t.view_zoom
  local size = tiled_area()
  if type(zoom) ~= 'table' or zoom.ended
    or not force and vim.deep_equal(zoom.filled, size)
    or not api.nvim_win_is_valid(zoom.win)
    or api.nvim_win_get_tabpage(zoom.win) ~= api.nvim_get_current_tabpage() then
    return
  end
  -- the zoom's own fill is no config's size
  _G.view_sized.win_call(zoom.win, function()
    _G.view_sized.exec2('wincmd _', {})
    _G.view_sized.exec2('wincmd |', {})
  end)
  zoom.filled = size
  vim.t.view_zoom = zoom
  local filled = api.nvim_tabpage_list_wins(0)
  vim.schedule(function()
    local tab = api.nvim_get_current_tabpage()
    local now = vim.t[tab].view_zoom
    if type(now) ~= 'table' or now.ended or now.win ~= zoom.win then
      return
    end
    -- a window opened or closed since the fill hands cells no config's
    -- evening gave, and view reads that layout from its own report
    if not vim.deep_equal(filled, api.nvim_tabpage_list_wins(tab)) then
      return
    end
    local narrow, short = squeezed(tab)
    for _, win in ipairs(api.nvim_tabpage_list_wins(tab)) do
      if win ~= now.win and not floating(win) and not narrow[win]
        and not short[win] then
        now.ended = true
        vim.t[tab].view_zoom = now
        pcall(report, false)
        return
      end
    end
  end)
end
vim.api.nvim_create_autocmd('WinResized', {
  group = group,
  callback = function()
    pcall(refill)
    pcall(report, false)
    pcall(remember)
  end,
})
vim.api.nvim_create_autocmd('VimResized', {
  group = group,
  callback = function()
    pcall(refill)
  end,
})
vim.api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = 'laststatus',
  callback = function()
    pcall(refill, true)
  end,
})
vim.api.nvim_create_autocmd('TabEnter', {
  group = group,
  callback = function()
    local tab = api.nvim_get_current_tabpage()
    local from = seen[tab]
    pcall(remember)
    if from and not vim.deep_equal(from, seen[tab]) then
      _G.view_resize = _G.view_resize or {}
      _G.view_resize[tab] = {
        from = from,
        raw = seen[tab],
        size = { vim.o.columns, vim.o.lines },
      }
    end
    pcall(refill)
    pcall(report, false)
  end,
})
local window_key, argument = false, false
local takes_argument = {}
for key in ('fFtTrm\\'`\"q@gzZ[]\\28'):gmatch('.') do
  takes_argument[key] = true
end
vim.on_key(function(key)
  if window_key then
    if key:match('^%d$') then
      return
    end
    window_key = false
    argument = key == 'g' and key
    local tab = api.nvim_get_current_tabpage()
    local zoom = vim.t[tab].view_zoom
    if key == '=' and type(zoom) == 'table' and not zoom.ended then
      zoom.ended = true
      vim.t[tab].view_zoom = zoom
      vim.schedule(function()
        pcall(report, false)
      end)
    end
  elseif argument then
    argument = argument == 'g' and (key == \"'\" or key == '`') and key
  elseif takes_argument[key] then
    argument = not (key == 'q' and vim.fn.reg_recording() ~= '') and key
  elseif key == '\\23' and api.nvim_get_mode().mode == 'n' then
    window_key = true
  end
end, api.nvim_create_namespace('view_bridge_' .. channel))
local function read_scheme()\n",
    probed_groups_lua!(),
    "\
end
local function send_scheme(event, name)
  local reading = read_scheme()
  local normal = api.nvim_get_hl(0, { name = 'Normal' })
  reading.fg, reading.bg = normal.fg, normal.bg
  pcall(vim.rpcnotify, channel, 'view_bridge', event, name, reading)
end
local function hook_scheme()
  return vim.api.nvim_create_autocmd('ColorScheme', {
    group = group,
    callback = function(args)
      send_scheme('colorscheme', args.match or '')
    end,
  })
end
local scheme_hook = hook_scheme()
vim.api.nvim_create_autocmd('DiagnosticChanged', {
  group = group,
  callback = function()
    local counts = vim.diagnostic.count(0)
    local errors = counts[vim.diagnostic.severity.ERROR] or 0
    local warnings = counts[vim.diagnostic.severity.WARN] or 0
    pcall(vim.rpcnotify, channel, 'view_bridge', 'diagnostics', errors,
      warnings)
  end,
})
local branch = { seq = 0, given_up = {}, stuck = 0 }
_G.view_branch = branch
local read_branch
local function send_branch(name)
  pcall(vim.rpcnotify, channel, 'view_bridge', 'git', name)
end
local function git(args, on_exit)
  local cmd = { 'git', '--no-optional-locks', '-c',
    'safe.bareRepository=explicit', unpack(args) }
  local ok, started = pcall(vim.system, cmd, { text = true,
    timeout = 3000, env = { GIT_NO_LAZY_FETCH = '1' } }, on_exit)
  if not ok then
    branch.error = tostring(started)
    return nil
  end
  return started
end
local function trimmed(text)
  return ((text or ''):gsub('%s+$', ''))
end
local function why(res)
  if res.code == 124 then
    return 'git did not answer within 3000 ms'
  end
  if (res.signal or 0) ~= 0 then
    return 'git was ended by signal ' .. res.signal
  end
  return trimmed(res.stderr)
end
local function answered(res)
  return res.code == 0 and (res.signal or 0) == 0
end
local function settle(seq, name, reason)
  if seq ~= branch.seq then
    if branch.given_up[seq] then
      branch.given_up[seq] = nil
      branch.stuck = branch.stuck - 1
    end
    return
  end
  branch.proc, branch.error = nil, reason
  if branch.again then
    branch.again = false
    return read_branch()
  end
  send_branch(name)
end
local function give_up(seq)
  if seq ~= branch.seq or not branch.proc then
    return
  end
  pcall(branch.proc.kill, branch.proc, 9)
  branch.given_up[seq], branch.stuck = true, branch.stuck + 1
  branch.seq, branch.proc = seq + 1, nil
  branch.error = 'git did not exit after it was stopped'
  send_branch('')
  if branch.again then
    branch.again = false
    read_branch()
  end
end
read_branch = function()
  if branch.proc then
    branch.again = true
    return
  end
  if branch.stuck >= 2 then
    return send_branch('')
  end
  branch.seq = branch.seq + 1
  local seq = branch.seq
  local proc = git({ 'symbolic-ref', '--short', '-q', 'HEAD' }, function(res)
    if answered(res) then
      return settle(seq, trimmed(res.stdout))
    end
    if res.code ~= 1 or seq ~= branch.seq then
      return settle(seq, '', why(res))
    end
    local short = git({ 'rev-parse', '--short', 'HEAD' }, function(head)
      settle(seq, answered(head) and trimmed(head.stdout) or '', why(head))
    end)
    if short then
      branch.proc = short
    else
      settle(seq, '', branch.error)
    end
  end)
  if not proc then
    return settle(seq, '', branch.error)
  end
  branch.proc = proc
  vim.defer_fn(function()
    give_up(seq)
  end, 6000)
end
local branch_live = vim.v.vim_did_enter == 1
vim.api.nvim_create_autocmd({ 'BufEnter', 'DirChanged', 'FocusGained' }, {
  group = group,
  callback = function()
    if branch_live then
      read_branch()
    end
  end,
})
vim.api.nvim_create_autocmd(
  { 'BufEnter', 'BufFilePost', 'BufWritePost', 'BufModifiedSet' }, {
  group = group,
  callback = function()
    pcall(vim.rpcnotify, channel, 'view_bridge', 'buffer', vim.fn.expand('%:t'),
      vim.bo.modified, vim.bo.filetype)
  end,
})
local float_armed, float_pending = false, false
local function report_float(win)
  local cfg = vim.api.nvim_win_get_config(win)
  if cfg.relative == '' then
    return
  end
  local buf = vim.api.nvim_win_get_buf(win)
  -- `vim.bo` on a buffer the current tab page does not show makes nvim
  -- spend a window handle on its autocommand window, at whatever moment
  -- this scan happens to run; `getbufvar` reads it without one
  pcall(vim.rpcnotify, channel, 'view_bridge', 'float', win, buf,
    math.floor(cfg.row or 0), math.floor(cfg.col or 0),
    cfg.width, cfg.height, cfg.zindex or 0,
    vim.fn.getbufvar(buf, '&filetype'),
    vim.api.nvim_buf_get_name(buf), cfg.anchor or 'NW',
    cfg.hide == true)
end
local function scan_floats()
  float_armed = false
  for _, win in ipairs(vim.api.nvim_list_wins()) do
    pcall(report_float, win)
  end
  pcall(vim.rpcnotify, channel, 'view_bridge', 'float_sweep')
  if float_pending then
    float_pending = false
    float_armed = true
    vim.defer_fn(scan_floats, float_throttle)
  end
end
local function arm_float_scan()
  if float_armed then
    float_pending = true
    return
  end
  float_armed = true
  vim.defer_fn(scan_floats, float_throttle)
end
vim.api.nvim_create_autocmd({ 'CmdlineEnter', 'CmdlineChanged',
  'ModeChanged', 'CursorHold', 'CursorHoldI', 'WinEnter',
  'WinClosed', 'WinNew' }, {
  group = group,
  callback = arm_float_scan,
})
vim.api.nvim_create_autocmd('User', {
  group = group,
  pattern = 'ViewScanFloats',
  callback = arm_float_scan,
})
local function relay_ttimeout()
  local within = vim.o.ttimeout and math.max(vim.o.ttimeoutlen, 0) or 0
  pcall(vim.rpcnotify, channel, 'view_bridge', 'ttimeout', tostring(within))
end
local function relay_showtabline()
  pcall(vim.rpcnotify, channel, 'view_bridge', 'showtabline',
    math.max(vim.o.showtabline, 0))
end
relay_ttimeout()
relay_showtabline()
vim.api.nvim_create_autocmd('VimEnter', {
  group = group,
  callback = function()
    relay_ttimeout()
    relay_showtabline()
    vim.schedule(function()
      branch_live = true
      read_branch()
    end)
    send_scheme('launch_scheme', vim.g.colors_name or '')
    api.nvim_del_autocmd(scheme_hook)
    scheme_hook = hook_scheme()
  end,
})
vim.api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'ttimeout', 'ttimeoutlen' },
  callback = relay_ttimeout,
})
vim.api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = 'showtabline',
  callback = relay_showtabline,
})
vim.api.nvim_create_autocmd('VimLeavePre', {
  group = group,
  callback = function()
    ",
    leave_call_lua!(),
    "
    -- a session's server closes view's socket channel once the quit is
    -- announced, so view ends even when a later VimLeave hangs
    if vim.tbl_contains(vim.g.view_channels or {}, channel) then
      pcall(vim.fn.chanclose, channel)
    end
  end,
})"
);

/// The float watcher's throttle in the milliseconds `vim.defer_fn` takes,
/// read off view-core's own [`view_core::update::FLOAT_SCAN_THROTTLE`] so
/// the chunk and the update module that explains it cannot disagree.
pub(crate) const FLOAT_SCAN_THROTTLE_MS: u64 =
    view_core::update::FLOAT_SCAN_THROTTLE.as_millis() as u64;

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    /// The leave hook makes the call the stand-ins share, in the text the
    /// chunk carried before the call was shared.
    #[test]
    fn the_leave_hook_makes_the_call_the_stand_ins_share() {
        let call = concat!(
            "  callback = function()\n",
            "    pcall(vim.rpcrequest, channel, 'view_leaving', vim.v.exiting,\n",
            "      vim.fn.eval([[get(v:, 'exitreason', '')]]))\n",
            "    -- a session's",
        );
        assert!(REGISTER_BRIDGE_CHUNK.contains(call));
        assert!(REGISTER_BRIDGE_CHUNK.contains(LEAVE_CALL));
    }

    /// Every trigger the bridge exists to carry lives in the one group, and
    /// that group clears itself: a consumer added later must not need its own
    /// registration, and re-registering after an engine restart must not
    /// stack a second copy of every autocommand.
    #[test]
    fn the_bridge_chunk_hooks_every_trigger_in_one_self_clearing_group() {
        for event in [
            "'ColorScheme'",
            "'DiagnosticChanged'",
            "'BufEnter'",
            "'DirChanged'",
            "'FocusGained'",
            "'BufFilePost'",
            "'BufWritePost'",
            "'BufModifiedSet'",
            "'CmdlineEnter'",
            "'CmdlineChanged'",
            "'ModeChanged'",
            "'CursorHold'",
            "'CursorHoldI'",
            "'WinEnter'",
            "'WinClosed'",
            "'WinNew'",
            "'ViewScanFloats'",
            "'OptionSet'",
            "'WinResized'",
            "'VimResized'",
            "'TabEnter'",
        ] {
            assert!(
                REGISTER_BRIDGE_CHUNK.contains(event),
                "the bridge must hook {event}"
            );
        }
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("vim.on_key(")
                && REGISTER_BRIDGE_CHUNK
                    .contains("nvim_create_namespace('view_bridge_' .. channel)"),
            "the bridge must read the keys nvim runs, under one namespace a restart replaces"
        );
        assert_eq!(
            REGISTER_BRIDGE_CHUNK.matches("nvim_create_augroup").count(),
            1,
            "one group, or a restart can lose one registration and leave the others working"
        );
        assert!(REGISTER_BRIDGE_CHUNK.contains("'view_bridge_' .. channel,\n  { clear = true }"));
        assert_eq!(
            // the argument list rather than the call, so a notify wrapped in
            // a `pcall` is still one of these
            REGISTER_BRIDGE_CHUNK
                .matches("channel, 'view_bridge'")
                .count(),
            9,
            "colorscheme with its reading, plus diagnostics, git, \
             buffer, float, the escape timing, the tab-row option and the \
             layout each sending their own richer payload instead of a bare \
             match, and the marker that closes a float scan"
        );
    }

    /// The float watcher's load-bearing properties, each of which is a
    /// silent defect if it drifts: a scan that is never armed twice at once
    /// reports a storm once per window rather than once per event, a scan
    /// that dropped hidden windows would stop reporting the float view has
    /// taken over and freeze its rows at whatever the menu held when the
    /// hide landed, a scan whose delay drops under nvim-cmp's own debounce
    /// runs before the window it exists to see, an anchor left off the wire
    /// puts an NE float's right edge where its left edge should be, a scan
    /// that reported only what changed would name a covering float once and
    /// then never again, and a window absorbed by the running throttle with
    /// no trailing scan behind it is a float nothing ever reports.
    ///
    /// The trailing scan is asserted live in
    /// `crates/view/tests/bridge_live.rs`, which opens a float after the
    /// leading scan has run; this is the cheap pin that fails first.
    #[test]
    fn the_float_watcher_scans_windows_throttled_and_reports_a_hidden_one() {
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("nvim_list_wins()"),
            "a float watcher cannot be built on WinNew: every observed \
             plugin opens its window with noautocmd \
             (docs/surface-float-wire-capture.md)"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("cfg.hide == true)"),
            "the hide flag rides on the sighting: a scan that dropped the \
             window view hid would leave the palette holding the candidates \
             the menu had at the keystroke the hide went out on"
        );
        assert!(
            !REGISTER_BRIDGE_CHUNK.contains("or cfg.hide"),
            "a hidden float is still walked, because that walk is how an \
             absorbed menu's rows keep being re-read as the prefix narrows"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("if float_armed then"),
            "the throttle is what bounds a float storm to one walk per window"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("vim.defer_fn(scan_floats, float_throttle)"),
            "the delay is view-core's own FLOAT_SCAN_THROTTLE, which is where \
             the rule that it outlast nvim-cmp's debounce is asserted"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("cfg.anchor or 'NW'"),
            "an NE-anchored float's col is its right edge; dropping the anchor \
             places nvim-notify's toast off the grid entirely"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("float_pending = true"),
            "an event absorbed by the running window still owes a scan: its \
             own float appears 61 ms later, after the leading edge has \
             already fired"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("pcall(report_float, win)"),
            "one window closing mid-walk must not cost the floats behind it, \
             and the timer-driven notify is the one that can outlive its \
             channel"
        );
        assert!(
            !REGISTER_BRIDGE_CHUNK.contains("float_seen"),
            "a scan reports what it sees: the keystroke that arms the next \
             scan is the one that dismissed the toast the last scan raised, \
             so a float whose geometry the next character does not move \
             would be named once and then covered silently"
        );
    }

    /// The statusline's diagnostics, git, and buffer triggers each compute a
    /// real payload rather than forwarding `args.match` -- see
    /// [`REGISTER_BRIDGE_CHUNK`]'s doc for why none of the three blocks
    /// nvim's main loop by doing so.
    #[test]
    fn the_bridge_chunk_computes_richer_payloads_for_the_statusline_triggers() {
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("vim.diagnostic.count(0)"),
            "diagnostics must read real counts, not forward a bare match"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("pcall(vim.system, cmd, { text = true,"),
            "the git lookup must run asynchronously, off nvim's main loop"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("local ok, started = pcall(vim.system, cmd,"),
            "a machine with no git refuses the spawn with an error, which \
             must stay inside the read"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK
                .contains(&format!("timeout = {}", BRANCH_READ_TIMEOUT.as_millis()))
                && REGISTER_BRIDGE_CHUNK
                    .contains(&format!("within {} ms", BRANCH_READ_TIMEOUT.as_millis()))
                && REGISTER_BRIDGE_CHUNK
                    .contains(&format!("end, {})", BRANCH_READ_GIVE_UP.as_millis())),
            "the chunk's bounds on a branch read are the ones view states"
        );
        let triggers = REGISTER_BRIDGE_CHUNK
            .find("'BufEnter', 'DirChanged', 'FocusGained'")
            .expect("the git triggers");
        assert!(
            REGISTER_BRIDGE_CHUNK[triggers..].contains("if branch_live then\n      read_branch()"),
            "a git trigger must not spawn while nvim is starting"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains(
                "relay_showtabline()\n    vim.schedule(function()\n      \
                 branch_live = true\n      read_branch()"
            ),
            "the first read is scheduled from VimEnter, behind the startup hook"
        );
        assert!(
            REGISTER_BRIDGE_CHUNK.contains("vim.fn.expand('%:t')")
                && REGISTER_BRIDGE_CHUNK.contains("vim.bo.modified"),
            "the buffer trigger must carry the current file's name and modified flag"
        );
    }
}
