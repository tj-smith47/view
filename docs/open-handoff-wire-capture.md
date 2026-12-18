# Open hand-off wire capture

What nvim sends view when it is asked to edit a picture or a video and the
hand-off is registered.

## Engine identity

```
$ nvim --version | head -1
NVIM v0.12.4
```

Matches `.engine-pin` (`v0.12.4`) exactly.

## Capture method

The capture runs `nvim --clean --headless --embed` and speaks msgpack-RPC
over its stdio, with `HOME` and the `XDG_*` directories set to a scratch
root. It reads its channel id from `nvim_get_api_info` and registers the
chunk with that id and the patterns of both classes. It changes into a
directory holding `A.txt` and `pic.png`, edits `A.txt`, then sends
`nvim_command` with `edit pic.png` and keeps every byte it reads until the
reply to that request. It then asks nvim for the current buffer's name and
the number of listed buffers, keeping the notifications that arrive ahead of
that reply. The last line is that read, taken once nvim has run the
callbacks the edit queued.

`crates/view-engine/tests/open_handoff_live.rs` reruns this path on the
pinned engine. Its first case registers the shipped chunk, edits `pic.png`
from `A.txt`, and checks the path view receives and the buffers nvim is left
with.

The shipped chunk, verbatim `OPEN_HANDOFF_CHUNK`:

