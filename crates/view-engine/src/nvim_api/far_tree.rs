//! A far host's file listing and git status, asked of the nvim running
//! there.
//!
//! Each chunk starts its program through `vim.system` and returns at once,
//! so the editor goes on reading keys while the program runs. The answer
//! comes back later as a `view_bridge` notification carrying the
//! generation it was asked under. Each request answers once, by
//! [`FAR_LISTING_TIMEOUT`] at the latest, and the listing answers at its
//! cap. Either way the program is ended together with every process it
//! started, so neither a huge tree, a wedged git nor a process git left
//! holding its output keeps a child running or the answer waiting.

use rmpv::Value;
use std::time::Duration;
use view_core::msg::Msg;
use view_core::native::porcelain::{from_prefix, parse_porcelain_v2_z};
use view_core::native::tree::FAR_LISTING_CAP;

use crate::handle::{EngineError, EngineHandle};

/// How long a far listing or status request runs before nvim answers it
/// with what it has and ends its program.
pub const FAR_LISTING_TIMEOUT: Duration = Duration::from_secs(10);

/// The Lua that ends, as the editor exits, every process group a far
/// request started and has not yet seen end. Each program is detached, to
/// lead a group of its own, and so outlives the editor unless ended. Puts
/// the pids it ends in `groups`, which a chunk fills as it starts a program
/// and empties as the program ends.
macro_rules! reaper {
    () => {
        "\
local groups = _G.view_far_groups
if not groups then
  groups = {}
  _G.view_far_groups = groups
  vim.api.nvim_create_autocmd('VimLeavePre', { once = true,
    callback = function()
      for pid in pairs(groups) do
        vim.uv.kill(-pid, 'sigkill')
      end
    end })
end
"
    };
}
pub(super) use reaper;

/// The Lua that makes `root` absolute on the host nvim runs on. An empty
/// root names the path `--remote` named, which the editor keeps as
/// `g:view_remote_root`, or where it named none the folder the editor
/// started in, which every spawn records as `g:view_login_dir` before any
/// config can `:cd` (see `process::SWAP_RECOVERY_CHUNK`). A relative root is
/// taken from that folder; an editor with no record falls back to its
/// working folder. `~` and a root starting `~/` name the home folder, a
/// root starting `~user` names that user's home, and no other part of the
/// root is expanded. The root is not checked for existence here.
macro_rules! resolve {
    () => {
        "\
local base = vim.g.view_login_dir
if type(base) ~= 'string' or base == '' then
  base = vim.fn.getcwd()
end
local named = vim.g.view_remote_root
if root == '' and type(named) == 'string' then
  root = named
end
if root == '' then
  root = base
elseif root:sub(1, 1) ~= '/' and root:sub(1, 1) ~= '~' then
  -- a start folder of `/` would otherwise join to `//rel`
  root = base:gsub('/+$', '') .. '/' .. root
end
root = vim.fs.normalize(vim.fn.fnamemodify(root, ':p'), { expand_env = false })
"
    };
}
pub(super) use resolve;

