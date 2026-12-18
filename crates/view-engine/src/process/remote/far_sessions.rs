//! The sessions of a remote host, listed and stopped through one ssh
//! command each: the far host's own editor runs [`FAR_SESSIONS_LUA`], which
//! asks every session's server for `SESSION_INFO_LUA` over its socket and
//! writes what it found to stdout as msgpack.

use super::session::FAR_REPLY_MARK;
use super::{env_tokens, joined_line, RemoteSpec};
use crate::nvim_api::SESSION_INFO_LUA;
use crate::process::EngineConfig;
use crate::sessions::{Listed, SessionInfo, Status, StopError};
use rmpv::Value;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The far side of a list or a stop, run as `NVIM --clean --headless --cmd
/// "lua <prelude><chunk>"` where the prelude sets `op` (`"list"` or
/// `"stop"`), `only` (the session a stop names), `force`, `within` (the
/// probe bound in milliseconds), `grace` (a forced stop's wait for the
/// server to exit, in milliseconds), `stale` (the age in seconds of a
/// `<name>.start` guard nothing holds) and `kernel` (the far kernel's name,
/// `nil` to read it there).
///
/// The sessions directory is found as the far launch finds it. A socket
/// nothing listens on is removed with its pid file, unless a launch holds
/// its `<name>.start` guard. A list writes `{home, sessions}`, each session
/// `{name, sock, pid, info}`, `info` the server's own report or absent for
/// a server that gave none within the bound. A stop mirrors a local one and
/// writes `{status, names, message}`; a forced stop kills a server only once
/// the far side has confirmed that pid serves the socket, through
/// `/proc/net/unix` and `/proc/<pid>/fd` on Linux and `lsof` on macOS, and
/// answers `unconfirmed` anywhere else.
pub(crate) const FAR_SESSIONS_LUA: &str = r"
local uv = vim.uv
-- this editor serves nothing, and a socket of its own left by a client
-- killed at its bound would stay in the far runtime directory
vim.fn.serverstop(vim.v.servername)
local function env(key)
  local value = os.getenv(key)
  if value ~= nil and value ~= '' then return value end
end
local root = env('XDG_STATE_HOME') or ((env('HOME') or '') .. '/.local/state')
local dir = root .. '/view/sessions'
local function emit(value)
  io.stdout:write(MARK .. '\n' .. vim.mpack.encode(value))
  io.stdout:flush()
  vim.cmd('qa!')
end
local function recorded(name)
  local file = io.open(dir .. '/' .. name .. '.pid')
  if not file then return nil end
  local pid = tonumber((file:read('*l') or ''):match('^%s*(%d+)'))
  file:close()
  return pid
end
local function alive(pid)
  return uv.kill(pid, 0) == 0
end
local function sweep(name)
  local start = uv.fs_stat(dir .. '/' .. name .. '.start')
  if start and os.time() - start.mtime.sec < stale then return end
  os.remove(dir .. '/' .. name .. '.sock')
  os.remove(dir .. '/' .. name .. '.pid')
end
-- one request over a socket, its state `gone` when nothing listens there,
-- `silent` while no reply has come, `answers` once one has
local function request(sock, method, params)
  local pipe = uv.new_pipe(false)
  local probe = { state = 'silent', bytes = '' }
  probe.pipe = pipe
  pipe:connect(sock, function(err)
    if err then
      if err:match('ECONNREFUSED') or err:match('ENOENT') then probe.state = 'gone' end
      probe.done = true
      return
    end
    if not method then probe.done = true return end
    pipe:write(vim.mpack.encode({ 0, 1, method, params }))
    pipe:read_start(function(rerr, data)
      if rerr or not data then probe.done = true return end
      probe.bytes = probe.bytes .. data
      local ok, reply = pcall(vim.mpack.decode, probe.bytes)
      if ok and type(reply) == 'table' then
        probe.state, probe.err, probe.result, probe.done = 'answers', reply[3], reply[4], true
      end
    end)
  end)
  return probe
end
local function settle(probes, bound)
  vim.wait(bound, function()
    for _, probe in ipairs(probes) do
      if not probe.done then return false end
    end
    return true
  end, 10)
  for _, probe in ipairs(probes) do
    if not probe.pipe:is_closing() then probe.pipe:close() end
  end
end
local function info_of(probe)
  if probe.state == 'answers' and probe.err == vim.NIL and type(probe.result) == 'table' then
    return probe.result
  end
end
local function probe_all(names)
  local probes = {}
  for _, name in ipairs(names) do
    probes[#probes + 1] = request(dir .. '/' .. name .. '.sock', 'nvim_exec_lua', { INFO, {} })
  end
  settle(probes, within)
  return probes
end
local function taken(sock)
  local probe = request(sock)
  settle({ probe }, within)
  return probe.state ~= 'gone' and uv.fs_stat(sock) ~= nil
end
local function serves(pid, sock)
  local system = kernel or uv.os_uname().sysname
  if system == 'Linux' then
    local listing = io.open('/proc/net/unix')
    if not listing then return nil end
    local inodes = {}
    for line in listing:lines() do
      local inode, path = line:match('^%S+%s+%S+%s+%S+%s+%S+%s+%S+%s+%S+%s+(%d+)%s+(.+)$')
      if path == sock then inodes['socket:[' .. inode .. ']'] = true end
    end
    listing:close()
    local fds = uv.fs_scandir('/proc/' .. pid .. '/fd')
    while fds do
      local fd = uv.fs_scandir_next(fds)
      if not fd then break end
      if inodes[uv.fs_readlink('/proc/' .. pid .. '/fd/' .. fd) or ''] then return true end
    end
    return false
  elseif system == 'Darwin' then
    if vim.fn.executable('lsof') == 0 then return nil end
    local out = vim.fn.system({ 'lsof', '-a', '-p', tostring(pid), '-U', '-Fn' })
    for line in out:gmatch('[^\n]+') do
      if line == 'n' .. sock then return true end
    end
    return false
  end
  return nil
end
local function wait_gone(pid, sock, bound)
  return vim.wait(bound, function() return not alive(pid) or not uv.fs_stat(sock) end, 20)
end
if op == 'list' then
  local names = {}
  local scan = uv.fs_scandir(dir)
  while scan do
    local file = uv.fs_scandir_next(scan)
    if not file then break end
    local name = file:match('^([%w._-]+)%.sock$')
    if name then names[#names + 1] = name end
  end
  table.sort(names)
  local sessions = {}
  for at, probe in ipairs(probe_all(names)) do
    local name = names[at]
    if probe.state == 'gone' then
      sweep(name)
    else
      sessions[#sessions + 1] = {
        name = name, sock = dir .. '/' .. name .. '.sock', pid = recorded(name), info = info_of(probe),
      }
    end
  end
  emit({ home = env('HOME') or '', sessions = sessions })
  return
end
local sock = dir .. '/' .. only .. '.sock'
local function stopped()
  if taken(sock) then return emit({ status = 'still_running' }) end
  emit({ status = 'ok' })
end
local probe = probe_all({ only })[1]
if probe.state == 'gone' then
  sweep(only)
  return emit({ status = 'not_running' })
end
local info = info_of(probe)
if info and not force then
  if #info.unsaved > 0 then return emit({ status = 'unsaved', names = info.unsaved }) end
  local asked = request(sock, 'nvim_command', { 'qa' })
  settle({ asked }, within)
  if asked.state == 'answers' and asked.err ~= vim.NIL then
    return emit({ status = 'refused', message = tostring(asked.err[2] or asked.err) })
  end
  wait_gone(info.pid, sock, within)
  return stopped()
end
local server = info and info.pid or recorded(only)
if not info and not (force and server) then return emit({ status = 'not_answering' }) end
local sent = request(sock, 'nvim_command', { 'qa!' })
settle({ sent }, 50)
if not wait_gone(server, sock, grace) and alive(server) then
  local confirmed = serves(server, sock)
  if confirmed == nil then return emit({ status = 'unconfirmed' }) end
  if confirmed then
    uv.kill(server, 'sigkill')
    vim.wait(grace, function() return not alive(server) end, 20)
  end
end
if not alive(server) and not taken(sock) then sweep(only) end
stopped()
";

/// What a far stop asks for: the session and whether it is forced.
#[derive(Debug, Clone, Copy)]
pub(in crate::process) enum Op<'a> {
    List,
    Stop { name: &'a str, force: bool },
}

/// The `:lua` command a far list or stop runs: the prelude, then
/// [`FAR_SESSIONS_LUA`], with `kernel` left `nil` for the far side to read.
fn far_sessions_cmd(op: Op<'_>, within: Duration) -> Result<String, String> {
    let (op, only, force) = match op {
        Op::List => ("list", "", false),
        Op::Stop { name, force } => ("stop", name, force),
    };
    // the name is embedded in a Lua string, so it has to be one a session
    // can carry, which holds no quote
    if (op == "stop" && only.is_empty()) || !only.chars().all(crate::sessions::name_char) {
        return Err(format!("{only:?} is no session name"));
    }
    let stale = super::session::FAR_START_STALE_MINUTES * 60;
    // a failure writes one line to stderr, and the `-c cquit 1` after the
    // chunk exits non-zero
    Ok(format!(
        "lua local ok, err = xpcall(function() \
         local op, only, force, within, grace, stale, kernel, MARK, INFO = \
         '{op}', '{only}', {force}, {}, {}, {stale}, nil, \
         '{FAR_REPLY_MARK}', \
         [==[{SESSION_INFO_LUA}]==]\n{FAR_SESSIONS_LUA}\nend, tostring)\n\
         if not ok then \
         local line = tostring(err):gsub('\\n', ' ') \
         io.stderr:write('view: ' .. line .. '\\n') end",
        within.as_millis(),
        crate::process::JOB_KILL_GRACE.as_millis(),
    ))
}

/// The command line a far list or stop hands `ssh`, under `cfg`'s
/// environment plan as the far launch runs, so both find the sessions
/// directory from the same variables.
pub(in crate::process) fn far_sessions_line(
    cfg: &EngineConfig,
    remote: &RemoteSpec,
    op: Op<'_>,
    within: Duration,
) -> Result<std::ffi::OsString, String> {
    let host = &remote.target;
    let cmd = far_sessions_cmd(op, within).map_err(|err| format!("{host}: {err}"))?;
    let mut tokens = env_tokens(cfg).map_err(|err| format!("{host}: {err}"))?;
    for token in [
        remote.remote_nvim_bin.as_str(),
        "--clean",
        "--headless",
        "--cmd",
        &cmd,
        // a far editor left idling after its chunk failed stays on the far
        // host for good
        "-c",
        "cquit 1",
    ] {
        tokens.push(token.as_bytes().to_vec());
    }
    joined_line(&tokens).map_err(|err| format!("{host}: {err}"))
}

/// Runs `line` on the far host through one ssh command bounded by
/// `within`, and returns what its standard output holds after the last
/// [`FAR_REPLY_MARK`] line, or the one line
/// naming the host and what went wrong: no client to run, a far host with
/// no editor, the last line the far side wrote to stderr, or no answer in
/// time, after which the client is killed.
pub(crate) fn run_far(
    remote: &RemoteSpec,
    line: std::ffi::OsString,
    within: Duration,
) -> Result<Vec<u8>, String> {
    let host = &remote.target;
    let mut command = Command::new(&remote.ssh_bin);
    command
        .args(remote.connection_args())
        .arg(line)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = view_proc::spawn_tied_to_this_process(command)
        .map_err(|err| format!("{}: {err}", remote.ssh_bin.display()))?;
    let out = read_off(child.stdout.take());
    let err = read_off(child.stderr.take());
    let deadline = Instant::now() + within;
    let status = loop {
        match view_proc::try_wait(&mut child) {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(FAR_STEP),
            outcome => {
                let _ = child.kill();
                let _ = view_proc::wait(&mut child);
                return Err(match outcome {
                    Err(err) => format!("{host}: {err}"),
                    Ok(_) => format!("{host}: no answer within {within:?}"),
                });
            }
        }
    };
    // a far process left holding the pipes open ends the read at the
    // bound, never past it
    let rest = || {
        deadline
            .saturating_duration_since(Instant::now())
            .max(FAR_STEP)
    };
    let out = out.recv_timeout(rest()).unwrap_or_default();
    let err = err.recv_timeout(rest()).unwrap_or_default();
    let err = String::from_utf8_lossy(&err);
    if status.code() == Some(127) {
        return Err(format!("{host} has no {} to run", remote.remote_nvim_bin));
    }
    if !status.success() {
        let why = last_line(&err).unwrap_or_else(|| format!("exited with {status}"));
        return Err(format!("{host}: {}", why.trim_start_matches("view: ")));
    }
    after_mark(&out)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| format!("{host}: the far side wrote no reply"))
}

/// What follows the last [`FAR_REPLY_MARK`] line of `out`.
fn after_mark(out: &[u8]) -> Option<&[u8]> {
    let mark = format!("{FAR_REPLY_MARK}\n");
    let at = out
        .windows(mark.len())
        .rposition(|window| window == mark.as_bytes())?;
    out.get(at + mark.len()..)
}

/// Everything `pipe` yields until its end, read on a thread of its own so
/// neither pipe fills while the client runs.
pub(super) fn read_off<R: Read + Send + 'static>(
    pipe: Option<R>,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut pipe) = pipe {
        // a refused thread leaves the receiver empty, read as nothing said
        let _ = view_proc::spawn_thread("view-far-pipe", move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send(bytes);
        });
    }
    rx
}

