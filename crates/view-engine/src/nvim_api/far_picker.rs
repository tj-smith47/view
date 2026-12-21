//! The picker in a remote session, asked of the nvim running on the far
//! host: its Files corpus (the tree's own listing, answered as
//! `far_files`), its live grep, and the preview of a file no buffer holds.
//!
//! The search starts its program through `vim.system` and returns at once,
//! and both chunks reach the disk through libuv's own callbacks, so the
//! far editor goes on reading keys while either runs. Matches cross back
//! in batches of at most [`FAR_GREP_BATCH_LINES`], a batch not yet full
//! going [`FAR_GREP_BATCH_WAIT`] after its first match, so no one send
//! holds the far editor's loop for long and no match waits long for one.

use rmpv::Value;
use std::time::Duration;
use view_core::msg::{FarGrepFailure, Msg};
use view_core::native::picker::{
    grep_line, PickerItem, GREP_MATCH_LIMIT, PREVIEW_LINE_BYTES, PREVIEW_WINDOW_LINES,
};

use super::far_tree::{decode_far_tree, git_lead, millis, reaper, resolve, text};
use crate::handle::{EngineError, EngineHandle};

/// How long a far search runs before nvim ends its program and keeps what
/// it sent.
pub const FAR_GREP_TIMEOUT: Duration = Duration::from_secs(10);

/// How many bytes of one matched line the far host sends. Past this the
/// line is cut there, which is far more than a row keeps of it.
const FAR_GREP_LINE_BYTES: usize = 2048;

/// The most matches one batch of a far search carries.
pub const FAR_GREP_BATCH_LINES: usize = 256;

/// How long a batch of a far search that has not filled waits before it
/// goes, about one frame.
pub const FAR_GREP_BATCH_WAIT: Duration = Duration::from_millis(16);

/// How many bytes of a failed program's error output the far host sends.
const FAR_GREP_STDERR_BYTES: usize = 512;