```lua
local channel, patterns = ...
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
local group = vim.api.nvim_create_augroup('view_open', { clear = true })
local fresh, leaving = nil, {}
vim.api.nvim_create_autocmd('WinNew', {
  group = group,
  callback = function()
    fresh = vim.api.nvim_get_current_win()
    vim.schedule(function()
      fresh = nil
    end)
  end,
})
vim.api.nvim_create_autocmd('BufEnter', {
  group = group,
  callback = function(args)
    local alt = vim.fn.bufnr('#')
    if alt ~= args.buf then
      vim.w.view_open_alt = alt
      vim.b.view_open_alt = alt
    end
  end,
})
local skipped = {}
local function matcher(pattern)
  local regpat = vim.fn.glob2regpat(pattern)
  if vim.o.fileignorecase then
    regpat = '\\c' .. regpat
  end
  local ok, rx = pcall(vim.regex, regpat)
  return ok and rx or nil
end
local function names(rx, pattern, paths)
  if not pattern:find('/') then
    return rx:match_str(vim.fn.fnamemodify(paths[1], ':t')) ~= nil
  end
  for _, path in ipairs(paths) do
    if rx:match_str(path) then
      return true
    end
  end
  return false
end
local function claimed(paths, events, catch_all)
  for _, au in ipairs(vim.api.nvim_get_autocmds({ event = events })) do
    if au.group ~= group and not au.buflocal then
      local rx = matcher(au.pattern)
      if not rx and au.event == 'BufReadCmd' then
        return true
      elseif not rx then
        local key = au.event .. ' ' .. au.pattern .. ' '
          .. (au.group_name or '')
        if not skipped[key] then
          skipped[key] = true
          send_own('view_bridge', 'open_pattern_skipped',
            au.event, au.pattern, au.group_name or '')
        end
      elseif names(rx, au.pattern, paths)
        and not (catch_all and names(rx, au.pattern, { catch_all })) then
        return true
      end
    end
  end
  return false
end
-- an error as nvim reports it: the throwpoint of the command that caught
-- it taken off, and the frames that put the handler under the check: the
-- three of its `vim.cmd` and the four `stack` names, the check's own down
-- to the `BufReadCmd` callback. LuaJIT shortens a deep traceback to its
-- head, a `\t...` line and its tail, so the frames may start part way
-- through, right after that line.
-- the handler's pattern and the error it raised, below any function or
-- autocommand that raised it for the handler
local cause = 'SwapExists Autocommands for "([^"]*)".-: (.*)$'
local function reported(err, stack)
  local text = tostring(err)
  text = select(2, text:match(cause)) or text:match('Vim%(%a+%):(.*)$')
    or text
  -- a failing `vim.cmd` in a Lua handler names the chain it ran under,
  -- which holds the hand-off's own `BufReadCmd`
  text = text:gsub('BufReadCmd Autocommands for "[^"]*"%.%.script '
    .. 'nvim_exec2%(%) called at BufReadCmd Autocommands for "[^"]*"'
    .. ':0%[1%]%.%.', '')
  local lines = vim.split((text:gsub('^Vim%(%a+%):', ''):gsub('^Vim:', '')),
    '\n', { plain = true })
  local frames = { "\t[C]: in function 'nvim_exec2'", false,
    "\t[C]: in function 'pcall'" }
  vim.list_extend(frames, vim.list_slice(vim.split(stack or '', '\n',
    { plain = true }), 2, 5))
  -- whether `lines` from `i` on are the frames from the `from`th on
  local function at_frames(i, from)
    for k = from, #frames do
      local line = lines[i + k - from]
      if line == nil or (frames[k] and line ~= frames[k]) then
        return false
      end
    end
    return true
  end
  local function cut(i, from)
    for _ = from, #frames do
      table.remove(lines, i)
    end
  end
  for i = 1, #frames == 7 and #lines or 0 do
    if at_frames(i, 1) then
      cut(i, 1)
      break
    elseif lines[i] == '\t...' then
      for from = 2, #frames do
        if at_frames(i + 1, from) then
          cut(i + 1, from)
          return table.concat(lines, '\n')
        end
      end
    end
  end
  return table.concat(lines, '\n')
end
-- Shows `text` as nvim shows an error and says whether it was shown.
-- Inside a request it fails the request instead, and `v:errmsg` keeps
-- what it held. Where it fails the request it is the last call before
-- the callback returns, since an API call after it clears the abort it
-- causes there.
local reporter = vim.api.nvim_create_augroup('view_open_report',
  { clear = true })
-- a Vimscript string that reads as `text`
local function quoted(text)
  return '"' .. text:gsub('[%c"\\]', function(c)
    return ('\\x%02x'):format(c:byte())
  end) .. '"'
end
-- raises a Lua error that reads as `text`, since nvim adds no position
-- and no traceback to an error that is not a string, and `thrown` is the
-- same written as Lua
local function fail(text)
  error(setmetatable({}, { __tostring = function()
    return text
  end }))
end
local function thrown(text)
  return 'error(setmetatable({}, { __tostring = function() return '
    .. (('%q'):format(text):gsub('\\\n', '\\n')) .. ' end }))'
end
-- The handler's own command, raising `text` and nothing else, so a
-- request fails naming that command. An expression that raises is made
-- to fail after it, at a `+` with nothing after it or at a word after it,
-- which reports nothing once an error is given, so the command prints and
-- assigns nothing, as when nvim's own evaluation fails. Any other command
-- raises it from `:call`.
local function again(command, text)
  local lua = text:match('^E5108: Lua: (.*)$')
  if command == 'echoerr' or command == 'throw' then
    return command .. ' ' .. quoted(text)
  elseif command == 'lua' and lua then
    return 'lua ' .. thrown(lua)
  end
  local raise = lua and 'luaeval(' .. quoted(thrown(lua)) .. ')'
    or 'nvim_err_writeln(' .. quoted(text) .. ')'
  local forms = { call = 'call %s', let = 'let g:view_open_raised = %s +',
    const = 'const g:view_open_raised = %s +', ['if'] = 'if %s x | endif',
    ['while'] = 'while %s x | endwhile', ['for'] = 'for _ in %s x | endfor' }
  for _, name in ipairs({ 'echo', 'echon', 'echomsg', 'execute', 'eval' }) do
    forms[name] = name .. ' %s +'
  end
  return (forms[command] or forms.call):format(raise)
end
-- a name `pattern` matches as it is written: each `{...}` its first
-- alternative, each `[...]` the first character the class admits
local function spelled(pattern)
  pattern = pattern:gsub('{([^,}]*)[^}]*}', '%1')
  local out, i = {}, 1
  while i <= #pattern do
    local j = i + 1
    if pattern:sub(i, i) == '[' then
      j = j + (pattern:sub(j, j):match('[!^]') and 1 or 0)
      j = j + (pattern:sub(j, j) == ']' and 1 or 0)
      while j <= #pattern and pattern:sub(j, j) ~= ']' do
        local close = pattern:sub(j, j + 1) == '[:'
          and pattern:find(':]', j + 2, true)
        j = close and close + 2 or j + 1
      end
    end
    local class = pattern:sub(i, i) == '[' and j <= #pattern
      and pattern:sub(i, j) or nil
    local ok, rx = pcall(vim.regex, '\\C^' .. (class or '') .. '$')
    local byte = nil
    for b = 33, 126 do
      if class and ok and rx:match_str(string.char(b)) then
        byte = string.char(b)
        break
      end
    end
    if byte then
      out[#out + 1], i = byte, j + 1
    else
      out[#out + 1], i = pattern:sub(i, i), i + 1
    end
  end
  return table.concat(out)
end
local made = 0
local function report(text, buf, verdict)
  -- what nvim shows of a value thrown and not caught, which it writes
  -- into a buffer of 1024 bytes
  local said = verdict.command == 'throw'
    and ('E605: Exception not caught: ' .. text):sub(1, 1024)
    or verdict.said or text
  local before, held = vim.v.errmsg, said
  if verdict.fired then
    -- the background load's attention message waits for its key here,
    -- with `v:errmsg` holding the error as nvim's does, and keeps what a
    -- callback sets meanwhile
    vim.v.errmsg = text
    vim.api.nvim_echo({}, false, {})
    held = vim.v.errmsg
  end
  vim.v.errmsg = ''
  -- a Lua callback's error, which nvim raises under `:append`
  local body = verdict.command == 'append'
    and text:match('^Lua callback: (.*)$')
  local ran, named = false, nil
  if verdict.handler then
    -- raised again from a `SwapExists` autocommand as the handler raised
    -- it, so nvim shows it with its kind, keeps it in its history and
    -- fails a request with it as it does the handler's, and draws nothing
    -- first. It fires on the handler's own pattern for the buffer, which
    -- matches the name as typed and the full name alike and splits neither
    -- at a comma. Where that pattern names it no more, it fires under a
    -- name spelled from the pattern, and else on the buffer.
    local function raise(at, fire)
      local function on(opts)
        opts.group, opts.once = reporter, true
        vim.api.nvim_create_autocmd('SwapExists', vim.tbl_extend('error',
          opts, at))
      end
      on({ callback = function()
        ran = true
      end })
      if body then
        on({ callback = function()
          fail(body)
        end })
      elseif verdict.command == 'append' then
        -- a Lua callback that reported its errors itself, raised again
        -- each the way it was reported, with what followed a held one: an
        -- `err` echo shown during the check keeps its history entry from
        -- then, `nvim_err_writeln` keeps none
        on({ callback = function()
          for _, said in ipairs(verdict.via or {}) do
            if said.replay then
              said.replay[1](unpack(said.replay, 2, said.replay.n))
            elseif said.shown then
              vim.api.nvim_echo({ { said.text } }, false, { err = true })
            else
              vim.api.nvim_err_writeln(said.text)
            end
          end
          if not verdict.via then
            vim.api.nvim_err_writeln(text)
          end
        end })
      elseif verdict.command == '' then
        -- an error a user command raises itself names no command; the
        -- command gets a name no other command has
        local lua = text:match('^Lua :command callback: (.*)$')
        repeat
          made = made + 1
          named = 'ViewOpenRaised' .. made
        until vim.fn.exists(':' .. named) ~= 2
        vim.api.nvim_buf_create_user_command(0, named, function()
          if lua then
            fail(lua)
          end
          vim.api.nvim_err_writeln(text)
        end, {})
        on({ command = named })
      else
        on({ command = again(verdict.command, text) })
      end
      vim.api.nvim_exec_autocmds('SwapExists', vim.tbl_extend('error',
        { group = reporter, modeline = false }, fire))
      -- removes the callbacks where the pattern did not match, and leaves
      -- the abort set, since no error check wraps this call
      vim.api.nvim_clear_autocmds({ group = reporter })
    end
    if not verdict.handler:find('^<buffer=%d+>$') then
      raise({ pattern = verdict.handler }, { buffer = buf })
      if not ran then
        raise({ pattern = verdict.handler },
          { pattern = spelled(verdict.handler) })
      end
    end
    if not ran then
      raise({ buffer = buf }, { buffer = buf })
    end
    if named then
      pcall(vim.api.nvim_buf_del_user_command, 0, named)
    end
  end
  if not ran then
    -- a NUL keeps a message with a newline one message
    vim.api.nvim_err_writeln((text:gsub('\n', '\0')))
  end
  -- the text itself, since a callback that runs while the message waits
  -- for its key may set `v:errmsg`
  local shown = vim.v.errmsg == said
  vim.v.errmsg = (shown or held ~= said) and held or before
  return shown
end
-- nvim's Abort: the interrupt flag set, and the key that set it dropped
-- when it is read. Keys typed or fed ahead of it are read first.
local function interrupt()
  local ns
  ns = vim.on_key(function(_, typed)
    if typed == '\3' then
      vim.on_key(nil, ns)
      return ''
    end
  end)
  vim.api.nvim_input('<C-c>')
end
-- whether the file changed after the swap file a recovery reads was
-- written, which nvim reports as E308. The buffer's own swap file took the
-- first free name after it.
local function changed(file, buf)
  local mine = vim.fn.swapname(buf)
  local swap = mine:gsub('%.sw.$', '.swp')
  local info = vim.fn.swapinfo(swap)
  local mtime = vim.fn.getftime(file)
  return swap ~= mine and info.mtime ~= nil
    and (mtime > vim.fn.getftime(swap) or mtime ~= info.mtime)
end
-- whether the edit runs under `:silent!`, which keeps an error in
-- `v:errmsg` and raises nothing
local function silenced()
  local errmsg = vim.v.errmsg
  local ok = pcall(vim.cmd, 'echoerr ""')
  vim.v.errmsg = errmsg
  return ok
end
-- whether nvim runs a `BufReadPre` autocommand for the buffer
local function heard(buf, paths)
  local ignored = ',' .. vim.o.eventignore:lower() .. ','
    .. vim.wo.eventignorewin:lower() .. ','
  if ignored:find(',all,') or ignored:find(',bufreadpre,') then
    return false
  end
  for _, au in ipairs(vim.api.nvim_get_autocmds({ event = 'BufReadPre' })) do
    local rx = not au.buflocal and matcher(au.pattern)
    if au.buflocal and au.buffer == buf
      or rx and names(rx, au.pattern, paths) then
      return true
    end
  end
  return false
end
local recovering, seen = {}, {}
local function read_here(buf, file, cmdarg, typed)
  -- `:doautocmd` needs the name escaped and keeps the backslashes in
  -- `<afile>` and `<amatch>`, and the API splits a name at its commas. Its
  -- argument list takes the name as it is, apart from leading blanks.
  local fire = function(event)
    if typed:find(',') then
      vim.cmd.doautocmd({ args = { '<nomodeline>', event, typed } })
    else
      vim.api.nvim_exec_autocmds(event, { pattern = typed, modeline = false })
    end
  end
  -- typed, nvim's E308 has set `v:errmsg`; inside a request it fails the
  -- recovery after `BufReadPre`
  local saved, again = recovering[buf], seen[buf]
  recovering[buf], seen[buf] = nil, true
  local stale = saved ~= nil and changed(file, buf)
    and not (vim.v.errmsg ~= saved.left and vim.v.errmsg:find('^E308'))
  if saved and saved.cleared and vim.v.errmsg == '' then
    vim.v.errmsg = saved.before
  end
  local function read(prompted, fired)
    if not fired then
      fire('BufReadPre')
    end
    if stale then
      -- nvim's E308 is on its way to the command that edits. A `BufReadPre`
      -- autocommand nvim runs turns it into an abort, which gives the read
      -- up and leaves the buffer read-only. The commands run since took up
      -- the abort it causes; an error caught inside a function call on a
      -- read-only buffer sets it again, and the edit still raises nvim's
      -- E308. With no such autocommand nvim leaves the buffer writable.
      local held = heard(buf, { file, typed }) or vim.bo.readonly
      vim.cmd('noautocmd setlocal readonly')
      pcall(vim.fn.eval, '')
      if not held then
        vim.cmd('noautocmd setlocal noreadonly')
      end
      return
    end
    local levels = vim.bo.undolevels
    vim.cmd('noautocmd setlocal undolevels=-1')
    -- a recovery reads the file above the empty line it starts from and
    -- tells by that line where the file ends
    local left = vim.v.errmsg
    local ok, err = pcall(vim.cmd, 'noautocmd '
      .. (vim.bo.readonly and 'noswapfile ' or '')
      .. 'silent keepalt ' .. (saved and '0' or '') .. 'read ++edit'
      .. cmdarg .. ' ' .. vim.fn.fnameescape(file))
    -- under `:silent!` an answer that gives the read up fails it without
    -- an error, and nvim's edit, which never reads, keeps E325
    if ok and prompted and vim.v.errmsg ~= left then
      ok, vim.v.errmsg = false, left
    end
    if ok and not saved then
      vim.cmd('silent keepjumps 1delete _')
    end
    vim.cmd('noautocmd setlocal undolevels=' .. levels)
    if not ok and prompted then
      return
    elseif not ok then
      return { say = reported(err) }
    end
    local undo = vim.bo.undofile and vim.fn.undofile(file) or ''
    if undo ~= '' and vim.fn.filereadable(undo) == 1 then
      vim.cmd('silent! rundo ' .. vim.fn.fnameescape(undo))
    end
    fire('BufReadPost')
  end
  local function check()
    -- nvim takes `'readonly'` afresh on every edit but a recovery's
    if again and not saved then
      vim.cmd('noautocmd setlocal noreadonly')
    end
    if not vim.fn.getfperm(file):find('w')
      or vim.fn.filewritable(file) == 0 then
      vim.cmd('noautocmd setlocal readonly')
    end
    if not vim.bo.swapfile or vim.bo.readonly then
      return read(false)
    end
    vim.v.swapchoice = ''
    local ignored = vim.o.eventignore
    local line = 'let &eventignore = ' .. vim.fn.string(ignored == ''
      and 'OptionSet' or ignored .. ',OptionSet') .. ' | setlocal swapfile'
    -- `noautocmd` puts 'eventignore' back without raising `OptionSet`,
    -- and the value set inside it lets `SwapExists` through
    local cmd = 'noautocmd execute ' .. vim.fn.string(line)
    local before = vim.v.errmsg
    -- each error a Lua handler reported itself and which way, since only
    -- that tells whether the history already holds it
    local via, said = {}, nil
    local writeln, echo, say =
      vim.api.nvim_err_writeln, vim.api.nvim_echo, print
    -- after an error held for the end, what follows is held too so the
    -- two keep their order
    local function queued(...)
      if via[1] == nil or via[#via].shown then
        return false
      end
      via[#via + 1] = { replay = { n = select('#', ...), ... } }
      return true
    end
    -- nvim checks the swap file with messages on, which `:silent` turns
    -- off around the hand-off's check
    local function loud(f, ...)
      local args = { n = select('#', ...), ... }
      return vim._with({ unsilent = true }, function()
        return f(unpack(args, 1, args.n))
      end)
    end
    vim.api.nvim_err_writeln = function(str)
      -- nvim sets `v:errmsg` once for each line written
      via[#via + 1], said = { text = str }, str:match('[^\n]*$')
      return writeln(str)
    end
    vim.api.nvim_echo = function(chunks, history, opts)
      if type(opts) ~= 'table' or not opts.err or type(chunks) ~= 'table' then
        return queued(echo, chunks, history, opts)
          or loud(echo, chunks, history, opts)
      end
      local text = {}
      for _, chunk in ipairs(chunks) do
        text[#text + 1] = type(chunk) == 'table' and chunk[1] or ''
      end
      said = table.concat(text)
      if queued(echo, chunks, history, opts) then
        return
      end
      via[#via + 1] = { text = said, shown = true }
      return (silenced() and loud or function(f, ...)
        return f(...)
      end)(echo, chunks, history, opts)
    end
    print = function(...)
      return queued(say, ...) or loud(say, ...)
    end
    -- taken on the line of the call, so its first frame reads as the one
    -- the handler's traceback carries
    local stack, ok, err = debug.traceback(), pcall(vim.cmd, cmd)
    vim.api.nvim_err_writeln, vim.api.nvim_echo, print = writeln, echo, say
    local answer = vim.v.swapchoice
    if vim.v.errmsg ~= before then
      vim.v.errmsg = reported(vim.v.errmsg, stack)
    end
    if not ok and tostring(err):find('Keyboard interrupt$') then
      return { interrupt = true }
    elseif ok and (answer == 'q' or answer == 'a') then
      return
    end
    -- `:silent!` raises no E325 and leaves it in `v:errmsg`
    local asked = not ok and tostring(err):find('E325') ~= nil
      or ok and vim.v.errmsg ~= before and vim.v.errmsg:find('^E325') ~= nil
    -- a background load gives no prompt, and nvim fails it after
    -- `BufReadPre`
    if asked and vim.fn.win_gettype() == 'autocmd' then
      fire('BufReadPre')
      vim.cmd('noautocmd setlocal readonly')
      return { say = reported(err), carry = 'e', fired = true }
    end
    if answer == 'r' or (not ok and answer == '') then
      -- the recovery reads the file again and tells nvim's E308 by what
      -- `v:errmsg` holds now; one left by an earlier recovery is put aside
      -- until then, or until the next tick where the recovery fails first
      local cleared = before:find('^E308') ~= nil and vim.v.errmsg == before
      if cleared then
        vim.v.errmsg = ''
      end
      local rec = { left = vim.v.errmsg, before = before, cleared = cleared }
      recovering[buf] = rec
      local function settle()
        if recovering[buf] == rec then
          recovering[buf] = nil
          if cleared and vim.v.errmsg == '' then
            vim.v.errmsg = before
          end
        end
      end
      -- a recovery that fails before it reads leaves the next read of the
      -- buffer to an edit of its own, which unloads it first
      local unload = vim.api.nvim_create_autocmd('BufUnload', {
        group = group, buffer = buf, once = true, callback = settle })
      vim.schedule(function()
        settle()
        pcall(vim.api.nvim_del_autocmd, unload)
      end)
    end
    if not ok and not asked then
      -- inside a request nvim acts on the answer a raising handler left
      if answer ~= 'r' and answer ~= 'q' then
        vim.cmd('noautocmd setlocal readonly')
      end
      -- the command nvim names in a request's error: `append` for a Lua
      -- callback's, none for a user command's own, and `throw` for a value
      -- thrown, the only error with no `Vim` prefix
      local handler, why = tostring(err):match(cause)
      local command = why and (why:match('^Vim%((%a+)%):')
        or why:find('^Vim:') and '' or 'throw')
      -- typed, a value thrown and not caught gives the read up as an error
      -- inside a request does, unless `:silent!` makes it harmless
      return { say = reported(err, stack), handler = handler,
        carry = (command ~= 'throw' or silenced())
          and answer:match('^[oedr]$') or nil,
        command = command, via = via[1] and via or nil, said = said }
    end
    return read(not ok or asked)
  end
  local step = check
  while true do
    local verdict = vim.api.nvim_buf_call(buf, step)
    if verdict and verdict.interrupt then
      return interrupt()
    elseif not verdict or not report(verdict.say, buf, verdict)
      or not verdict.carry then
      return
    end
    -- typed, nvim carries on with the read as the answer says
    local carry, fired = verdict.carry, verdict.fired
    step = function()
      if carry ~= 'o' then
        vim.cmd('noautocmd setlocal noreadonly')
      end
      return read(false, fired)
    end
  end
end
local function valid_buf(buf)
  return buf and buf > 0 and vim.api.nvim_buf_is_valid(buf)
end
vim.api.nvim_create_autocmd('BufReadCmd', {
  group = group,
  pattern = patterns,
  nested = true,
  callback = function(args)
    local file = vim.fn.fnamemodify(args.match, ':p')
    local paths = { file, args.file }
    if vim.fn.filereadable(file) ~= 1 or claimed(paths, 'BufReadCmd') then
      return
    end
    if vim.fn.fnamemodify(file, ':e') == ''
      or vim.fn.win_gettype() == 'autocmd'
      or claimed(paths, { 'BufReadPre', 'BufEnter', 'BufWinEnter',
        'BufReadPost' }, '/view-catch-all/view-catch-all.view-catch-all') then
      read_here(args.buf, file, vim.v.cmdarg, args.file)
      return
    end
    local win, buf = vim.api.nvim_get_current_win(), args.buf
    local made = fresh == win and #vim.api.nvim_list_wins() > 1
    local tabbed = made and #vim.api.nvim_tabpage_list_wins(0) == 1
    local home = made and not tabbed
      and vim.fn.win_getid(vim.fn.winnr('#')) or win
    local tab = vim.api.nvim_list_tabpages()[vim.fn.tabpagenr('#')]
    local back, alt = vim.fn.bufnr('#'), vim.w[home].view_open_alt
    if leaving[back] then
      back, alt = leaving[back].back, leaving[back].alt
    end
    leaving[buf] = { back = back, alt = alt }
    send('view_bridge', 'open', file)
    vim.schedule(function()
      local ok, err = pcall(function()
        local shown = vim.api.nvim_win_is_valid(win)
          and vim.api.nvim_win_get_buf(win) == buf
        if shown and not made and valid_buf(back) then
          vim.api.nvim_win_call(win, function()
            vim.cmd('keepalt buffer ' .. back)
          end)
        end
        leaving[buf] = nil
        pcall(vim.api.nvim_buf_delete, buf, { force = true })
        if shown and made then
          if tabbed and tab and vim.api.nvim_tabpage_is_valid(tab) then
            vim.api.nvim_set_current_tabpage(tab)
          elseif vim.api.nvim_win_is_valid(home) then
            vim.api.nvim_set_current_win(home)
          end
        end
        local here = vim.api.nvim_win_is_valid(home)
          and vim.api.nvim_win_get_buf(home)
        if here and alt == here then
          alt = vim.b[here].view_open_alt
        end
        if here and valid_buf(alt) and alt ~= here then
          vim.api.nvim_win_call(home, function()
            vim.fn.setreg('#', alt)
            vim.w.view_open_alt = alt
          end)
        end
      end)
      send('view_bridge', 'open_settled', file)
      if not ok then
        error(err, 0)
      end
    end)
  end,
})
```

