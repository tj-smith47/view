//! The `:View doctor` report, shown in a read-only buffer of its own.

/// The lua chunk [`EngineHandle::show_report`] runs inside nvim, taking the
/// report's lines as its single vararg.
///
/// Constant by construction: the lines travel as `nvim_exec_lua`'s
/// positional vararg and are never interpolated into the Lua source.
///
/// The buffer is an unlisted scratch buffer (no file, no swap file) that is
/// wiped once no window shows it, so `:q` in its tab leaves nothing behind
/// and the next report opens a fresh one. While it is open, a second report
/// replaces its text and moves to the window that shows it, in whichever
/// tab page that is: `win_findbuf` searches every tab page, where
/// `bufwinid` searches the current one only.
///
/// A window narrower than the report's 80 columns wraps its lines between
/// words, each continuation under the indent it continues, and the window
/// shows no line numbers, since the report is pasted and compared with what
/// the shell prints. The options are set for this buffer in this window
/// alone, so a file opened in the window later reads the config's own.
///
/// The buffer is named the way `OPEN_NATIVE_WINDOW_CHUNK` names a surface's
/// own buffer, under `noautocmd` so no `BufFile` autocmd of the config's
/// runs, and in a `pcall` that leaves it unnamed where a buffer still
/// holds the name. nvim labels a tab page with its window's buffer, so the
/// name is what the tab line shows.
///
/// [`EngineHandle::show_report`]: super::EngineHandle::show_report
pub(crate) const SHOW_REPORT_CHUNK: &str = "\
local lines = ...
local buf = vim.g.view_report_buf
if type(buf) ~= 'number' or not vim.api.nvim_buf_is_valid(buf) then
  buf = vim.api.nvim_create_buf(false, true)
  vim.bo[buf].bufhidden = 'wipe'
  pcall(vim.cmd, 'noautocmd lua vim.api.nvim_buf_set_name(' .. buf
    .. ', [[view://doctor]])')
  vim.g.view_report_buf = buf
end
vim.bo[buf].modifiable = true
vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
vim.bo[buf].modifiable = false
vim.bo[buf].modified = false
local win = vim.fn.win_findbuf(buf)[1]
if win then
  vim.api.nvim_set_current_win(win)
else
  vim.cmd('tab sbuffer ' .. buf)
  win = vim.api.nvim_get_current_win()
  for _, name in ipairs({ 'wrap', 'linebreak', 'breakindent' }) do
    vim.api.nvim_set_option_value(name, true, { scope = 'local', win = win })
  end
  for _, name in ipairs({ 'number', 'relativenumber' }) do
    vim.api.nvim_set_option_value(name, false, { scope = 'local', win = win })
  end
end
vim.api.nvim_win_set_cursor(win, { 1, 0 })";

impl super::EngineHandle {
    /// Shows `lines` in the report buffer, in a tab of its own, through
    /// `SHOW_REPORT_CHUNK`.
    ///
    /// A notify, with no reply awaited: the paint loop never waits on a
    /// reply, and the tab nvim opens reaches the screen through its own
    /// redraw.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn show_report(&self, lines: &[String]) -> Result<(), crate::handle::EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                rmpv::Value::from(SHOW_REPORT_CHUNK),
                rmpv::Value::Array(vec![rmpv::Value::Array(
                    lines
                        .iter()
                        .map(|line| rmpv::Value::from(line.as_str()))
                        .collect(),
                )]),
            ],
        )
    }
}
