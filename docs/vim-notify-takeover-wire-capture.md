# Wire capture: the `vim.notify` takeover (`HOLD_NOTIFY_CHUNK`)

Captured live against the pinned engine: every value below reflects an actual
run of the pinned binary. Source of truth for what "re-pointed at the engine
default" (spec §5.5) means on the wire, and for what
`view_engine::nvim_api::HOLD_NOTIFY_CHUNK` reproduces.

## Engine identity

```
$ nvim --version | head -3
NVIM v0.12.4
Build type: Release
LuaJIT 2.1.1787058514
```

Matches `.engine-pin` (`v0.12.4`) exactly. `nvim_exec_lua` answers
`vim.version().api_level` = `14`.

## Capture method

A standalone Python msgpack-rpc client, the same shape
`docs/toast-routing-wire-capture.md` uses: `nvim --embed --clean` (never
`--headless`, which suppresses `ext_messages` redraws entirely), hermetic
`XDG_*`/`HOME` isolation, full ext-option set at attach
(`ext_linegrid`/`ext_cmdline`/`ext_popupmenu`/`ext_messages`/`ext_tabline`).
Every `msg_*` event in each redraw batch is drained between calls, so each
block below is the whole message traffic one `vim.notify` call produced.

Two axes are walked on both sides of the takeover, because a reproduction
only covers what was varied: **level**, all five `vim.log.levels` values,
and **opts**, the four shapes the pinned default distinguishes
(`{ _truncate = true }`, `{ _truncate = false }`, no opts at all, and an opts
table carrying something the default ignores).

## Finding: the engine default is not recoverable once a plugin patches it

`vim.notify` is a field of the `vim` table itself, and the module a `require`
reaches for it *is* that table:

```
$ nvim --headless --clean -c 'lua ...' -c q
require vim._core.editor: true table
m.notify == vim.notify: true
m == vim (same table?): true
```

So after `vim.notify = plugin_fn`:

```
after patch: vim.notify == orig   false
m.notify == orig                  false
```

There is no second reference to restore from. A takeover therefore either saves
the function standing when it runs, or reproduces the default's behaviour.
Saving is wrong here: nvim-notify's own documented setup is
`vim.notify = require('notify')` in `init.lua`, and the plan is applied at
`VimEnter`, so the saved function is very often the plugin's; the exact inverse
of the takeover. `HOLD_NOTIFY_CHUNK` reproduces, and this capture is what it
reproduces from.

## Finding: the default's wire output, one call per `vim.log.levels` value

`vim.log.levels` on the pin:

```
{'TRACE': 0, 'DEBUG': 1, 'INFO': 2, 'WARN': 3, 'ERROR': 4, 'OFF': 5}
```

`debug.getinfo(vim.notify)` → `source = 'vim/_core/editor'`,
`linedefined = 548`, `nparams = 3`.

Each call below is `vim.notify('default-<level>', vim.log.levels.<LEVEL>)`, and
the line under it is the entire `msg_*` traffic it produced:

```
=== default vim.notify @ TRACE ===
  ['msg_show', ['echomsg', [[0, 'default-trace', 0]], False, True, False, 1, '']]
=== default vim.notify @ DEBUG ===
  ['msg_show', ['echomsg', [[0, 'default-debug', 0]], False, True, False, 2, '']]
=== default vim.notify @ INFO ===
  ['msg_show', ['echomsg', [[0, 'default-info', 0]], False, True, False, 3, '']]
=== default vim.notify @ WARN ===
  ['msg_show', ['echomsg', [[45, 'default-warn', 26]], False, True, False, 4, '']]
=== default vim.notify @ ERROR ===
  ['msg_show', ['echoerr', [[25, 'default-error', 6]], False, True, False, 5, '']]
```

Three distinct shapes cover all five levels: `TRACE`/`DEBUG`/`INFO` are one
unhighlighted `echomsg`, `WARN` is an `echomsg` under `WarningMsg` (hl id 26),
and `ERROR` is a `msg_show` of kind `echoerr` under hl id 6. A call passing no
level at all takes the unhighlighted arm:

```
vim.notify('no-level')                                   -> [True]
    ['msg_show', ['echomsg', [[0, 'no-level', 0]], False, True, False, 1, '']]
vim.notify('multi\nline')                                -> [True]
    ['msg_show', ['echomsg', [[0, 'multi\nline', 0]], False, True, False, 3, '']]
```