/// The last line of `text` holding anything but blanks, with every
/// character `view_core::printable::withheld` names dropped, since it is
/// quoted to the local terminal.
pub(super) fn last_line(text: &str) -> Option<String> {
    let line = text.lines().rev().find(|line| !line.trim().is_empty())?;
    Some(view_core::printable::clean(line))
}

/// How often [`run_far`] looks whether the client has exited.
const FAR_STEP: Duration = Duration::from_millis(10);

/// The bound on one far list or stop: the handshake timeout for the
/// connection, beside the far side's own waits.
fn bound(cfg: &EngineConfig, within: Duration) -> Duration {
    cfg.handshake_timeout + within * 3 + crate::process::JOB_KILL_GRACE * 2
}

/// The map `value` is, read by key.
fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .as_map()?
        .iter()
        .find(|(k, _)| k.as_str() == Some(key))
        .map(|(_, v)| v)
}

/// What [`decode_list`] says of a far list it cannot use.
const UNREADABLE: &str = "the far list was unreadable";

/// The sessions of a remote host, the far user's home, and how many rows
/// were left out, read off what [`FAR_SESSIONS_LUA`] wrote. A row naming a
/// session outside the name characters is left out, since a name is
/// printed and typed back.
fn decode_list(out: &[u8]) -> Result<(String, Vec<Listed>, usize), &'static str> {
    let (home, mut listed) = decode_list_shape(out).ok_or(UNREADABLE)?;
    let rows = listed.len();
    listed.retain(|one| crate::sessions::valid_name(one.name()));
    let skipped = rows - listed.len();
    Ok((home, listed, skipped))
}