## 1. `:edit pic.png`

```
channel 1
register None
RAW 9302ab766965775f62726964676592a46f70656ed93c2f726f6f742f2e636c617564652f746d702f73372f6d656469612f6669782f68616e646f66662f726f6f742d3436373631706d762f7069632e706e67940104c0c0
MSG [2, 'view_bridge', ['open', '/root/.claude/tmp/s7/media/fix/handoff/root-46761pmv/pic.png']]
MSG [1, 4, None, None]
MSG [2, 'view_bridge', ['open_settled', '/root/.claude/tmp/s7/media/fix/handoff/root-46761pmv/pic.png']]
after ['A.txt', 1]
```

- `RAW` is the bytes read off the channel up to the reply to the edit, as
  hex. The decode test in `crates/view-engine/src/handle.rs` reads them
  back.
- The `open` notification arrives ahead of the reply to the edit. Its
  params are the event name and the file's full path.
- The `open_settled` notification comes once the queued callback has put
  the window's own buffer back, after the reply to the edit and ahead of
  the reply to the next request. It carries the same full path.
- Once the queued callbacks have run, the window shows `A.txt` again and
  one buffer is listed, so `pic.png` is gone from `:ls`.

## Where messages differ from nvim's

An edit of a picture with a swap file runs the `SwapExists` autocommands of
the config. The error one of them reports, and the messages around it, can
read otherwise than nvim's in these cases:

