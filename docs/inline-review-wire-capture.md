# Wire capture: drawing an agent's proposed diff inside the file it edits

Captured live against the pinned engine: every value below reflects an actual
run of the pinned binary. Source of truth for `REVIEW_SHOW_CHUNK`,
`REVIEW_CLEAR_CHUNK` and `REVIEW_REFIT_CHUNK`, the three `nvim_exec_lua` chunks
`RpcCall::ReviewShow`, `RpcCall::ReviewClear` and `RpcCall::ReviewRefit` issue
to put a whole open review into the buffer it proposes to change, to take it
back off, and to fit its key legend to each window again.

Both are notifications, distinct from requests: nothing view holds depends on
an answer, and the loop that emits them is the loop that paints. What is
recorded here is therefore a description with no reply shape behind it, since
there is none. What matters is what the editor holds afterwards: which extmarks
landed on which rows, which mappings the buffer answers, and that the buffer's
own text and its `changedtick` did not move.

## Engine identity

```
$ nvim --version | head -3
NVIM v0.12.4
Build type: Release
LuaJIT 2.1.1787058514
```

Matches `.engine-pin` (`v0.12.4`).

## Capture method

`Engine::spawn(EngineConfig::isolated())`; `nvim --embed` under the hermetic
`HOME`/`XDG_*` isolation a real session gets; followed by
`nvim_ui_attach(80, 24)`, then `EngineHandle::review_show`/`review_clear`
themselves. **Not `--headless -l` **, for the reason
`docs/checktime-wire-capture.md` gives: view always attaches a UI before
issuing any RPC call, and the difference is material. Here it is the whole
point; a screenless capture can only echo extmark *attributes* back, and the
first version of this capture did exactly that while the deletion highlight was
painting one row too far. Every statement below about what the user sees is a
`screenattr`/`screenstring` read of a rendered screen.

The editor is read back through `nvim_buf_get_extmarks(details = true)`,
`nvim_buf_get_keymap`, `nvim_buf_get_changedtick`, `vim.fn.screenattr` and
`vim.fn.execute('messages')`. The capture harness is the live test's own
(`crates/view-engine/tests/inline_review_live.rs`), so the session shape here
and the session shape the assertions run in cannot drift apart. The mark dumps
in sections 1, 2, 3 and 6 and the header fits in section 6 are printed by
`crates/view-engine/tests/inline_review_wire_capture.rs`, an ignored test run
with:

```
cargo test -p view-engine --test inline_review_wire_capture -- --ignored --nocapture
```

The channel id in the capture is `1`; this embedded connection's own, learned
at the `nvim_get_api_info` handshake and carried on `EngineHandle`. A real
session's differs.

## 1. A three-hunk review, shown

The payload: a replacement of row 1 (`two` -> `TWO`) which is the current hunk
and so carries the header rows, a pure insertion before row 3, and a stale
replacement of row 5 that proposes nothing. `cursor_row = 1`, `focus = true`,
`open_target = 'current'`.

Read back as `row:end_row:line_hl_group:sign_text:virt_lines_above:virt|lines`,
from the review's namespace and every legend namespace, ordered by row. A mark
in a legend namespace is followed by that namespace and the windows it is
scoped to:

```
MARK 1:1:ViewReviewRemoved:nil:nil:
MARK 1:nil:nil:▶ :false:hunk 1/3 -- <leader>ha accept  <leader>hx reject  <leader>hA accept all/ViewReviewHeader|]c next  [c prev  <leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_1 wins=1000
MARK 3:nil:nil:nil:true:+inserted/ViewReviewAdded
MARK 5:5:ViewReviewStale:nil:nil:
WINDOW 1000 width=80 textoff=2
```

Four extmarks for three hunks. A hunk that replaces rows gets a range mark
carrying the row highlight: `ViewReviewRemoved`, or `ViewReviewStale` once the
buffer has moved under it (row 5). A hunk with anything to propose gets a
second mark carrying the virtual lines. The pure insertion (row 3) has only the
second kind, and it is the one mark with `virt_lines_above = true`: it replaces
no row, so its lines are drawn above the row it inserts before. The header and
the `▶` sign appear on the current hunk alone, which is what makes "which hunk
am I about to accept" answerable without the panel. The header spans two
virtual lines here: the position and the keys that decide the hunk on the
first, the keys that move and `<leader>hq leave` on the second.

