//! Captures what the pinned engine does when a UI's session ends without a
//! quit (`:detach`, `:connect`, `:restart`), where its server listens, and
//! how a listening server behaves before startup finishes, and pins
//! `docs/ui-lifecycle-wire-capture.md` to it.
//!
//! A test, so an engine-pin bump re-runs it: an event the engine grows or
//! drops, or a server that starts surviving what it used to die of, parts
//! the doc from the live engine and fails here.
//!
//! The connection is a bare [`EngineHandle::start`] over a child this file
//! spawns, as in `multigrid_capture.rs`: the subject is the undecoded
//! `connect` and `restart` tuples, which a pumped connection decodes away.
//!
//! Every socket and runtime directory is a scratch one. Every child is
//! killed and reaped on drop, and every server the engine starts on its own
//! is killed by the pid it was listed under.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use view_engine::process::EngineConfig;
use view_engine::{EngineHandle, EngineNotification};
use view_test_support::ScratchDir;

const COLS: u16 = 80;
const ROWS: u16 = 24;

/// The doc this capture holds itself to.
const DOC: &str = "docs/ui-lifecycle-wire-capture.md";

/// How long a step's traffic may keep arriving before it counts as settled.
const QUIET: Duration = Duration::from_millis(150);

/// The ceiling on any one wait for the engine: a channel closing, a server
/// accepting, a process exiting.
const WAIT: Duration = Duration::from_secs(10);

/// How often a wait looks again at a process or a socket.
const POLL: Duration = Duration::from_millis(10);

/// The variable [`PID_NOTE`] reads its file from.
const PIDS_VAR: &str = "VIEW_CAPTURE_PIDS";

/// The variable [`PID_NOTE`] reads this test process's pid from.
const PARENT_VAR: &str = "VIEW_CAPTURE_PARENT";

/// The `--cmd` every server here starts with: a server whose parent is not
/// this test process appends its pid to the file [`PIDS_VAR`] names, for
/// [`Strays`]. `:restart` copies it into the server it starts with every
/// other argument. Written with no single quote, so a remote shell command
/// can quote it whole.
const PID_NOTE: &str = "lua if vim.uv.os_getppid() ~= tonumber(vim.env.VIEW_CAPTURE_PARENT) \
    then vim.fn.writefile({tostring(vim.fn.getpid())}, vim.env.VIEW_CAPTURE_PIDS, [[a]]) end";

/// A `--cmd` whose only trace is `g:view_cmd_ran`, so a server that reads
/// the variable unset has run none of its `--cmd`s.
const CMD_RAN: &str = "let g:view_cmd_ran = 1";

/// The variable a `VimLeavePre` hook reads its marker path from.
const MARKER_VAR: &str = "VIEW_CAPTURE_MARKER";

/// The variable [`LEAVE_HOOK`] reads its children file from, kept apart from
/// [`PIDS_VAR`]'s so a pid in one cannot be mistaken for a pid in the other.
const CHILDREN_VAR: &str = "VIEW_CAPTURE_CHILDREN";

/// Writes the marker file and notifies the UI channel, the two things a
/// `VimLeavePre` hook can be seen doing from outside the process, and lists
/// the server's own children for [`Strays`]: the server `:restart` starts is
/// one of them by then.
const LEAVE_HOOK: &str = "lua vim.api.nvim_create_autocmd('VimLeavePre', \
    {callback = function() vim.fn.writefile({'VimLeavePre'}, vim.env.VIEW_CAPTURE_MARKER) \
    for _, p in ipairs(vim.api.nvim_get_proc_children(vim.fn.getpid())) do \
    vim.fn.writefile({tostring(p)}, vim.env.VIEW_CAPTURE_CHILDREN, 'a') end \
    for _, c in ipairs(vim.api.nvim_list_chans()) do if c.stream == 'stdio' then \
    pcall(vim.rpcnotify, c.id, 'view_leaving') end end end})";

/// Replaces each scratch path and pid in `text` with its placeholder,
/// longest path first so a socket inside a scratch directory keeps its own
/// name.
struct Names(Vec<(String, String)>);

impl Names {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn add(&mut self, real: impl AsRef<std::ffi::OsStr>, placeholder: &str) {
        let real = real.as_ref().to_string_lossy().into_owned();
        self.0.push((real, placeholder.to_string()));
        self.0
            .sort_by_key(|(real, _)| std::cmp::Reverse(real.len()));
    }

    fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (real, placeholder) in &self.0 {
            out = out.replace(real.as_str(), placeholder);
        }
        out
    }
}

