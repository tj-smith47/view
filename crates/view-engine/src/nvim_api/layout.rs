//! The Lua that reads nvim's own window layout for view: which tiled
//! windows sit at the smallest size nvim's layout allows them, and the
//! report view reads a zoom and a requested size from.

/// Lua defining `floating(win)`, `tiled_area()` and `squeezed(tab)`,
/// expecting a local `api` bound to `vim.api`.
///
/// `tiled_area()` answers the columns and rows the tiled windows of the
/// current tabpage cover, which a terminal resize changes, and so do the
/// command line, the tabline and the last status line taking or giving
/// back a row.
///
/// `squeezed(tab)` answers two maps over the tiled windows of `tab`: whether
/// each sits at its minimum width, and whether it sits at its minimum
/// height, read from `winlayout()` by the rules nvim's own
/// `frame_minwidth`/`frame_minheight` apply. A window's minimum is
/// `winminwidth` columns, and `winminheight` rows plus its winbar row. The
/// current window takes one cell more on an axis whose minimum is 0.
/// Frames side by side add their minimums and the separator column
/// between each pair, and stacked frames add theirs and the status line
/// between each pair. A frame's minimum across is the largest of its
/// children's. A window is at its minimum width when the frame its width
/// is bound to is, which is the outermost frame above it with no frame
/// side by side in between, and likewise for its height.
macro_rules! layout_squeeze_lua {
    () => {
        "\
local function floating(win)
  return api.nvim_win_get_config(win).relative ~= ''
end
local function tiled_area()
  local columns, rows = 0, 0
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    if not floating(win) then
      local at = api.nvim_win_get_position(win)
      columns = math.max(columns, at[2] + api.nvim_win_get_width(win))
      rows = math.max(rows, at[1] + api.nvim_win_get_height(win))
    end
  end
  return { columns, rows }
end
local function squeezed(tab)
  local cur = api.nvim_get_current_win()
  local wmw, wmh = vim.o.winminwidth, vim.o.winminheight
  local function size(node)
    if node[1] == 'leaf' then
      local win = node[2]
      local mw = wmw
      local mh = wmh + vim.fn.getwininfo(win)[1].winbar
      if win == cur and wmw == 0 then
        mw = 1
      end
      if win == cur and wmh == 0 then
        mh = mh + 1
      end
      return { win = win, w = api.nvim_win_get_width(win),
        h = api.nvim_win_get_height(win), mw = mw, mh = mh }
    end
    local frame = { kids = {}, across = node[1] == 'row',
      w = 0, h = 0, mw = 0, mh = 0 }
    for i, child in ipairs(node[2]) do
      local kid = size(child)
      local gap = i > 1 and 1 or 0
      frame.kids[i] = kid
      if frame.across then
        frame.w, frame.mw = frame.w + kid.w + gap, frame.mw + kid.mw + gap
        frame.h, frame.mh = math.max(frame.h, kid.h), math.max(frame.mh, kid.mh)
      else
        frame.h, frame.mh = frame.h + kid.h + gap, frame.mh + kid.mh + gap
        frame.w, frame.mw = math.max(frame.w, kid.w), math.max(frame.mw, kid.mw)
      end
    end
    return frame
  end
  local narrow, short = {}, {}
  local function mark(frame, wide, tall)
    if frame.win then
      narrow[frame.win], short[frame.win] = wide, tall
      return
    end
    for _, kid in ipairs(frame.kids) do
      if frame.across then
        mark(kid, kid.w <= kid.mw, tall)
      else
        mark(kid, wide, kid.h <= kid.mh)
      end
    end
  end
  local root = size(vim.fn.winlayout(api.nvim_tabpage_get_number(tab)))
  mark(root, root.w <= root.mw, root.h <= root.mh)
  return narrow, short
end
"
    };
}

/// Lua defining `report(force)`, expecting the locals `api`, `channel`,
/// `floating` and `squeezed` (`layout_squeeze_lua!`).
///
/// `report(force)` sends view a `view_bridge` `layout` notification for the
/// current tabpage: the tabpage, the generation of the last request view
/// sent that changes a window's size (`g:view_layout_generation`), the
/// window `t:view_zoom` holds (0 for none, or for one marked `ended`), the
/// current window, `winwidth` and
/// `winheight`, and each tiled window's id, columns, rows, top row, left
/// column, the frame `winlayout()` holds it in (`row`, `col`, or an empty
/// string for a window alone), and whether `layout_squeeze_lua!` reads it
/// at its minimum width and at its minimum height.
///
/// A chunk that sets the generation calls `report(true)`, which always
/// sends: that report is nvim's answer to the request, and it runs inside
/// the chunk, so it precedes the redraw that shows the request. The
/// `view_bridge` group's `WinResized` hook calls `report(false)` for every
/// other resize. nvim fires the hook once per pass of its main loop,
/// ahead of that pass's redraw, except while the command line is open,
/// where the redraw goes first and the hook fires once the command line
/// closes. `report(false)` sends nothing when the generation, the zoom,
/// the current window, the options read and every window's size and
/// position are what the last report sent, so a request's own resize is
/// reported once.
macro_rules! layout_report_lua {
    () => {
        "\
local function report(force)
  local tab = api.nvim_get_current_tabpage()
  local zoom = vim.t[tab].view_zoom
  zoom = type(zoom) == 'table' and not zoom.ended and zoom.win or 0
  local wins, key = {}, {
    tab, vim.g.view_layout_generation or 0, zoom,
    api.nvim_get_current_win(), vim.o.winwidth, vim.o.winheight,
    vim.o.winminwidth, vim.o.winminheight,
  }
  local frames = {}
  local function frame(node, kind)
    if node[1] == 'leaf' then
      frames[node[2]] = kind
    else
      for _, kid in ipairs(node[2]) do
        frame(kid, node[1])
      end
    end
  end
  frame(vim.fn.winlayout(api.nvim_tabpage_get_number(tab)), '')
  for _, win in ipairs(api.nvim_tabpage_list_wins(tab)) do
    if not floating(win) then
      local at = api.nvim_win_get_position(win)
      local entry = { win, api.nvim_win_get_width(win),
        api.nvim_win_get_height(win), at[1], at[2], frames[win] or '' }
      wins[#wins + 1] = entry
      key[#key + 1] = table.concat(entry, ':')
    end
  end
  key = table.concat(key, ' ')
  if not force and vim.g.view_layout_sent == key then
    return
  end
  vim.g.view_layout_sent = key
  local narrow, short = squeezed(tab)
  for _, entry in ipairs(wins) do
    entry[#entry + 1] = narrow[entry[1]] == true
    entry[#entry + 1] = short[entry[1]] == true
  end
  pcall(vim.rpcnotify, channel, 'view_bridge', 'layout', tab,
    vim.g.view_layout_generation or 0, zoom, api.nvim_get_current_win(),
    math.max(vim.o.winwidth, 0), math.max(vim.o.winheight, 0), wins)
end
"
    };
}
