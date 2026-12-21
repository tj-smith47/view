//! The launch of the view binary in a detachable session, the guard that
//! stops the server a session starts, and the waits on both, shared by
//! `sessions_live.rs` and `sessions_shared_live.rs`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use view_oracle::PtySession;
use view_test_support::reap::Stray;
use view_test_support::{host_deadline, ScratchDir};

use super::{view_command_with, wait_until};

pub const COLS: u16 = 120;
pub const ROWS: u16 = 30;

/// The line the fixture writes at `VimEnter`.
pub const MARKER: &str = "SESSION MARKER";

/// The title of the file picker `\ff` opens, a surface view draws on its
/// own screen and nowhere on the server.
pub const PICKER: &str = "╭ Files ";

/// How long a launch, a respawn or an exit may take.
pub const BUDGET: Duration = Duration::from_secs(20);

/// How long view may take to exit on a lost terminal: under the engine's
/// `JOB_KILL_GRACE`, which only a quit waits out.
pub const EXIT_BOUND: Duration = Duration::from_millis(2000);

/// One launch: its pty session, a guard on every server under its runtime
/// directory (a `:restart` or a detached session starts one that is no
/// child of view), its scratch home and the runtime directory its sessions
/// live under (in [`state_home`]).
pub struct Launch {
    pub session: PtySession,
    _servers: Stray,
    pub home: ScratchDir,
    pub runtime: ScratchDir,
}

/// Kills the server a session's pid file names, while its command line
/// still names the session's socket, when the test ends on any path. Made
/// before the launch and declared before it, so it runs after the session
/// is dropped.
pub struct ServerGuard {
    pub pid_file: PathBuf,
    socket: String,
    seen: Vec<Stray>,
    /// Every server under the runtime directory, the one a `:restart`
    /// starts before any pid of it is seen included.
    _under: Stray,
}

impl ServerGuard {
    pub fn new(runtime: &Path, name: &str) -> Self {
        let sessions = sessions_dir(runtime);
        Self {
            pid_file: sessions.join(format!("{name}.pid")),
            socket: sessions.join(format!("{name}.sock")).display().to_string(),
            seen: Vec::new(),
            // proven in `note` against every running server it is told of;
            // a launch with no session starts none
            _under: Stray::holding_dir(runtime).if_started(),
        }
    }

    /// Remembers `pid` for the drop, a server the pid file does not name.
    pub fn note(&mut self, pid: u32) {
        if !self.seen.iter().any(|stray| stray.pid() == Some(pid)) {
            self.seen.push(Stray::new(pid, self.socket.as_str()));
        }
        if view_test_support::reap::command_line(pid).is_some() {
            let under = self._under.held();
            // a server on its way out at a restart can exit between the
            // two reads, so only one still running is owed a match
            assert!(
                under.contains(&pid) || view_test_support::reap::command_line(pid).is_none(),
                "the runtime directory's guard does not hold the running server {pid}: {under:?}"
            );
        }
    }

    /// The pid in the pid file, remembered for the drop.
    pub fn pid(&mut self) -> Option<u32> {
        let pid = std::fs::read_to_string(&self.pid_file)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        self.note(pid);
        Some(pid)
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.pid();
    }
}

/// The state home a launch beside `runtime` keeps its sessions under, a
/// directory of its own inside the runtime scratch directory.
pub fn state_home(runtime: &Path) -> PathBuf {
    runtime.join("state")
}

pub fn sessions_dir(runtime: &Path) -> PathBuf {
    state_home(runtime).join("view").join("sessions")
}

/// A config that shows [`MARKER`] at `VimEnter`.
pub fn init_lua() -> String {
    format!(
        r#"vim.api.nvim_create_autocmd("VimEnter", {{ once = true, callback = function()
  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "{MARKER}" }})
  vim.bo.modified = false
end }})
"#
    )
}

/// The scratch home and runtime directory of a launch, made before the
/// guard so the guard can name the pid file.
pub fn dirs(label: &str) -> (ScratchDir, ScratchDir) {
    let home = ScratchDir::new(label).unwrap();
    let runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
    (home, runtime)
}

/// Starts the view binary with `args` ahead of its config, in `cwd` under
/// its home, every root it writes under scratch directories.
pub fn launch(home: ScratchDir, runtime: ScratchDir, args: &[&str], cwd: &str) -> Launch {
    launch_with(home, runtime, args, cwd, &init_lua())
}

/// [`launch`] with `config` as the config.
pub fn launch_with(
    home: ScratchDir,
    runtime: ScratchDir,
    args: &[&str],
    cwd: &str,
    config: &str,
) -> Launch {
    launch_in(home, runtime, args, cwd, config, &[])
}