/// The Lua that guards every git run in a folder, the far twin of
/// `view_core::native::git_guard`. `git_lead(dir, go)` lists the folder's
/// config with its scopes, `git_guard::READ`, and hands `go` the options
/// `git_options` builds from it on the editor's loop, or `nil` when the
/// read failed, a signal ended it, or the config names a filter no option
/// can turn off, and then no git runs. `git_cmd(lead, ...)` is the command
/// line `git --no-optional-locks`, the options, then the arguments. The
/// config is read afresh for every request, so a filter the repository
/// adds later is turned off too. Opens after the chunk's own `proc` and
/// `groups`, so its read is the program the chunk's bound ends and the
/// editor's exit reaps.
macro_rules! git_lead {
    () => {
        "\
local function git_true(value)
  local word = vim.trim(value):lower()
  return word == 'true' or word == 'yes' or word == 'on'
    or (word:match('^[+-]?%d+$') ~= nil and tonumber(word) ~= 0)
end
local function git_options(listed)
  local lead = { '-c', 'safe.bareRepository=explicit' }
  local monitor, named, seen = nil, {}, {}
  local fields = vim.split(listed, '\\0', { plain = true })
  for at = 1, #fields - 1, 2 do
    local scope, entry = fields[at], fields[at + 1]
    local key, value = entry:match('^([^\\n]*)\\n(.*)$')
    key = key or entry
    if key == 'core.fsmonitor' then
      monitor = { scope = scope, value = value }
    elseif scope == 'local' or scope == 'worktree' then
      local name, part = key:match('^filter%.(.*)%.([^.]*)$')
      if part == 'clean' or part == 'smudge' or part == 'process' then
        -- a `-c` option splits at the first `=`, so no option names it
        if name:find('[=\\n]') then
          return nil
        end
        if not seen[name] then
          seen[name] = true
          named[#named + 1] = name
        end
      end
    end
  end
  local pinned = 'false'
  if monitor and (monitor.scope == 'global' or monitor.scope == 'system') then
    pinned = monitor.value or 'true'
  elseif monitor and (monitor.value == nil or git_true(monitor.value)) then
    pinned = 'true'
  end
  vim.list_extend(lead, { '-c', 'core.fsmonitor=' .. pinned })
  for _, name in ipairs(named) do
    local filter = 'filter.' .. name
    vim.list_extend(lead, { '-c', filter .. '.clean=', '-c',
      filter .. '.process=', '-c', filter .. '.required=false' })
  end
  return lead
end
local function git_lead(dir, go)
  local pid, query
  local ok, started = pcall(vim.system, { 'git', '--no-optional-locks', '-C',
    dir, '-c', 'safe.bareRepository=explicit', 'config', '-z', '--show-scope',
    '--list' },
    { cwd = dir, detach = true, text = false, stderr = false,
      env = { GIT_NO_LAZY_FETCH = '1' } },
    function(out)
      if pid then
        groups[pid] = nil
      end
      if proc == query then
        proc = nil
      end
      local lead = (out.signal or 0) == 0 and out.code == 0
        and git_options(out.stdout or '') or nil
      vim.schedule(function()
        go(lead)
      end)
    end)
  if ok then
    query = started
    proc, pid = started, started.pid
    groups[pid] = true
  else
    go(nil)
  end
end
local function git_cmd(lead, ...)
  local cmd = { 'git', '--no-optional-locks' }
  vim.list_extend(cmd, lead)
  return vim.list_extend(cmd, { ... })
end
"
    };
}
pub(super) use git_lead;

/// The Lua both chunks open with. It reads the arguments, resolves the
/// root, a file naming the folder holding it, as does a file not yet
/// written in a folder that exists, keeps the root's `stat`, nil for a root
/// that does not exist, and defines `answer`, which sends the
/// reply once and stops the bound's timer, `stop`, which ends the running
/// program's process group, `bound`, which answers through its argument
/// once the bound passes, and `run`, which starts a program in the root
/// and hands its NUL-ended records, or its whole output, to the caller.
macro_rules! prelude {
    () => {
        concat!(
            "local channel, generation, root, timeout, cap, event = ...\n",
            reaper!(),
            resolve!(),
            "\
local stat = vim.uv.fs_stat(root)
if stat and stat.type ~= 'directory' then
  root = vim.fs.dirname(root)
elseif not stat then
  -- a file not yet written, in a folder that exists
  local parent = vim.fs.dirname(root)
  local held = vim.uv.fs_stat(parent)
  if held and held.type == 'directory' then
    root, stat = parent, held
  end
end
local replied, proc, timer = false, nil, nil
local function answer(event, ...)
  if replied then
    return
  end
  replied = true
  if timer then
    timer:stop()
    timer:close()
  end
  local args = { ... }
  vim.schedule(function()
    pcall(vim.rpcnotify, channel, 'view_bridge', event, unpack(args))
  end)
end
local function stop()
  if proc and vim.uv.kill(-proc.pid, 'sigkill') ~= 0 then
    pcall(proc.kill, proc, 'sigkill')
  end
end
-- vim.system calls on_exit only once the output pipe closes, which a
-- process the program started can hold open long after it is gone, so
-- the bound answers on a timer of its own
local function bound(on_timeout)
  timer = vim.uv.new_timer()
  timer:start(timeout, 0, function()
    stop()
    on_timeout()
  end)
end
local function run(cmd, on_record, on_exit)
  if replied then
    return true
  end
  -- detached, the program leads a process group of its own for stop
  local opts = { cwd = root, detach = true, text = false, stderr = false,
    env = { GIT_NO_LAZY_FETCH = '1' } }
  if on_record then
    local tail = ''
    opts.stdout = function(_, data)
      if not data or replied then
        return
      end
      tail = tail .. data
      local from = 1
      while not replied do
        local nul = tail:find('\\0', from, true)
        if not nul then
          break
        end
        on_record(tail:sub(from, nul - 1))
        from = nul + 1
      end
      tail = tail:sub(from)
    end
  end
  local pid
  local ok, started = pcall(vim.system, cmd, opts, function(out)
    if pid then
      groups[pid] = nil
    end
    if not replied then
      on_exit(out)
    end
  end)
  if ok then
    proc, pid = started, started.pid
    groups[pid] = true
  end
  return ok
end\n",
            git_lead!(),
        )
    };
}

/// Lists a root on the host nvim runs on, the way view's own scan lists a
/// folder on this one. Inside a git work tree, git lists the tracked and
/// untracked files and leaves out what it ignores and tracked files gone
/// from disk; a submodule, a nested repository and a link to a folder are
/// listed as folders with nothing beneath them, and the root's own `.git`
/// with what sits directly in it. Elsewhere, or where git is missing or
/// refuses, `find` lists every path beneath the root, printing a folder
/// twice in a row so the reader can tell it from a file, a link to a
/// folder as a folder it does not enter, and nothing deeper than what sits
/// directly in a `.git` folder. The root resolves as `resolve!` makes it
/// absolute, and a file, written or not yet written, names the folder
/// holding it.
///
/// Takes view's channel id, the generation, the root, the bound in
/// milliseconds, the cap and the event to answer with: `far_tree` for the
/// tree, `far_files` for the picker. Answers with that event, the
/// generation, the root as the absolute path nvim resolved, `{path,
/// is_dir}` pairs relative to it, and the listing's state: `whole`, `cut`
/// where it stopped short at its cap or its bound, or `missing`, with no
/// pairs, where neither the root nor the folder holding it exists.
pub const FAR_TREE_CHUNK: &str = concat!(
    prelude!(),
    "\
local paths, truncated, last = {}, false, nil
local function reply(state)
  state = state or (truncated and 'cut' or 'whole')
  if event == 'far_files' then
    return answer('far_files', generation, root, paths, state)
  end
  answer('far_tree', generation, root, paths, state)
end
if not stat then
  return reply('missing')
end
bound(function()
  truncated = true
  reply()
end)
local function add(path, is_dir)
  if #paths >= cap then
    truncated = true
    stop()
    return reply()
  end
  paths[#paths + 1] = { path, is_dir }
  last = path
end
local function is_folder(path)
  local found = vim.uv.fs_stat(root .. '/' .. path)
  return found ~= nil and found.type == 'directory'
end
local function find()
  last = nil
  local started = run({ 'find', '.', '-mindepth', '1',
    '(', '-path', '*/.git/*/*', '-prune', ')', '-o',
    '(', '-type', 'd', '-o', '(', '-type', 'l', '-exec', 'test', '-d', '{}',
    ';', ')', ')', '-print0', '-print0', '-o', '-print0' },
    function(record)
      local path = record:gsub('^%./', '')
      if path == last then
        paths[#paths][2] = true
      else
        add(path, false)
      end
    end, function()
      reply()
    end)
  if not started then
    reply()
  end
end
local function git_dir()
  local dot = vim.uv.fs_stat(root .. '/.git')
  if not dot or replied then
    return
  end
  add('.git', dot.type == 'directory')
  local dir = dot.type == 'directory' and vim.uv.fs_scandir(root .. '/.git')
  while dir and not replied do
    local name, kind = vim.uv.fs_scandir_next(dir)
    if not name then
      break
    end
    local path = '.git/' .. name
    add(path, kind == 'directory' or (kind == 'link' and is_folder(path)))
  end
end
-- `-t` tags a tracked file gone from disk `R` right after its own entry,
-- and `-s` gives the mode that marks a submodule or a link
local function listed(lead)
  return run(git_cmd(lead, '-C', root, 'ls-files', '-z', '-t', '-s', '--cached',
    '--others', '--deleted', '--exclude-standard'),
  function(record)
    local path = record:match('^%? (.*)$')
    if path then
      -- an untracked nested repository ends in `/`, and git lists a link
      -- as a file whatever it points at
      if path:sub(-1) == '/' then
        return add(path:sub(1, -2), true)
      end
      return add(path, is_folder(path))
    end
    local tag, mode
    tag, mode, path = record:match('^(%S) (%d+) %x+ %d+\\t(.*)$')
    if not tag then
      return
    end
    if tag == 'R' then
      if path == last then
        paths[#paths] = nil
        last = nil
      end
      return
    end
    if path ~= last then
      add(path, mode == '160000' or (mode == '120000' and is_folder(path)))
    end
  end,
  function(out)
    -- git answers with nothing for a root inside a folder it ignores,
    -- where the files are still there to list
    if out.code ~= 0 or #paths == 0 then
      paths, last = {}, nil
      return vim.schedule(find)
    end
    git_dir()
    reply()
  end)
end
git_lead(root, function(lead)
  if not lead or not listed(lead) then
    find()
  end
end)"
);

/// Reads `git status --porcelain=v2 -z --untracked-files=all` for a root
/// on the host nvim runs on, scoped to that root and resolving it as
/// [`FAR_TREE_CHUNK`] does. A root that does not exist, or one outside a
/// work tree, or a host with no git, answers with an empty status; the
/// listing is what says a root is missing.
///
/// Takes view's channel id, the generation, the root and the bound in
/// milliseconds. Answers with `far_git`, the generation, the raw output,
/// whether the bound ended git, and the root's path from the top of its
/// work tree, which every path in the output starts with.
pub const FAR_GIT_CHUNK: &str = concat!(
    prelude!(),
    "\
local function reply(text, timed_out, prefix)
  answer('far_git', generation, text, timed_out, prefix)
end
if not stat then
  return reply('', false, '')
end
bound(function()
  reply('', true, '')
end)
local lead = {}
-- a submodule's own status would run under its own config, which the
-- guard read here never saw; its moved commit is still read from here
local function status(prefix)
  return run(git_cmd(lead, '-C', root, 'status', '--porcelain=v2', '-z',
    '--untracked-files=all', '--ignore-submodules=dirty', '--', '.'), nil,
    function(out)
      if out.code == 0 then
        reply(out.stdout or '', false, prefix)
      else
        reply('', false, '')
      end
    end)
end
-- porcelain names a path from the top of the work tree, and the tree's
-- rows name it from the root
git_lead(root, function(chosen)
  if not chosen then
    return reply('', false, '')
  end
  lead = chosen
  local started = run(git_cmd(lead, '-C', root, 'rev-parse', '--show-prefix'),
    nil, function(out)
      if out.code ~= 0 then
        return reply('', false, '')
      end
      local prefix = (out.stdout or ''):gsub('\\n$', '')
      vim.schedule(function()
        if not status(prefix) then
          reply('', false, '')
        end
      end)
    end)
  if not started then
    reply('', false, '')
  end
end)"
);

impl EngineHandle {
    /// Asks the nvim at the other end of this connection to list `root` on
    /// its own host, stopping at [`FAR_LISTING_CAP`] paths. The answer
    /// crosses back as `Msg::FarTreeListing` tagged `generation`. A notify:
    /// nothing waits on nvim, and nvim starts the listing and returns to
    /// the keys it is reading.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn list_far_tree(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.list_far_tree_with(generation, root, FAR_LISTING_CAP, FAR_LISTING_TIMEOUT)
    }

    /// [`list_far_tree`](Self::list_far_tree), stopping at `cap` paths and
    /// answering by `timeout`.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn list_far_tree_with(
        &self,
        generation: u64,
        root: &str,
        cap: usize,
        timeout: Duration,
    ) -> Result<(), EngineError> {
        self.list_far("far_tree", generation, root, cap, timeout)
    }

    /// Asks the nvim at the other end of this connection to list `root` on
    /// its own host for the picker, on the terms of
    /// [`list_far_tree`](Self::list_far_tree). The answer crosses back as
    /// `Msg::FarPickerFiles` tagged `generation`, holding the files alone.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn list_far_files(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.list_far(
            "far_files",
            generation,
            root,
            FAR_LISTING_CAP,
            FAR_LISTING_TIMEOUT,
        )
    }

    fn list_far(
        &self,
        event: &str,
        generation: u64,
        root: &str,
        cap: usize,
        timeout: Duration,
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FAR_TREE_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(root),
                    Value::from(millis(timeout)),
                    // past i64 the far editor reads the cap as negative
                    Value::from(i64::try_from(cap).unwrap_or(i64::MAX)),
                    Value::from(event),
                ]),
            ],
        )
    }

    /// Asks the nvim at the other end of this connection for the git status
    /// of `root` on its own host. The answer crosses back as
    /// `Msg::TreeGitResult` tagged `generation`, its paths relative to
    /// `root` as the listing's are, on the terms of
    /// [`list_far_tree`](Self::list_far_tree).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn far_git_status(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.far_git_status_with(generation, root, FAR_LISTING_TIMEOUT)
    }

    /// [`far_git_status`](Self::far_git_status), answering by `timeout`.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn far_git_status_with(
        &self,
        generation: u64,
        root: &str,
        timeout: Duration,
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(FAR_GIT_CHUNK),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(root),
                    Value::from(millis(timeout)),
                ]),
            ],
        )
    }
}

