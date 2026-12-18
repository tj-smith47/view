//! `window fit` and `[ui] fit_active`: a window sized to the longest line it
//! shows.
//!
//! The measuring runs inside nvim because the width of a line lives only
//! there: a line longer than its window reaches view already wrapped across
//! grid rows.

use crate::handle::EngineError;
use rmpv::Value;

/// The lua chunk [`EngineHandle::fit_window`],
/// [`EngineHandle::fit_entered`] and [`EngineHandle::set_fit_active`] run
/// inside nvim, taking an operation (`fit`, `entered`, `on` or `off`), the
/// columns a gapped frame takes off each side of the slot and view's
/// channel, which names the group the hook lives in.
///
/// Constant by construction, for the reason
/// [`REGISTER_BRIDGE_CHUNK`](super::REGISTER_BRIDGE_CHUNK) is: no caller
/// data is interpolated into the Lua source.
///
/// The text width is the widest `strdisplaywidth` over the lines from `w0`
/// to `w$`, plus one column for the cursor past the last character, and
/// never under `winwidth`. It is capped at `textwidth`, or where that is 0
/// at the first `colorcolumn` entry that is a plain number, so the marker
/// column stays in view.
/// The slot adds the number and sign columns (`textoff`) and the frame on
/// both sides.
///
/// Under `equalalways` the other windows share what the fitted one left,
/// through `horizontal wincmd =` with the fitted one held by `winfixwidth`
/// for that one command; the hold goes on and off under `noautocmd` so no
/// `OptionSet` handler sees a sidebar that never existed. Without it only
/// the neighbour nvim takes the columns from moves.
///
/// Floats, windows already holding `winfixwidth` (view's own sidebars and a
/// plugin's) and terminals are left alone.
///
/// `on` replaces the `view_fit_<channel>` group with a `WinEnter` hook that fits the
/// entered window at the inset it was handed. It skips every window on a
/// tabpage whose `t:view_zoom` names a window still on that tabpage and is
/// not marked `ended`, so a look into a window the zoom squeezed and back
/// leaves the zoom to the `window zoom` verb's own rules. It also skips a
/// window every other window is squeezed around, each at the minimum
/// nvim's layout allows it on either axis (`layout_squeeze_lua!`), view's
/// own native windows and floats left out. So opening and closing a float
/// over a zoomed tile does not undo the zoom.
///
/// [`EngineHandle::fit_window`]: super::EngineHandle::fit_window
/// [`EngineHandle::fit_entered`]: super::EngineHandle::fit_entered
/// [`EngineHandle::set_fit_active`]: super::EngineHandle::set_fit_active
pub(crate) const FIT_CHUNK: &str = concat!(
    "local op, inset, channel = ...\n",
    "local api = vim.api\n",
    layout_squeeze_lua!(),
    "\
local function fit(win)
  local buf = api.nvim_win_get_buf(win)
  if floating(win) or vim.wo[win].winfixwidth
    or vim.bo[buf].buftype == 'terminal' then
    return
  end
  local longest = api.nvim_win_call(win, function()
    local widest = 0
    local first, last = vim.fn.line('w0'), vim.fn.line('w$')
    for _, line in ipairs(api.nvim_buf_get_lines(buf, first - 1, last,
      false)) do
      widest = math.max(widest, vim.fn.strdisplaywidth(line))
    end
    return widest
  end)
  local target = math.max(longest + 1, vim.o.winwidth)
  local cap = vim.bo[buf].textwidth
  if cap <= 0 then
    cap = 0
    -- with textwidth 0 a relative entry draws no marker, and tonumber
    -- reads '+1' as 1, so only a plain number counts
    for entry in vim.wo[win].colorcolumn:gmatch('[^,]+') do
      if entry:match('^%d+$') then
        cap = tonumber(entry)
        break
      end
    end
  end
  if cap > 0 then
    target = math.min(target, cap)
  end
  local textoff = vim.fn.getwininfo(win)[1].textoff
  api.nvim_win_set_width(win, target + textoff + 2 * inset)
  if vim.o.equalalways then
    api.nvim_win_call(win, function()
      vim.cmd('noautocmd setlocal winfixwidth')
      local ok, err = pcall(vim.cmd, 'horizontal wincmd =')
      vim.cmd('noautocmd setlocal nowinfixwidth')
      if not ok then
        error(err, 0)
      end
    end)
  end
end
local function zoomed(win)
  local tab = api.nvim_win_get_tabpage(win)
  local zoom = vim.t[tab].view_zoom
  if type(zoom) == 'table' and not zoom.ended
    and api.nvim_win_is_valid(zoom.win)
    and api.nvim_win_get_tabpage(zoom.win) == tab then
    return true
  end
  local native = {}
  for _, held in pairs(vim.g.view_native_windows or {}) do
    native[held.win] = true
  end
  local narrow, short = squeezed(tab)
  for _, other in ipairs(api.nvim_tabpage_list_wins(tab)) do
    if other ~= win and not native[other] and not floating(other)
      and not narrow[other] and not short[other] then
      return false
    end
  end
  return true
end
local function run(win)
  local ok, err = pcall(fit, win)
  if not ok then
    vim.notify('Fitting the window failed: ' .. tostring(err) .. '.',
      vim.log.levels.ERROR)
  end
end
if op == 'fit' then
  run(api.nvim_get_current_win())
  return
end
if op == 'entered' then
  local win = api.nvim_get_current_win()
  if not zoomed(win) then
    run(win)
  end
  return
end
local group = api.nvim_create_augroup('view_fit_' .. channel,
  { clear = true })
if op == 'on' then
  api.nvim_create_autocmd('WinEnter', {
    group = group,
    callback = function()
      local win = api.nvim_get_current_win()
      if not zoomed(win) then
        run(win)
      end
    end,
  })
end"
);

impl super::EngineHandle {
    /// Sizes nvim's current window to the longest line it shows, `inset_cols`
    /// being the frame's columns on each side of the slot. A notify on
    /// [`close_native_window`](Self::close_native_window)'s terms: the answer
    /// is the `win_pos` traffic the resize produces.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn fit_window(&self, inset_cols: u16) -> Result<(), EngineError> {
        self.fit("fit", inset_cols)
    }

    /// Fits nvim's current window as the fit on window entry does: left
    /// as it is where that fit skips it. A notify on
    /// [`fit_window`](Self::fit_window)'s terms.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn fit_entered(&self, inset_cols: u16) -> Result<(), EngineError> {
        self.fit("entered", inset_cols)
    }

    /// Turns the fit on window entry on or off, at `inset_cols`. Sending it
    /// again replaces the hook, which is how a look change hands over its
    /// new inset.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn set_fit_active(&self, on: bool, inset_cols: u16) -> Result<(), EngineError> {
        self.fit(if on { "on" } else { "off" }, inset_cols)
    }

    fn fit(&self, op: &str, inset_cols: u16) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FIT_CHUNK),
                Value::Array(vec![
                    Value::from(op),
                    Value::from(inset_cols),
                    Value::from(self.channel_id),
                ]),
            ],
        )
    }
}