/// [`launch_with`] with `env` set on view's environment.
pub fn launch_in(
    home: ScratchDir,
    runtime: ScratchDir,
    args: &[&str],
    cwd: &str,
    config: &str,
    env: &[(&str, &std::ffi::OsStr)],
) -> Launch {
    let init = home.join("init.lua");
    std::fs::write(&init, config).unwrap();
    let dir = home.join(cwd);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cmd = view_command_with(&home, &init, args);
    cmd.cwd(&dir);
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    cmd.env("XDG_STATE_HOME", state_home(runtime.path()));
    for (name, value) in env {
        cmd.env(name, value);
    }
    // proven in `shows` against every running server a session pid file
    // names; a launch with no session, or a refused one, starts none
    let servers = Stray::holding_dir(runtime.path()).if_started();
    let session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    Launch {
        session,
        _servers: servers,
        home,
        runtime,
    }
}

impl Launch {
    pub fn socket(&self, name: &str) -> PathBuf {
        sessions_dir(self.runtime.path()).join(format!("{name}.sock"))
    }

    pub fn address(&self, name: &str) -> String {
        self.socket(name).display().to_string()
    }

    pub fn type_keys(&mut self, keys: &str) {
        self.session.send(keys.as_bytes()).unwrap();
    }

    pub fn shows(&mut self, text: &str) -> bool {
        let text = text.to_owned();
        let shown = wait_until(&mut self.session, BUDGET, |session| {
            session.screen().contains(&text)
        });
        if shown {
            self.assert_guarded();
        }
        shown
    }

    /// Fails unless the runtime directory's guard holds every running
    /// server a session pid file under it names.
    fn assert_guarded(&self) {
        let Ok(entries) = std::fs::read_dir(sessions_dir(self.runtime.path())) else {
            return;
        };
        let running = entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "pid"))
            .filter_map(|entry| {
                std::fs::read_to_string(entry.path())
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            })
            .filter(|&pid| view_test_support::reap::command_line(pid).is_some());
        for pid in running {
            let held = self._servers.held();
            // as in `ServerGuard::note`: gone between the two reads
            assert!(
                held.contains(&pid) || view_test_support::reap::command_line(pid).is_none(),
                "the runtime directory's guard does not hold the running server {pid}: {held:?}"
            );
        }
    }

    pub fn assert_shows(&mut self, text: &str) {
        assert!(
            self.shows(text),
            "the screen never showed {text:?}:\n{}",
            self.session.screen()
        );
    }

    /// Waits for view to exit and returns its exit code.
    pub fn exit_code(&mut self) -> u32 {
        let status = self.session.wait_for_exit(host_deadline(BUDGET));
        let screen = self.session.screen();
        status
            .unwrap_or_else(|| panic!("view did not exit; screen:\n{screen}"))
            .exit_code()
    }

    /// Types unsaved text into the session and waits for it on screen, and
    /// for the cursor readout of normal mode.
    pub fn edit_unsaved(&mut self) {
        self.assert_shows(MARKER);
        self.type_keys("ggIunsaved \x1b");
        self.assert_shows("unsaved SESSION");
        // view holds an Escape for its key timeout, and a connection cut
        // while it is held loses it; insert mode reads 1:9 here
        self.assert_shows("╰ 1:8 ");
    }
}

/// Whether `pid` is a process that has not exited: a zombie has exited.
pub fn running_process(pid: u32) -> bool {
    Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| {
            let stat = String::from_utf8_lossy(&out.stdout);
            !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
        })
}

/// The command line of `pid`, through `ps`.
pub fn command_of(pid: u32) -> String {
    Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// An editor and the one UI attached to it: the editor's pid and the
/// channel that UI is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attached {
    pid: u32,
    chan: u64,
}

/// The editor at `address` and its one UI, or `None` while it does not
/// answer or lists no UI or more than one.
pub fn attached(address: &str) -> Option<Attached> {
    let answer = super::try_remote_expr(
        address,
        "getpid() . ' ' . (len(nvim_list_uis()) == 1 ? nvim_list_uis()[0].chan : 0)",
    )?;
    let (pid, chan) = answer.split_once(' ')?;
    let chan = chan.parse().ok().filter(|&chan| chan != 0)?;
    Some(Attached {
        pid: pid.parse().ok()?,
        chan,
    })
}

/// Waits until the editor at `address` lists exactly one UI attached since
/// `before` was read: on a channel of its own, or on an editor with a pid
/// of its own. view drops a key whose write reaches an editor that has
/// gone, so a test types into the replacement once its UI is listed.
/// `screen` is the view's, for the failure.
pub fn assert_attached_anew(
    address: &str,
    before: Option<Attached>,
    screen: &mut PtySession,
) -> Attached {
    let mut now = None;
    assert!(
        eventually(|| {
            now = attached(address).filter(|now| Some(*now) != before);
            now.is_some()
        }),
        "no UI attached anew to {address} (before: {before:?}, now: {:?}):\n{}",
        attached(address),
        screen.screen()
    );
    now.unwrap()
}

