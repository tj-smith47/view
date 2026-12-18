//! The Lua chunks that answer an agent's `fs/read_text_file` and
//! `fs/write_text_file` against a buffer nvim already holds, and the two
//! calls that issue them.

use crate::handle::{EngineError, EngineHandle};
use rmpv::Value;
use view_core::msg::BufferHandle;

/// Reads a resolved buffer's text for an agent's `fs/read_text_file`,
/// verified live against the pinned engine (see
/// `docs/acp-fs-wire-capture.md`). Constant, like every other chunk here:
/// the buffer handle and the window travel as `nvim_exec_lua`'s positional
/// varargs, never interpolated into the source.
///
/// Takes a buffer rather than a path because `RpcCall::LoadHidden` already
/// resolved one and took the hold this read rides -- re-resolving here
/// would take a second hold nothing releases. That the buffer may be a
/// real window's own modified buffer is the point: the wire requires a read
/// to include unsaved editor state, and a chunk that read the file instead
/// would return the one thing the method exists not to return (capture
/// case 4).
///
/// `line`/`limit` are the wire's own 1-based start and maximum count, mapped
/// onto `nvim_buf_get_lines`'s 0-indexed, end-exclusive window here rather
/// than on the Rust side, so the call fetches only the lines asked for. The
/// `line > 1` guard is what makes `line = 0` (a value the schema's own
/// `minimum: 0` admits despite the 1-based description) read from the first
/// line rather than under-run into a negative index, and testing `limit`
/// with `type(limit) == 'number'` rather than truthiness is what keeps an
/// explicit `limit = 0` an empty window instead of a whole-file read
/// (capture case 2).
///
/// `strict_indexing = false` is what turns a start past the end of the
/// buffer into an empty answer instead of a thrown error: an agent asking
/// for line 99 of a 3-line file has asked a well-formed question.
///
/// `eol` is computed against the window, not the file. nvim's line list
/// carries no record of a final newline at all, so the terminator has to
/// travel beside the lines -- but a window that stops short of the last
/// line ends where a newline genuinely does follow, whatever the file's own
/// `endofline` says (capture case 2).
pub(super) const AI_FS_READ_CHUNK: &str = "\
local buf, line, limit = ...
if not vim.api.nvim_buf_is_valid(buf) then
  return { ok = false }
end
if not vim.api.nvim_buf_is_loaded(buf) then
  vim.fn.bufload(buf)
end
local total = vim.api.nvim_buf_line_count(buf)
local first = 0
if type(line) == 'number' and line > 1 then
  first = line - 1
end
local last = -1
if type(limit) == 'number' then
  last = first + limit