The current hunk's mark lives in `view_review_fit_2_1`, a namespace named for
the buffer (2) and the fit (the first, the widest), scoped with
`nvim__ns_set` to window 1000. nvim draws a scoped namespace's marks only in the
windows it is scoped to. The review's own namespace holds an undecorated mark
at the same row, which the dump leaves out, and the legend mark is set at the
row that mark has moved to.

The groups are the review's own, derived from the colorscheme's
`DiffDelete`/`DiffChange`/`DiffAdd`/`DiffText`, distinct from being them; once,
the first time a review shows, and again on every `ColorScheme`, so the
per-keystroke redraws a review does between those events derive nothing. Under
this session's default scheme:

```
Normal            bg=14161b fg=e0e2ea
DiffAdd           bg=005523 fg=eef1f8
DiffChange        bg=4f5258 fg=eef1f8
DiffDelete        bg=nil    fg=ffc0b9
DiffText          bg=007373 fg=eef1f8

ViewReviewRemoved bg=43383b fg=nil
ViewReviewStale   bg=4f5258 fg=nil
ViewReviewAdded   bg=005523 fg=eef1f8
ViewReviewHeader  bg=007373 fg=eef1f8
ViewReviewSign    bg=007373 fg=eef1f8
```

What is read off each group is the color nvim would *fill* a row with. For
`DiffAdd`, `DiffChange` and `DiffText` here that is the `guibg`, handed over as
it stands, because that background is what the author drew for a diffed row.
`DiffDelete` here has only a `guifg`, so that foreground is laid a fifth of the
way over `Normal`'s background instead: `#ffc0b9` a fifth over `#14161b` is the
`43383b` above. A `reverse` group (dracula's `DiffDelete`, and the
`quiet`/`sorbet`/`zaibatsu` schemes nvim itself ships) is the case where the
two fields swap; nvim fills such a row from the *foreground*; so the fill is
read off `guifg` there and blended the same way; reading `guibg` under
`reverse` collapsed all four review states into the one background those
schemes share. Text is the first color that reads at WCAG 3:1 or better on the
fill it lands on: the group's own non-fill color; its `guifg`, or its `guibg`
under `reverse`; then `Normal`'s foreground, then plain black or white. The
`eef1f8` rows above are the first of those, `DiffAdd` and `DiffText`'s own
paired foreground. Neither of the simpler rules survives the population: a diff
group's own foreground is the row's background under `reverse`, and `Normal`'s
foreground alone is light on a dark scheme while nvim's legacy diff palette
hands `DiffText` a `#c6c6c6` fill over verbatim, which is 12 of the 28 schemes
the pinned nvim ships reading between 1.06:1 and 1.71:1. 3:1 is the floor view
holds on its own, distinct from a standard it quotes: it is the point past
which the scheme's own paired color still survives, and a stricter number would
trade the author's palette for plain black or white on schemes that read
perfectly well. `ViewReviewSign` carries `ViewReviewHeader`'s fill; both name
the same hunk; and runs the ladder against that, so the marker never depends
on what the gutter under it happens to be. It cannot: the `▶` sits on the hunk
the cursor is on, whose sign cell nvim fills from `CursorLineSign` while the
cursor is on that row and from `SignColumn` the moment it moves off or
`'cursorline'` is cleared (`:h hl-CursorLineSign`), 18 of the 28 schemes the
pinned nvim ships give those two different backgrounds, and moving the cursor
one row raises no event a re-derive could hang off. nvim pads the sign to the
width of the column it draws in, and the fill covers all of it. Nothing else
crosses: `ViewReviewRemoved` and `ViewReviewStale` carry a background alone, so
a reviewed row keeps whatever foreground its own syntax gave it, and no
`reverse` or `bold` follows the color across. A colorscheme designs its diff
groups for diff mode, where they color cells inside a diffed line; a
`line_hl_group` paints a whole row with them, and dracula's foreground-only
`reverse` `DiffDelete` fills that row with a solid block of `#FF5555`. The
derived group is a fifth of that same red instead, under the row's own text
(`crates/view-engine/tests/inline_review_live.rs`'s
`a_reverse_video_diff_group_becomes_a_subtle_background_not_a_solid_block` pins
both halves against a dracula-shaped scheme, and
`a_background_defined_diff_group_is_taken_verbatim` pins the other side).

The range mark's `end_row` is one *below* the hunk's own `old_range` end: the
range is half-open and nvim's `end_row` is inclusive for `line_hl_group`, so
`end_row = m.end_row - 1`. Passing the range end through paints the untouched
row after every hunk as deleted; invisible in this section (the stored
attribute reads plausible either way) and obvious in the rendered screen
below.

