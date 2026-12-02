//! Opening the file and line an agent's question is about.

use view_core::events::WinHandle;
use view_core::msg::ReviewOpenTarget;

use super::picked::say_lua;

/// Opens a file at a line, taking `(path, line, target, claimed)` as
/// varargs: `line` is `0` for none, `target` is `current` or `split`, and
/// `claimed` lists the windows view paints a sidebar over. Constant: no
/// caller data is interpolated into the source.
///
/// The window is chosen as a review's is: a docked window on this tab that
/// already shows the file's buffer is entered, and otherwise the file opens
/// in the current window or a split above it, as `target` names. The buffer
/// is the one `bufnr` finds for the path, a symlink's target included, and
/// only while both resolve to one file, since a path no buffer holds is
/// read by `bufnr` as a pattern that can match another buffer's name. A
/// line inside a closed fold is opened to. The open itself
/// is `OPEN_PICKED_CHUNK`'s, carried here as a function, so a sidebar is
/// left for an ordinary window, the line is held to the buffer's last, and
/// a read nvim refuses leaves a message saying so. A modified buffer nvim
/// cannot hide stays in its window and the file opens in a split above it.
///
/// A file that does not exist (one the question asks to create) leaves a
/// message saying so and the cursor where it was, and the chunk returns
/// nil. Otherwise it returns the handle of the window the cursor is in
/// once the open has run, whether it opened anything or not.
pub(super) const OPEN_AT_CHUNK: &str = concat!(
    "local function open_picked(...)\n",
    super::picked::open_picked_lua!(),
    "\nend\n",
    say_lua!(),
    "\
local path, line, target, claimed = ...
if not vim.uv.fs_stat(path) then
  say(path .. ' does not exist', false)
  return nil
end
local buf = vim.fn.bufnr(path)
if buf > 0 and vim.uv.fs_realpath(vim.api.nvim_buf_get_name(buf))
    == vim.uv.fs_realpath(path) then
  local tab = vim.api.nvim_get_current_tabpage()
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do
    if vim.api.nvim_win_get_tabpage(win) == tab
        and vim.api.nvim_win_get_config(win).relative == '' then
      vim.api.nvim_set_current_win(win)
      if line > 0 then
        local last = vim.api.nvim_buf_line_count(buf)
        vim.api.nvim_win_set_cursor(win, { math.min(line, last), 0 })
        vim.cmd('normal! zv')
      end
      vim.cmd.redraw()
      return win
    end
  end
end
return open_picked(path, target == 'split' and 'split' or 'edit', line, 0,
  claimed, true)"
);

/// Leaves its one vararg in the message history as an error, on one line
/// (see `say_lua`). Constant: the text is never interpolated into the
/// source.
pub(super) const SAY_CHUNK: &str = concat!(say_lua!(), "say(..., true)");

impl super::EngineHandle {
    /// Opens `path` with the cursor on `line` via `OPEN_AT_CHUNK`, in the
    /// window showing it or where `target` names, never in one of the
    /// `claimed` windows.
    ///
    /// Async: nvim's answer is routed as `Msg::PickedOpened` carrying
    /// `generation` and the window the cursor ended in, or no window for a
    /// file that does not exist, which is the answer the keys typed behind
    /// the open wait on.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::UnusablePath` for a spelling
    /// [`super::hidden_path_refusal`] refuses, after a message saying so
    /// and before the open reaches the wire. Returns `EngineError::Closed`
    /// if the connection is already closed or the writer thread has
    /// already exited.
    pub fn open_file_at(
        &self,
        path: &str,
        line: Option<u32>,
        target: ReviewOpenTarget,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), crate::handle::EngineError> {
        if let Some(reason) = super::hidden_path_refusal(path) {
            let said = format!("{path} cannot be opened: {reason}");
            self.notify(
                "nvim_exec_lua",
                vec![
                    rmpv::Value::from(SAY_CHUNK),
                    rmpv::Value::Array(vec![rmpv::Value::from(said)]),
                ],
            )?;
            return Err(crate::handle::EngineError::UnusablePath {
                path: path.to_owned(),
                reason,
            });
        }
        let target = match target {
            ReviewOpenTarget::Current => "current",
            ReviewOpenTarget::Split => "split",
        };
        self.request_async(
            "nvim_exec_lua",
            vec![
                rmpv::Value::from(OPEN_AT_CHUNK),
                rmpv::Value::Array(vec![
                    rmpv::Value::from(path),
                    rmpv::Value::from(line.unwrap_or(0)),
                    rmpv::Value::from(target),
                    rmpv::Value::Array(
                        claimed.iter().map(|win| rmpv::Value::from(win.0)).collect(),
                    ),
                ]),
            ],
            crate::handle::Waiter::Opened { generation },
        )
    }
}