The default does not stringify its argument. A non-string `msg` is refused by
`nvim_echo` itself, from inside the default:

```
vim.notify({ 1, 2 })
  -> [False, '[string "vim/_core/editor"]:550: Invalid chunk: expected Array with 1 or 2 Strings']
```

`HOLD_NOTIFY_CHUNK` passes `msg` through unconverted for that reason: a
takeover that stringified would hand nvim a message the caller never wrote, and
would accept a call the engine rejects.

## Finding: `opts` is not ignored; `_truncate` reaches `nvim_echo`

The reproduction target, read directly from the pinned tree:

```
$ sed -n '548,555p' \
    "$VIMRUNTIME/lua/vim/_core/editor.lua"
function vim.notify(msg, level, opts) -- luacheck: no unused args
  local chunks = { { msg, level == vim.log.levels.WARN and 'WarningMsg' or nil } }
  vim.api.nvim_echo(
    chunks,
    true,
    { err = level == vim.log.levels.ERROR, _truncate = opts and opts._truncate }
  )
end
```

`opts` carries one term the default forwards, `_truncate`, so a reproduction
that took `(msg, level, _)` would be a partial one. The opts axis, walked
against the default before the takeover is installed (200 `T` s, wider than the
80-column capture UI, so a truncation would be visible in the echoed length):

```
=== default @ INFO opts={ _truncate = true } ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=208, head='default-TTTTTTTTTT']
=== default @ INFO opts={ _truncate = false } ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=208, head='default-TTTTTTTTTT']
=== default @ INFO opts=nil opts ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=208, head='default-TTTTTTTTTT']
=== default @ INFO opts={ title = 't' } ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=14, head='default-titled']
```

`_truncate` is **inert on this pin over `ext_messages` **: the flag shortens
what nvim itself draws in the message area, and an externalized consumer
receives the whole text either way, so all three long-message rows are the same
208 characters. That is a measured result on this pin, and `HOLD_NOTIFY_CHUNK`
forwards the flag anyway, so the reproduction stays true term for term if a
later pin gives the flag an observable effect. Nothing else in this repo would
catch that change.

## The chunk, and its output beside the default's

verbatim `HOLD_NOTIFY_CHUNK`:

```lua
local channel = ...
local function channel_open(chan)
  return next(vim.api.nvim_get_chan_info(chan)) ~= nil
end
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
local function send(...)
  local reached = false
  for _, chan in ipairs(open_views() or { channel }) do
    reached = pcall(vim.rpcnotify, chan, ...) or reached
  end
  if not reached and ... == 'view_invoke' then
    error('view: no view is attached to run this', 0)
  end
end
local function send_own(...)
  if not pcall(vim.rpcnotify, channel, ...) then
    send(...)
  end
end
local function is_engine_notify(fn)
  if type(fn) ~= 'function' or type(vim.notify_once) ~= 'function' then
    return false
  end
  if rawequal(fn, rawget(_G, 'view_notify_hold')) then
    return true
  end
  local ok, sink = pcall(debug.getinfo, fn, 'S')
  local fine, own = pcall(debug.getinfo, vim.notify_once, 'S')
  return ok and fine and sink ~= nil and own ~= nil
    and sink.source == own.source
end
local function notify_source(fn)
  local ok, info = pcall(debug.getinfo, fn, 'S')
  if ok and info ~= nil and info.source ~= nil then
    return info.source
  end
  return tostring(fn)
end
local notify = assert(load([[
local msg, level, opts = ...
local chunks =
  { { msg, level == vim.log.levels.WARN and 'WarningMsg' or nil } }
vim.api.nvim_echo(chunks, true, {
  err = level == vim.log.levels.ERROR,
  _truncate = opts and opts._truncate,
})
]], '@view (the message area)'))
-- the hold a view already attached to this server set is view's own
local before = rawget(_G, 'view_notify_hold')
_G.view_notify_hold = notify
local seen = {}
local function report(held)
  local source = notify_source(held)
  if seen[source] then
    return
  end
  seen[source] = true
  send_own('view_bridge', 'channel_held',
    'vim.notify', source)
end
local function hold()
  if vim.notify ~= notify then
    local held = vim.notify
    vim.notify = notify
    if not is_engine_notify(held) and not rawequal(held, before) then
      report(held)
    end
  end
end
hold()
local group = vim.api.nvim_create_augroup(
  'view-hold-notify', { clear = true })
vim.api.nvim_create_autocmd('SafeState', {
  group = group,
  callback = hold,
})
```

