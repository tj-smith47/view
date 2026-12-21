//! The Lua an inline review runs inside nvim: the chunks that draw it and
//! take it back off, the marks they draw as the arguments they take them
//! in, and the Lua that fits the current hunk's key legend to each window.

use rmpv::Value;
use view_core::msg::{BufferHandle, HunkMark, LegendFit};

use crate::handle::{EngineError, EngineHandle};

/// Defines `clear_fits(b)`, which takes every legend mark off buffer `b`.
///
/// Each fit a window draws lives in a namespace of its own, named for the
/// buffer and the fit, and scoped with `nvim__ns_set` to the windows that
/// draw it: nvim draws a window-scoped namespace's marks in those windows
/// alone, so two windows of different widths each show their own fit.
macro_rules! review_fits_clear_lua {
    () => {
        "\
local function clear_fits(b)
  for name, id in pairs(vim.api.nvim_get_namespaces()) do
    if name:find('view_review_fit_' .. b .. '_', 1, true) == 1 then
      vim.api.nvim_buf_clear_namespace(b, id, 0, -1)
    end
  end
end
"
    };
}

/// The autocmds that fit the legend again, created once in the review's
/// augroup `group`: a window opened, closed or resized, a buffer shown in
/// a window, a diff recomputed, and a change to the columns nvim draws
/// virtual lines past. `WinClosed` fires while the closing window still
/// shows the buffer, so its refit waits for the next loop turn. A refit
/// that throws is caught, so one buffer's failure leaves the others fitted.
macro_rules! review_legend_autocmds_lua {
    () => {
        "  local function refit_all()
    for b in pairs(_G.view_review_legend or {}) do
      pcall(_G.view_review_refit, b)
    end
  end
  vim.api.nvim_create_autocmd(
    { 'WinResized', 'WinNew', 'BufWinEnter', 'DiffUpdated' },
    { group = group, callback = refit_all })
  vim.api.nvim_create_autocmd('WinClosed', { group = group,
    callback = function() vim.schedule(refit_all) end })
  vim.api.nvim_create_autocmd('OptionSet', { group = group,
    pattern = { 'number', 'relativenumber', 'numberwidth', 'signcolumn',
      'foldcolumn', 'statuscolumn' },
    callback = refit_all })
"
    };
}