`sign_text` reads back as `"▶ "`; nvim pads a one-cell sign to the two cells
the sign column is wide. `virt_lines_above` reads back as `nil`, distinct from
`false`, on a mark that set no `virt_lines`.

```
KEYMAP [c -> <Cmd>call rpcnotify(1, 'view_invoke', 'review', 'prev')<CR>
KEYMAP \hA -> <Cmd>call rpcnotify(1, 'view_invoke', 'review', 'accept_all')<CR>
KEYMAP \hR -> <Cmd>call rpcnotify(1, 'view_invoke', 'review', 'rediff')<CR>
KEYMAP \ha -> <Cmd>call rpcnotify(1, 'view_invoke', 'review', 'accept')<CR>
KEYMAP \hq -> <Cmd>call rpcnotify(1, 'view_invoke', 'review', 'leave')<CR>
KEYMAP \hx -> <Cmd>call rpcnotify(1, 'view_invoke', 'review', 'reject')<CR>
KEYMAP ]c -> <Cmd>call rpcnotify(1, 'view_invoke', 'review', 'next')<CR>
GLOBAL n-maps after show: 55
```

Seven mappings, read out of `nvim_buf_get_keymap(buf, 'n')`; the reviewed
buffer's own list, and no other buffer's; and the global map count is
untouched. `<leader>` is nvim's default `\` here, expanded by `vim.keymap.set`
when the map is set, so the review's keys follow whatever `mapleader` the
user's own config chose. The right-hand side is literal `rpcnotify` text,
distinct from an opaque Lua callback, which is what lets `:map`, `maparg()` and
any plugin that introspects mappings show exactly what view installed and why.
Beside another live view on a server several views share, the right-hand side
calls `view_send`, which sends every view attached.

```
TEXT unchanged=true state [changedtick 2, modified true] -> [changedtick 2, modified true]
CURSOR row=2 (focus=true, cursor_row=1)
```

The text is byte-identical across the draw and `changedtick` did not move: an
extmark carries no edit of its own. That is the whole reason the decoration can
be view's while the text stays nvim's, and it is why a proposal can be
displayed over a file the user is still editing without a merge to undo later.
(`modified=true` is the capture fixture's own doing; it built the buffer with
`nvim_buf_set_lines`; and is unchanged by the draw; the live test asserts the
flag across the call, distinct from its absolute value.) The cursor lands on
row 2, 1-indexed, for the 0-indexed `cursor_row = 1` the payload named.

The same review as the user's screen holds it; `screenattr` at column 3 and
`screenstring` across the row, after a `redraw`:

```
row  attr  screen
 1     0   |  one|
 2    59   |▶ two|            ViewReviewRemoved  the row the hunk replaces
 3    61   |  hunk 1/3 ...|   ViewReviewHeader   header, a virtual line
 4    61   |  ]c next ...|    ViewReviewHeader   the header's second virtual line
 5    60   |  +TWO|           ViewReviewAdded    the proposal, a virtual line
 6     0   |  three|                             untouched, and painted as such
 7    60   |  +inserted|      ViewReviewAdded    the insertion, above its row
 8     0   |  four|
 9     0   |  five|
10    32   |  six|            ViewReviewStale    the stale hunk
```

`ViewReviewStale` reads at attribute 32, which is `DiffChange`'s own: a
background taken verbatim with no other attribute makes the two groups
identical to nvim's attribute cache. A shared id there is the rule working as
intended, and no bug.

Row 6 is the assertion that matters: the row after a hunk carries the same
attribute as an untouched row. Nothing but a rendered read answers it; this is
the exact cell the half-open/inclusive mismatch paints, and the extmark
attributes above look correct in both versions.

## 2. The user inserts two lines above every hunk

```
MARK 3:3:ViewReviewRemoved:nil:nil:
MARK 3:nil:nil:▶ :false:hunk 1/3 -- <leader>ha accept  <leader>hx reject  <leader>hA accept all/ViewReviewHeader|]c next  [c prev  <leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_1 wins=1000
MARK 5:nil:nil:nil:true:+inserted/ViewReviewAdded
MARK 7:7:ViewReviewStale:nil:nil:
WINDOW 1000 width=80 textoff=2
```

