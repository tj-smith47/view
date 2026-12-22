//! The Lua every spawn carries to bring unsaved text back from a swap file.

use super::EngineConfig;

/// Answers an otherwise unanswered swap-file prompt with "recover", on every
/// spawn, before any file is opened.
///
/// Finding a swap file is a question nvim asks its user
/// (`[O]pen/[E]dit/[R]ecover/[D]elete/[Q]uit`) and then blocks its own main
/// loop until somebody answers. An embedded engine meets that question at
/// the two moments it can least afford to stop: during startup, before the
/// frontend has a frame to draw the question in, and inside the `:edit` a
/// later file open turns into, which then never returns. `v:swapchoice` is
/// nvim's own documented way for an autocommand to answer on the user's
/// behalf (`:help SwapExists`), and `r`, recover from the swap, is the
/// answer that keeps the work.
///
/// It is also the whole of how a restart gets its predecessor's unsaved work
/// back. nvim's own [`RECOVERY_ARG`] would do the same thing where a swap
/// file is there and end the child where one is not, and only the host
/// holding the file can tell those apart. That is this host for a local
/// engine and the far side for a remote one. This runs on whichever host it
/// is, so neither spawn has to guess (see [`RECOVERY_ARG`] for the
/// measurement).
///
/// # Only the swap nobody still owns
///
/// The answer is given only when `v:swapchoice` is still empty, which is the
/// difference between recovering a dead session's work and stealing a live
/// one's. nvim ships its own `SwapExists` handler in the `nvim.swapfile`
/// group, it runs first, and against the pinned engine it decides the two
/// cases apart: a swap whose owning process is gone reads back
/// `swapinfo().pid == 0`, so nvim leaves `v:swapchoice` empty for a human to
/// answer. That is the crash case, and the one this recovers. A swap whose
/// owner is
/// still running is answered `e` with a `W325` warning, and a second view
/// started on that file must keep exactly that behavior: two sessions
/// recovering one swap end holding divergent unsaved copies of the file, with
/// nothing on screen to say so.
///
/// # In a group of its own
///
/// nvim passes `-u` through verbatim, so a migrated vimrc runs whatever it
/// already said, and a bare `autocmd!` at the top of one is a common way for
/// a config to claim the autocommands from there on. Ungrouped, that line
/// deletes this guard and silently reinstates both hangs. The named group is
/// what survives it, the same hardening nvim's own defaults use for the same
/// reason.
///
/// # Why a startup argument
///
/// Measured against the pinned engine. An autocommand
/// registered over the RPC channel after the handshake and before
/// `nvim_ui_attach` does fire: it runs, and `v:swapchoice` reads back `r`
/// inside it from both Lua and Vimscript. nvim still shows `E325` and parks
/// the session on the dialog, then applies the dialog's own default, which
/// opens the file from disk and drops everything the swap held. The identical
/// autocommand given as `--cmd` recovers the swap, which is also what a real
/// terminal nvim does with it.
///
/// Answering erases the trace of the *prompt*: no `E325` notice, and a
/// recovered buffer that looks exactly like a buffer whose file simply held
/// that text. It erases nothing of the replay itself, which nvim reports in
/// several lines whatever answered for it (see below).
///
/// # Why the recovery redraws, and only sometimes
///
/// nvim writes its own multi-line report about every swap it replays (the
/// swap file's name, `Recovery completed`, what to check). Where that report
/// goes is the attached UI's answer, not this autocommand's, and the two
/// answers are not the same session:
///
/// - With `ext_messages` attached, nvim puts no message in the grid at all.
///   The report crosses as `msg_show`, becomes view's own overlay, and view
///   decides when it is over (`view_core::update::supervision`, which redraws
///   only where the reading says the recovery went well).
/// - Without it (`[native] notifications = false`), nvim keeps its message
///   area and writes the report into the grid. Measured on the pinned engine:
///   the report overflows the last row, `need_wait_return` is set, and the
///   main loop parks on `Press ENTER` the moment `VimEnter` returns. Every
///   *deferred* request is swallowed for as long as that prompt stands, view's
///   own swap probe among them, so the session comes up on a screen of nvim's
///   report with no account of the recovery anywhere and no engine answering.
///
/// So the `VimEnter` handler issues `:redraw` in exactly the second case,
/// which repaints the buffer over the report and clears the pending
/// hit-enter (`ex_redraw`'s own `need_wait_return = false`). Both terms are
/// needed: without `ext_messages` in the test, a startup would repaint
/// over a report view had not decided about yet, and without the recovery
/// term it would clear a hit-enter prompt raised by the *user's* config on
/// every launch. `nvim_list_uis` is the predicate because it is nvim's own
/// (`ui_has(kUIMessages)` is true when any attached UI carries it).
///
/// A swap met mid-session gets no redraw: the window is closed by then, and a
/// hit-enter prompt there is ordinary nvim behavior that the user's next key
/// answers.
///
/// # The recovery window, and why the reading is taken inside it
///
/// `v:errmsg` holds the last error raised at any point in the session, so on
/// its own it cannot say whether a recovery went wrong. A session's
/// arguments cannot say it either, since the two ways a swap gets replayed
/// look nothing alike from `v:argv` (the prompt path carries no
/// [`RECOVERY_ARG`], and every first launch after a crash takes it). What
/// answers the question is the recovery itself, so these autocommands watch
/// it happen.
///
/// The window opens where the recovery is decided and closes at `VimEnter`,
/// with `v:errmsg` snapshotted as it opens. Every buffer event inside it
/// compares `v:errmsg` against that snapshot, so what is recorded in
/// `g:view_swap_error` is an error this recovery raised and never one that
/// was already standing. Measured on the pinned engine: a corrupt swap raises
/// its `E309` between the reads of a window opened this way, on both the
/// prompt path and the [`RECOVERY_ARG`] path, and a config that raises `E313`
/// on an ordinary launch opens no window at all.
///
/// Where that moment is differs by path, and only one of the two announces
/// itself. The prompt path opens on the `SwapExists` answer, which nvim
/// raises before it replays anything. A [`RECOVERY_ARG`] spawn raises no
/// event at all before the replay: measured on the pinned engine with an
/// event trace, the first autocommand of that startup is a `BufReadPre` that
/// already carries the recovery's own `E308`, so a window opened there
/// snapshots the error it exists to catch and compares it away. The last
/// moment that provably precedes the replay is this `--cmd` itself. nvim
/// runs it before sourcing any config and before opening any file, so a
/// spawn carrying [`RECOVERY_ARG`] opens its window here, on a `v:errmsg`
/// the same trace reads as empty.
///
/// The window is a span because nvim reads the file more than once while
/// recovering it. The recovery's own error comes with the last of those
/// reads, after a boundary drawn at any single read has already closed.
///
/// A window opened there spans the config sourcing that follows, and that is
/// what `fault` bounds: it recognizes only the codes a recovery itself raises
/// (`E305`-`E312`, plus the `E295` a swap read fault raises under one),
/// never the `E300`-`E304` an ordinary session raises writing its own swap
/// file. A config that cannot open a swap file of its own raises `E303`
/// while the window is open, and it is not this recovery's to report.
///
/// `g:view_swap_read` is a separate mark, set by the first file read of a
/// startup, because the reading below needs the
/// two apart: a startup that opened a window and one that got as far as
/// reading a file are the same thing on the prompt path and different things
/// on a [`RECOVERY_ARG`] spawn, whose window is open before nvim has done
/// anything at all. Its `BufReadPre` autocommand is deleted once `VimEnter`
/// has run, so a file read later in the session runs none of view's.
///
/// A swap met mid-session opens nothing. `VimEnter` is the only close there
/// is and it cannot fire twice, so a window opened after it would stay open
/// for the rest of the session, recording every later error as a recovery's
/// and counting every modified buffer as recovered work. The prompt is still
/// answered, since an editor that parks on a dialog nobody can see is the
/// hang this guard exists to prevent. nvim's own recovery report is left
/// standing, since nothing asks for the redraw that takes it away.
///
/// `g:view_swap_recovered` counts the buffers that came back holding work the
/// file on disk does not have, read off `&modified` at the close of the
/// window. It counts recoveries that returned something, never prompts
/// answered: a swap nvim could not read answers its prompt exactly like one
/// it could, and counting the prompt is how a session ends up announcing work
/// that is gone. `g:view_swap_paths` names those same buffers, so a notice can
/// say which files came back.
///
/// # The reopen
///
/// A spawn built by [`EngineConfig::reopening`] carries [`REOPEN_ARM`] on the
/// end of this chunk, which makes the `VimEnter` close edit every file of the
/// argument list after the first before it closes the window, so each of
/// their recoveries is read inside it. nvim loads only the first file of its
/// argument list at startup, and a swap is recovered only for a buffer nvim
/// loads. The close is `nested` so those edits raise `SwapExists` and the
/// reads, and `:hide` keeps a recovered buffer loaded under a config that
/// turns `'hidden'` off. It rides this `--cmd` because nvim allows ten `-c`
/// arguments and a caller's own launch may already spend all of them.
///
/// # The folder the editor started in
///
/// The chunk also records the editor's working folder as
/// `g:view_login_dir`, before any config is sourced. In a remote session
/// that is the far login folder a relative `--remote` path names, and the
/// far tree, picker and search resolve a relative root from it, whatever
/// `:cd` a config or a person runs later. It rides this `--cmd` so it
/// spends none of the nine a config may still use.
///
/// It records [`REMOTE_ROOT_VAR`] as `g:view_remote_root` too, empty where
/// the variable is unset: the path `--remote` named, as typed, which a
/// session's server keeps for every view that reattaches to it later. The
/// path arrives as an environment variable so no byte of it is ever read
/// as Lua or Vimscript.
///
/// [`RECOVERY_ARG`]: super::RECOVERY_ARG
/// [`REMOTE_ROOT_VAR`]: super::REMOTE_ROOT_VAR
pub(super) const SWAP_RECOVERY_CHUNK: &str = "lua \
     vim.g.view_login_dir = vim.fn.getcwd() \
     vim.g.view_remote_root = os.getenv('VIEW_REMOTE_ROOT') or '' \
     local group = vim.api.nvim_create_augroup('view_swap_recovery', { clear = true }) \
     local window = false \
     local before = '' \
     local reopen, reopening = false, false \
     local function fault(err) \
     local code = tonumber(err:match('^E(%d+):') or '') \
     return code == 295 or (code ~= nil and code >= 305 and code <= 312) \
     end \
     local function open() \
     if window then return end \
     window = true \
     vim.g.view_swap_open = true \
     before = vim.v.errmsg \
     end \
     local function grid_messages() \
     for _, ui in ipairs(vim.api.nvim_list_uis()) do \
     if ui.ext_messages then return false end \
     end \
     return true \
     end \
     local function look() \
     if not window then return end \
     vim.g.view_swap_reported = 1 \
     local err = vim.v.errmsg \
     if err ~= before then \
     before = err \
     if fault(err) then \
     vim.g.view_swap_error = err \
     vim.g.view_swap_empty = (vim.api.nvim_buf_line_count(0) == 1 \
     and vim.api.nvim_buf_get_lines(0, 0, 1, false)[1] == '') and 1 or 0 \
     end \
     end \
     if vim.bo.modified and not vim.b.view_swap_counted then \
     vim.b.view_swap_counted = true \
     vim.g.view_swap_recovered = (vim.g.view_swap_recovered or 0) + 1 \
     local paths = vim.g.view_swap_paths or {} \
     table.insert(paths, vim.api.nvim_buf_get_name(0)) \
     vim.g.view_swap_paths = paths \
     end \
     end \
     if vim.tbl_contains(vim.v.argv, '-r') then open() end \
     vim.api.nvim_create_autocmd('SwapExists', { \
     group = group, \
     pattern = '*', \
     desc = 'Recover a swap file no live process still owns', \
     callback = function() \
     if vim.v.swapchoice ~= '' then return end \
     vim.v.swapchoice = 'r' \
     if vim.v.vim_did_enter == 0 or reopening then open() end \
     if view_swap then view_swap() end \
     end, \
     }) \
     local mark = vim.api.nvim_create_autocmd('BufReadPre', { \
     group = group, \
     pattern = '*', \
     desc = 'Mark the startup that got as far as reading a file', \
     callback = function() \
     if vim.v.vim_did_enter == 0 then vim.g.view_swap_read = 1 end \
     end, \
     }) \
     vim.api.nvim_create_autocmd({ 'BufReadPost', 'BufWinEnter' }, { \
     group = group, \
     pattern = '*', \
     desc = 'Read what the recovery raised while it is still the recovery', \
     callback = look, \
     }) \
     vim.api.nvim_create_autocmd('VimEnter', { \
     group = group, \
     desc = 'Close the recovery window the startup has finished', \
     nested = true, \
     callback = function() \
     if reopen then \
     reopening = true \
     for i = 2, vim.fn.argc() do \
     pcall(vim.cmd, 'hide ' .. i .. 'argument') \
     end \
     reopening = false \
     end \
     local recovering = window \
     look() \
     window = false \
     vim.g.view_swap_open = nil \
     pcall(vim.api.nvim_del_autocmd, mark) \
     if recovering and grid_messages() then vim.cmd('redraw') end \
     end, \
     })";