/// Waits until `ready` holds, re-checking every 20 ms.
pub fn eventually(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + host_deadline(BUDGET);
    while !ready() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// A second view on a pty, attached with `flags` to the sessions under
/// `runtime`, with a home of its own and an empty config.
pub fn beside(runtime: &Path, label: &str, flags: &[&str]) -> (ScratchDir, PtySession) {
    let home = ScratchDir::for_sockets(label).unwrap();
    let init = home.join("init.lua");
    std::fs::write(&init, "").unwrap();
    let mut cmd = view_command_with(&home, &init, flags);
    cmd.env("XDG_RUNTIME_DIR", runtime);
    cmd.env("XDG_STATE_HOME", state_home(runtime));
    let session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    (home, session)
}

/// What one run of the view binary without a terminal printed and how it
/// exited.
pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
}

/// Runs the view binary with `args` and no terminal, its sessions under
/// `runtime` and `home` as the home directory, killed at [`BUDGET`].
pub fn run_view(runtime: &Path, home: &Path, args: &[&str]) -> Ran {
    run_view_in(runtime, home, args, &[])
}

/// [`run_view`] with `env` set on view's environment.
pub fn run_view_in(
    runtime: &Path,
    home: &Path,
    args: &[&str],
    env: &[(&str, &std::ffi::OsStr)],
) -> Ran {
    let mut view = Command::new(env!("CARGO_BIN_EXE_view"));
    for name in super::view_variables() {
        view.env_remove(name);
    }
    let child = view
        .args(args)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_STATE_HOME", state_home(runtime))
        .env("HOME", home)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let Ok(output) = rx.recv_timeout(host_deadline(BUDGET)) else {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
        panic!("view {args:?} did not exit");
    };
    let output = output.unwrap();
    Ran {
        code: output.status.code(),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        err: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

impl Launch {
    /// `view args` with no terminal, beside this launch's sessions.
    pub fn run_cli(&self, args: &[&str]) -> Ran {
        run_view(self.runtime.path(), self.home.path(), args)
    }

    /// Edits unsaved text into the session, then detaches from it.
    pub fn detach_unsaved(&mut self) {
        self.edit_unsaved();
        self.detach();
    }

    pub fn detach(&mut self) {
        self.type_keys(":View session detach\r");
        assert_eq!(self.exit_code(), 0, "a detach is a clean exit");
    }

    /// Types `:restart` over unsaved text, which nvim refuses with `E37`,
    /// and asserts the server `pid` still runs.
    pub fn refused_restart(&mut self, pid: u32) {
        self.edit_unsaved();
        self.type_keys(":restart\r");
        self.assert_shows("E37");
        assert!(
            running_process(pid),
            "the refused restart stopped the server"
        );
    }

    /// After [`refused_restart`](Self::refused_restart): a detach exits 0
    /// with its note, and the server `pid` keeps the text.
    pub fn detach_after_a_refused_restart(&mut self, name: &str, pid: u32, address: &str) {
        self.detach();
        self.assert_shows(&format!("view: detached from session '{name}'"));
        assert!(running_process(pid), "the server stopped with view");
        assert_eq!(
            super::try_remote_expr(address, "getline(1)").as_deref(),
            Some("unsaved SESSION MARKER")
        );
    }

    /// After [`refused_restart`](Self::refused_restart): writes the text
    /// and types `:restart` again, which nvim then performs, and view shows
    /// the restarted server.
    pub fn restart_after_a_refused_one(
        &mut self,
        guard: &mut ServerGuard,
        address: &str,
        pid: u32,
    ) {
        self.type_keys(":w notes.txt\r");
        let _ = self.restarted(guard, address, pid);
        self.type_keys("ggIagain \x1b");
        self.assert_shows("again SESSION MARKER");
    }

    /// Types `:restart`, asserts the server at `address` then answers from
    /// a pid other than `pid`, which `guard` stops, and returns that pid
    /// once view is attached to the restarted server and shows it.
    pub fn restarted(&mut self, guard: &mut ServerGuard, address: &str, pid: u32) -> u32 {
        let before = attached(address);
        self.type_keys(":restart\r");
        let mut new = None;
        assert!(
            eventually(|| {
                new = super::pid_at(address).filter(|new| *new != pid);
                new.is_some()
            }),
            "the second restart left the server:\n{}",
            self.session.screen()
        );
        let new = new.unwrap_or(pid);
        guard.note(new);
        let _ = assert_attached_anew(address, before, &mut self.session);
        self.assert_shows(MARKER);
        new
    }
}

/// Asserts `ran` failed with status 1 and the one line `line` on stderr.
pub fn assert_refused(ran: &Ran, line: &str) {
    assert_eq!(ran.code, Some(1), "stderr: {}", ran.err);
    assert_eq!(ran.err, format!("view: {line}\n"));
    assert_eq!(ran.out, "");
}