Every mark moved down by exactly two, with no call from view. Extmarks track
edits themselves, so ordinary typing inside a buffer under review costs no RPC
and no redraw call at all, and the decoration cannot drift from the rows it
describes while the user works around it.

## 3. A mark past the end of a shrunk buffer

The buffer is cut to one line, then a payload naming row 40 is shown.

```
line_count=1 keys=7
```

```
MARK 1:40:ViewReviewRemoved:nil:nil:
MARK 1:nil:nil:▶ :false:hunk 1/1/ViewReviewHeader|+late/ViewReviewAdded
  in view_review_fit_2_1 wins=1000
WINDOW 1000 width=80 textoff=2
```

`strict = false` does load-bearing work, beyond mere defense: the row is
clamped and nothing raises. Under the default `strict = true` this call raises,
and a raise here abandons the rest of the chunk; including the seven
`vim.keymap.set` calls; leaving a buffer decorated with a review no key could
answer. The race is ordinary: the user deletes lines while a notify carrying
rows computed against the older buffer is still in flight.

## 4. `review_clear`, twice

```
marks=0 buffer keymaps=0
messages after two clears: ""
derive flag=nil  view_review augroup=gone
```

The namespace is emptied and every mapping is gone. So are the derived groups'
one-shot flag and the `ColorScheme` autocmd that keeps them current: the next
review derives against whatever colorscheme is loaded then, and never against a
session-old answer, and no autocmd outlives the review that installed it. A
second clear over an already-clear buffer answers without error:
`vim.keymap.del` raises for a mapping that does not exist, which is what the
`pcall` around it absorbs. Idempotence is what lets a review's teardown run
without first proving a show ever landed.

The empty message history is worth reading precisely: it says the `pcall`
absorbed the delete; a raise being visible is a different matter entirely.
Measured on this same session, a notification whose chunk raises reaches nvim's
log and nothing else, bypassing `:messages`, `v:errmsg`, and the connection
that sent it. That is what the `nvim_buf_is_valid` guard at the head of each
chunk exists for, and also why no test can observe its absence: the cost of
dropping it is noise in a log file, paid by whoever debugs the session later.

## 5. Where a file no window shows lands

```
current: wins=1 current_buf_is_proposal=true
split: wins=2 current_buf_is_proposal=true other_still_visible=true
```

With `ai.review.open_target = current` the proposal takes the window the user
is in and the layout is untouched; the same "show me this file" move the picker
and the file tree already make. With `split` the proposal gets a new window and
whatever was being read stays on screen beside it. Either way the cursor ends
in the proposal, which is what `focus = true` asked for. A file some window
already shows is drawn where it already is: neither target moves it or splits
anything.

## 6. The header in a narrower window

The section 1 review again. Its header crosses as eight fits, widest first,
each the widest row's width in cells and the rows it draws:

```
FIT 71 ["hunk 1/3 -- <leader>ha accept  <leader>hx reject  <leader>hA accept all", "]c next  [c prev  <leader>hq leave"]
FIT 48 ["hunk 1/3 -- <leader>ha accept  <leader>hx reject", "]c next  [c prev  <leader>hq leave"]
FIT 34 ["hunk 1/3 -- <leader>ha accept", "]c next  [c prev  <leader>hq leave"]
FIT 29 ["hunk 1/3 -- <leader>ha accept", "]c next  <leader>hq leave"]
FIT 25 ["hunk 1/3", "<leader>ha accept", "]c next  <leader>hq leave"]
FIT 17 ["hunk 1/3", "<leader>ha accept", "<leader>hq leave"]
FIT 16 ["hunk 1/3", "<leader>ha", "accept", "<leader>hq leave"]
FIT 10 ["hunk 1/3", "<leader>ha", "accept", "<leader>hq", "leave"]
```

A `:vnew` beside the review, then the review's window set to 36 columns, then
to 22, then to 15, then `:only`. The header mark after each:

```
MARK 1:nil:nil:▶ :false:hunk 1/3 -- <leader>ha accept/ViewReviewHeader|]c next  [c prev  <leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_3 wins=1000
WINDOW 1000 width=36 textoff=2
MARK 1:nil:nil:▶ :false:hunk 1/3/ViewReviewHeader|<leader>ha accept/ViewReviewHeader|<leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_6 wins=1000
WINDOW 1000 width=22 textoff=2
MARK 1:nil:nil:▶ :false:hunk 1/3/ViewReviewHeader|<leader>ha/ViewReviewHeader|accept/ViewReviewHeader|<leader>hq/ViewReviewHeader|leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_8 wins=1000
WINDOW 1000 width=15 textoff=2
MARK 1:nil:nil:▶ :false:hunk 1/3 -- <leader>ha accept  <leader>hx reject  <leader>hA accept all/ViewReviewHeader|]c next  [c prev  <leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_1 wins=1000
WINDOW 1000 width=80 textoff=2
```