/// Searches the files beneath a root on the host nvim runs on for a
/// literal text, ending the search an earlier call on the same channel
/// started there first. `rg` searches where the host has it; else
/// `git grep` searches a work tree, tracked and untracked files alike;
/// else, or where git cannot search (no work tree, a git refusing a flag)
/// or the root lies inside a folder git ignores, `grep -r` searches
/// everything beneath the root. Each leaves out hidden and binary files,
/// and `rg` ignored files too, as view's own search does. The text and the
/// root reach the program as arguments, never as source or a shell line,
/// and the program leads a process group of its own, ended with everything
/// it started once the search is superseded, reaches its cap, passes its
/// bound, or the editor exits. An empty text ends the running search and
/// starts none. The root resolves as the tree's listing resolves it, and
/// one that does not exist, in a folder that does not exist either,
/// answers with `missing` where the failure stands.
///
/// Takes view's channel id, the generation, the root, the text, the bound
/// in milliseconds, the cap, the bytes a line keeps, the lines a batch
/// holds and the milliseconds a batch waits to fill. Answers with
/// `far_grep`, the generation, the root as the absolute path nvim
/// resolved, a batch of raw output lines, the programs tried where none
/// could start a search (else empty), and nil, the program, exit code and
/// first error output of one that failed having matched nothing, or
/// `missing` for a root that does not exist, and whether the batch is the
/// search's last. A batch goes once full or once its wait passes, and a
/// last one, possibly empty, when the search ends. A search a later one
/// supersedes sends no last batch.
pub const FAR_GREP_CHUNK: &str = concat!(
    "local channel, generation, root, needle, timeout, cap, line_bytes, \
batch_lines, batch_ms = ...\n",
    reaper!(),
    "\
local searches = _G.view_far_grep or {}
_G.view_far_grep = searches
local running = searches[channel]
searches[channel] = nil
if running then
  running()
end
if needle == '' then
  return
end\n",
    resolve!(),
    "\
local over, proc, count, batch, tried = false, nil, 0, {}, {}
local tail, long, broken = '', false, false
local timer, flusher = vim.uv.new_timer(), vim.uv.new_timer()
local function send(lines, tried, failed, done)
  vim.schedule(function()
    pcall(vim.rpcnotify, channel, 'view_bridge', 'far_grep', generation,
      root, lines, tried, failed, done)
  end)
end
local function flush()
  if #batch > 0 then
    send(batch, {}, vim.NIL, false)
    batch = {}
  end
end
local function stop()
  over = true
  for _, t in ipairs({ timer, flusher }) do
    if not t:is_closing() then
      t:stop()
      t:close()
    end
  end
  if proc and vim.uv.kill(-proc.pid, 'sigkill') ~= 0 then
    pcall(proc.kill, proc, 'sigkill')
  end
end
local function finish(tried, failed)
  if over then
    return
  end
  stop()
  if searches[channel] == stop then
    searches[channel] = nil
  end
  -- the last batch goes even when empty, so the search reads as answered
  send(batch, tried or {}, failed or vim.NIL, true)
  batch = {}
end
-- a name holding a newline splits its record: the part with no NUL and
-- the line after it name no file, so both are left out
local function take(line)
  if not line:find('\\0', 1, true) then
    broken = true
    return
  end
  if broken then
    broken = false
    return
  end
  count = count + 1
  batch[#batch + 1] = line:sub(1, line_bytes)
  if count >= cap then
    return finish()
  end
  if #batch >= batch_lines then
    flush()
  end
end
-- a line longer than a row could show is held at its first bytes and the
-- rest skipped, so one huge line costs no more than a short one
local function read(_, data)
  if over then
    return
  end
  if not data then
    if tail ~= '' then
      take(tail)
      tail = ''
    end
    return
  end
  if long then
    local nl = data:find('\\n', 1, true)
    if not nl then
      return
    end
    data = data:sub(nl)
    long = false
  end
  tail = tail .. data
  local from = 1
  while not over do
    local nl = tail:find('\\n', from, true)
    if not nl then
      break
    end
    take(tail:sub(from, nl - 1))
    from = nl + 1
  end
  tail = tail:sub(from)
  if #tail > line_bytes then
    tail, long = tail:sub(1, line_bytes), true
  end
  if not over and #batch > 0 and not flusher:is_active() then
    flusher:start(batch_ms, 0, flush)
  end
end
local function run(cmd, on_exit, untried)
  if over then
    return true
  end
  if not untried then
    tried[#tried + 1] = cmd[1]
  end
  local err = ''
  -- detached, the program leads a process group of its own for stop
  local opts = { cwd = root, detach = true, text = false, stdout = read,
    env = { GIT_NO_LAZY_FETCH = '1' },
    stderr = function(_, data)
      if data and #err < 512 then
        err = err .. data:sub(1, 512 - #err)
      end
    end }
  local pid
  local ok, started = pcall(vim.system, cmd, opts, function(out)
    if pid then
      groups[pid] = nil
    end
    proc = nil
    if not over then
      on_exit(out.code, err)
    end
  end)
  if ok then
    proc, pid = started, started.pid
    groups[pid] = true
  end
  return ok
end\n",
    git_lead!(),
    "\
local function done(program)
  return function(code, err)
    if code > 1 and count == 0 then
      return finish(nil, { program, code, err })
    end
    finish()
  end
end
local function grep()
  if over then
    return
  end
  -- BSD grep matches these against the whole `./` path as well, where a
  -- `*` matches a `/` too, so a pattern has to refuse the `/` after a
  -- leading dot or it leaves out every file
  if not run({ 'grep', '-r', '-n', '-I', '-F', '--null',
    '--exclude=.[!/]*', '--exclude-dir=.[!/]*', '-e', needle, '--', '.' },
    done('grep')) then
    finish(tried)
  end
end
local function search(lead)
  return run(git_cmd(lead, '-C', root, 'grep', '-z', '-n', '-I', '--untracked',
      '--fixed-strings', '--no-color', '-e', needle, '--',
      ':(exclude,glob)**/.*', ':(exclude,glob)**/.*/**'),
    function(code)
      if count > 0 or code == 0 then
        return finish()
      end
      -- outside a work tree git answers 128, and a git too old for a flag
      -- 129: past 1 is a git that could not search
      if code > 1 then
        return vim.schedule(grep)
      end
      -- git answers with no match for a root inside a folder it ignores,
      -- where the files are still there to search
      vim.schedule(function()
        if not run(git_cmd(lead, '-C', root, 'check-ignore', '-q', '.'),
          function(ignored)
            if ignored == 0 then
              return vim.schedule(grep)
            end
            finish()
          end, true) then
          finish()
        end
      end)
    end)
end
local function git()
  git_lead(root, function(lead)
    if not lead then
      tried[#tried + 1] = 'git'
      return grep()
    end
    if not search(lead) then
      grep()
    end
  end)
  return true
end
local start
function start(stat)
  if over then
    return
  end
  if not stat then
    -- a file not yet written, in a folder that exists
    local parent = vim.fs.dirname(root)
    return vim.uv.fs_stat(parent, function(_, held)
      vim.schedule(function()
        if held and held.type == 'directory' then
          root = parent
          return start(held)
        end
        finish(nil, 'missing')
      end)
    end)
  end
  if stat.type ~= 'directory' then
    root = vim.fs.dirname(root)
  end
  -- a program the host lacks fails to start, and the next one is tried
  if not run({ 'rg', '--no-config', '--null', '--line-number',
    '--no-heading', '--with-filename', '--color', 'never', '--fixed-strings',
    '-e', needle, '--', '.' }, done('rg')) and not git() then
    grep()
  end
end
searches[channel] = stop
timer:start(timeout, 0, function()
  finish()
end)
vim.uv.fs_stat(root, function(_, stat)
  vim.schedule(function()
    start(stat)
  end)
end)"
);

/// Reads lines of a file on the host nvim runs on, for the preview of a
/// far file no buffer holds, the way view's own preview reads a file on
/// this one: `count` lines from the 1-based line `first` on, fewer where
/// the file ends first, each cut at `cap` bytes on a character boundary,
/// and nothing kept of the lines before `first`. A path that names no
/// regular file answers with no lines at all, and a read superseded by a
/// later one on the same channel stops without answering.
///
/// Takes view's channel id, the generation, the path, `first`, `count` and
/// `cap`. Answers with `far_preview`, the generation and the lines, or nil
/// for a path it could not read.
pub const FAR_PREVIEW_CHUNK: &str = "\
local channel, generation, path, first, count, cap = ...
local previews = _G.view_far_preview or {}
_G.view_far_preview = previews
previews[channel] = generation
local function reply(lines)
  vim.schedule(function()
    pcall(vim.rpcnotify, channel, 'view_bridge', 'far_preview', generation,
      lines)
  end)
end
local function cut(line)
  if #line <= cap then
    return line
  end
  local e = cap
  local b = line:byte(e + 1)
  while e > 0 and b and b >= 0x80 and b < 0xc0 do
    e = e - 1
    b = line:byte(e + 1)
  end
  return line:sub(1, e)
end
local last = first + count - 1
local lines, n, held, pending, offset = {}, 1, '', false, 0
local function read(fd)
  local function close(answer)
    vim.uv.fs_close(fd)
    if answer then
      reply(answer)
    end
  end
  local step
  step = function(read_err, data)
    if previews[channel] ~= generation then
      return close(nil)
    end
    if read_err then
      return close(vim.NIL)
    end
    if not data or data == '' then
      if pending and n >= first and n <= last then
        lines[#lines + 1] = cut(held)
      end
      return close(lines)
    end
    offset = offset + #data
    local from = 1
    while true do
      local nl = data:find('\\n', from, true)
      local keep = n >= first
      if keep and #held <= cap then
        held = held .. data:sub(from, (nl or #data + 1) - 1):sub(1, cap + 4)
      end
      if not nl then
        pending = pending or from <= #data
        break
      end
      if keep then
        lines[#lines + 1] = cut(held)
      end
      held, pending, n, from = '', false, n + 1, nl + 1
      if n > last then
        return close(lines)
      end
    end
    vim.uv.fs_read(fd, 65536, offset, step)
  end
  vim.uv.fs_read(fd, 65536, 0, step)
end
vim.uv.fs_stat(path, function(_, stat)
  if not stat or stat.type ~= 'file' then
    return reply(vim.NIL)
  end
  vim.uv.fs_open(path, 'r', 0, function(err, fd)
    if err or not fd then
      return reply(vim.NIL)
    end
    read(fd)
  end)
end)";

impl EngineHandle {
    /// Asks the nvim at the other end of this connection to search the
    /// files beneath `root` on its own host for the literal `needle`,
    /// ending the search an earlier call started there, keeping at most
    /// [`GREP_MATCH_LIMIT`] matches and stopping by `FAR_GREP_TIMEOUT`.
    /// The matches cross back in batches as `Msg::FarGrepLines` tagged
    /// `generation`. An empty `needle` ends the running search and starts
    /// none. A notify: nothing waits on nvim.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn far_grep(&self, generation: u64, root: &str, needle: &str) -> Result<(), EngineError> {
        self.far_grep_with(generation, root, needle, GREP_MATCH_LIMIT, FAR_GREP_TIMEOUT)
    }

    /// [`far_grep`](Self::far_grep), keeping at most `cap` matches and
    /// stopping by `timeout`.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn far_grep_with(
        &self,
        generation: u64,
        root: &str,
        needle: &str,
        cap: usize,
        timeout: Duration,
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FAR_GREP_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(root),
                    Value::from(needle),
                    Value::from(millis(timeout)),
                    // past i64 the far editor reads the cap as negative
                    Value::from(i64::try_from(cap).unwrap_or(i64::MAX)),
                    Value::from(u64::try_from(FAR_GREP_LINE_BYTES).unwrap_or(u64::MAX)),
                    Value::from(u64::try_from(FAR_GREP_BATCH_LINES).unwrap_or(u64::MAX)),
                    Value::from(millis(FAR_GREP_BATCH_WAIT)),
                ]),
            ],
        )
    }

    /// Asks the nvim at the other end of this connection to read
    /// `line_count` lines of the file at `path` on its own host from the
    /// 1-based `first_line` on, each cut at [`PREVIEW_LINE_BYTES`]. The
    /// answer crosses back as `Msg::PickerPreviewFile` tagged
    /// `generation`. A notify: nothing waits on nvim.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn far_preview_window(
        &self,
        generation: u64,
        path: &str,
        first_line: u64,
        line_count: u64,
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FAR_PREVIEW_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(path),
                    Value::from(first_line),
                    Value::from(line_count),
                    Value::from(PREVIEW_LINE_BYTES),
                ]),
            ],
        )
    }
}