/// Appended to [`SWAP_RECOVERY_CHUNK`] for [`EngineConfig::reopening`], where
/// it sets that chunk's own `reopen` flag.
pub(super) const REOPEN_ARM: &str = " reopen = true";

/// The `--cmd` every spawn carries: [`SWAP_RECOVERY_CHUNK`], armed with
/// [`REOPEN_ARM`] when the spawn reopens a session's files.
pub(super) fn swap_recovery_cmd(cfg: &EngineConfig) -> std::borrow::Cow<'static, str> {
    if cfg.reopen {
        format!("{SWAP_RECOVERY_CHUNK}{REOPEN_ARM}").into()
    } else {
        SWAP_RECOVERY_CHUNK.into()
    }
}

/// Picks the unsaved copy a buffer opens with, and removes that copy once its
/// text is saved. `SWAP_RECOVERY_CHUNK` calls it for every swap file no
/// process holds.
///
/// It runs behind that chunk and ahead of any config, in the text
/// `late_attach_cmd` builds, so it
/// adds nothing to the command line on Windows. A launch that meets no swap
/// file defines one function and leaves the rest an unparsed string.
///
/// # Where the text is
///
/// | moment | file that holds the unsaved text |
/// |---|---|
/// | after the crash, and during the recovery | the recovered swap file |
/// | after the recovery | that file and the buffer's own swap file |
/// | after a whole write of the buffer | the file itself |
/// | after the delete | the file itself |
///
/// # Which copy is read
///
/// The newest one with unsaved text that this host wrote, by its path. Read
/// any other way, nvim searches every folder of `'directory'` and asks where
/// it finds two, and a second editor can take the copy between the question
/// and the answer. One copy alone is read whichever host wrote it. A copy
/// that raises an error is passed over for the next older one, and read
/// again if none is whole.
///
/// nvim names the buffer after the header, with `$` and a `~` after a space
/// or a comma expanded, so a copy is read by its path only where the header
/// holds neither. The header's spelling of the same file is left in place:
/// nvim refuses a plain `:write` (`E13`) once a name is set back.
///
/// A copy older than both the file and a later clean swap file was saved
/// over, and is left alone.
///
/// # Which copy is deleted
///
/// Only the one recovered from, and only where all of these hold:
///
/// - the recovery read it by its path and ended with no error besides `E308`
/// - the header names this host, no live process, and this buffer's file
/// - the buffer was not read again since. `:recover`, `:edit!` and a reload
///   after another program changed the file each put other text in it.
///   `:noautocmd recover!` raises no event a handler can see, so after it a
///   save deletes the copy the buffer opened with
/// - the write covered the whole buffer, went to the buffer's own file, and
///   gave that file a new time. nvim raises `FileWritePost` for a range,
///   and a handler can announce a write it did not make
/// - the copy has the time, size and inode it had when it was read
///
/// nvim compares no host itself: `swapinfo().pid` is 0 for an editor that
/// runs on another machine sharing the folder, or in a container. An editor
/// in a container that uses this host's own name cannot be told from a dead
/// one: its swap file carries no lock, and an idle one stops changing.
///
/// # The first swap file name
///
/// nvim raises `SwapExists` for a name ending in `.swp` alone. The recovered
/// buffer holds a later name, so once the old file is gone nvim would miss
/// that buffer's next crash. The write therefore moves the buffer back to the
/// first name, by closing and opening its swap file while the text is saved.
/// An older copy that holds the first name is renamed to a free later one,
/// where it stays readable and no longer comes back over the saved file. A
/// copy written there since the recovery is another editor's crash: it keeps
/// the first name, and the next open offers it.
///
/// # A crash after a recovery
///
/// nvim writes the recovered blocks to the buffer's own swap file with
/// numbers that say "still in the original file". A second recovery then
/// takes those lines from the disk and reports no error. Two `:preserve`
/// right after a recovery give every block a number of its own.
///
/// `g:view_swap_kept` names the files that still have a copy in the folder
/// for [`SWAP_RECOVERY_PROBE`](super::SWAP_RECOVERY_PROBE). After startup
/// the chunk says it with `nvim_echo`, as it does for a failed delete.
pub const SWAP_COPIES_CHUNK: &str = "\
function view_swap()
  view_swap = assert(load([=[
local api, fn, uv = vim.api, vim.fn, vim.uv
local group = api.nvim_create_augroup('view_swap_copies', { clear = true })
local met
local function on(event, opts, callback)
  opts.group, opts.callback = group, callback
  api.nvim_create_autocmd(event, opts)
end
local function say(text, err)
  vim.schedule(function()
    -- where nvim draws its own messages, one that wraps waits for a key
    local room = vim.v.echospace
    for _, ui in ipairs(api.nvim_list_uis()) do
      room = ui.ext_messages and math.huge or room
    end
    while room > 0 and fn.strdisplaywidth(text) > room do
      text = fn.strcharpart(text, 0, fn.strchars(text) - 2) .. '…'
    end
    api.nvim_echo({ { text } }, true, { err = err })
  end)
end
local function tell(text, path)
  say(text:format(fn.fnamemodify(path, ':t')))
end
local function age(stat)
  return stat and stat.mtime.sec + stat.mtime.nsec / 1e9
end
-- which writing of a file `stat` saw. A clock that ticks once a second or two
-- gives two of them one time
local function stamp(stat)
  return stat and table.concat({
    stat.mtime.sec, stat.mtime.nsec, stat.size, stat.ino }, ' ')
end
local function real(path)
  return uv.fs_realpath(path) or path
end
-- the copy at `path`: whether it is one of `name`, when it was last written,
-- and whether this host wrote it and no process holds it
local function copy(path, name)
  local stat = uv.fs_stat(path)
  local info = stat and fn.swapinfo(path)
  if not info or info.error then
    return stat and { path = path, dirty = stat.size > 0, broken = true }
  end
  local whose = info.fname:gsub('^~[^/\\\\]*', fn.expand)
  local of = real(whose) == real(name)
  local here = info.host == uv.os_gethostname():sub(1, 39)
  return {
    path = path,
    of = of,
    -- nvim expands these in the name it takes from the header
    plain = of and not whose:find('%$') and not whose:find('[ ,]~'),
    at = age(stat),
    stamp = stamp(stat),
    dirty = info.dirty == 1,
    live = here and info.pid ~= 0,
    dead = here and info.pid == 0,
  }
end
local function code()
  return tonumber(vim.v.errmsg:match('^E(%d+):') or 0)
end
-- a file that changed since the copy (E308) is still a whole recovery
local function whole()
  local err = code()
  return err ~= 295 and (err < 305 or err == 308 or err > 312)
end
-- nvim numbers a recovered block as one still in the file, so a later
-- recovery takes those lines from disk. The first pass numbers the blocks,
-- the second one the pointer to the block that was in use. The swap file
-- says it holds nothing unsaved until both are written, and nvim writes that
-- mark where 'fileformat' is set
local function settle()
  local changed, format = vim.bo.modified, ' fileformat=' .. vim.bo.fileformat
  local full
  pcall(vim.cmd, 'noautocmd setlocal nomodified' .. format)
  for _ = 1, 2 do
    local ok, err = pcall(vim.cmd, 'silent preserve')
    full = full or not ok and err:match('E297:.*')
  end
  if changed then pcall(vim.cmd, 'noautocmd setlocal modified' .. format) end
  -- nvim raises it once, and the pass above took that turn
  if full then say(full, true) end
end
local function letters(first)
  local at = 113
  return function()
    at = at - 1
    if at > 96 then return first:sub(1, -2) .. string.char(at) end
  end
end
-- nvim looks for a crashed editor's text under the first name alone, so a copy
-- written since the one `seen` keeps that name for the next open to find
local function take_first(name, first, seen)
  local left = copy(first, name)
  if left and left.dead and left.of and left.stamp == seen then
    for free in letters(first) do
      -- an empty file holds the name, so no other editor's swap file is
      -- replaced
      local held = uv.fs_open(free, 'wx', 384)
      if held then
        uv.fs_close(held)
        if not uv.fs_rename(first, free) then
          -- a network folder can report an error for a rename it made
          local stat = uv.fs_stat(free)
          if stat and stat.size == 0 then uv.fs_unlink(free) end
        end
        break
      end
    end
  end
  if vim.bo.swapfile and not uv.fs_stat(first) then
    vim.cmd('noautocmd setlocal noswapfile')
    vim.cmd('noautocmd setlocal swapfile')
  end
end
-- the text is in the file by the time this runs, so every step can be the last
local function clear(used, name, first, seen)
  local now = copy(used.path, name)
  if now and now.dead and now.of and now.stamp == used.stamp
    and not uv.fs_unlink(used.path) then
    return tell('The old swap file of %s could not be removed. \
                 The next open can bring its old text back.', name)
  end
  take_first(name, first, seen)
end
local function forget(buf)
  -- a config can have deleted the group
  pcall(api.nvim_clear_autocmds, {
    group = group, buffer = buf, event = 'BufWritePost' })
end
local function remember(buf, used, first)
  local name = api.nvim_buf_get_name(buf)
  local was, seen = age(uv.fs_stat(name)), stamp(uv.fs_stat(first))
  on('BufWritePost', { buffer = buf }, function(args)
    local now = age(uv.fs_stat(name))
    if now and now ~= was and real(args.match) == real(name)
      and api.nvim_buf_get_name(0) == name and not vim.bo.modified then
      clear(used, name, first, seen)
      return true
    end
  end)
  -- the buffer is read again: what a save writes from then on is other text
  local function gone() forget(buf) end
  api.nvim_buf_attach(buf, false, { on_reload = gone, on_detach = gone })
end
on('BufReadPost', {}, function(args)
  if not met or met.buf ~= args.buf then return forget(args.buf) end
  met.whole = whole()
end)
local function replay(copies, first)
  local buf, name = api.nvim_get_current_buf(), api.nvim_buf_get_name(0)
  local told = vim.g.view_swap_error
  copies[#copies + 1] = copies[2] and copies[1]
  for _, used in ipairs(copies) do
    vim.v.errmsg, vim.g.view_swap_error = '', told
    met = { buf = buf }
    pcall(vim.cmd, { cmd = 'recover', bang = true, args = { used.path },
      magic = { file = false, bar = false }, mods = { emsg_silent = true } })
    local good = met.whole
    met = nil
    if real(api.nvim_buf_get_name(0)) ~= real(name) then
      pcall(api.nvim_buf_set_name, 0, name)
    end
    if good then
      if used.dead then remember(buf, used, first) end
      break
    end
  end
  settle()
  -- a damaged copy recovered before leaves a whole one that holds nvim's
  -- marks for what was missing
  local mark = [[\\C^???\\%(\\u\\u\\u\\| lines may\\| from here until\\)]]
  if whole() and fn.search(mark, 'nw') > 0 then
    vim.v.errmsg = 'E312: Errors detected while recovering; \
                    look for lines starting with ???'
  end
  -- E302: the buffer's swap file keeps the name it had, and works the same
  if code() > 0 and code() ~= 302 and not vim.g.view_swap_open then
    api.nvim_echo({ { vim.v.errmsg } }, true, { err = true })
  end
end
return function()
  local name, first = api.nvim_buf_get_name(0), vim.fs.abspath(vim.v.swapname)
  local buf = api.nvim_get_current_buf()
  api.nvim_clear_autocmds({ group = group, buffer = buf })
  local files, kept, saved, copies, live, broken, over = 0, 0, 0, {}
  for path in letters(first) do
    local it = copy(path, name)
    -- an empty file under a later name is one a kill left in `take_first`
    if it and (it.dirty or not it.broken or path == first) then
      files = files + 1
      if it.of or path == first then
        live, broken = live or it.live, it.broken
        kept = kept + (it.dirty and 1 or 0)
        if it.of and not it.dirty and not it.live then
          saved = math.max(saved, it.at)
        elseif it.plain and it.dirty then
          copies[#copies + 1] = it
        end
      end
    end
  end
  local disk = age(uv.fs_stat(name))
  copies = vim.tbl_filter(function(it)
    local past = disk and disk > it.at and saved > it.at
    over = over or past
    return not past and not live and (it.dead or files == 1)
  end, copies)
  table.sort(copies, function(a, b) return a.at > b.at end)
  local act = copies[1] and replay
    or over and not live and function()
      take_first(name, first, stamp(uv.fs_stat(first)))
    end
  if act then
    if copies[1] and copies[1].dead then kept = kept - 1 end
    -- one letter is an answer a config gives; the whole word is this one
    vim.v.swapchoice = 'edit'
    on('BufWinEnter', { buffer = buf, once = true, nested = true }, function()
      if vim.v.swapchoice == 'edit' then act(copies, first) end
    end)
  elseif files == 1 and not name:find('[%[*?{`$]')
    and #vim.opt.directory:get() == 1 then
    -- `r` looks for the swap file by a pattern made of the name, in every
    -- folder of 'directory', and asks where it finds two. No save removes a
    -- copy read this way
    if broken then kept = 0 end
    vim.schedule(function()
      if api.nvim_get_current_buf() == buf then settle() end
    end)
  else
    vim.v.swapchoice = 'e'
  end
  if kept > 0 then
    if vim.g.view_swap_open then
      local told = vim.g.view_swap_kept or {}
      vim.g.view_swap_kept = vim.list_extend(told, { name })
    else
      tell('Unsaved text of %s is still in a swap file. \
            To open it, save the buffer and see `:help recovery`.', name)
    end
  end
end
]=]))()
  view_swap()
end";

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::{swap_recovery_cmd, SWAP_COPIES_CHUNK};
    use crate::process::{local_command, startup_cmd::file_body, EngineConfig};

    /// The chunk acts on the answer [`super::SWAP_RECOVERY_CHUNK`] gives, so
    /// its text runs behind that one.
    #[test]
    fn every_launch_answers_a_swap_file_before_it_picks_the_copy() {
        let cfg = EngineConfig::isolated().with_late_attach(80, 24);
        let command = local_command(&cfg, None).unwrap();
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        let answer = args.iter().position(|arg| *arg == swap_recovery_cmd(&cfg));
        // the inline startup text, or the loader of the file that holds it
        let copies = args.iter().position(|arg| {
            arg.contains("function view_swap()") || cfg!(windows) && arg.contains("vim.uv.fs_open")
        });
        assert!(answer.unwrap() < copies.unwrap());
        assert!(file_body().contains("function view_swap()"));
    }

    /// The same moment is told in the same words at startup, where the
    /// session says it, and later, where the editor does.
    #[test]
    fn the_editor_says_what_the_session_says_about_a_copy_left_behind() {
        let said = view_core::native::supervision::swap_recovery_kept_notice(&["%s".to_owned()]);
        assert!(SWAP_COPIES_CHUNK.contains(&said.unwrap()));
    }
}
