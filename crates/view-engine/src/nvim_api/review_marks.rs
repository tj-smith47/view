//! The marks `REVIEW_SHOW_CHUNK` draws, as the arguments it takes them in,
//! and the Lua that fits the current hunk's key legend to each window.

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