pub(crate) fn millis(timeout: Duration) -> u64 {
    u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)
}

/// A wire string as text, with any byte that is not UTF-8 replaced.
pub(crate) fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(String::from_utf8_lossy(s.as_bytes()).into_owned()),
        _ => None,
    }
}

/// Decodes a `far_tree` event's `(generation, root, pairs, state)`, the
/// state one of `whole`, `cut` or `missing`. nvim sends an empty Lua table
/// as either an array or a map, so an empty map reads as no paths. An
/// answer in the earlier shape, a boolean where the state stands, is
/// refused, since it cannot say whether its root exists.
///
/// A far name is whatever bytes that host allowed, and one that is not
/// UTF-8 has no text naming the same file, so it is left out and the
/// listing reads as stopped short; a root that is not UTF-8 lists nothing
/// on the same terms. Pairs past [`FAR_LISTING_CAP`] are left out the same
/// way.
pub(crate) fn decode_far_tree(generation: &Value, rest: &[Value]) -> Option<Msg> {
    let [root, pairs, state, ..] = rest else {
        return None;
    };
    let (mut truncated, missing) = match state.as_str()? {
        "whole" => (false, false),
        "cut" => (true, false),
        "missing" => (false, true),
        _ => return None,
    };
    let pairs: &[Value] = match pairs {
        Value::Array(pairs) => pairs,
        Value::Map(map) if map.is_empty() => &[],
        _ => return None,
    };
    let mut paths = Vec::with_capacity(pairs.len().min(FAR_LISTING_CAP));
    if root.as_str().is_none() {
        truncated = true;
    } else {
        for pair in pairs {
            let Some([path, is_dir, ..]) = pair.as_array().map(Vec::as_slice) else {
                continue;
            };
            let Some(is_dir) = is_dir.as_bool() else {
                continue;
            };
            match path.as_str() {
                _ if paths.len() == FAR_LISTING_CAP => {
                    truncated = true;
                    break;
                }
                Some(path) => paths.push((path.to_owned(), is_dir)),
                None => truncated = true,
            }
        }
    }
    Some(Msg::FarTreeListing {
        generation: generation.as_u64()?,
        root: text(root)?,
        paths,
        truncated,
        missing,
    })
}

