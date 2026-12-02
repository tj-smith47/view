//! The default keys, the desktop chords and the `:View` command: one
//! registration chunk that claims every one of them and answers with what
//! it took.
//!
//! Beside [`super::buffers`] and [`super::window_status`] in shape (a
//! constant Lua chunk plus the [`super::EngineHandle`] method that sends
//! it), and with a method of its own beside the data: the chunk's
//! five arguments are assembled from two different tables
//! ([`default_maps`] and [`command_only_forms`]) and a caller-supplied spec
//! list, which is [`mapping_args`]'s own job and belongs beside the chunk
//! it feeds.

use rmpv::Value;

use crate::handle::EngineError;
use view_core::native::mappings::{
    command_only_forms, default_maps, form_arguments, is_spellable, is_token, MappingSpec, Rhs,
    COMMAND,
};

/// The lua chunk [`EngineHandle::register_mappings`] runs inside nvim,
/// taking view's channel id, the specs to register, every feature/verb pair
/// the command can complete, the command's own name and
/// [`REGISTER_COMMAND_CHUNK`] as its five varargs. Constant by
/// construction for the same reason as
/// [`FEED_KEYS_CHUNK`](super::FEED_KEYS_CHUNK): no caller data is
/// interpolated into the Lua source.
///
/// A claim for a key that invokes view carries `keys`, the key sequence
/// nvim matches for it with the leader resolved, spelled by `keytrans()`.
/// View holds the keys typed behind that sequence until the invocation
/// reports back, so they reach the surface it opens.
///
/// One chunk for every key, and it answers with the whole claim list: what
/// view claimed is one fact a user is told once, so it is established in one
/// atomic pass over the specs. Replies to a call per key would interleave
/// with startup traffic.
///
/// It answers with one more reading beside the claims: whether the user's
/// config maps `:` in normal or visual mode
/// ([`MAPPINGS_COLON_KEY`]). The palette speculates the command line open on
/// that keystroke (`view_core::native::speculate::may_speculate_cmdline`)
/// and needs the answer on every `:`, which is not a question to put on the
/// wire per keystroke; the snapshot this chunk already takes has it.
///
/// Three `vim.fn.maparg(':', mode)` calls, for `n`, `x` and `v`, and no
/// keymap walk: `maparg` answers for the current buffer's own mappings as
/// well as the global ones, and the current buffer is the one the `:` is
/// going to. It reads a Lua-callback mapping as well as a string one (the
/// rhs comes back as `<Lua 42: ...>`, which is not the empty string
/// `maparg` returns for no mapping at all). The `:` reading costs those
/// three calls per fire; the user's keys below cost one walk of the global
/// normal-mode table, and no buffer's own.
///
/// Re-read on five events, reported on the `view_bridge` `colon_mapped`
/// event only when the answer moved. `User LazyLoad` and `User VeryLazy`,
/// so a plugin or a keymap file that loads late and maps `:` closes the
/// gate for the rest of the session --
/// and `BufEnter`, `FileType` and `BufWinEnter` beside it, because a config
/// that loads no plugin lazily fires the first one never, and because a
/// buffer-local `:` map belongs to whichever buffer is current: an ftplugin
/// mapping `:` in a file opened later is seen at the moment its buffer
/// becomes the one being typed into, and leaving that buffer is reported
/// the same way. `BufEnter` is what carries the window switch, which is the
/// change of current buffer the other two say nothing about: moving into a
/// window whose buffer maps `:` -- `<C-w>w`, a jump back out of a file
/// tree -- would otherwise leave the reading `false` and speculate a
/// palette for a key that reaches the mapping.
///
/// Those listeners get an augroup of their own (`view_colon_map`) that
/// never retires itself: a group that stops listening part way through a
/// session leaves every plugin loaded after that free to map `:`
/// unobserved.
///
/// Where no other live view shares the server, a run first restores
/// whatever the previous run left in
/// `vim.g.view_registered_keys` -- a profile flip or a late kitty-protocol
/// answer re-registers the whole set under a different modifier, and
/// without a restore the first run's claims would linger as view's own
/// mappings under keys the new run no longer spells that way. Every `lhs`
/// this run is about to set is snapshotted again, right before it is set,
/// into that same global for the *next* run to restore -- an empty dict
/// means nothing preceded view there, and the restore deletes view's own
/// mapping.
///
/// Where another live view is in `g:view_channels`, the keys are every
/// attached view's, so a run removes and restores nothing: it only adds or
/// replaces keys, and the snapshot keeps what each key shadowed for the
/// last view's leave to put back. A mapping view set is never read as the
/// user's.
///
/// Where another live view is in `g:view_channels`, a key's right-hand
/// side is `<Cmd>lua view_send('view_invoke', feature, verb)<CR>`, which
/// [`REGISTER_COMMAND_CHUNK`] defines to send every view in the record at
/// the moment the key fires; each view decides whether it typed the key.
/// A view alone on its server, or with no record, maps the plain
/// `rpcnotify` below, as a spawned default session does.
///
/// What the user's config already mapped is snapshotted BEFORE the first key
/// is set, since setting it is what destroys the answer. The snapshot spans
/// the global table and every loaded buffer's own, because
/// `vim.fn.maparg(lhs, 'n')` answers only for the current buffer: a
/// buffer-local mapping elsewhere -- an ftplugin's, most commonly -- beats
/// view's global one wherever it applies, so a claim report built from
/// `maparg` alone would say a key was free while the user watches it keep
/// doing what it always did. Keys are compared after
/// `nvim_replace_termcodes`, which is what turns `<leader>ff` into the bytes
/// a registered mapping is actually stored under.
///
/// A [`Rhs::Keys`] spec's right-hand side is the chord's own key sequence,
/// set with no remapping: `<D-Left>` becomes `<C-w>h` exactly as if the
/// user had typed it, which costs nothing beyond what typing `<C-w>h`
/// already costs. Every other spec's right-hand side is the plain
/// `<Cmd>rpcnotify(...)<CR>` string every default key has always used, so
/// that `:map`, `maparg()`, and every plugin that introspects mappings show
/// exactly what view did, in a form a user can read and copy. It is built
/// with `string.format` from the spec's own fields inside the chunk, never
/// interpolated into the chunk source, and every token reaching it is
/// `[a-z0-9_-]` by [`is_spellable`], applied in
/// [`register_mappings`](crate::handle::EngineHandle::register_mappings).
///
/// Normal mode is the whole scope of the *claims*, matching
/// [`MappingSpec`]'s own normal-mode-only contract: the snapshot reads `'n'`
/// maps, globally and per loaded buffer, and every key is set with
/// `vim.keymap.set('n', ...)`. A spec carries no mode to vary that by, so
/// every `'n'` literal in the chunk below is the scope, and no caller
/// overrides it. The `:` reading beside them is the one thing that
/// spans `n`, `x` and `v`, because a `:` typed in visual mode opens a
/// command line too.
///
/// The same global snapshot answers with every sequence the user's config
/// maps in normal mode, spelled by `keytrans()`, and `'timeoutlen'` (`-1`
/// where `'timeout'` is off): a surface of view's own with a window of its
/// own passes those keys on to nvim, the way a buffer tile does, and waits
/// on a sequence's prefix as long as nvim would. `<Plug>` and `<SNR>` keys
/// are left out, since no one types them, and so are view's own, which
/// the claims carry, and the user's mappings a claim replaced, which nvim
/// no longer runs. Both are read again by the same listener as `:`, and
/// sent on the `view_bridge` `user_keys` event when they moved, so a
/// mapping a config sets on `VeryLazy` reaches the windowed tree the way
/// it reaches a tile. That read walks every global normal-mode map, and one
/// file open raises three or four of the events, so the events of one tick
/// share a single walk scheduled after them.
///
/// The current buffer's own normal-mode mappings are read first and join
/// the keys, each shadowing a global mapping with the same lhs. `LspAttach`
/// re-reads them beside the events above, since a language server's keys
/// are set on the buffer after it is entered. `CursorHold` compares the
/// maps it sees, the current buffer's and the global ones, with the last
/// read and reads again only where they moved, for a mapping set from a
/// deferred callback or by a stub remapping itself. `OptionSet` on
/// `'timeout'` or `'timeoutlen'` reads again too.
///
/// Each of those keys is answered with whose it is, under `user_owners`
/// and on the `user_owners` bridge event, one row per key: its `keytrans()`
/// lhs, the mapping's `desc`, else its rhs, else `<Lua callback>`, whether
/// it is the buffer's own, and the file that set it relative to the config
/// directory. That file is the script nvim names (a positive `sid`), or
/// the file and line a Lua callback was defined at, an absolute path
/// outside nvim's own runtime. A C function has none. A function of nvim's
/// runtime or of the modules compiled into it has none either, unless it
/// wraps a function a person wrote in a file of their own. The event is
/// sent when a row moved, a description alone included. A claim carries
/// the same description of the mapping it was set over under `displaced`,
/// read from the snapshot the restore keeps, and the verb its spec names.
/// The key log reads both, so a fired mapping is described with no read of
/// its own.
///
/// The same read answers with the user's command-line mappings and
/// abbreviations (`maplist()` rows in mode `c` or `!`), each as its
/// `keytrans()` lhs, its rhs and its `abbr`, `noremap`, `expr`, `nowait`
/// and `buffer` flags, a Lua callback counted as `expr`. nvim expands them
/// after view has sent the keys, so the input hold behind a `:View` reads
/// a submitted line through them. They ride the `user_keys` event as its
/// third argument.
///
/// Two more events re-read them, beside the five above: `SourcePost`, for
/// a config sourced again, and `CmdlineLeave` on a `:` line, for a
/// `:cabbrev` or `:cunmap` typed at the prompt. The read is scheduled, so
/// it runs after the command that line submits.
///
/// The command registers unconditionally, outside the spec loop: a user who
/// turned every default key off, or every feature, still has a way in.
///
/// [`EngineHandle::register_mappings`]: crate::handle::EngineHandle::register_mappings
pub(crate) const REGISTER_MAPPINGS_CHUNK: &str = concat!(
    "local channel, specs, entries, command, command_chunk = ...\n",
    view_shared_lua!(),
    "\
local previous = vim.g.view_registered_keys or {}
local registered_now = {}
if shared then
  -- the keys are every attached view's, so a view joining or registering
  -- again only adds or replaces, and the snapshot keeps what they shadowed
  registered_now = previous
else
  for lhs, saved in pairs(previous) do
    if type(saved) == 'table' and next(saved) ~= nil then
      pcall(vim.fn.mapset, 'n', false, saved)
    else
      pcall(vim.keymap.del, 'n', lhs)
    end
  end
end
local taken = {}
local function note(maps)
  for _, m in ipairs(maps) do
    if not vim.startswith(m.desc or '', 'view: ') then
      if m.lhsraw then taken[m.lhsraw] = true end
      taken[m.lhs] = true
    end
  end
end
note(vim.api.nvim_get_keymap('n'))
local config = vim.fn.stdpath('config') .. '/'
local scripts = {}
local function short(name)
  if vim.startswith(name, config) then return name:sub(#config + 1) end
  return name ~= '' and vim.fn.fnamemodify(name, ':~') or ''
end
local runtime = vim.fs.normalize(vim.env.VIMRUNTIME or '') .. '/'
local function defined(fn)
  local info = debug.getinfo(fn, 'S')
  local src = info.source or ''
  if info.what == 'C' or not vim.startswith(src, '@') then return nil end
  local file = vim.fs.normalize(src:sub(2))
  -- nvim loads its built-in modules under relative chunk names (`vim/F`)
  local absolute = vim.startswith(file, '/') or file:match('^%a:/') ~= nil
  if not absolute or vim.startswith(file, runtime) then return nil end
  return file, info.linedefined
end
local function callback_script(fn)
  -- a Lua-set mapping records no script id unless nvim runs verbose, so
  -- the callback's own definition names the file
  local file, line = defined(fn)
  -- nvim's keymap wrapper closes over the function the config passed
  local i = 1
  while file == nil do
    local name, value = debug.getupvalue(fn, i)
    if name == nil then break end
    if type(value) == 'function' then file, line = defined(value) end
    i = i + 1
  end
  return file and short(file) .. ':' .. line or nil
end
local function owner(m)
  if type(m) ~= 'table' or next(m) == nil then return nil end
  local label = m.desc
  if label == nil or label == '' then
    label = (m.rhs ~= nil and m.rhs ~= '') and m.rhs or '<Lua callback>'
  end
  local lhs = vim.fn.keytrans(m.lhsraw or m.lhs or '')
  local buffer = (m.buffer or 0) ~= 0
  if type(m.callback) == 'function' then
    return { lhs = lhs, label = label, script = callback_script(m.callback),
      buffer = buffer }
  end
  local sid = m.sid or 0
  if sid > 0 and scripts[sid] == nil then
    local ok, info = pcall(vim.fn.getscriptinfo, { sid = sid })
    scripts[sid] = short(ok and info[1] and info[1].name or '')
  end
  local script = scripts[sid]
  return { lhs = lhs, label = label, buffer = buffer,
    script = script ~= '' and script or nil }
end
local function signature(maps)
  local parts = {}
  for _, list in ipairs(maps) do
    for _, m in ipairs(list) do
      parts[#parts + 1] = m.lhs .. '\\0' .. (m.rhs or tostring(m.callback))
        .. '\\0' .. (m.desc or '')
    end
  end
  return table.concat(parts, '\\n')
end
local function keymaps()
  return { vim.api.nvim_buf_get_keymap(0, 'n'), vim.api.nvim_get_keymap('n') }
end
local held_maps = ''
local function read_user_keys()
  local keys, owners, rows, mapped = {}, {}, {}, {}
  local maps = keymaps()
  held_maps = signature(maps)
  for _, list in ipairs(maps) do
    for _, m in ipairs(list) do
      local lhs = vim.fn.keytrans(m.lhsraw or m.lhs)
      local typed = not vim.startswith(m.lhs, '<Plug>')
        and not vim.startswith(m.lhs, '<SNR>')
        and not vim.startswith(m.desc or '', 'view: ')
        and not mapped[lhs]
      if typed then
        mapped[lhs] = true
        keys[#keys + 1] = lhs
        local row = owner(m)
        if row then
          owners[#owners + 1] = row
          rows[#rows + 1] = table.concat({ row.lhs, row.label,
            row.script or '', tostring(row.buffer) }, '\\0')
        end
      end
    end
  end
  local cmdline, seen = {}, {}
  for _, abbr in ipairs({ false, true }) do
    for _, m in ipairs(vim.fn.maplist(abbr)) do
      if m.mode == 'c' or m.mode == '!' then
        local row = {
          lhs = vim.fn.keytrans(m.lhsraw or m.lhs),
          rhs = m.rhs or '',
          abbr = abbr,
          noremap = m.noremap == 1,
          expr = m.expr == 1 or m.callback ~= nil,
          nowait = m.nowait == 1,
          buffer = (m.buffer or 0) ~= 0,
        }
        cmdline[#cmdline + 1] = row
        seen[#seen + 1] = table.concat({ row.lhs, row.rhs,
          tostring(abbr), tostring(row.noremap), tostring(row.expr),
          tostring(row.nowait), tostring(row.buffer) }, '\\0')
      end
    end
  end
  local wait = vim.o.timeout and vim.o.timeoutlen or -1
  return keys, wait, cmdline, table.concat(seen, '\\n'), owners,
    table.concat(rows, '\\n')
end
local user_keys, timeoutlen, cmdline_maps, cmdline_read, user_owners,
  owners_read, user_read
for _, buf in ipairs(vim.api.nvim_list_bufs()) do
  if vim.api.nvim_buf_is_loaded(buf) then
    note(vim.api.nvim_buf_get_keymap(buf, 'n'))
  end
end
local function colon_mapped()
  for _, mode in ipairs({ 'n', 'x', 'v' }) do
    if vim.fn.maparg(':', mode) ~= '' then return true end
  end
  return false
end
local colon = colon_mapped()
local group = vim.api.nvim_create_augroup('view_colon_map_' .. channel,
  { clear = true })
local keys_pending = false
local function reread_keys()
  keys_pending = false
  local keys, wait, maps, maps_read, owners, read_owners = read_user_keys()
  local read = table.concat(keys, ' ') .. ' ' .. wait .. '\\n' .. maps_read
  if read ~= user_read then
    user_read = read
    pcall(vim.rpcnotify, channel, 'view_bridge', 'user_keys', keys, wait,
      maps)
  end
  if read_owners ~= owners_read then
    owners_read = read_owners
    pcall(vim.rpcnotify, channel, 'view_bridge', 'user_owners', owners)
  end
end
local function reread()
  local now = colon_mapped()
  if now ~= colon then
    colon = now
    pcall(vim.rpcnotify, channel, 'view_bridge', 'colon_mapped', now)
  end
  if not keys_pending then
    keys_pending = true
    vim.schedule(reread_keys)
  end
end
vim.api.nvim_create_autocmd('User', {
  group = group,
  pattern = { 'LazyLoad', 'VeryLazy' },
  callback = reread,
})
vim.api.nvim_create_autocmd({ 'BufEnter', 'FileType', 'BufWinEnter',
  'LspAttach' }, {
  group = group,
  callback = reread,
})
vim.api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'timeout', 'timeoutlen' },
  callback = reread,
})
-- a mapping set from a deferred callback, or by a stub remapping itself,
-- raises no event of its own, so an idle moment compares the maps it sees
vim.api.nvim_create_autocmd('CursorHold', {
  group = group,
  callback = function()
    if signature(keymaps()) ~= held_maps then reread() end
  end,
})
vim.api.nvim_create_autocmd('SourcePost', { group = group, callback = reread })
vim.api.nvim_create_autocmd('CmdlineLeave', {
  group = group,
  pattern = ':',
  callback = reread,
})
local claimed = {}
for _, spec in ipairs(specs) do
  local resolved = vim.api.nvim_replace_termcodes(spec.lhs, true, true, true)
  if registered_now[spec.lhs] == nil then
    registered_now[spec.lhs] = vim.fn.maparg(spec.lhs, 'n', false, true)
  end
  local rhs
  if spec.keys then
    rhs = spec.keys
  elseif shared then
    rhs = string.format(
      \"<Cmd>lua view_send('view_invoke', '%s', '%s')<CR>\",
      spec.feature, spec.verb)
  else
    rhs = string.format(
      \"<Cmd>call rpcnotify(%d, 'view_invoke', '%s', '%s')<CR>\",
      channel, spec.feature, spec.verb)
  end
  vim.keymap.set('n', spec.lhs, rhs, {
    desc = string.format('view: %s %s', spec.feature, spec.verb),
    silent = true,
  })
  claimed[#claimed + 1] = {
    feature = spec.feature,
    verb = spec.verb,
    lhs = spec.lhs,
    had_user_mapping = (taken[resolved] or taken[spec.lhs]
      or next(registered_now[spec.lhs]) ~= nil) == true,
    keys = (not spec.keys) and vim.fn.keytrans(resolved) or nil,
    displaced = owner(registered_now[spec.lhs]),
  }
end
vim.g.view_registered_keys = registered_now
-- read once view's keys have replaced the user's mappings they claim,
-- which nvim no longer runs
user_keys, timeoutlen, cmdline_maps, cmdline_read, user_owners,
  owners_read = read_user_keys()
user_read = table.concat(user_keys, ' ') .. ' ' .. timeoutlen
  .. '\\n' .. cmdline_read
assert(load(command_chunk))(channel, entries, command)
return {
  claims = claimed,
  colon_mapped = colon,
  user_keys = user_keys,
  user_owners = user_owners,
  timeoutlen = timeoutlen,
  cmdline_maps = cmdline_maps,
}"
);