/// A child nvim this file spawned, killed and reaped on drop.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Reaped {
    /// Waits up to [`WAIT`] for the child to exit, and answers whether it did.
    fn exits(&mut self) -> bool {
        let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
        while Instant::now() < deadline {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return true;
            }
            std::thread::sleep(view_test_support::host_deadline(POLL));
        }
        false
    }

    /// Whether the child is still running, without waiting.
    fn running(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

/// The servers no process here is the parent of (the one `:restart`
/// starts, the one a remote shell backgrounds), as [`PID_NOTE`] and
/// [`LEAVE_HOOK`] listed them in the files of `scratch`. Each still running
/// an nvim is killed on drop.
struct Strays<'a>(&'a Path);

impl Drop for Strays<'_> {
    fn drop(&mut self) {
        for file in ["pids", "children"] {
            for pid in pids_in(&self.0.join(file)) {
                // a listed pid may have been reused by another process since
                if command_line(pid).is_some_and(|line| line.contains("nvim")) {
                    let pid = nix::unistd::Pid::from_raw(pid);
                    let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
                }
            }
        }
    }
}

/// The pids listed one per line in `file`.
fn pids_in(file: &Path) -> Vec<i32> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// The command line of a running `pid`, or `None` when no process has it.
fn command_line(pid: i32) -> Option<String> {
    if let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        return Some(String::from_utf8_lossy(&raw).replace('\0', " "));
    }
    let out = Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !line.is_empty()).then_some(line)
}

/// An RPC client on `sock`, retried for up to `within` while the socket is
/// missing or refuses.
fn dial(sock: &Path, within: Duration) -> Option<(EngineHandle, Receiver<EngineNotification>)> {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(stream) = UnixStream::connect(sock) {
            let reader = stream.try_clone().ok()?;
            return Some(EngineHandle::start(reader, stream));
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(view_test_support::host_deadline(POLL));
    }
}

/// `nvim` with the isolated config's environment, `runtime` as its runtime
/// directory, `marker` as the path the leave hook writes, and listening on
/// `listen` when given. Without `listen` its socket is `nvim.<pid>.0` in
/// `runtime`.
fn nvim(runtime: &Path, marker: &Path, listen: Option<&Path>) -> Command {
    let cfg = EngineConfig::isolated();
    view_engine::env::prepare_empty_search_path().unwrap();
    view_engine::env::prepare_hermetic_home().unwrap();
    let mut command = Command::new(&cfg.nvim_bin);
    for (name, value) in cfg.env_plan() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    command
        .env("XDG_RUNTIME_DIR", runtime)
        .env(MARKER_VAR, marker)
        .env(PIDS_VAR, runtime.join("pids"))
        .env(CHILDREN_VAR, runtime.join("children"))
        .env(PARENT_VAR, std::process::id().to_string());
    if let Some(sock) = listen {
        command.arg("--listen").arg(sock);
    }
    command.arg("--cmd").arg(PID_NOTE);
    command
}

/// An attached `nvim --embed` UI over the child's own pipes.
struct Ui {
    child: Reaped,
    handle: EngineHandle,
    notifications: Receiver<EngineNotification>,
}

impl Ui {
    /// Spawns `nvim --embed --clean`, listening on `listen` when given, with
    /// the leave hook and `cmds` as `--cmd`s, and attaches to it. `swap`
    /// keeps swap files on; otherwise the isolated config's `-n` and
    /// `updatecount=0` turn them off.
    fn spawn(scratch: &Path, listen: Option<&Path>, swap: bool, cmds: &[&str]) -> Self {
        let mut command = nvim(scratch, &scratch.join("leave"), listen);
        command.arg("--embed").arg("--clean");
        if !swap {
            command.args(["-n", "--cmd", "set updatecount=0"]);
        }
        command.arg("--cmd").arg(LEAVE_HOOK);
        for cmd in cmds {
            command.arg("--cmd").arg(cmd);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = Reaped(command.spawn().expect("the pinned nvim must be on PATH"));
        let stdout = child.0.stdout.take().unwrap();
        let stdin = child.0.stdin.take().unwrap();
        let (handle, notifications) = EngineHandle::start(stdout, stdin);
        handle
            .ui_attach(COLS, ROWS, view_engine::UI_EXT_OPTIONS)
            .unwrap();
        let mut ui = Self {
            child,
            handle,
            notifications,
        };
        ui.settle();
        ui
    }

    /// Drains traffic until none has arrived for [`QUIET`].
    fn settle(&mut self) {
        let quiet = view_test_support::host_deadline(QUIET);
        while self.notifications.recv_timeout(quiet).is_ok() {}
    }

    /// Every notification that arrives until the channel closes, one line
    /// per redraw tuple whose event is not a grid or highlight update, and
    /// one per other method; then `EOF`, or `no EOF` after [`WAIT`].
    fn until_eof(&mut self) -> Vec<String> {
        let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
        let mut lines = Vec::new();
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            match self.notifications.recv_timeout(wait) {
                Ok(notification) if notification.method == "redraw" => {
                    lines.extend(lifecycle_tuples(&notification));
                }
                Ok(notification) => lines.push(format!("notification {}", notification.method)),
                Err(RecvTimeoutError::Disconnected) => {
                    lines.push("EOF".to_string());
                    return lines;
                }
                Err(RecvTimeoutError::Timeout) => {
                    lines.push("no EOF".to_string());
                    return lines;
                }
            }
        }
    }