The global is the hold's own function published under a name every reading of
`vim.notify` can compare against by identity. Without it the readings fall back
to comparing `debug.getinfo(...).source` against `vim.notify_once`'s, and
view's hold, which stands apart from the engine's default, reads as a
plugin's notifier in the session that installed it.

Run in the same session, immediately after the block above, then one
`vim.notify('held-<level>', …)` per level:

```
=== held vim.notify @ TRACE ===
  ['msg_show', ['echomsg', [[0, 'held-trace', 0]], False, True, False, 10, '']]
=== held vim.notify @ DEBUG ===
  ['msg_show', ['echomsg', [[0, 'held-debug', 0]], False, True, False, 11, '']]
=== held vim.notify @ INFO ===
  ['msg_show', ['echomsg', [[0, 'held-info', 0]], False, True, False, 12, '']]
=== held vim.notify @ WARN ===
  ['msg_show', ['echomsg', [[45, 'held-warn', 26]], False, True, False, 13, '']]
=== held vim.notify @ ERROR ===
  ['msg_show', ['echoerr', [[25, 'held-error', 6]], False, True, False, 14, '']]
```

and the same opts axis, run against the held function in the same session:

```
=== held @ INFO opts={ _truncate = true } ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=205, head='held-TTTTTTTTTTTTT']
=== held @ INFO opts={ _truncate = false } ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=205, head='held-TTTTTTTTTTTTT']
=== held @ INFO opts=nil opts ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=205, head='held-TTTTTTTTTTTTT']
=== held @ INFO opts={ title = 't' } ===
  ['msg_show', kind='echomsg', attr=0, hl=0, len=11, head='held-titled']
```

Kind, attr id and hl id match the default's row for row on both axes; the
lengths differ by exactly the three characters between the `default-` and
`held-` tags. Only the message text and the monotonically increasing message id
differ. That is the whole of "re-pointed at the engine default": a
consumer reading `msg_show` cannot tell the two apart.

One divergence sits in the error text alone; the message traffic matches: a
non-string `msg` is refused by `nvim_echo` from inside the held function too,
with the same message, but the location names the takeover's own chunk where
the default names the runtime file.

```
held      -> [0, 'Lua: [string "<nvim>"]:4: Invalid chunk: expected Array with 1 or 2 Strings ...']
default   -> [False, '[string "vim/_core/editor"]:550: Invalid chunk: expected Array with 1 or 2 Strings']
```

Unavoidable for any reproduction; a Lua function knows where it was compiled;
and it reaches only a caller that already passed an argument the API rejects.

`vim.notify_once` routes through the held function too; it calls `vim.notify`
by name and holds no reference of its own:

```
notify_once -> ['msg_show', ['echomsg', [[0, 'once-routed', 0]], False, True, False, 1, '']]
```

## Finding: the guard holds, and a plain assignment does not

With the chunk above installed, a plugin patches the function and nvim is given
one turn on its main loop:

```
### a plugin re-patches vim.notify after the takeover
_G.__plugin installed, vim.notify == _G.__plugin: true
after SafeState, vim.notify is the plugin's: false
=== vim.notify after the re-assert ===
  ['msg_show', ['echomsg', [[0, 'after-repatch', 0]], False, True, False, 19, '']]
the plugin function saw: nil
```

The same session driven from a chunk whose last line is a plain
`vim.notify = notify` with no autocmd; the falsifiable control:

```
### a plugin re-patches vim.notify after the takeover
_G.__plugin installed, vim.notify == _G.__plugin: true
after SafeState, vim.notify is the plugin's: true
=== vim.notify after the re-assert ===
  (nothing)
the plugin function saw: after-repatch
```

Nothing reaches `ext_messages` at all: the message goes to the plugin, which is
where a one-shot takeover leaves it.

Re-applying the chunk replaces its guard (`clear = true` on the augroup) in
place, so a second one never stacks. An idle transition that changed nothing
writes nothing:

```
chunk err (2nd apply): None
autocmds on the group: 1
unchanged across SafeState: true
```