/// The lua chunk that creates the `:View` command, taking view's channel id,
/// every feature/verb pair the command completes, and the command's own
/// name as its three varargs.
///
/// It depends on nothing a config sets (the keys wait for `mapleader`, the
/// command has no key), so the startup `--cmd` runs it before the user's
/// config and before any `-c`: `view -c 'View ai open'` and an `init.lua`
/// that calls `:View` both find the command there. The command's
/// invocations reach view as notifications, and a feature invoked before
/// the session can open it takes the deferred-command path.
/// [`REGISTER_MAPPINGS_CHUNK`] runs it again, so a caller that registers
/// over the channel alone still gets the command.
///
/// `:View` and the line report go to every view in `g:view_channels` where
/// it is set, each of which decides whether its person typed the line, and
/// to the channel vararg where it is not. The chunk defines the global
/// `view_send(...)` that the keys of a shared server call.
///
/// The verb is the argument text after the feature word, every blank in it
/// kept and nothing in it expanded. A path a verb takes names a file on
/// the machine view runs on, so view reads it; the engine may run on
/// another host.
///
/// Every `:` line submitted with `<CR>` is reported back as a `line_ran`
/// bridge notification carrying the line's first
/// [`LINE_REPORT_CHARS`](view_core::native::submit_hold::LINE_REPORT_CHARS)
/// characters, sent once the line has returned to nvim's main loop: after
/// every invocation it made, after any `:sleep`, `vim.wait`, `input()` or
/// `getchar()` it ran, and for a line that failed, ran nothing or left
/// nvim in insert or terminal mode. A line waiting at a `confirm()` or
/// `:s///c` question is reported at the question. Where an attached UI
/// draws nvim's own messages, a line that stops at a hit-enter or more
/// prompt is reported at that prompt too. A line left with `<Esc>` and a
/// mapping's `<Cmd>` send none. The per-line hooks live in the
/// `view_line_hooks` group, which a bare `:autocmd!` and this chunk's
/// own clearing of `view_line_ran` leave in place.
///
/// Run with a fourth argument, the count of lines view's holds have armed,
/// the chunk answers with a `line_report_restored` bridge notification
/// carrying it where it found the report cleared, or where no line is left
/// waiting to report: none still running, and none waiting for a key in
/// `input()` or `getchar()`. It answers neither while anything waits in
/// typeahead, since a `:` line typed behind a mapping's `vim.wait` has no
/// hooks until nvim reads it.
pub(crate) const REGISTER_COMMAND_CHUNK: &str = concat!(
    "local channel, entries, command, armed = ...\n",
    // the server cannot tell which UI typed a key, so where views share it
    // every one of them is sent the event and decides whether it typed it
    view_send_lua!(),
    "\
_G.view_send = send
-- a report found cleared never reached the lines submitted before now, and
-- with no line's hooks left every line that will report has reported,
-- unless a line is still in typeahead behind a mapping's `vim.wait`
if armed and vim.fn.getchar(1) == 0 then
  local ok, kept = pcall(vim.api.nvim_get_autocmds, { group = 'view_line_ran' })
  local hooked, hooks = pcall(vim.api.nvim_get_autocmds,
    { group = 'view_line_hooks' })
  if not (ok and #kept > 0) or not (hooked and #hooks > 0) then
    pcall(vim.rpcnotify, channel, 'view_bridge', 'line_report_restored', armed)
  end
end
vim.api.nvim_create_user_command(command, function(opts)
  local feature = opts.fargs[1] or ''
  local verb = (opts.args:gsub('^%s*%S+%s*', '', 1))
  send('view_invoke', feature, verb)
end, {
  nargs = '*',
  bar = true,
  desc = 'invoke a view native feature',
  complete = function(lead, line)
    local words = vim.split(vim.trim(line), '%s+')
    local at = #words - 1 + ((line:sub(-1) == ' ') and 1 or 0)
    local seen, out = {}, {}
    for _, entry in ipairs(entries) do
      local offered = {}
      if at <= 1 then
        offered = { entry.feature }
      elseif at == 2 and entry.feature == words[2] then
        offered = { entry.verb }
      elseif at == 3 and entry.feature == words[2]
          and entry.verb == words[3] then
        offered = entry.args or {}
      end
      for _, word in ipairs(offered) do
        if not seen[word] and vim.startswith(word, lead) then
          seen[word] = true
          out[#out + 1] = word
        end
      end
    end
    table.sort(out)
    return out
  end,
})
vim.api.nvim_create_autocmd('CmdlineLeave', {
  group = vim.api.nvim_create_augroup('view_line_ran', { clear = true }),
  pattern = ':',
  callback = function()
    if vim.v.event.abort then
      return
    end
    local line = vim.fn.strcharpart(vim.fn.getcmdline(), 0, 256)
    local sent = false
    local hooks = {}
    local function send()
      if not sent then
        sent = true
        for _, chan in ipairs(vim.g.view_channels or { channel }) do
          pcall(vim.rpcnotify, chan, 'view_bridge', 'line_ran', line)
        end
      end
    end
    local function report()
      send()
      for _, hook in ipairs(hooks) do
        pcall(vim.api.nvim_del_autocmd, hook)
      end
    end
    -- a group of their own, which a bare `:autocmd!` in a sourced config
    -- and the registration's own clearing both leave alone
    local group = vim.api.nvim_create_augroup('view_line_hooks',
      { clear = false })
    -- `:sleep` and `vim.wait` run events inside the line and are never
    -- safe; an `input()` the line waits in is safe in command-line mode
    hooks[1] = vim.api.nvim_create_autocmd('SafeState', {
      group = group,
      callback = function()
        if vim.fn.mode() ~= 'c' then
          report()
        end
      end,
    })
    -- terminal mode is never safe
    hooks[2] = vim.api.nvim_create_autocmd('TermEnter', {
      group = group,
      callback = report,
    })
    local prompts = false
    for _, ui in ipairs(vim.api.nvim_list_uis()) do
      prompts = prompts or not ui.ext_messages
    end
    if not prompts then
      return
    end
    -- a line that ends at a hit-enter or more prompt waits there unsafe,
    -- and only a libuv callback sees it
    local waiting = vim.uv.new_prepare()
    waiting:start(function()
      local mode = vim.api.nvim_get_mode().mode
      if sent or mode == 'r' or mode == 'rm' then
        waiting:stop()
        waiting:close()
        send()
      end
    end)
  end,
})"
);

/// Every feature/verb pair `:View` completes, with the words the form
/// takes after its verb: the keyed entry points and the command-only
/// forms, whatever this session mapped.
fn command_entries() -> impl Iterator<Item = (&'static str, &'static str, &'static [&'static str])>
{
    default_maps()
        .iter()
        .map(|spec| (spec.feature, spec.verb))
        .chain(
            command_only_forms()
                .iter()
                .map(|form| (form.feature, form.verb)),
        )
        .map(|(feature, verb)| (feature, verb, form_arguments(feature, verb)))
}

/// [`command_entries`] as a Lua table literal, for the startup `--cmd`,
/// which has no channel to receive arguments over. A pair whose tokens
/// need escaping is left out, the same vetting [`is_spellable`] gives a
/// key, and every compiled-in pair passes it.
pub(crate) fn command_entries_lua() -> String {
    let rows: Vec<String> = command_entries()
        .filter(|(feature, verb, args)| {
            is_token(feature) && is_token(verb) && args.iter().all(|arg| is_token(arg))
        })
        .map(|(feature, verb, args)| {
            let args: Vec<String> = args.iter().map(|arg| format!("'{arg}'")).collect();
            let args = if args.is_empty() {
                String::new()
            } else {
                format!(", args = {{ {} }}", args.join(", "))
            };
            format!("{{ feature = '{feature}', verb = '{verb}'{args} }}")
        })
        .collect();
    format!("{{ {} }}", rows.join(", "))
}

/// The two keys [`REGISTER_MAPPINGS_CHUNK`] answers under: the claim rows,
/// and its reading of whether `:` carries a user mapping. Pinned against the
/// chunk's own source by
/// `the_mapping_reply_names_the_keys_its_decoder_reads`.
pub(crate) const MAPPINGS_CLAIMS_KEY: &str = "claims";
pub(crate) const MAPPINGS_COLON_KEY: &str = "colon_mapped";
/// The keys the user's own normal-mode mappings answer under, and
/// `'timeoutlen'` beside them, in the same reply.
pub(crate) const MAPPINGS_USER_KEYS_KEY: &str = "user_keys";
pub(crate) const MAPPINGS_TIMEOUT_KEY: &str = "timeoutlen";
/// The user's command-line mappings and abbreviations, in the same reply.
pub(crate) const MAPPINGS_CMDLINE_KEY: &str = "cmdline_maps";

impl super::EngineHandle {
    /// Registers `specs` as real nvim mappings and the `:View` command in
    /// one `REGISTER_MAPPINGS_CHUNK` pass, notifying back to `channel_id`
    /// when either is used.
    ///
    /// Async by construction, like
    /// [`probe_default_hl`](Self::probe_default_hl): this issues the
    /// request through [`EngineHandle::request_mappings`] and returns
    /// immediately, and the claim list crosses back as
    /// `Msg::MappingsClaimed` through the connection's pump. The caller is
    /// the runtime loop, which never awaits an RPC reply.
    ///
    /// A request, unlike the other calls the loop emits, which are
    /// notifications: the reply is the claim list, and an error reply is how
    /// a chunk nvim refused is reported at all. Without it the keys would
    /// silently never register.
    ///
    /// The `:View` completion candidates come from [`default_maps`]: the
    /// command is registered whatever the user has turned off, so what it
    /// completes is every entry point this build has, including those this
    /// session mapped no key to.
    ///
    /// A spec whose tokens [cannot be spelled](is_spellable) inside the
    /// mapping the chunk generates is dropped here: this method takes any
    /// `&[MappingSpec]`, and the table's own vetting in `view-core` cannot
    /// speak for a spec a future caller assembles.
    /// Dropping is the safe direction -- view registers nothing, so the key
    /// stays whatever the user's config made it -- and the omission is
    /// visible, since a dropped spec returns no claim either.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    ///
    /// [`EngineHandle::request_mappings`]: crate::handle::EngineHandle::request_mappings
    pub fn register_mappings(
        &self,
        specs: &[MappingSpec],
        channel_id: u64,
    ) -> Result<(), EngineError> {
        self.request_mappings(
            "nvim_exec_lua",
            vec![
                Value::from(REGISTER_MAPPINGS_CHUNK),
                Value::Array(mapping_args(specs, channel_id)),
            ],
        )
    }

    /// Runs `REGISTER_COMMAND_CHUNK` alone over this connection once
    /// view's holds have armed `armed` lines, which puts back the `:View`
    /// command and its line report after a config has cleared nvim's
    /// autocmds. Where the report was gone, or no line is left waiting to
    /// report, nvim answers with `Msg::LineReportRestored` carrying `armed`.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn restore_line_report(&self, armed: u64) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(REGISTER_COMMAND_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::Array(command_entry_values()),
                    Value::from(COMMAND),
                    Value::from(armed),
                ]),
            ],
        )
    }
}