/// Whether a path relative to the listed root passes through a hidden
/// name, which view's own Files walk leaves out.
fn hidden(path: &str) -> bool {
    path.split('/').any(|part| part.starts_with('.'))
}

/// Decodes a `far_files` event, which carries the tree's listing, into the
/// picker's files: folders and hidden names left out, as view's own Files
/// walk leaves them out.
pub(crate) fn decode_far_files(generation: &Value, rest: &[Value]) -> Option<Msg> {
    let Msg::FarTreeListing {
        generation,
        root,
        paths,
        truncated,
        missing,
    } = decode_far_tree(generation, rest)?
    else {
        return None;
    };
    let items = paths
        .into_iter()
        .filter(|(path, is_dir)| !is_dir && !hidden(path))
        .map(|(path, _)| PickerItem::new(path))
        .collect();
    Some(Msg::FarPickerFiles {
        generation,
        root,
        items,
        truncated,
        missing,
    })
}

/// At most the first `cap` bytes as text, a character the cut splits left
/// out and any other byte that is not UTF-8 replaced.
fn capped_text(bytes: &[u8], cap: usize) -> String {
    let cut = bytes.get(..cap).unwrap_or(bytes);
    let cut = match std::str::from_utf8(cut) {
        Err(e) if e.error_len().is_none() => cut.get(..e.valid_up_to()).unwrap_or(cut),
        _ => cut,
    };
    String::from_utf8_lossy(cut).into_owned()
}