The drawn fit is the first whose width is at most the window's width less its
`textoff`: 34 cells hold the third fit, 20 cells the sixth, 13 cells the
eighth, and 78 cells the first. The mark moved with no call from view. The
chunk installs autocmds in the `view_review` augroup that draw the fits again
on `WinResized`, `WinNew`, `WinClosed`, `BufWinEnter`, `DiffUpdated` and an
`OptionSet` of the number, sign, fold and status columns, and on
`TextChanged`, `TextChangedI` and `DiagnosticChanged` in the reviewed buffer.

Then a `:vsplit` of the review, the new window set to 24 columns:

```
MARK 1:nil:nil:▶ :false:hunk 1/3 -- <leader>ha accept  <leader>hx reject/ViewReviewHeader|]c next  [c prev  <leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_2 wins=1000
MARK 1:nil:nil:▶ :false:hunk 1/3/ViewReviewHeader|<leader>ha accept/ViewReviewHeader|<leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_6 wins=1002
WINDOW 1000 width=55 textoff=2
WINDOW 1002 width=24 textoff=2
```

Each window holds its own mark, in a namespace scoped to it alone: the 53-cell
text area draws the second fit and the 22-cell one the sixth. Closing the
24-column window gives its columns back to window 1000, which draws the first
fit again:

```
MARK 1:nil:nil:▶ :false:hunk 1/3 -- <leader>ha accept  <leader>hx reject  <leader>hA accept all/ViewReviewHeader|]c next  [c prev  <leader>hq leave/ViewReviewHeader|+TWO/ViewReviewAdded
  in view_review_fit_2_1 wins=1000
WINDOW 1000 width=80 textoff=2
```

A grid view resizes inside its layout slot leaves `nvim_win_get_width` where it
was and raises no `WinResized`. view sends `REVIEW_REFIT_CHUNK` for it, which
calls the refit the show installed.

## Production chunk shape: review_show

Verbatim `REVIEW_SHOW_CHUNK`:

```lua
local buf, marks, cursor_row, focus, target, channel, keys = ...
local function channel_open(chan)
  return next(vim.api.nvim_get_chan_info(chan)) ~= nil
end
local shared = false
for _, chan in ipairs(vim.g.view_channels or {}) do
  shared = shared or (chan ~= channel and channel_open(chan))
end
local ns = vim.api.nvim_create_namespace('view_review')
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
    { group = group, callback = derive })
  local function refit_all()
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
end
local function clear_fits(b)
  for name, id in pairs(vim.api.nvim_get_namespaces()) do
    if name:find('view_review_fit_' .. b .. '_', 1, true) == 1 then
      vim.api.nvim_buf_clear_namespace(b, id, 0, -1)
    end
  end
end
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
      sign_text = '▶',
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
    "<Cmd>lua view_send('view_invoke', 'review', '%s')<CR>", k.verb)
    or string.format(
    "<Cmd>call rpcnotify(%d, 'view_invoke', 'review', '%s')<CR>",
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
end
```

`m.header`, a list of `{ width, rows }` fits, is left out of the payload for a
hunk that carries no header: msgpack nil decodes to `vim.NIL`, which `ipairs`
cannot walk, so a key sent as nil would throw inside the loop that draws every
hunk.

## Production chunk shape: review_clear

Verbatim `REVIEW_CLEAR_CHUNK`:

```lua
local buf, channel = ...
local ns = vim.api.nvim_create_namespace('view_review')
local function clear_fits(b)
  for name, id in pairs(vim.api.nvim_get_namespaces()) do
    if name:find('view_review_fit_' .. b .. '_', 1, true) == 1 then
      vim.api.nvim_buf_clear_namespace(b, id, 0, -1)
    end
  end
end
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
hand_back(buf, restore)
```

## Production chunk shape: review_refit

Verbatim `REVIEW_REFIT_CHUNK`:

```lua
local buf = ...
if _G.view_review_refit ~= nil then
  pcall(_G.view_review_refit, buf)
end
```

The refit returns before touching a mark when every window would draw the fit
it already draws. Before the first show no refit exists, and the chunk does
nothing.