/// [`command_entries`] as the table [`REGISTER_COMMAND_CHUNK`] takes.
fn command_entry_values() -> Vec<Value> {
    command_entries()
        .map(|(feature, verb, args)| {
            let mut fields = vec![
                (Value::from("feature"), Value::from(feature)),
                (Value::from("verb"), Value::from(verb)),
            ];
            if !args.is_empty() {
                let args = args.iter().map(|arg| Value::from(*arg)).collect();
                fields.push((Value::from("args"), Value::Array(args)));
            }
            Value::Map(fields)
        })
        .collect()
}

/// [`REGISTER_MAPPINGS_CHUNK`]'s five arguments, shared by the call that
/// sends it alone and the takeover that batches it.
pub(crate) fn mapping_args(specs: &[MappingSpec], channel_id: u64) -> Vec<Value> {
    let specs = specs
        .iter()
        .filter(|spec| is_spellable(spec))
        .map(|spec| {
            let mut fields = vec![
                (Value::from("feature"), Value::from(spec.feature)),
                (Value::from("lhs"), Value::from(spec.lhs.as_ref())),
                (Value::from("verb"), Value::from(spec.verb)),
            ];
            if let Rhs::Keys(keys) = spec.rhs {
                fields.push((Value::from("keys"), Value::from(keys)));
            }
            Value::Map(fields)
        })
        .collect();
    vec![
        Value::from(channel_id),
        Value::Array(specs),
        Value::Array(command_entry_values()),
        Value::from(COMMAND),
        Value::from(REGISTER_COMMAND_CHUNK),
    ]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::borrow::Cow;

    use super::*;

    fn spec(feature: &'static str, verb: &'static str, rhs: Rhs) -> MappingSpec {
        MappingSpec {
            feature,
            lhs: Cow::Borrowed("<M-x>"),
            verb,
            rhs,
        }
    }

    fn arg_map(args: &[Value]) -> &Vec<(Value, Value)> {
        args[1]
            .as_array()
            .expect("the specs must cross as an array")[0]
            .as_map()
            .expect("each spec must cross as a map")
    }

    /// A chord that stands in for a plain nvim keystroke (`<C-w>h` and
    /// its siblings) crosses with its own `keys` field, which is what
    /// `REGISTER_MAPPINGS_CHUNK`'s `if spec.keys then rhs = spec.keys`
    /// branch reads, and no `rpcnotify` bridge call is built for it.
    #[test]
    fn a_keys_row_sets_the_nvim_keys_with_no_remapping() {
        let specs = [spec("window", "focus_left", Rhs::Keys("<C-w>h"))];
        let args = mapping_args(&specs, 7);
        let fields = arg_map(&args);
        assert!(
            fields.contains(&(Value::from("keys"), Value::from("<C-w>h"))),
            "a Keys row must carry its own nvim keys across: {fields:?}"
        );
    }

    /// The startup `--cmd` spells every pair the command completes, so no
    /// pair completes over the channel and not before `VimEnter`.
    #[test]
    fn the_startup_command_completes_every_pair_the_channel_does() {
        let lua = command_entries_lua();
        assert_eq!(
            lua.matches("feature = ").count(),
            command_entries().count(),
            "{lua}"
        );
    }

    /// The default row shape -- a bridge call into view -- crosses with no
    /// `keys` field at all, which is what sends `REGISTER_MAPPINGS_CHUNK`
    /// down its `rpcnotify(channel, 'view_invoke', feature, verb)` branch.
    #[test]
    fn an_invoke_row_sets_the_bridge_call() {
        let specs = [spec("picker", "files", Rhs::Invoke)];
        let args = mapping_args(&specs, 7);
        let fields = arg_map(&args);
        assert!(
            !fields.iter().any(|(k, _)| *k == Value::from("keys")),
            "an Invoke row must carry no keys field, so the chunk falls \
             through to its rpcnotify branch: {fields:?}"
        );
    }

    /// The chunk cuts the reported line at the length view compares.
    #[test]
    fn the_reported_line_is_cut_where_view_compares_it() {
        let cut = format!(
            "strcharpart(vim.fn.getcmdline(), 0, {})",
            view_core::native::submit_hold::LINE_REPORT_CHARS
        );
        assert!(REGISTER_COMMAND_CHUNK.contains(&cut), "{cut}");
    }
}