/// The bytes a wire string or binary carries.
fn bytes(value: &Value) -> Option<&[u8]> {
    match value {
        Value::String(s) => Some(s.as_bytes()),
        Value::Binary(b) => Some(b),
        _ => None,
    }
}

/// One line of `rg --null`, `git grep -z` or `grep --null` output: the
/// path, a NUL, the line number, a `:` or a NUL, then the text. A path
/// that is not UTF-8 names no file a pick could open, so its line is left
/// out.
fn grep_record(record: &[u8]) -> Option<PickerItem> {
    let nul = record.iter().position(|b| *b == 0)?;
    let path = std::str::from_utf8(record.get(..nul)?).ok()?;
    let path = path.strip_prefix("./").unwrap_or(path);
    let rest = record.get(nul + 1..)?;
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let line = std::str::from_utf8(rest.get(..digits)?)
        .ok()?
        .parse()
        .ok()?;
    if !matches!(rest.get(digits), Some(b':' | 0)) {
        return None;
    }
    let text = capped_text(rest.get(digits + 1..)?, FAR_GREP_LINE_BYTES);
    Some(PickerItem::grep_match(path, line, &grep_line(&text)))
}

/// Decodes a `far_grep` event's `(generation, root, lines, tried,
/// failed, done)`, keeping no more lines than the picker keeps matches.
/// `failed` is nil, the failed program's `{program, code, stderr}`, or
/// `missing`, and `done` whether the batch is the search's last.
pub(crate) fn decode_far_grep(generation: &Value, rest: &[Value]) -> Option<Msg> {
    let [root, lines, tried, failed, done, ..] = rest else {
        return None;
    };
    let done = done.as_bool()?;
    let items = match lines {
        Value::Array(lines) => lines
            .iter()
            .take(GREP_MATCH_LIMIT)
            .filter_map(|line| grep_record(bytes(line)?))
            .collect(),
        Value::Map(map) if map.is_empty() => Vec::new(),
        _ => return None,
    };
    let failure = match (tried, failed) {
        (Value::Array(tried), _) if !tried.is_empty() => Some(Box::new(FarGrepFailure::NoProgram(
            tried.iter().filter_map(text).collect(),
        ))),
        (_, Value::String(failed)) if failed.as_str() == Some("missing") => {
            Some(Box::new(FarGrepFailure::Missing))
        }
        (_, Value::Array(failed)) => {
            let [program, code, stderr, ..] = failed.as_slice() else {
                return None;
            };
            Some(Box::new(FarGrepFailure::Failed {
                program: text(program)?,
                code: code.as_i64()?,
                stderr: capped_text(bytes(stderr)?, FAR_GREP_STDERR_BYTES),
            }))
        }
        _ => None,
    };
    Some(Msg::FarGrepLines {
        generation: generation.as_u64()?,
        root: text(root)?,
        items,
        failure,
        done,
    })
}