/// Defines `_G.view_review_refit(b)`, which draws in each window showing
/// `b` the first fit of the current hunk's legend that its text area
/// (width less `textoff`) holds, or the narrowest where none does. Floats
/// and windows with no text area draw none, and change nothing elsewhere.
/// It returns before touching a mark when every window would draw the fit
/// it already draws, which is what makes the per-keystroke
/// `TextChanged`/`TextChangedI` and `DiagnosticChanged` refits, set here
/// on the buffer itself, cost a `win_findbuf` and one `getwininfo` per
/// window. A line count crossing a power of ten, a sign column appearing
/// and a diagnostic gutter each change `textoff` with no event of their
/// own.
macro_rules! review_legend_lua {
    () => {
        "\
local legend = _G.view_review_legend or {}
_G.view_review_legend = legend
legend[buf] = nil
function _G.view_review_refit(b)
  local entry = legend[b]
  if entry == nil then
    return
  end
  if not vim.api.nvim_buf_is_valid(b) then
    legend[b] = nil
    return
  end
  local scopes, key = {}, {}
  for _, win in ipairs(vim.fn.win_findbuf(b)) do
    local info = vim.fn.getwininfo(win)[1]
    local cells = info.width - info.textoff
    if cells > 0 and vim.api.nvim_win_get_config(win).relative == '' then
      local at = #entry.fits
      for i, fit in ipairs(entry.fits) do
        if fit.width <= cells then
          at = i
          break
        end
      end
      scopes[at] = scopes[at] or {}
      table.insert(scopes[at], win)
      key[#key + 1] = win .. '=' .. at
    end
  end
  key = table.concat(key, ' ')
  if key == entry.key then
    return
  end
  local pos = vim.api.nvim_buf_get_extmark_by_id(b, ns, entry.id, {})
  if pos[1] == nil then
    legend[b] = nil
    return
  end
  entry.key = key
  clear_fits(b)
  for at, wins in pairs(scopes) do
    local scoped =
      vim.api.nvim_create_namespace('view_review_fit_' .. b .. '_' .. at)
    vim.api.nvim__ns_set(scoped, { wins = wins })
    local virt = {}
    for _, line in ipairs(entry.fits[at].rows) do
      virt[#virt + 1] = { { line, 'ViewReviewHeader' } }
    end
    for _, line in ipairs(entry.added) do
      virt[#virt + 1] = line
    end
    vim.api.nvim_buf_set_extmark(b, scoped, pos[1], 0, {
      virt_lines = virt,
      virt_lines_above = entry.above,
      sign_text = '\u{25b6}',
      sign_hl_group = 'ViewReviewSign',
      priority = 100,
      strict = false,
    })
  end
end
vim.api.nvim_clear_autocmds({ group = 'view_review', buffer = buf })
vim.api.nvim_create_autocmd(
  { 'TextChanged', 'TextChangedI', 'DiagnosticChanged' },
  { group = 'view_review', buffer = buf,
    callback = function(args) pcall(_G.view_review_refit, args.buf) end })
"
    };
}

/// Defines `hand_back(b, restore)`, which takes view's own review keys off
/// buffer `b`, found by their `desc`, and maps again each entry of
/// `restore` (what the review's first show displaced) whose left-hand side
/// it took a view key off. A key the person mapped again during the review
/// carries their `desc`, so it is neither taken off nor mapped over.
macro_rules! review_hand_back_lua {
    () => {
        "\
local function hand_back(b, restore)
  local taken = {}
  for _, m in ipairs(vim.api.nvim_buf_get_keymap(b, 'n')) do
    if (m.desc or ''):find('view: review ', 1, true) == 1
      and pcall(vim.keymap.del, 'n', m.lhs, { buffer = b }) then
      taken[m.lhs] = true
    end
  end
  vim.api.nvim_buf_call(b, function()
    for _, m in ipairs(restore or {}) do
      if taken[m.lhs] then
        pcall(vim.fn.mapset, 'n', false, m)
      end
    end
  end)
end
"
    };
}

/// [`REVIEW_NAMESPACE`](super::REVIEW_NAMESPACE)'s resolution, as the one Lua line both review
/// chunks open with. A macro rather than a `const` for the reason
/// `hidden_canon_lua!` is one: `concat!` composes literals, not constants.
macro_rules! review_ns_lua {
    () => {
        "local ns = vim.api.nvim_create_namespace('view_review')\n"
    };
}

/// The lua chunk [`EngineHandle::review_show`] runs inside nvim, taking the
/// buffer, the marks, the cursor row, whether to take the user there, where
/// to put the file when no window has it, view's channel id, and the keys
/// to install as its seven varargs. Constant by construction for the same
/// reason as [`FEED_KEYS_CHUNK`](super::FEED_KEYS_CHUNK): no caller data is interpolated into the
/// Lua source.
///
/// Total and idempotent, never incremental (see
/// [`view_core::msg::RpcCall::ReviewShow`]): the namespace is cleared
/// before anything is set, so what is on screen is a function of this one
/// payload and view's state cannot drift from nvim's decoration.
///
/// The review paints in five groups of its own -- `ViewReviewRemoved` on
/// the rows a hunk replaces (`ViewReviewStale` once the buffer has moved
/// under it), `ViewReviewAdded` on the lines it proposes,
/// `ViewReviewHeader` on the header and `ViewReviewSign` on the current
/// hunk's sign -- each derived from the colorscheme's matching diff group
/// (`:h hl-DiffDelete`, `:h hl-DiffChange`, `:h hl-DiffAdd`, `:h
/// hl-DiffText`) rather than being that group.
///
/// What is read off each group is the color nvim would *fill* a row with,
/// which is not always its `bg`: `reverse` swaps the pair, filling from
/// the foreground and drawing the text in the background. Three schemes
/// the pinned nvim ships set it (`quiet`, `sorbet`, `zaibatsu`), and all
/// three give their four diff groups one shared background, so reading
/// `bg` as the fill collapsed the four review states into one color and,
/// under `quiet`, into the row's own.
///
/// A fill the group states outright is taken as it stands: its author
/// already chose what a diffed row sits on, and a scheme that says so is
/// not improved by view averaging it with something else. A fill that came
/// from a foreground -- a `reverse` group, or one with no background at
/// all -- goes a fifth of the way over `Normal`'s background instead,
/// because a foreground was drawn to be read against a row, not to be the
/// row. So does a fill that is already `Normal`'s background, which would
/// mark nothing. A `reverse` group stating no foreground inherits
/// `Normal`'s, which is what nvim would fill such a row from -- reading
/// its `bg` there would derive the fill from the field that is its text.
/// Either way the attributes stay behind, which is the point: a
/// colorscheme designs its diff groups for diff mode, where they color
/// cells inside a diffed line, and a `line_hl_group` paints a whole row
/// with them -- dracula's `reverse` `DiffDelete` over a whole row is a
/// solid block of `#FF5555`.
///
/// The text over those backgrounds is the first color that reads on them:
/// the group's own non-fill color -- the pairing its author drew, `fg`
/// normally and `bg` under `reverse` -- then `Normal`'s foreground, then
/// plain black or white by which side of the fill's own luminance is
/// further away. A candidate is taken only where its WCAG contrast
/// against the fill reaches 3:1, because both of the simpler rules are
/// wrong on part of the population: a diff group's own foreground is the
/// row's background under `reverse`, and `Normal`'s foreground is light on
/// a dark scheme while nvim's legacy diff palette hands `DiffText` a
/// `#c6c6c6` fill over verbatim -- light on light, on 12 of the 28 schemes
/// the pinned nvim ships. 3:1 is a deliberate floor rather than a
/// standard quoted: it is the point past which the scheme's own paired
/// color still survives, and raising it to WCAG AA's 4.5:1 for body text
/// would push at least one shipped scheme off its author's palette and
/// onto plain black or white.
///
/// The sign carries the header's fill and reads its own accent on it,
/// rather than being drawn on whatever the gutter is. What the gutter is
/// under the marker is not the review's to know: `▶` sits on the row the
/// cursor is on while it is there, which nvim fills from `CursorLineSign`
/// under `'cursorline'` and from `SignColumn` otherwise (`:h
/// hl-CursorLineSign`), and 18 of the 28 schemes the pinned nvim ships
/// give those two different backgrounds -- reading `pablo`'s marker off
/// them gives 8.94:1 on one and 1.38:1 on the other, and no single
/// foreground clears 3:1 on both. Moving the cursor one row changes which
/// applies and raises no event at all, so a fill of the review's own is
/// the only thing that holds the marker legible wherever the cursor is;
/// it takes the header's because both name the same hunk. The block nvim
/// pads the sign to takes that fill with it, so the marker is a marked
/// gutter rather than a one-cell island. It keeps the scheme's diff
/// accent wherever that accent reads (dracula's `#8BE9FD`) and steps back
/// where it does not.
///
/// A `Normal` carrying no background of its own -- a scheme drawing on
/// the terminal's, which is what dracula.nvim does -- blends against
/// black or white by `'background'`, since nothing inside nvim can see
/// what the terminal is painting behind it.
///
/// Derived once per session rather than once per show: `ReviewShow` is
/// re-issued on every hunk step, and `nvim_set_hl` on namespace 0
/// redefines a global group, which is a heavier event than the extmark
/// churn a redraw already costs. The `ColorScheme` autocmd in the
/// review's augroup is what keeps that from going stale: the groups hold
/// resolved colors rather than a link, so a scheme switched mid-review
/// would otherwise leave the old one's tint on the rows. Nothing else
/// moves them, since every fill is read off the colorscheme alone -- no
/// window option, no cursor position and no gutter group takes part.
/// [`REVIEW_CLEAR_CHUNK`] takes both the flag and the augroup back off.
///
/// The sign is the only part a user can have turned off (`signcolumn=no`);
/// the header names the verbs, so nothing is unreachable without it.
///
/// The validity guard is the chunk's first statement because a notify
/// carries no reply to fail: a buffer wiped while this call was in flight
/// would raise inside nvim, and that raise reaches nvim's log rather than
/// `:messages`, `v:errmsg` or this connection -- invisible to the session
/// and to any test it could be written into.
///
/// `end_row - 1` on the range mark, because the two ends do not mean the
/// same thing: a hunk's `old_range` is half-open and nvim's `end_row` is
/// inclusive for `line_hl_group`, so passing it through paints one
/// untouched row below every hunk as deleted. The `m.end_row > m.row` guard
/// above keeps the subtraction off a pure insertion, which sets no range
/// mark at all.
///
/// `strict = false` on every mark is load-bearing rather than defensive: a
/// row this payload names can already be past the end of the buffer by the
/// time the notify arrives (the user deleted lines while it was in flight),
/// and a throw there would abandon the rest of the chunk -- including the
/// keys, leaving a decorated buffer nothing can act on.
///
/// The right-hand side of each key is a readable
/// `<Cmd>call rpcnotify(..)<CR>` string built with `string.format` inside
/// the chunk, exactly as `REGISTER_MAPPINGS_CHUNK` builds its own and for
/// the same reasons: `:map` and every plugin that introspects mappings show
/// what view did, and the only interpolated tokens are
/// [`review_keys`](view_core::native::mappings::review_keys)'s static
/// `[a-z_]` verbs. Buffer-local, so the file under review is the only place
/// these words mean anything. Beside another live view on a shared server
/// it is the `view_send` call.
///
/// A key view claims can already be the user's own: a git-hunk plugin
/// takes `]c`, `[c` and `<leader>hR` buffer-locally in every file it
/// attaches to, and a review that ended would otherwise leave those dead
/// for the rest of the session -- the migration contract broken by the one
/// feature that borrowed the git-hunk vocabulary. So the mapping each key
/// displaces is kept, and [`REVIEW_CLEAR_CHUNK`] hands it back. The keymap
/// list is read before and after the set rather than matched against `k.lhs`,
/// because `<leader>` is expanded at set time and only nvim knows what it
/// expanded to: the entries carrying view's own `desc` name the expanded
/// left-hand sides, and whatever the earlier read held under those names is
/// what this review took. The bookkeeping is a Lua global keyed by buffer
/// rather than a buffer variable, since a mapping set from Lua carries a
/// function in its `callback` field and `b:` holds only what msgpack can
/// carry. Only a review's first show saves, or a redraw would save view's own
/// keys over the user's.
///
/// The cursor is moved only when `focus` asks for it, and never past the
/// end of a buffer the user has since shortened.
///
/// The buffer is recorded as `channel`'s review right after the validity
/// guard, and the chunk defines `_G.view_review_forget(chan)`, which a
/// view's leave runs (see `CHANNEL_LEAVE_CHUNK`), since a view whose
/// channel is already closed can send no clear of its own. It acts only on
/// the buffers whose review `chan` drew last: their marks and view's keys
/// go, the way [`REVIEW_CLEAR_CHUNK`] takes them, and a buffer is deleted
/// only where `chan` created it (`LOAD_HIDDEN_CHUNK`'s record), no other
/// view channel is open on the server (one whose bridge group stands), no
/// window shows it, it is unlisted and it is unmodified.
pub(super) const REVIEW_SHOW_CHUNK: &str = concat!(
    "local buf, marks, cursor_row, focus, target, channel, keys = ...\n",
    view_shared_lua!(),
    review_ns_lua!(),
    "\
if not vim.api.nvim_buf_is_valid(buf) then
  return
end
local owners = _G.view_review_owner or {}
_G.view_review_owner = owners
owners[buf] = channel
local function derive()
  local normal = vim.api.nvim_get_hl(0, { name = 'Normal', link = false })
  local base =
    normal.bg or (vim.o.background == 'light' and 0xffffff or 0x000000)
  local function blend(color)
    local out = 0
    for _, shift in ipairs({ 16, 8, 0 }) do
      local c = math.floor(color / 2 ^ shift) % 256
      local b = math.floor(base / 2 ^ shift) % 256
      out = out * 256 + math.floor(b + (c - b) * 0.2 + 0.5)
    end
    return out
  end
  local function luminance(color)
    local out, weight = 0, { 0.2126, 0.7152, 0.0722 }
    for i, shift in ipairs({ 16, 8, 0 }) do
      local c = (math.floor(color / 2 ^ shift) % 256) / 255
      c = c <= 0.03928 and c / 12.92 or ((c + 0.055) / 1.055) ^ 2.4
      out = out + weight[i] * c
    end
    return out
  end
  local function legible(fill, ...)
    for i = 1, select('#', ...) do
      local candidate = select(i, ...)
      if candidate ~= nil then
        local a, b = luminance(candidate), luminance(fill)
        if a < b then a, b = b, a end
        if (a + 0.05) / (b + 0.05) >= 3 then
          return candidate
        end
      end
    end
    return luminance(fill) > 0.18 and 0x000000 or 0xffffff
  end
  local function tint(name)
    local hl = vim.api.nvim_get_hl(0, { name = name, link = false })
    local fill, text = hl.bg, hl.fg
    if hl.reverse then
      fill, text = hl.fg or normal.fg, hl.bg
    end
    if fill ~= nil and fill ~= base and not hl.reverse then
      return fill, text, hl
    end
    local color = fill
    if color == nil or color == base then
      color = text
    end
    if color == nil or color == base then
      color = normal.fg or base
    end
    return blend(color), text, hl
  end
  local added, added_text = tint('DiffAdd')
  local header, header_text, header_hl = tint('DiffText')
  vim.api.nvim_set_hl(0, 'ViewReviewRemoved', { bg = tint('DiffDelete') })
  vim.api.nvim_set_hl(0, 'ViewReviewStale', { bg = tint('DiffChange') })
  vim.api.nvim_set_hl(0, 'ViewReviewAdded',
    { bg = added, fg = legible(added, added_text, normal.fg) })
  vim.api.nvim_set_hl(0, 'ViewReviewHeader',
    { bg = header, fg = legible(header, header_text, normal.fg) })
  vim.api.nvim_set_hl(0, 'ViewReviewSign',
    { bg = header,
      fg = legible(header, header_hl.fg, header_hl.bg, normal.fg) })
end
if not _G.view_review_derived then
  _G.view_review_derived = true
  derive()
  local group = vim.api.nvim_create_augroup('view_review', { clear = true })
  vim.api.nvim_create_autocmd('ColorScheme',
    { group = group, callback = derive })\n",
    review_legend_autocmds_lua!(),
    "end\n",
    review_fits_clear_lua!(),
    review_legend_lua!(),
    review_hand_back_lua!(),
    "\
vim.api.nvim_buf_clear_namespace(buf, ns, 0, -1)
clear_fits(buf)
for _, m in ipairs(marks) do
  if m.end_row > m.row then
    vim.api.nvim_buf_set_extmark(buf, ns, m.row, 0, {
      end_row = m.end_row - 1,
      line_hl_group = m.stale and 'ViewReviewStale' or 'ViewReviewRemoved',
      priority = 100,
      strict = false,
    })
  end
  local virt = {}
  for _, line in ipairs(m.added) do
    virt[#virt + 1] = { { '+' .. line, 'ViewReviewAdded' } }
  end
  if m.header ~= nil then
    legend[buf] = { fits = m.header, added = virt,
      above = m.end_row == m.row,
      id = vim.api.nvim_buf_set_extmark(buf, ns, m.anchor, 0,
        { strict = false }) }
  elseif #virt > 0 then
    vim.api.nvim_buf_set_extmark(buf, ns, m.anchor, 0, {
      virt_lines = virt,
      virt_lines_above = m.end_row == m.row,
      priority = 100,
      strict = false,
    })
  end
end
pcall(_G.view_review_refit, buf)
local displaced = _G.view_review_displaced or {}
_G.view_review_displaced = displaced
local before = nil
if displaced[buf] == nil then
  before = {}
  for _, m in ipairs(vim.api.nvim_buf_get_keymap(buf, 'n')) do
    before[m.lhs] = m
  end
end
for _, k in ipairs(keys) do
  vim.keymap.set('n', k.lhs, shared and string.format(
    \"<Cmd>lua view_send('view_invoke', 'review', '%s')<CR>\", k.verb)
    or string.format(
    \"<Cmd>call rpcnotify(%d, 'view_invoke', 'review', '%s')<CR>\",
    channel, k.verb),
    { buffer = buf, silent = true, desc = 'view: review ' .. k.verb })
end
if before ~= nil then
  local taken = {}
  for _, m in ipairs(vim.api.nvim_buf_get_keymap(buf, 'n')) do
    if m.desc ~= nil and before[m.lhs] ~= nil
      and m.desc:find('view: review ', 1, true) == 1 then
      taken[#taken + 1] = before[m.lhs]
    end
  end
  displaced[buf] = taken
end
_G.view_review_forget = function(chan)
  local others = false
  for _, open in ipairs(vim.api.nvim_list_chans()) do
    others = others
      or (open.id ~= chan and vim.fn.exists('#view_bridge_' .. open.id) == 1)
  end
  local made = rawget(_G, 'view_hidden_made') or {}
  for b, owner in pairs(owners) do
    if owner == chan then
      owners[b] = nil
      local restore = displaced[b]
      displaced[b] = nil
      if _G.view_review_legend ~= nil then
        _G.view_review_legend[b] = nil
      end
      if vim.api.nvim_buf_is_valid(b) then
        vim.api.nvim_buf_clear_namespace(b, ns, 0, -1)
        clear_fits(b)
        hand_back(b, restore)
        if made[b] == chan and not others
          and next(vim.fn.win_findbuf(b)) == nil
          and vim.fn.buflisted(b) == 0
          and vim.fn.getbufvar(b, '&modified') == 0 then
          pcall(vim.api.nvim_buf_delete, b, {})
        end
      end
    end
  end
  if next(owners) == nil then
    _G.view_review_derived = nil
    pcall(vim.api.nvim_del_augroup_by_name, 'view_review')
  end
end
if focus then
  local win = vim.fn.win_findbuf(buf)[1]
  if win == nil then
    if target == 'split' then
      vim.cmd('split')
    end
    win = vim.api.nvim_get_current_win()
    vim.api.nvim_win_set_buf(win, buf)
  end
  vim.api.nvim_set_current_win(win)
  local rows = vim.api.nvim_buf_line_count(buf)
  vim.api.nvim_win_set_cursor(win,
    { math.max(1, math.min(cursor_row + 1, rows)), 0 })
  vim.cmd('normal! zz')
end"
);

/// The lua chunk [`EngineHandle::review_clear`] runs inside nvim, taking
/// the buffer and view's channel id as its two varargs. Constant by
/// construction on [`REVIEW_SHOW_CHUNK`]'s own terms.
///
/// A buffer whose review another view's channel drew last is left as it
/// is: those marks and keys are that view's.
///
/// `pcall` around each delete rather than a check: a key this review never
/// managed to set (the show that would have set it raced a buffer wipe) is
/// not a failure, and a throw here would leave the keys after it installed
/// on a buffer with no review behind them. The keys are found by their
/// `desc`, so a key the person mapped again during the review keeps their
/// mapping.
///
/// The derived highlight groups are released once no review is left on
/// the server: the flag [`REVIEW_SHOW_CHUNK`] derives behind goes back to
/// nil and the augroup carrying the `ColorScheme` re-derive is deleted, so
/// a session with no review open re-derives nothing on a colorscheme change
/// and the next review starts from the scheme it actually opens under.
/// Deleting by name through `pcall` rather than checking first, for the
/// same reason the keymap deletes are wrapped: an augroup a show never
/// managed to install is not a failure to fail on.
///
/// What the show displaced goes back afterwards, from the dict
/// `nvim_buf_get_keymap` returned, under each left-hand side a view key was
/// taken off: `mapset` is the only restore that carries a Lua callback back
/// intact, and it acts on the current buffer, hence `nvim_buf_call`. The
/// bookkeeping is released before the validity guard, so a buffer wiped
/// mid-review leaves nothing for a later buffer reusing its handle to
/// inherit.
pub(super) const REVIEW_CLEAR_CHUNK: &str = concat!(
    "local buf, channel = ...\n",
    review_ns_lua!(),
    review_fits_clear_lua!(),
    review_hand_back_lua!(),
    "\
local owners = _G.view_review_owner or {}
if owners[buf] ~= nil and owners[buf] ~= channel then
  return
end
owners[buf] = nil
local displaced = _G.view_review_displaced
local restore = nil
if _G.view_review_legend ~= nil then
  _G.view_review_legend[buf] = nil
end
if displaced ~= nil then
  restore = displaced[buf]
  displaced[buf] = nil
end
if next(owners) == nil then
  _G.view_review_derived = nil
  pcall(vim.api.nvim_del_augroup_by_name, 'view_review')
end
if not vim.api.nvim_buf_is_valid(buf) then
  return
end
vim.api.nvim_buf_clear_namespace(buf, ns, 0, -1)
clear_fits(buf)
hand_back(buf, restore)"
);

/// The lua chunk [`EngineHandle::review_refit`] runs inside nvim, taking
/// the buffer as its one vararg. Constant by construction: no caller data
/// is interpolated into the Lua source.
pub(super) const REVIEW_REFIT_CHUNK: &str = "\
local buf = ...
if _G.view_review_refit ~= nil then
  pcall(_G.view_review_refit, buf)
end";

impl EngineHandle {
    /// Fits the key legend of the review drawn in `buf` to each window's
    /// width again via `REVIEW_REFIT_CHUNK`: a short chunk calling the
    /// refit `review_show` installed, which redraws the legend marks only
    /// where a window's fit changed. Fire-and-forget, on
    /// [`review_show`](Self::review_show)'s terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn review_refit(&self, buf: BufferHandle) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(REVIEW_REFIT_CHUNK),
                Value::Array(vec![Value::from(buf.0)]),
            ],
        )
    }
}

/// Each mark as the Lua table the chunk reads: its rows, the lines it
/// proposes, its two flags, and the header's fits on the current hunk.
pub(super) fn marks_value(marks: &[HunkMark]) -> Vec<Value> {
    marks
        .iter()
        .map(|mark| {
            let mut fields = vec![
                (Value::from("row"), Value::from(mark.row)),
                (Value::from("end_row"), Value::from(mark.end_row)),
                (Value::from("anchor"), Value::from(mark.anchor)),
                (Value::from("added"), strings(&mark.added)),
                (Value::from("stale"), Value::from(mark.stale)),
                (Value::from("current"), Value::from(mark.current)),
            ];
            // left out when empty: msgpack's nil decodes to `vim.NIL` in
            // Lua, which `ipairs` cannot walk, so a header sent as nil
            // would throw inside the chunk that draws every hunk
            if !mark.header.is_empty() {
                let fits = mark.header.iter().map(fit_value).collect();
                fields.push((Value::from("header"), Value::Array(fits)));
            }
            Value::Map(fields)
        })
        .collect()
}

/// One fit as `{ width = .., rows = { .. } }`.
fn fit_value(fit: &LegendFit) -> Value {
    Value::Map(vec![
        (Value::from("width"), Value::from(fit.width)),
        (Value::from("rows"), strings(&fit.rows)),
    ])
}

/// `lines` as a Lua list of strings.
fn strings(lines: &[String]) -> Value {
    Value::Array(lines.iter().map(|l| Value::from(l.as_str())).collect())
}