/// [`decode_list`] before its names are checked.
fn decode_list_shape(out: &[u8]) -> Option<(String, Vec<Listed>)> {
    let value = rmpv::decode::read_value(&mut &out[..]).ok()?;
    let home = field(&value, "home")?.as_str()?.to_owned();
    let mut listed = Vec::new();
    // an empty Lua table crosses as an empty array or an empty map alike
    for one in field(&value, "sessions")?
        .as_array()
        .map_or(&[][..], Vec::as_slice)
    {
        let pid = field(one, "pid")
            .and_then(Value::as_u64)
            .and_then(|pid| u32::try_from(pid).ok());
        let status = field(one, "info")
            .and_then(SessionInfo::from_reply)
            .map_or(Status::Silent { pid }, Status::Answers);
        listed.push(Listed::far(
            field(one, "name")?.as_str()?.to_owned(),
            PathBuf::from(field(one, "sock")?.as_str()?),
            status,
        ));
    }
    Some((home, listed))
}

/// The sessions running on the host `cfg`'s remote spec names, each probed
/// within `within` by the far host's own editor through one ssh command,
/// the far user's home directory, and how many sessions were left out for
/// a name outside the name characters.
///
/// # Errors
///
/// One line naming the host and what went wrong.
pub fn list_remote(
    cfg: &EngineConfig,
    within: Duration,
) -> Result<(String, Vec<Listed>, usize), String> {
    let Some(remote) = cfg.remote() else {
        return Err("a remote list needs a host".to_owned());
    };
    let line = far_sessions_line(cfg, remote, Op::List, within)?;
    let out = run_far(remote, line, bound(cfg, within))?;
    decode_list(&out).map_err(|why| format!("{}: {why}", remote.target))
}