/// Decodes a `far_preview` event's `(generation, lines)`, nil lines
/// standing for a path the far host could not read, keeping no more
/// lines than a preview window and no more of each than a preview line.
pub(crate) fn decode_far_preview(generation: &Value, rest: &[Value]) -> Option<Msg> {
    let window = usize::try_from(PREVIEW_WINDOW_LINES).unwrap_or(usize::MAX);
    let line_bytes = usize::try_from(PREVIEW_LINE_BYTES).unwrap_or(usize::MAX);
    let lines = match rest.first() {
        None | Some(Value::Nil) => None,
        Some(Value::Map(map)) if map.is_empty() => Some(Vec::new()),
        Some(Value::Array(lines)) => Some(
            lines
                .iter()
                .take(window)
                .filter_map(|line| Some(capped_text(bytes(line)?, line_bytes)))
                .collect(),
        ),
        Some(_) => return None,
    };
    Some(Msg::PickerPreviewFile {
        generation: generation.as_u64()?,
        lines,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// No program missing, as nvim sends an empty Lua table.
    fn none() -> Value {
        Value::Map(Vec::new())
    }

    fn items(msg: Option<Msg>) -> Vec<PickerItem> {
        match msg {
            Some(Msg::FarGrepLines { items, .. } | Msg::FarPickerFiles { items, .. }) => items,
            other => panic!("not a batch: {other:?}"),
        }
    }

    #[test]
    fn each_programs_output_decodes_to_a_match_at_its_line() {
        let lines = vec![
            Value::from("./src/a b.rs\u{0}12:let x = 1;"),
            Value::from("src/c:d.rs\u{0}3\u{0}c: d"),
            Value::from("no separator"),
        ];
        let rest = [
            Value::from("/r"),
            Value::Array(lines),
            none(),
            Value::Nil,
            Value::from(false),
        ];
        let got = items(decode_far_grep(&Value::from(4), &rest));
        assert_eq!(
            got,
            [
                PickerItem::grep_match("src/a b.rs", 12, "let x = 1;"),
                PickerItem::grep_match("src/c:d.rs", 3, "c: d"),
            ]
        );
    }

    #[test]
    fn a_long_matched_line_keeps_what_a_row_keeps() {
        let long = format!("f\u{0}1:{}", "y".repeat(2000));
        let rest = [
            Value::from("/r"),
            Value::Array(vec![Value::from(long)]),
            none(),
            Value::Nil,
            Value::from(false),
        ];
        let got = items(decode_far_grep(&Value::from(1), &rest));
        assert_eq!(got[0].path.as_deref(), Some("f"));
        let text = &got[0].label[got[0].match_start..];
        assert_eq!(
            text.chars().count(),
            view_core::native::picker::GREP_LINE_CHAR_LIMIT + 1
        );
    }

    #[test]
    fn the_far_listing_gives_the_picker_its_files_alone() {
        let pair = |p: &str, d: bool| Value::Array(vec![Value::from(p), Value::from(d)]);
        let rest = [
            Value::from("/r"),
            Value::Array(vec![
                pair("src", true),
                pair("src/main.rs", false),
                pair(".git/HEAD", false),
                pair(".github/ci.yml", false),
                pair("a/.env", false),
                pair("README", false),
            ]),
            Value::from("cut"),
        ];
        let msg = decode_far_files(&Value::from(2), &rest);
        let Some(Msg::FarPickerFiles { truncated, .. }) = &msg else {
            panic!("{msg:?}");
        };
        assert!(truncated);
        let labels: Vec<String> = items(msg).into_iter().map(|i| i.label).collect();
        assert_eq!(labels, ["src/main.rs", "README"]);
    }

    #[test]
    fn a_missing_root_reaches_the_picker_and_the_search_as_such() {
        let rest = [
            Value::from("/gone"),
            Value::Map(Vec::new()),
            Value::from("missing"),
        ];
        let Some(Msg::FarPickerFiles {
            missing, truncated, ..
        }) = decode_far_files(&Value::from(2), &rest)
        else {
            panic!("not a listing");
        };
        assert!(missing && !truncated);

        let rest = [
            Value::from("/gone"),
            Value::Array(Vec::new()),
            none(),
            Value::from("missing"),
            Value::from(true),
        ];
        let Some(Msg::FarGrepLines { failure, done, .. }) = decode_far_grep(&Value::from(1), &rest)
        else {
            panic!("not a batch");
        };
        assert_eq!(failure.as_deref(), Some(&FarGrepFailure::Missing));
        assert!(done);
    }

    #[test]
    fn a_search_batch_says_whether_it_is_the_last_and_one_that_does_not_is_refused() {
        let batch = |done: Option<bool>| {
            let mut rest = vec![
                Value::from("/r"),
                Value::Array(Vec::new()),
                none(),
                Value::Nil,
            ];
            rest.extend(done.map(Value::from));
            decode_far_grep(&Value::from(1), &rest)
        };
        for done in [false, true] {
            let Some(Msg::FarGrepLines { done: got, .. }) = batch(Some(done)) else {
                panic!("not a batch");
            };
            assert_eq!(got, done);
        }
        assert!(batch(None).is_none());
    }

    #[test]
    fn the_decoders_keep_no_more_than_a_row_or_a_window_holds() {
        let line = Value::from(format!("f\u{0}1:{}", "y".repeat(100)));
        let rest = [
            Value::from("/r"),
            Value::Array(vec![line; GREP_MATCH_LIMIT + 5]),
            none(),
            Value::Nil,
            Value::from(true),
        ];
        assert_eq!(
            items(decode_far_grep(&Value::from(1), &rest)).len(),
            GREP_MATCH_LIMIT
        );

        let cap = usize::try_from(PREVIEW_LINE_BYTES).unwrap();
        let huge = format!("{}\u{fc}", "a".repeat(cap - 1));
        let lines = vec![Value::from(huge); 3];
        let Some(Msg::PickerPreviewFile {
            lines: Some(lines), ..
        }) = decode_far_preview(&Value::from(1), &[Value::Array(lines)])
        else {
            panic!("no lines");
        };
        assert_eq!(lines.len(), 3);
        assert!(
            lines.iter().all(|l| l == &"a".repeat(cap - 1)),
            "{}",
            lines[0].len()
        );
    }

    /// The far editor reads keys while a search or a preview resolves its
    /// path, so neither waits on the disk in its loop.
    #[test]
    fn no_chunk_stats_a_path_in_the_editors_loop() {
        for chunk in [FAR_GREP_CHUNK, FAR_PREVIEW_CHUNK] {
            for (at, _) in chunk.match_indices("fs_stat(") {
                let call = &chunk[at..];
                let call = &call[..call.find('\n').unwrap_or(call.len())];
                assert!(call.contains("function"), "a blocking stat: {call}");
            }
        }
    }

    #[test]
    fn a_preview_the_far_host_could_not_read_has_no_lines() {
        assert!(matches!(
            decode_far_preview(&Value::from(3), &[Value::Nil]),
            Some(Msg::PickerPreviewFile {
                generation: 3,
                lines: None
            })
        ));
    }
}