    /// The command's own outcome, as `ok` or the error's kind.
    fn issue(&self, cmd: &str) -> String {
        match self.handle.command(cmd) {
            Ok(()) => "ok".to_string(),
            Err(view_engine::EngineError::Closed) => "channel closed".to_string(),
            Err(err) => format!("error: {err}"),
        }
    }
}

/// The redraw tuples in one notification that say something about the
/// session: every event but the grid, highlight, option, mode and cursor
/// updates every redraw carries.
fn lifecycle_tuples(notification: &EngineNotification) -> Vec<String> {
    const SCREEN: &[&str] = &[
        "grid_line",
        "grid_clear",
        "grid_cursor_goto",
        "grid_scroll",
        "grid_resize",
        "hl_attr_define",
        "hl_group_set",
        "default_colors_set",
        "option_set",
        "mode_info_set",
        "mode_change",
        "chdir",
        "win_viewport",
        "flush",
    ];
    let mut out = Vec::new();
    for batch in &notification.params {
        let Some((name, tuples)) = batch.as_array().and_then(|items| items.split_first()) else {
            continue;
        };
        let Some(name) = name.as_str() else {
            continue;
        };
        if SCREEN.contains(&name) {
            continue;
        }
        for tuple in tuples {
            let args: Vec<String> = tuple
                .as_array()
                .map(|args| {
                    args.iter()
                        .map(|arg| match arg.as_str() {
                            Some(text) => format!("{text:?}"),
                            None => arg.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.push(format!("redraw {name} [{}]", args.join(", ")));
        }
    }
    out
}

/// What a fresh client on `sock` reads: whether it connected, and the
/// server's `v:servername` and attached UI count.
fn probe(sock: &Path, names: &Names) -> Vec<String> {
    let Some((handle, _rx)) = dial(sock, view_test_support::host_deadline(WAIT)) else {
        return vec!["connect: refused".to_string()];
    };
    let servername = handle.eval_str("v:servername").unwrap_or_default();
    let uis = handle.eval_str("len(nvim_list_uis())").unwrap_or_default();
    vec![
        "connect: accepted".to_string(),
        format!("v:servername: {}", names.apply(&servername)),
        format!("nvim_list_uis(): {uis}"),
    ]
}

fn marker(scratch: &Path) -> String {
    match std::fs::read_to_string(scratch.join("leave")) {
        Ok(_) => "VimLeavePre: fired".to_string(),
        Err(_) => "VimLeavePre: not fired".to_string(),
    }
}

/// A headless server listening on `sock`, as a `:connect` target.
fn target(scratch: &Path, sock: &Path) -> Reaped {
    let mut command = nvim(scratch, &scratch.join("target-leave"), Some(sock));
    command
        .args(["--headless", "--clean", "-n"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = Reaped(command.spawn().expect("the pinned nvim must be on PATH"));
    assert!(
        dial(sock, view_test_support::host_deadline(WAIT)).is_some(),
        "the connect target never accepted on its socket"
    );
    child
}

fn artifact(name: &str, lines: &[String]) {
    let dir = view_oracle::target_root().join("lifecycle-capture");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
}

/// The fenced block that follows `heading` in the doc, as lines.
fn doc_fence(heading: &str) -> Vec<String> {
    let doc = std::fs::read_to_string(view_oracle::workspace_root().join(DOC)).unwrap_or_default();
    let body = doc
        .split_once(&format!("\n{heading}\n"))
        .and_then(|(_, rest)| rest.split_once("```\n"))
        .and_then(|(_, body)| body.split_once("\n```"))
        .map(|(body, _)| body);
    assert!(
        body.is_some(),
        "{DOC} must carry {heading:?} with a fence under it"
    );
    body.unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Writes `lines` to the artifact directory and asserts the doc's fence
/// under `heading` equals them.
fn pin(heading: &str, artifact_name: &str, lines: &[String]) {
    artifact(artifact_name, lines);
    assert_eq!(
        doc_fence(heading),
        lines,
        "{DOC}'s {heading:?} fence has parted from the live engine"
    );
}

#[test]
fn detach_closes_the_channel_and_keeps_the_server() {
    let scratch = ScratchDir::for_sockets("lc-detach").unwrap();
    let sock = scratch.join("s.sock");
    let mut names = Names::new();
    names.add(&sock, "<SOCK>");
    let mut ui = Ui::spawn(&scratch, Some(&sock), false, &[]);
    let mut lines = vec![format!(":detach -> {}", ui.issue("detach"))];
    lines.extend(ui.until_eof());
    lines.push(marker(&scratch));
    lines.push(format!(
        "child: {}",
        if ui.child.running() {
            "running"
        } else {
            "exited"
        }
    ));
    let probed = probe(&sock, &names);
    lines.extend(probed);
    lines.push(format!("after the probe, {}", marker(&scratch)));
    pin("### `:detach` on an `--embed` UI", "detach.txt", &lines);
}

/// `:connect` or `:connect!` to a second server, from a UI whose buffer is
/// modified when `modified` is set; answers the transcript.
fn connect(label: &str, bang: bool, modified: bool) -> Vec<String> {
    let scratch = ScratchDir::for_sockets(label).unwrap();
    let sock = scratch.join("s.sock");
    let far = scratch.join("t.sock");
    let swap_dir = scratch.join("swap");
    std::fs::create_dir_all(&swap_dir).unwrap();
    let file = scratch.join("note.txt");
    std::fs::write(&file, "kept\n").unwrap();
    let mut names = Names::new();
    names.add(&sock, "<SOCK>");
    names.add(&far, "<TARGET>");
    let _target = target(&scratch, &far);
    let directory = format!("set directory={}//", swap_dir.display());
    let mut ui = Ui::spawn(&scratch, Some(&sock), modified, &[&directory]);
    let mut lines = Vec::new();
    if modified {
        ui.handle
            .command(&format!("edit {}", file.display()))
            .unwrap();
        ui.handle.command("call setline(1, 'changed')").unwrap();
        ui.settle();
        lines.push(format!(
            "swap files before: {}",
            swap_files(&swap_dir).len()
        ));
        let changed = ui.handle.eval_str("&modified").unwrap_or_default();
        lines.push(format!("&modified before: {changed}"));
        let line = ui.handle.eval_str("getline(1)").unwrap_or_default();
        lines.push(format!("line 1 before: {line:?}"));
    }
    let cmd = format!("connect{} {}", if bang { "!" } else { "" }, far.display());
    lines.push(format!(
        ":{} -> {}",
        names.apply(&cmd),
        names.apply(&ui.issue(&cmd))
    ));
    lines.extend(ui.until_eof().iter().map(|line| names.apply(line)));
    let exited = ui.child.exits();
    lines.push(format!(
        "old server: {}",
        if exited { "exited" } else { "running" }
    ));
    lines.push(marker(&scratch));
    if !exited {
        let probed = probe(&sock, &names);
        lines.extend(probed);
    }
    if modified {
        lines.push(format!("swap files after: {}", swap_files(&swap_dir).len()));
        lines.push(format!(
            "file on disk: {:?}",
            std::fs::read_to_string(&file).unwrap_or_default()
        ));
    }
    lines
}

fn swap_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default()
}

#[test]
fn connect_sends_the_address_it_was_given() {
    let lines = connect("lc-connect", false, false);
    pin("### `:connect {addr}`", "connect.txt", &lines);
}

#[test]
fn connect_bang_stops_the_old_server() {
    let clean = connect("lc-connect-bang", true, false);
    let modified = connect("lc-connect-bang-mod", true, true);
    artifact("connect-bang-modified.txt", &modified);
    pin("### `:connect! {addr}`", "connect-bang.txt", &clean);
    pin(
        "### `:connect! {addr}` with a modified buffer",
        "connect-bang-modified.txt",
        &modified,
    );
}

#[test]
fn restart_announces_its_listen_address_before_the_channel_closes() {
    let scratch = ScratchDir::for_sockets("lc-restart").unwrap();
    let _strays = Strays(&scratch);
    let sock = scratch.join("s.sock");
    let mut names = Names::new();
    names.add(&sock, "<SOCK>");
    names.add(&*scratch, "<RUNTIME>");
    names.add(LEAVE_HOOK, "<LEAVE_HOOK>");
    names.add(PID_NOTE, "<PID_NOTE>");
    let mut ui = Ui::spawn(&scratch, Some(&sock), false, &[CMD_RAN]);
    let old_pid = ui.child.0.id().to_string();
    let old_argv = ui.handle.eval_str("join(v:argv, ' | ')").unwrap();
    let issued = ui.issue("restart");
    let mut events = ui.until_eof();
    let listen = events.iter().find_map(|line| {
        line.strip_prefix("redraw restart [\"")
            .and_then(|rest| rest.strip_suffix("\"]"))
            .map(PathBuf::from)
    });
    // one attempt, no retry: whether the new server is already accepting
    // when the old one's channel closes is the handoff race in question
    let first_try = match listen.as_ref().map(UnixStream::connect) {
        Some(Ok(stream)) => match stream.try_clone() {
            Ok(reader) => {
                let (handle, _rx) = EngineHandle::start(reader, stream);
                match handle.eval_str("getpid()") {
                    Ok(pid) if pid == old_pid => "accepted, answered by the old server".to_string(),
                    Ok(_) => "accepted, answered by another process".to_string(),
                    Err(err) => format!("accepted, no answer: {err}"),
                }
            }
            Err(err) => format!("accepted, unreadable: {err}"),
        },
        Some(Err(err)) => format!("refused: {}", err.kind()),
        None => "no address".to_string(),
    };
    artifact(
        "restart-first-connect.txt",
        &[format!("first connect after EOF: {first_try}")],
    );
    for line in &mut events {
        *line = names.apply(line);
    }
    let mut lines = vec![
        format!("old v:argv: {}", names.apply(&old_argv)),
        format!(":restart -> {issued}"),
    ];
    lines.extend(events);
    // the old server is gone before the new one is dialled, so whoever
    // answers on the socket is the new server
    lines.push(format!(
        "old server: {}",
        if ui.child.exits() {
            "exited"
        } else {
            "running"
        }
    ));
    lines.push(marker(&scratch));
    if let Some(listen) = &listen {
        if let Some((handle, _rx)) = dial(listen, view_test_support::host_deadline(WAIT)) {
            let read = |expr: &str| {
                handle
                    .eval_str(expr)
                    .unwrap_or_else(|err| format!("error: {err}"))
            };
            let pid = read("getpid()");
            let ppid = read("luaeval('vim.uv.os_getppid()')");
            lines.push(format!(
                "restarted v:argv: {}",
                names.apply(&read("join(v:argv, ' | ')"))
            ));
            lines.push(format!(
                "restarted v:servername: {}",
                names.apply(&read("v:servername"))
            ));
            lines.push(format!(
                "restarted nvim_list_uis(): {}",
                read("len(nvim_list_uis())")
            ));
            lines.push(format!(
                "restarted v:vim_did_enter: {}",
                read("v:vim_did_enter")
            ));
            lines.push(format!(
                "restarted exists('g:view_cmd_ran'): {}",
                read("exists('g:view_cmd_ran')")
            ));
            lines.push(format!(
                "restarted VimLeavePre autocmds: {}",
                read("len(nvim_get_autocmds({'event': 'VimLeavePre'}))")
            ));
            let listed = |file: &str| {
                pids_in(&scratch.join(file))
                    .iter()
                    .any(|p| p.to_string() == pid)
            };
            lines.push(format!(
                "restarted pid is a child of the old server at VimLeavePre: {}",
                listed("children")
            ));
            lines.push(format!(
                "restarted pid wrote <PID_NOTE>'s file: {}",
                listed("pids")
            ));
            lines.push(format!(
                "restarted pid is the old server's: {}",
                pid == old_pid
            ));
            lines.push(format!(
                "restarted parent is the old server: {}",
                ppid == old_pid
            ));
            lines.push(format!(
                "restarted parent is the process that spawned the UI: {}",
                ppid == std::process::id().to_string()
            ));
        }
    }
    pin("### `:restart`", "restart.txt", &lines);
}

#[test]
fn embed_child_listens_on_its_servername() {
    let scratch = ScratchDir::for_sockets("lc-servername").unwrap();
    let sock = scratch.join("s.sock");
    let mut names = Names::new();
    names.add(&sock, "<SOCK>");
    names.add(&*scratch, "<RUNTIME>");
    let mut lines = Vec::new();
    for (arm, listen) in [("without --listen", None), ("with --listen", Some(&*sock))] {
        let ui = Ui::spawn(&scratch, listen, false, &[]);
        let mut arm_names = Names(names.0.clone());
        arm_names.add(ui.child.0.id().to_string(), "<PID>");
        let servername = ui.handle.eval_str("v:servername").unwrap();
        let address = PathBuf::from(&servername);
        lines.push(format!(
            "{arm}: v:servername: {}",
            arm_names.apply(&servername)
        ));
        let probed = probe(&address, &arm_names);
        lines.extend(probed.iter().map(|line| format!("{arm}: {line}")));
    }
    pin(
        "### `v:servername` of an `--embed` child",
        "servername.txt",
        &lines,
    );
}

/// `nvim --headless --listen` whose `--cmd` runs `lua` before startup goes
/// on: the child, its socket, and the marker path the `--cmd` writes.
fn listen_with_cmd(scratch: &Path, lua: &str) -> (Reaped, PathBuf) {
    let sock = scratch.join("s.sock");
    let mut command = nvim(scratch, &scratch.join("cmd"), Some(&sock));
    command
        .args(["--headless", "--clean", "-n"])
        .arg("--cmd")
        .arg(format!("lua {lua}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    (
        Reaped(command.spawn().expect("the pinned nvim must be on PATH")),
        sock,
    )
}

#[test]
fn listen_server_is_bound_before_cmd_runs() {
    let scratch = ScratchDir::for_sockets("lc-bound").unwrap();
    let (mut child, sock) = listen_with_cmd(
        &scratch,
        "local s = vim.uv.fs_stat(vim.v.servername) \
         vim.fn.writefile({'socket at --cmd: ' .. (s and s.type or 'absent'), \
         'v:vim_did_enter at --cmd: ' .. vim.v.vim_did_enter}, vim.env.VIEW_CAPTURE_MARKER)",
    );
    let mut names = Names::new();
    names.add(&sock, "<SOCK>");
    let mut lines = probe(&sock, &names);
    lines.extend(
        std::fs::read_to_string(scratch.join("cmd"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string),
    );
    if let Some((handle, _rx)) = dial(&sock, Duration::ZERO) {
        let _ = handle.command("qa!");
    }
    lines.push(format!(
        "server: {}",
        if child.exits() {
            "exited on qa!"
        } else {
            "running"
        }
    ));
    pin(
        "### A `--listen` server is bound before `--cmd` runs",
        "bound.txt",
        &lines,
    );
}

#[test]
fn vim_wait_in_cmd_serves_socket_requests() {
    let scratch = ScratchDir::for_sockets("lc-wait").unwrap();
    let bound_ms = view_test_support::host_deadline(WAIT).as_millis();
    let (mut child, sock) = listen_with_cmd(
        &scratch,
        &format!(
            "local ok = vim.wait({bound_ms}, function() return vim.g.view_go ~= nil end, 10) \
             vim.fn.writefile({{'vim.wait returned: ' .. tostring(ok)}}, vim.env.VIEW_CAPTURE_MARKER)"
        ),
    );
    let mut lines = Vec::new();
    match dial(&sock, view_test_support::host_deadline(WAIT)) {
        Some((handle, _rx)) => {
            lines.push("connect during --cmd: accepted".to_string());
            let entered = handle
                .eval_str("v:vim_did_enter")
                .unwrap_or_else(|err| format!("error: {err}"));
            lines.push(format!("nvim_eval('v:vim_did_enter'): {entered}"));
            let go = match handle.command("let g:view_go = 1") {
                Ok(()) => "ok".to_string(),
                Err(err) => format!("error: {err}"),
            };
            lines.push(format!("nvim_command('let g:view_go = 1'): {go}"));
            let entered = handle
                .eval_str("v:vim_did_enter")
                .unwrap_or_else(|err| format!("error: {err}"));
            lines.push(format!("after the wait, v:vim_did_enter: {entered}"));
            let _ = handle.command("qa!");
        }
        None => lines.push("connect during --cmd: refused".to_string()),
    }
    lines.extend(
        std::fs::read_to_string(scratch.join("cmd"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string),
    );
    lines.push(format!(
        "server: {}",
        if child.exits() {
            "exited on qa!"
        } else {
            "running"
        }
    ));
    pin(
        "### `vim.wait` in `--cmd` serves socket requests",
        "vim-wait.txt",
        &lines,
    );
}

/// The stand-in ssh client running `remote` on the far side, with this
/// file's isolated environment and its runtime directory.
fn ssh(scratch: &Path, remote: &str) -> Command {
    let cfg = EngineConfig::isolated();
    let mut command = Command::new(view_oracle::remote::stub_client());
    for (name, value) in cfg.env_plan() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    command
        .env("XDG_RUNTIME_DIR", scratch)
        .env(PIDS_VAR, scratch.join("pids"))
        .env(PARENT_VAR, std::process::id().to_string())
        .args(["-T", "stub-host", remote]);
    command
}

#[test]
fn remote_server_outlives_the_channel_only_with_its_stdio_on_dev_null() {
    assert!(
        view_oracle::remote::stub_available(),
        "the stand-in ssh client is missing"
    );
    let scratch = ScratchDir::for_sockets("lc-remote").unwrap();
    let _strays = Strays(&scratch);
    let nvim_bin = EngineConfig::isolated().nvim_bin;
    let bin = nvim_bin.display();
    let mut lines = Vec::new();

    let embed = scratch.join("e.sock");
    let mut names = Names::new();
    names.add(&embed, "<SOCK>");
    let mut client = Reaped(
        ssh(
            &scratch,
            &format!("{bin} --embed --clean -n --listen {}", embed.display()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap(),
    );
    let accepting = dial(&embed, view_test_support::host_deadline(WAIT)).is_some();
    lines.push(format!(
        "--embed, stdio is the channel: accepting before the drop: {accepting}"
    ));
    drop(client.0.stdin.take());
    drop(client.0.stdout.take());
    lines.push(format!(
        "--embed, stdio is the channel: after the drop: {}",
        if client.exits() { "exited" } else { "running" }
    ));
    lines.push(format!(
        "--embed, stdio is the channel: socket file left: {}",
        embed.exists()
    ));

    let detached = scratch.join("d.sock");
    names.add(&detached, "<SOCK>");
    let mut client = Reaped(
        ssh(
            &scratch,
            &format!(
                "{bin} --headless --clean -n --cmd '{}' --listen {} </dev/null >/dev/null 2>&1 &",
                PID_NOTE,
                detached.display()
            ),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap(),
    );
    lines.push(format!(
        "--headless, stdio on /dev/null, backgrounded: ssh client: {}",
        if client.exits() { "exited" } else { "running" }
    ));
    let probed = probe(&detached, &names);
    lines.extend(
        probed
            .iter()
            .map(|line| format!("--headless, stdio on /dev/null, backgrounded: {line}")),
    );
    pin(
        "### A remote server after the ssh channel closes",
        "remote.txt",
        &lines,
    );
}

#[test]
fn engine_identity_matches_the_pin() {
    let fence = doc_fence("## Engine identity");
    let scratch = ScratchDir::for_sockets("lc-identity").unwrap();
    let out = nvim(
        &scratch,
        &scratch.join("leave"),
        Some(&scratch.join("s.sock")),
    )
    .arg("--version")
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .output()
    .expect("the pinned nvim must be on PATH");
    let mut lines = vec!["$ nvim --version | head -3".to_string()];
    lines.extend(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .take(3)
            .map(str::to_string),
    );
    pin("## Engine identity", "identity.txt", &lines);
    let pin_file = std::fs::read_to_string(view_oracle::workspace_root().join(".engine-pin"))
        .unwrap_or_default();
    let pinned = pin_file.trim();
    assert_eq!(
        fence.get(1).map(String::as_str),
        Some(format!("NVIM {pinned}").as_str()),
        "{DOC}'s engine identity must name the version in .engine-pin"
    );
}

/// Whether a multigrid UI attached at `sock` is sent the place of window
/// grid 2, and how many of its rows it is sent whole, from the first
/// column, until the server goes quiet: after `before` runs with no UI on
/// the server when given, and after `after` runs once the UI is attached.
fn window_sent(sock: &Path, before: Option<&str>, after: Option<&str>) -> (bool, usize) {
    let (handle, rx) = dial(sock, view_test_support::host_deadline(WAIT)).unwrap();
    if let Some(chunk) = before {
        handle.command(chunk).unwrap();
    }
    handle
        .ui_attach(COLS, ROWS, view_engine::UI_EXT_OPTIONS_MULTIGRID)
        .unwrap();
    if let Some(cmd) = after {
        handle.command(cmd).unwrap();
    }
    let quiet = view_test_support::host_deadline(QUIET);
    let (mut placed, mut rows) = (false, std::collections::BTreeSet::new());
    while let Ok(notification) = rx.recv_timeout(quiet) {
        for batch in notification.params.iter().filter_map(|b| b.as_array()) {
            let Some((name, calls)) = batch.split_first() else {
                continue;
            };
            for args in calls.iter().filter_map(|c| c.as_array()) {
                let at = |i: usize| args.get(i).and_then(|v| v.as_i64());
                match name.as_str() {
                    Some("win_pos") if at(0) == Some(2) => placed = true,
                    Some("grid_line") if at(0) == Some(2) && at(2) == Some(0) => {
                        rows.insert(at(1));
                    }
                    _ => {}
                }
            }
        }
    }
    let _ = handle.command("detach");
    (placed, rows.len())
}

/// A single-grid UI attached to `sock` at another height and detached.
fn pass_single_grid_ui(sock: &Path) {
    let (handle, _rx) = dial(sock, view_test_support::host_deadline(WAIT)).unwrap();
    handle
        .ui_attach(COLS, ROWS + 1, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let _ = handle.command("detach");
}

/// What a reattach has to work around: a server sends a multigrid UI only
/// the window cells that changed since the last multigrid UI saw them, and
/// no window place at the size that UI had, so a UI attaching after it is
/// sent neither and cannot place or fill a window it has not seen. Moving
/// the server's height before the attach sends the place alone, and
/// `nvim__redraw`, `:mode` and `:redraw!` after it send nothing. A
/// single-grid UI passing through at another height sends both.
#[test]
fn a_ui_attaching_after_another_multigrid_ui_is_sent_its_windows_only_after_a_single_grid_one() {
    let scratch = ScratchDir::for_sockets("lc-winpos").unwrap();
    let sock = scratch.join("s.sock");
    let ui = Ui::spawn(&scratch, Some(&sock), false, &["call setline(1, 'TEXT')"]);
    let _ = ui.issue("detach");
    let whole = usize::from(ROWS - 1);
    assert_eq!(
        window_sent(&sock, None, None),
        (true, whole),
        "a multigrid UI after a single-grid one is sent the window"
    );
    assert_eq!(window_sent(&sock, None, None), (false, 0), "the next");
    let taller = format!("lua vim.o.lines = {}", ROWS + 1);
    assert_eq!(
        window_sent(&sock, Some(&taller), None),
        (true, 0),
        "a height moved before the attach sends the place alone"
    );
    for repaint in [
        "lua vim.api.nvim__redraw({ valid = false, flush = true })",
        "mode",
        "redraw!",
    ] {
        assert_eq!(
            window_sent(&sock, None, Some(repaint)),
            (false, 0),
            "{repaint}"
        );
    }
    pass_single_grid_ui(&sock);
    assert_eq!(
        window_sent(&sock, None, None),
        (true, whole),
        "after a single-grid UI"
    );
}

/// What one multigrid UI is sent until the server goes quiet: whether it
/// is sent the place of window grid 2, how many of its rows whole from the
/// first column, and whether that grid is cleared.
fn window_traffic(rx: &Receiver<EngineNotification>) -> (bool, usize, bool) {
    let quiet = view_test_support::host_deadline(QUIET);
    let (mut placed, mut cleared, mut rows) = (false, false, std::collections::BTreeSet::new());
    while let Ok(notification) = rx.recv_timeout(quiet) {
        for batch in notification.params.iter().filter_map(|b| b.as_array()) {
            let Some((name, calls)) = batch.split_first() else {
                continue;
            };
            for args in calls.iter().filter_map(|c| c.as_array()) {
                let at = |i: usize| args.get(i).and_then(|v| v.as_i64());
                match name.as_str() {
                    Some("win_pos") if at(0) == Some(2) => placed = true,
                    Some("grid_clear") if at(0) == Some(2) => cleared = true,
                    Some("grid_line") if at(0) == Some(2) && at(2) == Some(0) => {
                        rows.insert(at(1));
                    }
                    _ => {}
                }
            }
        }
    }
    (placed, rows.len(), cleared)
}

/// A multigrid UI joining one already attached is sent no window, and no
/// redraw request, `:mode` or `:redraw!` sends it one (the capture above).
/// `JOIN_REPAINT_CHUNK` sends both UIs every window row and place, and
/// clears no window grid, so the UI already attached keeps its screen.
#[test]
fn a_ui_joining_another_multigrid_ui_is_sent_its_windows_by_the_join_repaint() {
    let scratch = ScratchDir::for_sockets("lc-join").unwrap();
    let sock = scratch.join("s.sock");
    let ui = Ui::spawn(&scratch, Some(&sock), false, &["call setline(1, 'TEXT')"]);
    let _ = ui.issue("detach");
    let whole = usize::from(ROWS - 1);
    let multigrid = |deadline| {
        let (handle, rx) = dial(&sock, deadline).unwrap();
        handle
            .ui_attach(COLS, ROWS, view_engine::UI_EXT_OPTIONS_MULTIGRID)
            .unwrap();
        (handle, rx)
    };
    let (first, first_rx) = multigrid(view_test_support::host_deadline(WAIT));
    assert_eq!(window_traffic(&first_rx), (true, whole, false), "the first");
    let (joined, joined_rx) = multigrid(view_test_support::host_deadline(WAIT));
    assert_eq!(
        window_traffic(&joined_rx),
        (false, 0, false),
        "a join alone"
    );
    assert_eq!(window_traffic(&first_rx), (false, 0, false), "the first");
    // the chunk carries no comment, so its lines join into one `:lua`
    let repaint = view_engine::nvim_api::JOIN_REPAINT_CHUNK.replace('\n', " ");
    joined.command(&format!("lua {repaint}")).unwrap();
    assert_eq!(
        window_traffic(&joined_rx),
        (true, whole, false),
        "after the join repaint"
    );
    assert_eq!(
        window_traffic(&first_rx),
        (true, whole, false),
        "the first, after the join repaint"
    );
    let _ = joined.command("detach");
    let _ = first.command("detach");
}