/// Stops the session `name` on the host `cfg`'s remote spec names, as
/// `SessionSlot::stop` stops a local one, through one ssh command.
///
/// # Errors
///
/// The outer `Err` is one line naming the host and what went wrong with the
/// connection; the inner one is why the session was not stopped, where
/// [`StopError::Unconfirmed`] is a forced stop of a server the far host
/// cannot confirm serves the socket.
pub fn stop_remote(
    cfg: &EngineConfig,
    name: &str,
    force: bool,
    within: Duration,
) -> Result<Result<(), StopError>, String> {
    let Some(remote) = cfg.remote() else {
        return Err("a remote stop needs a host".to_owned());
    };
    let line = far_sessions_line(cfg, remote, Op::Stop { name, force }, within)?;
    let out = run_far(remote, line, bound(cfg, within))?;
    decode_stop(&out).ok_or_else(|| format!("{}: the far stop was unreadable", remote.target))
}

/// What a far stop [`FAR_SESSIONS_LUA`] wrote found.
fn decode_stop(out: &[u8]) -> Option<Result<(), StopError>> {
    let value = rmpv::decode::read_value(&mut &out[..]).ok()?;
    let text = |key| field(&value, key).and_then(Value::as_str);
    Some(match text("status")? {
        "ok" => Ok(()),
        "not_running" => Err(StopError::NotRunning),
        "not_answering" => Err(StopError::NotAnswering),
        "still_running" => Err(StopError::StillRunning),
        "unconfirmed" => Err(StopError::Unconfirmed),
        "refused" => Err(StopError::Refused(text("message").unwrap_or("").to_owned())),
        "unsaved" => Err(StopError::Unsaved(
            field(&value, "names")
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(|name| name.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        )),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// A far host's state home with its sessions directory made.
    fn far_root(label: &str) -> (view_test_support::ScratchDir, PathBuf) {
        let scratch = view_test_support::ScratchDir::for_sockets(label).unwrap();
        let sessions = scratch.path().join("view").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        for dir in [scratch.path(), &scratch.path().join("view"), &sessions] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        (scratch, sessions)
    }

    /// Kills the servers a test started, on every path out of it.
    struct Servers(Vec<std::process::Child>);

    impl Drop for Servers {
        fn drop(&mut self) {
            for child in &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    impl Servers {
        /// Whether the server `pid` has not exited, reaping it when it has:
        /// a test's server is its child, a zombie until waited for.
        fn running(&mut self, pid: u32) -> bool {
            self.0
                .iter_mut()
                .find(|child| child.id() == pid)
                .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
        }

        /// Whether the server `pid` exits within five seconds.
        fn exits(&mut self, pid: u32) -> bool {
            let Some(child) = self.0.iter_mut().find(|child| child.id() == pid) else {
                return false;
            };
            let deadline =
                Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }

        /// Starts a session's server `name` under `sessions`, its pid file
        /// written, and waits for its socket.
        fn start(&mut self, sessions: &Path, name: &str) -> u32 {
            let nvim = EngineConfig::default().nvim_bin;
            let sock = sessions.join(format!("{name}.sock"));
            let child = std::process::Command::new(nvim)
                .args(["--clean", "--headless", "--listen"])
                .arg(&sock)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            self.0.push(child);
            std::fs::write(sessions.join(format!("{name}.pid")), format!("{pid}\n")).unwrap();
            let deadline =
                Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
            while crate::sessions::probe_at(&sock, Duration::from_secs(1)).is_none() {
                assert!(Instant::now() < deadline, "{name} never listened");
                std::thread::sleep(Duration::from_millis(20));
            }
            pid
        }
    }

    /// Runs the far side of `op` as the far host's editor would, under the
    /// state home `root`, and returns what it wrote after its mark.
    fn far(root: &Path, op: Op<'_>) -> Vec<u8> {
        far_on(root, op, "")
    }

    /// [`far`] on a far host whose kernel is `system`, or this one's when
    /// empty.
    fn far_on(root: &Path, op: Op<'_>, system: &str) -> Vec<u8> {
        let home = Path::new("/view/far-home");
        let env = [("XDG_STATE_HOME", Some(root)), ("HOME", Some(home))];
        far_with(root, op, system, &env)
    }

    /// [`far_on`] with `env` set on the far editor, a `None` value unset,
    /// its runtime root and log under `root`.
    fn far_with(root: &Path, op: Op<'_>, system: &str, env: &[(&str, Option<&Path>)]) -> Vec<u8> {
        let nvim = EngineConfig::default().nvim_bin;
        let cmd = far_sessions_cmd(op, Duration::from_millis(500)).unwrap();
        let stale = super::super::session::FAR_START_STALE_MINUTES * 60;
        let cmd = match system {
            "" => cmd,
            system => cmd.replacen(
                &format!(", {stale}, nil, "),
                &format!(", {stale}, '{system}', "),
                1,
            ),
        };
        let mut far = std::process::Command::new(nvim);
        far.args(["--clean", "--headless", "--listen"])
            .arg(root.join("probe.sock"))
            .args(["--cmd", &cmd])
            .env("XDG_RUNTIME_DIR", root)
            // with no home to keep its log under, nvim writes it to the cwd
            .env("NVIM_LOG_FILE", root.join("nvim.log"))
            .stdin(std::process::Stdio::null());
        set_env(&mut far, env);
        let out = far.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!root.join("probe.sock").exists(), "the probe left a socket");
        after_mark(&out.stdout).unwrap().to_vec()
    }

    fn set_env(command: &mut std::process::Command, env: &[(&str, Option<&Path>)]) {
        for (name, value) in env {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
    }

    /// The far launch script, the far list's Lua and this host's
    /// `sessions_dir` find the sessions directory by one rule, with
    /// `XDG_STATE_HOME` set and without it.
    #[test]
    fn the_far_launch_the_far_list_and_this_host_keep_sessions_in_one_place() {
        let scratch = view_test_support::ScratchDir::for_sockets("far-one-place").unwrap();
        let home = scratch.path().join("home");
        let state = scratch.path().join("state");
        std::fs::create_dir(&home).unwrap();
        let nvim = EngineConfig::default().nvim_bin;
        for set in [true, false] {
            let state = set.then_some(state.as_path());
            let env = [("XDG_STATE_HOME", state), ("HOME", Some(home.as_path()))];
            let root = crate::sessions::state_root_from(
                state.map(|state| state.as_os_str().to_owned()),
                Some(home.as_os_str().to_owned()),
            )
            .unwrap();
            let want = root.join("view").join("sessions").join("work.sock");
            let mut launch = std::process::Command::new("sh");
            launch
                .args([
                    "-c",
                    super::super::session::FAR_LAUNCH_SCRIPT,
                    "sh",
                    "work",
                    "",
                ])
                .arg(&nvim)
                .arg("--clean")
                .env("XDG_RUNTIME_DIR", scratch.path())
                .env("NVIM_LOG_FILE", scratch.path().join("nvim.log"))
                .stdin(std::process::Stdio::null());
            set_env(&mut launch, &env);
            let out = launch.output().unwrap();
            let reply =
                String::from_utf8_lossy(after_mark(&out.stdout).unwrap_or_default()).into_owned();
            let started: Vec<&str> = reply.lines().collect();
            let _server = match started.as_slice() {
                [_, pid, sock] => Some(view_test_support::reap::Stray::new(
                    pid.parse().unwrap(),
                    *sock,
                )),
                _ => None,
            };
            let listed = decode_list(&far_with(scratch.path(), Op::List, "", &env));
            if let [_, pid, sock] = started.as_slice() {
                let _ = crate::process::attach::write_once(
                    Path::new(sock),
                    "nvim_command",
                    vec![Value::from("qa!")],
                    view_test_support::host_deadline(Duration::from_secs(2)),
                );
                let pid: u32 = pid.parse().unwrap();
                let deadline =
                    Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
                while view_proc::pid_running(pid) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            assert_eq!(
                started.get(2).map(PathBuf::from),
                Some(want.clone()),
                "{out:?}"
            );
            let (_, listed, _) = listed.unwrap();
            assert_eq!(
                listed.iter().map(Listed::socket).collect::<Vec<_>>(),
                [want.as_path()]
            );
        }
    }

    fn signal(pid: u32, name: &str) {
        let status = std::process::Command::new("kill")
            .args([&format!("-{name}"), &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn the_far_list_reports_each_server_and_removes_a_dead_socket() {
        let (scratch, sessions) = far_root("far-list");
        let mut servers = Servers(Vec::new());
        let pid = servers.start(&sessions, "work");
        drop(std::os::unix::net::UnixListener::bind(sessions.join("dead.sock")).unwrap());
        std::fs::write(sessions.join("dead.pid"), "1\n").unwrap();
        let (home, listed, _) = decode_list(&far(scratch.path(), Op::List)).unwrap();
        assert_eq!(home, "/view/far-home");
        let [work] = listed.as_slice() else {
            panic!("one session expected: {listed:?}");
        };
        assert_eq!(work.name(), "work");
        assert_eq!(work.socket(), sessions.join("work.sock"));
        let Status::Answers(info) = work.status() else {
            panic!("work did not answer: {work:?}");
        };
        assert_eq!(info.pid(), pid);
        assert!(
            !sessions.join("dead.sock").exists(),
            "the dead socket was kept"
        );
        assert!(
            !sessions.join("dead.pid").exists(),
            "the dead pid file was kept"
        );
    }

    #[test]
    fn the_far_list_shows_a_silent_server_by_its_pid_file() {
        let (scratch, sessions) = far_root("far-silent");
        let mut servers = Servers(Vec::new());
        let pid = servers.start(&sessions, "wedged");
        signal(pid, "STOP");
        let listed = decode_list(&far(scratch.path(), Op::List)).map(|(_, listed, _)| listed);
        signal(pid, "CONT");
        let listed = listed.unwrap();
        assert_eq!(
            listed.first().map(Listed::status),
            Some(&Status::Silent { pid: Some(pid) })
        );
    }

    #[test]
    fn a_far_stop_refuses_unsaved_text_and_then_stops_the_server() {
        let (scratch, sessions) = far_root("far-stop");
        let mut servers = Servers(Vec::new());
        let pid = servers.start(&sessions, "work");
        let sock = sessions.join("work.sock");
        crate::process::attach::request_once(
            &sock,
            "nvim_command",
            vec![Value::from("call setline(1, 'x') | file notes.md")],
            view_test_support::host_deadline(Duration::from_secs(2)),
        )
        .unwrap();
        let stop = |force| {
            decode_stop(&far(
                scratch.path(),
                Op::Stop {
                    name: "work",
                    force,
                },
            ))
        };
        match stop(false) {
            Some(Err(StopError::Unsaved(names))) => assert_eq!(names, ["notes.md"]),
            other => panic!("unsaved text was not refused: {other:?}"),
        }
        assert!(servers.running(pid));
        crate::process::attach::request_once(
            &sock,
            "nvim_command",
            vec![Value::from("set nomodified")],
            view_test_support::host_deadline(Duration::from_secs(2)),
        )
        .unwrap();
        assert!(matches!(stop(false), Some(Ok(()))), "the stop failed");
        assert!(servers.exits(pid), "the server outlived its stop");
        assert!(!sock.exists(), "the socket was kept");
        assert!(matches!(stop(false), Some(Err(StopError::NotRunning))));
    }

    #[test]
    fn a_far_stop_kills_a_silent_server_only_when_forced() {
        let (scratch, sessions) = far_root("far-kill");
        let mut servers = Servers(Vec::new());
        let pid = servers.start(&sessions, "wedged");
        signal(pid, "STOP");
        let stop = |force| {
            decode_stop(&far(
                scratch.path(),
                Op::Stop {
                    name: "wedged",
                    force,
                },
            ))
        };
        let unforced = stop(false);
        assert!(servers.running(pid), "an unforced stop signalled");
        assert!(
            matches!(unforced, Some(Err(StopError::NotAnswering))),
            "{unforced:?}"
        );
        assert!(matches!(stop(true), Some(Ok(()))), "the forced stop failed");
        assert!(servers.exits(pid), "the silent server still runs");
    }

    #[test]
    fn a_forced_far_stop_spares_a_pid_that_does_not_serve_the_socket() {
        let (scratch, sessions) = far_root("far-spare");
        let mut servers = Servers(Vec::new());
        let wedged = servers.start(&sessions, "wedged");
        let other = servers.start(&sessions, "other");
        signal(wedged, "STOP");
        std::fs::write(sessions.join("wedged.pid"), format!("{other}\n")).unwrap();
        let got = decode_stop(&far(
            scratch.path(),
            Op::Stop {
                name: "wedged",
                force: true,
            },
        ));
        signal(wedged, "CONT");
        assert!(
            servers.running(other),
            "a pid serving another socket was killed"
        );
        assert!(matches!(got, Some(Err(StopError::StillRunning))), "{got:?}");
    }

    #[test]
    fn a_forced_far_stop_refuses_where_the_far_host_cannot_confirm_the_pid() {
        let (scratch, sessions) = far_root("far-unconfirmed");
        let mut servers = Servers(Vec::new());
        let pid = servers.start(&sessions, "wedged");
        signal(pid, "STOP");
        let stop = Op::Stop {
            name: "wedged",
            force: true,
        };
        let got = decode_stop(&far_on(scratch.path(), stop, "FreeBSD"));
        let spared = servers.running(pid);
        signal(pid, "CONT");
        assert!(spared, "a pid the far host could not confirm was killed");
        assert!(matches!(got, Some(Err(StopError::Unconfirmed))), "{got:?}");
    }

    /// What a far login shell prints ahead of the reply is skipped.
    #[test]
    fn the_reply_is_what_follows_the_last_mark() {
        let out = format!("welcome\n{FAR_REPLY_MARK}\nold\n{FAR_REPLY_MARK}\nreply");
        assert_eq!(after_mark(out.as_bytes()), Some(&b"reply"[..]));
        assert_eq!(after_mark(b"welcome\nreply"), None);
    }

    /// A far answer longer than a pipe holds is read whole, and so is a
    /// stderr written past it.
    #[test]
    fn a_far_answer_past_the_pipe_buffer_is_read_whole() {
        let remote = RemoteSpec::new("view-test-host").with_ssh_bin(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../scripts/test-fixtures/fake-ssh-forward"),
        );
        let line = format!(
            "printf '{FAR_REPLY_MARK}\\n' \
             && head -c 300000 /dev/zero | tr '\\000' x \
             && head -c 300000 /dev/zero >&2"
        );
        let got = run_far(&remote, line.into(), Duration::from_secs(5));
        assert_eq!(got.map(|out| out.len()), Ok(300_000));
    }

    /// A far editor whose Lua fails, as one with no `vim.uv` does, exits
    /// with the error on stderr, and one whose chunk does not even compile
    /// exits all the same; nothing on the far host outlives the call.
    #[test]
    fn a_far_list_whose_lua_fails_exits_and_leaves_no_editor() {
        let (scratch, _) = far_root("far-lua-fails");
        let remote = RemoteSpec::new("view-test-host")
            .with_ssh_bin(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/test-fixtures/fake-ssh-forward"),
            )
            .with_remote_nvim_bin(EngineConfig::default().nvim_bin.to_str().unwrap());
        let cfg = EngineConfig::default().with_remote(remote.clone());
        let line = far_sessions_line(&cfg, &remote, Op::List, Duration::from_millis(500)).unwrap();
        let line = line.to_str().unwrap();
        for (at, (broken, said)) in [("vim.no_such_uv", Some("nil value")), ("= vim.uv", None)]
            .into_iter()
            .enumerate()
        {
            let pid_file = scratch.path().join(format!("far-editor-{at}.pid"));
            let noted = format!(
                "'--clean' '--cmd' 'lua local f = io.open([[{}]], [[w]]) \
                 f:write(vim.fn.getpid()) f:close()'",
                pid_file.display()
            );
            let line = line
                .replacen("local uv = vim.uv", &format!("local uv = {broken}"), 1)
                .replacen("'--clean'", &noted, 1);
            let root = scratch.path().display();
            let line = format!(
                "HOME=/view/far-home XDG_RUNTIME_DIR={root} \
                 XDG_STATE_HOME={root} NVIM_LOG_FILE={root}/nvim.log {line}"
            );
            let got = run_far(&remote, line.into(), Duration::from_secs(5));
            let pid: Option<u32> = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|pid| pid.trim().parse().ok());
            let left = pid.filter(|&pid| {
                let deadline =
                    Instant::now() + view_test_support::host_deadline(Duration::from_secs(2));
                while view_proc::pid_running(pid) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                view_proc::pid_running(pid)
            });
            if let Some(pid) = left {
                signal(pid, "KILL");
            }
            assert!(pid.is_some(), "{broken}: the far editor never ran: {got:?}");
            assert_eq!(left, None, "{broken}: the far editor was left: {got:?}");
            let err = got.unwrap_err();
            if let Some(said) = said {
                assert!(err.contains(said), "{err}");
            }
        }
    }

    /// The guard age the far list honours and the kernel a test stands in
    /// for arrive in the prelude: no literal copy of a Rust constant and no
    /// global in the shipped chunk.
    #[test]
    fn the_far_lua_takes_the_stale_age_and_the_kernel_from_its_prelude() {
        assert!(!FAR_SESSIONS_LUA.contains("SYSTEM"), "a global test seam");
        assert!(!FAR_SESSIONS_LUA.contains("< 60"), "a literal stale age");
        let cmd = far_sessions_cmd(Op::List, Duration::ZERO).unwrap();
        let stale = super::super::session::FAR_START_STALE_MINUTES * 60;
        assert!(cmd.contains(&format!(", {stale}, nil, ")), "{cmd}");
    }

    const HOSTILE: [&str; 3] = ["\x1b]52;c;QQ==\x07", "\x1b[2;5H", "\u{202e}"];

    #[test]
    fn a_far_stderr_line_reaches_no_terminal_raw() {
        for hostile in HOSTILE {
            let line = last_line(&format!("banner\nbad {hostile}news\n\n")).unwrap();
            assert!(!line.contains(['\x1b', '\x07', '\u{202e}']), "{line:?}");
            assert!(
                line.starts_with("bad ") && line.ends_with("news"),
                "{line:?}"
            );
        }
    }

    fn list_reply(name: &str, cwd: &str) -> Vec<u8> {
        let info = Value::Map(vec![
            (Value::from("pid"), Value::from(7)),
            (Value::from("cwd"), Value::from(cwd)),
            (Value::from("unsaved"), Value::Array(Vec::new())),
            (Value::from("uis"), Value::from(0)),
        ]);
        let one = Value::Map(vec![
            (Value::from("name"), Value::from(name)),
            (Value::from("sock"), Value::from("/far/s.sock")),
            (Value::from("pid"), Value::from(7)),
            (Value::from("info"), info),
        ]);
        let reply = Value::Map(vec![
            (Value::from("home"), Value::from("/far/home")),
            (Value::from("sessions"), Value::Array(vec![one])),
        ]);
        let mut out = Vec::new();
        rmpv::encode::write_value(&mut out, &reply).unwrap();
        out
    }

    #[test]
    fn a_far_list_row_naming_a_session_outside_the_name_characters_is_left_out() {
        let (_, listed, skipped) = decode_list(&list_reply("work", "/far/src")).unwrap();
        assert_eq!(listed.first().map(Listed::name), Some("work"));
        assert_eq!(skipped, 0);
        for hostile in HOSTILE
            .into_iter()
            .map(|h| format!("w{h}"))
            .chain([String::new()])
        {
            let (home, listed, skipped) = decode_list(&list_reply(&hostile, "/far/src")).unwrap();
            assert_eq!(
                (home.as_str(), listed.len(), skipped),
                ("/far/home", 0, 1),
                "{hostile:?}"
            );
        }
        assert_eq!(decode_list(b"\xc1").err(), Some(UNREADABLE));
    }

    #[test]
    fn a_far_stop_name_outside_the_name_characters_is_refused() {
        for name in ["", "it's", "a b"] {
            assert!(far_sessions_cmd(Op::Stop { name, force: false }, Duration::ZERO).is_err());
        }
    }
}