/// Decodes a `far_git` event's `(generation, output, timed_out, prefix)`,
/// naming each path from the root by taking `prefix` off it.
pub(crate) fn decode_far_git(generation: &Value, rest: &[Value]) -> Option<Msg> {
    let [output, timed_out, prefix, ..] = rest else {
        return None;
    };
    if !prefix.is_str() {
        return None;
    }
    let status = match prefix.as_str() {
        Some(prefix) => from_prefix(parse_porcelain_v2_z(&text(output)?), prefix),
        // a root whose path is not UTF-8 names no row, so nothing decorates
        None => Vec::new(),
    };
    Some(Msg::TreeGitResult {
        generation: generation.as_u64()?,
        status,
        timed_out: timed_out.as_bool()?,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn pair(path: Value, is_dir: bool) -> Value {
        Value::Array(vec![path, Value::from(is_dir)])
    }

    fn listing(msg: Option<Msg>) -> (Vec<(String, bool)>, bool) {
        match msg {
            Some(Msg::FarTreeListing {
                paths, truncated, ..
            }) => (paths, truncated),
            other => panic!("not a listing: {other:?}"),
        }
    }

    #[test]
    fn a_name_that_is_not_utf8_is_dropped_and_the_listing_says_so() {
        // a msgpack str of the four bytes `bad` and 0xff
        let bad = rmpv::decode::read_value(&mut &[0xa4, b'b', b'a', b'd', 0xff][..]).unwrap();
        let rest = [
            Value::from("/r"),
            Value::Array(vec![pair(bad, false), pair(Value::from("good"), false)]),
            Value::from("whole"),
        ];
        let (paths, truncated) = listing(decode_far_tree(&Value::from(1), &rest));
        assert_eq!(paths, [("good".to_owned(), false)]);
        assert!(truncated);
    }

    #[test]
    fn a_listing_past_the_cap_is_cut_there_without_growing_past_it() {
        let pairs = (0..FAR_LISTING_CAP + 5)
            .map(|i| pair(Value::from(format!("f{i}")), false))
            .collect();
        let rest = [Value::from("/r"), Value::Array(pairs), Value::from("whole")];
        let (paths, truncated) = listing(decode_far_tree(&Value::from(1), &rest));
        assert_eq!(paths.len(), FAR_LISTING_CAP);
        assert!(paths.capacity() <= FAR_LISTING_CAP, "{}", paths.capacity());
        assert!(truncated);
    }

    #[test]
    fn each_state_decodes_and_a_missing_root_is_told_from_an_empty_one() {
        let decode = |state: &str| {
            let rest = [
                Value::from("/r"),
                Value::Map(Vec::new()),
                Value::from(state),
            ];
            match decode_far_tree(&Value::from(1), &rest) {
                Some(Msg::FarTreeListing {
                    truncated, missing, ..
                }) => (truncated, missing),
                other => panic!("{state}: {other:?}"),
            }
        };
        assert_eq!(decode("whole"), (false, false));
        assert_eq!(decode("cut"), (true, false));
        assert_eq!(decode("missing"), (false, true));
    }

    #[test]
    fn an_answer_in_the_earlier_shape_or_an_unknown_state_is_refused() {
        for state in [Value::from(false), Value::from(true), Value::from("gone")] {
            let rest = [Value::from("/r"), Value::Array(Vec::new()), state.clone()];
            assert!(
                decode_far_tree(&Value::from(1), &rest).is_none(),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_status_names_its_paths_from_the_root() {
        let output = "1 .M N... 100644 100644 100644 aaaa aaaa sub/t.txt\0? sub/u/g\0";
        let rest = [Value::from(output), Value::from(false), Value::from("sub/")];
        let Some(Msg::TreeGitResult { status, .. }) = decode_far_git(&Value::from(1), &rest) else {
            panic!("not a status");
        };
        let paths: Vec<_> = status.iter().map(|e| e.path.clone()).collect();
        assert_eq!(
            paths,
            [std::path::PathBuf::from("t.txt"), "u/g".into()],
            "{status:?}"
        );
    }

    /// The far guard reads the config with the arguments the local guard
    /// reads it with, every git a far chunk runs is built by `git_cmd`
    /// behind that read, and both the read and the chunk's own runs carry
    /// `GIT_NO_LAZY_FETCH`.
    #[test]
    fn every_far_git_runs_behind_the_guard_read() {
        let lead = git_lead!();
        for arg in view_core::native::git_guard::READ {
            assert!(lead.contains(&format!("'{arg}'")), "{arg}");
        }
        for chunk in [
            FAR_TREE_CHUNK,
            FAR_GIT_CHUNK,
            super::super::far_picker::FAR_GREP_CHUNK,
        ] {
            assert_eq!(chunk.matches("{ 'git'").count(), 2, "{chunk}");
            assert_eq!(
                chunk.matches("GIT_NO_LAZY_FETCH = '1'").count(),
                2,
                "{chunk}"
            );
        }
    }
}