end
local lines = vim.api.nvim_buf_get_lines(buf, first, last, false)
return { ok = true, lines = lines,
  eol = first + #lines < total or vim.bo[buf].endofline }";

/// Replaces a resolved buffer's whole text and saves it, for an agent's
/// `fs/write_text_file`, verified live against the pinned engine (see
/// `docs/acp-fs-wire-capture.md`).
///
/// `nvim_buf_set_lines`, not the byte-column `nvim_buf_set_text`
/// [`BUF_SET_TEXT_CHUNK`] uses: expressing "replace the whole buffer" in
/// column form needs the byte length of the buffer's current last line,
/// which the caller does not have and could only learn through an extra
/// read whose answer could be stale by the time this ran -- reopening the
/// exact race `expected` exists to close, in order to satisfy an API shape
/// (capture case 11).
///
/// The tick guard is [`BUF_SET_TEXT_CHUNK`]'s, verbatim in intent and in
/// its `type(expected) == 'number'` spelling: msgpack nil crosses into Lua
/// as `vim.NIL`, a userdata sentinel that is not `nil`, so an `expected ~=
/// nil` test reads "no expectation" as an expectation no tick can equal. It
/// runs before the first replacement, so a refused write leaves both the
/// buffer and the file exactly as they were.
///
/// `expected` is the tick of the agent's last read of this buffer, or nil
/// when it never read it. Before the first replacement the chunk also
/// refuses a buffer with unsaved changes, a read-only buffer or file, and a
/// file changed on disk since nvim loaded or last wrote it. A buffer that
/// already holds exactly the agent's lines skips the unsaved and tick
/// checks, and the write then saves what the person already has.
///
/// Changed on disk is nvim's own verdict, the one `:checktime` gives: the
/// file's modification time against the one recorded when the buffer was
/// read or written, with a second of slack either side. An unmodified
/// buffer with `'autoread'` is reloaded by that check and its tick moves; a
/// `FileChangedShell` handler answers for every other buffer, so nvim asks
/// nothing, reloading an unmodified one and leaving a modified one alone.
/// Comparing bytes would refuse every file nvim transcodes on write: a
/// byte order mark, a `'fileencoding'` other than UTF-8, `\r\n` or `\r`
/// line ends. The save keeps its `!`, because `:write` without it
/// stops on a prompt for a file changed on disk and holds nvim's main loop
/// until someone answers, so the chunk makes the read-only and
/// changed-on-disk checks itself.
///
/// No `undojoin`, unlike that chunk: a diff review's hunks are one user
/// decision spread over several calls and belong in one undo entry, while
/// an agent-initiated write arrives at a moment the user did not choose,
/// and joining it onto whatever the user last typed would make a single `u`
/// revert both (capture case 10).
///
/// `endofline` and `fixendofline` are both set, not just the first:
/// `fixendofline` is what nvim consults to decide whether to *add* a
/// missing final newline on write, so setting `endofline = false` alone
/// still lands a trailing newline on disk. Together they make an agent's
/// `content` string round-trip byte for byte (capture case 7).
///
/// The save is part of this call rather than a step after it. The wire
/// requires a write to create the file if it does not exist, and a write
/// that stopped at buffer text would be discarded along with the hidden
/// buffer the moment its hold was released -- the agent's write silently
/// lost. `mkdir` with `'p'` covers the directory the file may need, since
/// creating a file in a new directory is an ordinary thing an agent does
/// and `:write` alone answers `E212` for it (capture case 8).
///
/// The `pcall` around the write is what turns a failure into a reply
/// instead of an `nvim_exec_lua` error, so the agent is told which failure.
/// Its raw error is a full Lua traceback, reduced here to its first line
/// and then to the `E<number>:` diagnostic within that line: what crosses
/// the wire is nvim's own wording, not the call stack of the chunk that
/// produced it (capture case 9).
///
/// [`BUF_SET_TEXT_CHUNK`]: super::BUF_SET_TEXT_CHUNK
pub(super) const AI_FS_WRITE_CHUNK: &str = "\
local buf, expected, lines, eol = ...
local function refuse(message)
  return { applied = false, saved = false, message = message }
end
if not vim.api.nvim_buf_is_valid(buf) then
  return refuse('no such buffer')
end
local name = vim.api.nvim_buf_get_name(buf)
local now = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
local same = vim.deep_equal(now, lines)
local function changed_on_disk()
  local fired = false
  local group = vim.api.nvim_create_augroup('view_ai_fs_write_probe',
    { clear = true })
  vim.api.nvim_create_autocmd('FileChangedShell', {
    group = group,
    buffer = buf,
    once = true,
    callback = function()
      fired = true
      if vim.bo[buf].modified then
        vim.v.fcs_choice = ''
      else
        vim.v.fcs_choice = 'reload'
      end
    end,
  })
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  local checked = pcall(vim.cmd, 'checktime ' .. buf)
  pcall(vim.api.nvim_del_augroup_by_id, group)
  return not checked or fired or vim.api.nvim_buf_get_changedtick(buf) ~= tick
end
if not same then
  if vim.bo[buf].modified then
    return refuse('the buffer has changes that are not saved')
  end
  if type(expected) == 'number'
    and vim.api.nvim_buf_get_changedtick(buf) ~= expected then
    return refuse('the buffer changed since the agent read it')
  end
end
if name ~= '' and (vim.uv or vim.loop).fs_stat(name) ~= nil then
  if vim.bo[buf].readonly or vim.fn.filewritable(name) ~= 1 then
    return refuse('the file is read-only')
  end
  if changed_on_disk() then
    return refuse('the file changed on disk')
  end
end
if not same then
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
end
vim.bo[buf].endofline = eol
vim.bo[buf].fixendofline = eol
if name ~= '' then
  pcall(vim.fn.mkdir, vim.fn.fnamemodify(name, ':h'), 'p')
end
local ok, err = pcall(function()
  vim.api.nvim_buf_call(buf, function()
    vim.cmd('silent keepalt write!')
  end)
end)
if not ok then
  local first = tostring(err):match('[^\\n]*') or ''
  return { applied = true, saved = false,
    message = first:match('E%d+:.*') or first }
end
return { applied = true, saved = true,
  changedtick = vim.api.nvim_buf_get_changedtick(buf) }";

impl EngineHandle {
    /// Issues `AI_FS_READ_CHUNK` as an async request correlated on
    /// `request_id`, reading `buf`'s text for an agent's
    /// `fs/read_text_file`. Async on the same terms as
    /// [`preview_buffer_window`](Self::preview_buffer_window): the answer
    /// crosses back as `Msg::AiFsReadReply` through the connection's pump,
    /// and nothing on the loop thread waits for it.
    ///
    /// `line`/`limit` travel as the wire's own optional window (1-based
    /// start line, maximum line count), unchanged; the chunk is what maps
    /// them onto `nvim_buf_get_lines`'s 0-indexed, end-exclusive form. Each
    /// absent value crosses as msgpack nil, which the chunk tests for with
    /// `type(x) == 'number'` -- see `docs/acp-fs-wire-capture.md` case 3
    /// for why a `~= nil` test reads an absent window as a requested one.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn ai_fs_read(
        &self,
        request_id: u64,
        buf: BufferHandle,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<(), EngineError> {
        self.request_ai_fs(
            "nvim_exec_lua",
            vec![
                Value::from(AI_FS_READ_CHUNK),
                Value::Array(vec![
                    Value::from(buf.0),
                    line.map_or(Value::Nil, Value::from),
                    limit.map_or(Value::Nil, Value::from),
                ]),
            ],
            request_id,
            false,
        )
    }

    /// Issues `AI_FS_WRITE_CHUNK` as an async request correlated on
    /// `request_id`, replacing `buf`'s whole text with `lines` and saving
    /// it for an agent's `fs/write_text_file`. Async on the same terms as
    /// [`ai_fs_read`](Self::ai_fs_read), answering `Msg::AiFsWriteReply`.
    ///
    /// `expected_changedtick`, the tick of the agent's last read, is checked
    /// inside the chunk before the first line is replaced: a buffer changed
    /// since that read refuses the write with nothing written and nothing
    /// saved. `None` names no read. Unsaved changes, a read-only file and a
    /// file changed on disk refuse it too (see `AI_FS_WRITE_CHUNK`).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn ai_fs_write(
        &self,
        request_id: u64,
        buf: BufferHandle,
        lines: &[String],
        eol: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<(), EngineError> {
        self.request_ai_fs(
            "nvim_exec_lua",
            vec![
                Value::from(AI_FS_WRITE_CHUNK),
                Value::Array(vec![
                    Value::from(buf.0),
                    expected_changedtick.map_or(Value::Nil, Value::from),
                    Value::Array(
                        lines
                            .iter()
                            .map(|line| Value::from(line.as_str()))
                            .collect(),
                    ),
                    Value::from(eol),
                ]),
            ],
            request_id,
            true,
        )
    }
}