- the edit is sent as a request or made inside a `try`, no autocommand
  answers, and nvim fails it with `E325`. The hand-off completes it, and a
  command chained after it runs under the hand-off alone;
- the picture is read by `bufload()`, whose attention message comes before
  the load returns;
- no autocommand answers, and `E325` is left out of `v:errmsg`,
  `:messages`, the screen and a `:redir` open across the edit;
- no autocommand answers and the handler raises, and the error is not
  shown;
- no autocommand answers and the handler schedules its report to run after
  the edit;
- the error is raised in a function or an autocommand the handler calls,
  and its header leaves out the function or `User` autocommand nvim names;
- the handler answers Abort and raises, and a typed edit shows no error;
- the edit is sent as a request inside a `try` and the handler answers
  Abort: nvim fails the request with `Keyboard interrupt`, and the hand-off
  completes it;
- the handler raises a second error, or sets its answer after the error;
- the handler raises inside a `try` with no `catch`;
- a `:redir` open across the edit holds the line the read writes, a
  `BufReadCmd` frame in the error header, an empty line, or an error's text
  at another column, which nvim's capture does not;
- a `:redir` open across the edit holds the attention text, or, in a
  request answered Recover, misses the recovery text;
- a command is chained after an edit answered Quit, Abort or Recover;
- the edit runs under `:silent` or `:silent!`;
- a recovery inside a request or a `try` reports `E308`;
- a typed edit under `:silent` answered Recover shows the `Using swap file`
  and `Original file` lines nvim leaves out;
- a Lua handler reports through `nvim_echo` or `vim.notify` it saved while
  the config loaded, or reports and then raises with `error()`;
- a Vimscript handler reports through `nvim_echo` with `err`,
  `nvim_err_writeln` with two lines, `v:lua.vim.notify` or
  `:lua nvim_err_writeln`;
- a handler reports through `vim.cmd('echomsg')`, `nvim_out_write`, an
  `nvim_echo` with `err` and more than one chunk, or `nvim_err_writeln` with
  an empty string;
- the session has given the notifications back to nvim, and an error whose
  first line takes two rows asks for Enter once more.

80 more cells differ in ways no case above names, all of them shapes reviews
tried by hand. Every other cell reads as nvim's. Each cell is listed with its
cause, and those 80 under `probe`, in
`crates/view-engine/tests/fixtures/open_handoff_population/verdicts.tsv`.
