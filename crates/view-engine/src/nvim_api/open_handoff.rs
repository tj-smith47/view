//! Handing nvim's own edit of a picture or a video to view's open.

use rmpv::Value;
use view_core::native::open::{IMAGE_EXTS, MEDIA_EXTS};

use crate::handle::{EngineError, EngineHandle};

/// Registers the `BufReadCmd` hand-off, taking `(channel, patterns)` as
/// varargs. Constant, like every other chunk here: the patterns arrive as
/// an argument.
///
/// A readable file a pattern names is sent as `view_bridge` `open` with its
/// full path, unless one of these keeps it in nvim:
///
/// - another group's `BufReadCmd` matches it, and that handler reads it;
/// - its name is only an extension (`.png`), which view opens as text;
/// - another group's `BufReadPre`, `BufEnter`, `BufWinEnter`, `BufRead` or
///   `BufReadPost` names it in a pattern narrower than `*` and `*.*`, which
///   is how a plugin that draws pictures in a window claims them, and how a
///   plugin manager loads one on the first picture read;
/// - it is read into a hidden buffer (`bufload`), with no window to show it.
///
/// A pattern names the file as nvim's own match does: case-blind under
/// `'fileignorecase'`, by the tail where it has no `/`, and by the name as
/// typed or the full path where it has one. A filetype a config maps with
/// `vim.filetype.add` is not read. A pattern `vim.regex` cannot compile is
/// skipped, and the first time each event, pattern and group is met it is
/// sent as `view_bridge` `open_pattern_skipped` with all three. In
/// `BufReadCmd` such a pattern keeps every file, since its handler may read
/// them.
///
/// Every file kept for one of the last three reasons is read as nvim's
/// `:e` reads it: the swap file check first (`SwapExists`, which may
/// abandon the edit), `'readonly'` for a file nobody may write, then
/// `BufReadPre`, the read with the `++opt` arguments the edit was given,
/// the undo file under `'undofile'`, and `BufReadPost`. `BufReadPre` and
/// `BufReadPost` fire under the name as typed, as nvim's own do, so
/// `<afile>` is that name with no escaping, `<amatch>` its full path, and a
/// pattern with a `/` matches it. A name holding a comma that starts with a
/// blank fires them with the blank left out. The options the read sets on
/// the way raise no `OptionSet`. A plugin loaded on `BufReadPre` therefore
/// loads, and claims the file as it would in nvim. `b:changedtick` ends two
/// higher. Except where the swap file is recovered, one
/// `BufModifiedSet` nvim's `:e` does not fire follows on the next turn of
/// the main loop: the read marks the buffer modified and clears it, and
/// nvim reports the change through a flag nothing reachable from Lua
/// resets.
///
/// A `SwapExists` handler that raises is reported as nvim reports it and stops
/// at that error, and what follows depends on the answer `v:swapchoice` held
/// then. Typed, nvim runs the handler on to its end, and four shapes end
/// differently there. An answer set after the error is the one nvim's edit
/// follows. A second error is shown as well, and `v:errmsg` holds it. An error
/// in an `abort` function reads the file writable. An error inside a `try`
/// with no `catch` gives the read up. Inside a request the two agree. Typed,
/// the error is shown and the edit carries on: Open Read-Only, Edit anyway and
/// Delete it read the file, the last two writable, Recover recovers it, and
/// Quit and Abort give the edit up. A value it throws and does not catch gives
/// the read up as a request does, and under `:silent!` reads the file as the
/// answer says. Inside a request the error fails the request
/// and leaves the buffer as nvim does: Recover the file recovered and writable,
/// Quit and Abort the edit given up, and any other answer or none an empty
/// read-only buffer. An Abort fails a request with `Keyboard interrupt` and
/// shows nothing typed. Inside a request, a recovery from a swap file older
/// than its file reports `E308`, with `b:changedtick` two higher, and leaves
/// the buffer read-only where nvim runs a `BufReadPre` autocommand for it, and
/// writable where nvim runs none or `'eventignore'` or `'eventignorewin'`
/// leaves that event out. A background load such as
/// `bufload()` of a file a swap file holds fails with `E325: ATTENTION` after
/// `BufReadPre` and leaves the buffer empty and read-only.
///
/// Such an error names the hand-off's `BufReadCmd` autocommand, and the
/// `SwapExists` one after it where a handler raised. nvim's names the
/// `SwapExists` one alone where a handler raised, and no autocommand where
/// a background load or a `:lua` command read the file. That first line is
/// longer than nvim's, so without `ext_messages` a typed edit whose first
/// line takes two rows asks for Enter once more than nvim's where the
/// second row is the one that fills the screen. A handler whose
/// own stack is deep enough that LuaJIT shortens its traceback shows fewer
/// of its frames than nvim's. A handler that answers Abort and raises
/// shows no error when the edit is typed, and a Vimscript `try`
/// around that edit catches `Vim:Interrupt` where nvim's catches nothing.
/// A handler that raises during a typed edit stops the `SwapExists`
/// autocommands registered after it, which nvim runs.
///
/// A `:redir` capture open across the edit receives the line the read
/// writes for the file, which nvim's edit leaves out. Under `:silent!` a
/// handler's error there comes after a header naming the hand-off's
/// `BufReadCmd`. An error a Lua handler reports through `vim.notify` or
/// through `nvim_echo` with `err` comes there after one more empty line than
/// nvim's, and an error's text can stand at another column than in nvim's
/// capture.
///
/// A Lua error, an `:echoerr`, a `:throw`, a user command's error, the
/// error of a command that evaluates an expression, and an error a Lua
/// handler reports through `vim.notify`, `nvim_echo` or `nvim_err_writeln`,
/// each of them where it reports more than one, are shown with nvim's kind,
/// kept in `:messages` as nvim keeps them, and fail a request
/// naming the command nvim's names. A command that
/// evaluates none, such as `:set`, `:lcd` or `:normal`, fails a request
/// naming `:call`. An error raised below the handler, in a function it
/// calls or an autocommand it fires, has nvim's kind and command, and a
/// header that lacks the `..function F` and its `line N`, or the
/// `..User Autocommands for "P"`, that nvim's names. Where the handler
/// leaves its own pattern naming the buffer no more, as turning
/// `'fileignorecase'` off does, the header names that pattern too. nvim
/// leaves out the header of an error from the autocommand the last error
/// came from, and a thrown value counts the hand-off's `BufReadCmd` as part
/// of its own, so a value thrown after another error from the same handler,
/// or an error after a value thrown, shows a header nvim leaves out.
///
/// A background load shows its attention message before `E325` and waits for
/// the key that message asks for before it returns. nvim shows `E325` first and
/// waits once the load has returned. Requests served during that wait run with
/// the load's autocommand window current, so `%` names the picture. An edit the
/// handler gives up with Quit, or a Quit typed at nvim's prompt, fires
/// `BufEnter` and `BufWinEnter` once more inside a request, and typed fires
/// `BufWinEnter` after the `BufEnter` nvim fires, as it does inside a request
/// under `:silent!` where the handler raised. Where no `SwapExists` answers,
/// nvim keeps `E325: ATTENTION` in `v:errmsg`, `:messages`, on the screen and
/// in a `:redir` once its prompt is answered and the hand-off keeps it in
/// none of them, under `:silent!` both keep it in `v:errmsg` alone, and a
/// Quit typed there fires `BufReadPre` as well. Under `:silent!` a Vimscript
/// handler's `:echomsg` is left out of `:messages`, which nvim keeps it in.
/// Inside a request or a Vimscript `try`, nvim's edit then fails with that
/// `E325`, and the hand-off's carries on as the key typed says. A handler that
/// raises with no answer given before that prompt has its error shown by nvim
/// and not by the hand-off.
///
/// A `:view` or `:view!` of a buffer read before is read as `:e!` reads
/// it: the swap file is checked, and kept, before `'readonly'` is set.
///
/// The other group is matched when the file is read, so a handler a
/// plugin registers late still keeps the file. A file that is not readable
/// is left as nvim's new empty buffer, which `:w` writes.
///
/// One tick later the edit is undone and the buffer read is wiped, so
/// `:ls` never lists it. The wipe closes a window the same tick made
/// (`:sp`, `:tabe`), and the cursor goes back where it was. Any other
/// window shows the buffer it showed before, with the alternate it had
/// then, which `BufEnter` keeps in `w:view_open_alt` and
/// `b:view_open_alt` since nvim has moved
/// `#` by the time the file is read. Two hand-offs in one tick go back to
/// the buffer the first one left.
///
/// A command that sets `#` with no `BufEnter` after it (`:balt`,
/// `:file {name}`, `:w {file}`, `:r {file}`) is not seen, and the
/// alternate comes back as it stood at the last `BufEnter`. No event of the
/// edit sees the old `#`, since nvim replaces it before the first one
/// fires. Where the alternate would name the buffer shown, which a start
/// buffer that wipes itself leaves, it is the alternate that buffer had
/// when it was last entered.
///
/// `WinNew` and `BufEnter` run on every window made and every buffer
/// entered, a Lua call each that sets a variable or two.
pub(super) const OPEN_HANDOFF_CHUNK: &str = concat!(
    "local channel, patterns = ...\n",
    view_send_lua!(),
    "\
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
    regpat = '\\\\c' .. regpat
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
-- head, a `\\t...` line and its tail, so the frames may start part way
-- through, right after that line.
-- the handler's pattern and the error it raised, below any function or
-- autocommand that raised it for the handler
local cause = 'SwapExists Autocommands for \"([^\"]*)\".-: (.*)$'
local function reported(err, stack)
  local text = tostring(err)
  text = select(2, text:match(cause)) or text:match('Vim%(%a+%):(.*)$')
    or text
  -- a failing `vim.cmd` in a Lua handler names the chain it ran under,
  -- which holds the hand-off's own `BufReadCmd`
  text = text:gsub('BufReadCmd Autocommands for \"[^\"]*\"%.%.script '
    .. 'nvim_exec2%(%) called at BufReadCmd Autocommands for \"[^\"]*\"'
    .. ':0%[1%]%.%.', '')
  local lines = vim.split((text:gsub('^Vim%(%a+%):', ''):gsub('^Vim:', '')),
    '\\n', { plain = true })
  local frames = { \"\\t[C]: in function 'nvim_exec2'\", false,
    \"\\t[C]: in function 'pcall'\" }
  vim.list_extend(frames, vim.list_slice(vim.split(stack or '', '\\n',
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
    elseif lines[i] == '\\t...' then
      for from = 2, #frames do
        if at_frames(i + 1, from) then
          cut(i + 1, from)
          return table.concat(lines, '\\n')
        end
      end
    end
  end
  return table.concat(lines, '\\n')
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
  return '\"' .. text:gsub('[%c\"\\\\]', function(c)
    return ('\\\\x%02x'):format(c:byte())
  end) .. '\"'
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
    .. (('%q'):format(text):gsub('\\\\\\n', '\\\\n')) .. ' end }))'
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
    local ok, rx = pcall(vim.regex, '\\\\C^' .. (class or '') .. '$')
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
    vim.api.nvim_err_writeln((text:gsub('\\n', '\\0')))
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
    if typed == '\\3' then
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
  local ok = pcall(vim.cmd, 'echoerr \"\"')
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
      via[#via + 1], said = { text = str }, str:match('[^\\n]*$')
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
})"
);

/// The `BufReadCmd` patterns for the classes `image` and `media` turn on,
/// one per extension in [`IMAGE_EXTS`] and [`MEDIA_EXTS`]. Each letter is
/// a `[xX]` pair, since an autocmd pattern matches case-sensitively unless
/// `'fileignorecase'` is set, where [`view_core::native::open::classify`]
/// never does.
pub(crate) fn handoff_patterns(image: bool, media: bool) -> Vec<String> {
    let tables = [(image, IMAGE_EXTS), (media, MEDIA_EXTS)];
    tables
        .into_iter()
        .filter(|(on, _)| *on)
        .flat_map(|(_, exts)| exts.iter())
        .map(|ext| {
            let either_case: String = ext
                .chars()
                .map(|c| {
                    if c.is_ascii_alphabetic() {
                        format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase())
                    } else {
                        c.to_string()
                    }
                })
                .collect();
            format!("*.{either_case}")
        })
        .collect()
}

impl EngineHandle {
    /// Registers `OPEN_HANDOFF_CHUNK` for the classes `image` and `media`
    /// turn on, replacing any earlier registration. Fire-and-forget: each
    /// hand-off arrives later as a `view_bridge` `open` notification.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn register_open_handoff(&self, image: bool, media: bool) -> Result<(), EngineError> {
        let patterns = handoff_patterns(image, media);
        if patterns.is_empty() {
            return Ok(());
        }
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(OPEN_HANDOFF_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::Array(patterns.into_iter().map(Value::from).collect()),
                ]),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use view_core::native::open::{classify, OpenConfig, OpenKind};

    /// The extension a `*.[pP][nN][gG]` pattern stands for, lowercase.
    fn extension(pattern: &str) -> String {
        pattern
            .trim_start_matches("*.")
            .replace(['[', ']'], "")
            .chars()
            .filter(|c| !c.is_ascii_uppercase())
            .collect()
    }

    /// Whether `pattern` names `name`: any stem, a dot, then the
    /// extension in either case.
    fn names(pattern: &str, name: &str) -> bool {
        let ext = extension(pattern);
        name.len() > ext.len()
            && name.is_char_boundary(name.len() - ext.len())
            && name[..name.len() - ext.len()].ends_with('.')
            && name[name.len() - ext.len()..].eq_ignore_ascii_case(&ext)
    }

    /// Whether the chunk's `fnamemodify(file, ':e')` reads an extension in
    /// `name`: the tail has a dot after its first character.
    fn vim_reads_an_extension(name: &str) -> bool {
        name.rfind('.').is_some_and(|dot| dot > 0)
    }

    /// The patterns name every extension of each table the class reads,
    /// and nothing else, so a table that gains an extension hands it off
    /// without anyone writing a pattern. A name the patterns match and
    /// `classify` reads as text is kept by the chunk's own extension check.
    #[test]
    fn the_patterns_are_the_classify_tables() {
        let cfg = OpenConfig {
            image: true,
            media: true,
            ..OpenConfig::default()
        };
        for (image, media, want) in [
            (true, false, IMAGE_EXTS.to_vec()),
            (false, true, MEDIA_EXTS.to_vec()),
            (true, true, [IMAGE_EXTS, MEDIA_EXTS].concat()),
            (false, false, Vec::new()),
        ] {
            let read: Vec<String> = handoff_patterns(image, media)
                .iter()
                .map(|pattern| extension(pattern))
                .collect();
            assert_eq!(read, want, "image={image} media={media}");
        }
        let patterns = handoff_patterns(true, true);
        for pattern in &patterns {
            let ext = extension(pattern);
            let kind = classify(Path::new(&format!("a.{}", ext.to_uppercase())), &cfg);
            assert_ne!(kind, OpenKind::Text, "{pattern} hands off a text file");
            let pairs = pattern.matches('[').count();
            assert_eq!(
                pairs,
                ext.chars().filter(char::is_ascii_alphabetic).count(),
                "{pattern} leaves a letter matching one case only"
            );
        }
        assert!(
            OPEN_HANDOFF_CHUNK.contains("if vim.fn.fnamemodify(file, ':e') == ''"),
            "the chunk no longer keeps a name that is only an extension"
        );
        for (name, matched, kind) in [
            (".png", true, OpenKind::Text),
            ("png", false, OpenKind::Text),
            ("a.PNG", true, OpenKind::Image),
            ("..mkv", true, OpenKind::Media),
            (".a.png", true, OpenKind::Image),
        ] {
            let named = patterns.iter().any(|pattern| names(pattern, name));
            assert_eq!(named, matched, "{name}: a pattern names it");
            assert_eq!(classify(Path::new(name), &cfg), kind, "{name}");
            assert_eq!(
                named && vim_reads_an_extension(name),
                kind != OpenKind::Text,
                "{name}: the chunk hands it off where classify reads it as {kind:?}"
            );
        }
    }
}
