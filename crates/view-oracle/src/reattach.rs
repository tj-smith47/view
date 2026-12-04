//! A session view reached again against one that never left: the same keys
//! typed into two view processes, one of them detached and reattached (or
//! restarted) partway, and everything a person sees held equal.
//!
//! Each side is the view binary in a pty of its own, with a home, a runtime
//! directory and a state home of its own, so the two servers share no
//! socket, swap file or session. What is compared at each settle point:
//!
//! - every listed buffer's name, lines and modified flag, and the tab
//!   pages, window layouts, cursors, view tops and closed folds, read from
//!   each server over its socket;
//! - nvim's own screen, cell by cell through `screenstring()`, which no
//!   part of view draws;
//! - the terminal view drew, cell by cell, and its cursor.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;
use view_test_support::reap::Stray;
use view_test_support::{host_deadline, ScratchDir};

use crate::compat::CompatSession;
use crate::testenv;

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// How long a launch, a reattach or a settle may take.
const BUDGET: Duration = Duration::from_secs(20);

/// How long a terminal must write nothing to count as settled.
const QUIET: Duration = Duration::from_millis(300);

/// The detachable session every test names.
const NAME: &str = "work";

/// The file each side opens, in a home of its own.
const FILE: &str = "notes.txt";

/// The config every side reads, with the status and tab lines a person's
/// config commonly turns on, which view's own setup replaces.
const INIT: &str =
    "vim.o.number = true\nvim.o.swapfile = true\nvim.o.laststatus = 2\nvim.o.showtabline = 2\n";

/// The keys typed before the reattach: a vertical split, a closed fold, an
/// unsaved non-ASCII line, a second tab page with a split and unsaved text
/// of its own, and the cursor left on the wrapped long line in the other
/// window of the first tab page.
const BEFORE: &[&str] = &[
    ":vsplit\r",
    ":4,8fold\r",
    "ggOunsaved Grüße ✓ 日本\x1b",
    ":tabnew other.txt\r",
    ":split\r",
    "itab two, unsaved\x1b",
    "gt",
    "\x17l",
    "13G60|",
];

/// The keys typed after the reattach: an edit in the window the cursor was
/// left in, the fold opened in one window and a new one closed in the
/// other, the second tab page's text changed, and the cursor moved again.
const AFTER: &[&str] = &[
    "Aafter é\x1b",
    "\x17h",
    "zR",
    ":20,24fold\r",
    "gt",
    "\x17jGo¡second! ✓\x1b",
    "gT",
    "30G8|",
];

/// The lines of [`FILE`]: a long line that wraps at [`COLS`], a non-ASCII
/// line, and enough lines to fold and to scroll.
fn file_text() -> String {
    let mut lines: Vec<String> = (1..=40).map(|n| format!("line {n}")).collect();
    lines[12] = format!("long {}", "wrapping words ".repeat(18));
    lines[14] = String::from("Grüße, naïve café 日本語 ✓");
    lines.join("\n") + "\n"
}

/// The view binary, built from this tree once per test process.
fn view_bin() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let release = !cfg!(debug_assertions);
            let mut args = vec!["build", "-p", "view", "--bin", "view"];
            if release {
                args.push("--release");
            }
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| String::from("cargo"));
            let status =
                testenv::spawning(|| Command::new(cargo).args(&args).status()).expect("cargo runs");
            assert!(status.success(), "cargo {args:?} failed");
            crate::target_root()
                .join(if release { "release" } else { "debug" })
                .join("view")
        })
        .clone()
}

/// The committed `ssh` stand-in that also serves `-L` forwards.
fn forward_fixture() -> PathBuf {
    crate::workspace_root()
        .join("scripts")
        .join("test-fixtures")
        .join("fake-ssh-forward")
}

/// The far host of a remote side: the directory `ssh` resolves to the
/// fixture in, the far runtime directory and the file each forward appends
/// its pid to.
struct Far {
    bin: ScratchDir,
    runtime: ScratchDir,
}

impl Far {
    fn new(label: &str) -> Self {
        let bin = ScratchDir::new(&format!("{label}-bin")).unwrap();
        std::os::unix::fs::symlink(forward_fixture(), bin.join("ssh")).unwrap();
        let runtime = ScratchDir::for_sockets(&format!("{label}-far")).unwrap();
        Self { bin, runtime }
    }

    fn forwards(&self) -> PathBuf {
        self.bin.join("forwards")
    }

    /// The pids every forward so far recorded.
    fn forward_pids(&self) -> Vec<u32> {
        std::fs::read_to_string(self.forwards())
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }
}

/// Kills, when the test ends on any path, every server this side's probes
/// have reported and the one its session's pid file names, while its
/// command line still names the session's socket, since a detachable or
/// restarted server is no child of the pty and outlives its process group.
#[derive(Default)]
struct ServerGuard {
    socket: String,
    seen: Vec<Stray>,
    /// Read at the drop, so a server no probe reached before a failure is
    /// still stopped.
    pid_file: PathBuf,
}

impl ServerGuard {
    fn on(socket: &Path) -> Self {
        Self {
            socket: socket.display().to_string(),
            seen: Vec::new(),
            pid_file: socket.with_extension("pid"),
        }
    }

    fn note(&mut self, pid: u32) {
        if !self.seen.iter().any(|stray| stray.pid() == Some(pid)) {
            self.seen.push(Stray::new(pid, self.socket.as_str()));
        }
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let named = std::fs::read_to_string(&self.pid_file)
            .ok()
            .and_then(|text| text.trim().parse().ok());
        if let Some(pid) = named {
            self.note(pid);
        }
    }
}

/// One side of a comparison: its directories, its running view, and the
/// guard over the servers it reached.
struct Side {
    label: &'static str,
    home: ScratchDir,
    runtime: ScratchDir,
    far: Option<Far>,
    view: Option<CompatSession>,
    // declared after `view`, so the server outlives the pty's own teardown
    guard: ServerGuard,
    /// Every server listening under this side's runtime directories, the
    /// one a `:restart` starts before any probe reaches it included.
    _under: Vec<Stray>,
}

impl Side {
    fn new(label: &'static str, remote: bool) -> Self {
        let home = ScratchDir::for_sockets(label).unwrap();
        let runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
        std::fs::write(home.join("init.lua"), INIT).unwrap();
        std::fs::create_dir_all(home.join("work")).unwrap();
        std::fs::write(home.join("work").join(FILE), file_text()).unwrap();
        let far = remote.then(|| Far::new(label));
        let under = std::iter::once(&runtime)
            .chain(far.as_ref().map(|far| &far.runtime))
            .map(|dir| Stray::holding_dir(dir.path()))
            .collect();
        let mut side = Self {
            label,
            home,
            runtime,
            far,
            view: None,
            guard: ServerGuard::default(),
            _under: under,
        };
        side.guard = ServerGuard::on(&side.socket());
        side
    }

    fn state_home(&self) -> PathBuf {
        self.runtime.join("state")
    }

    /// The socket the session's server listens on, on whichever host runs
    /// it.
    fn socket(&self) -> PathBuf {
        match &self.far {
            Some(far) => far.runtime.join("state"),
            None => self.state_home(),
        }
        .join("view")
        .join("sessions")
        .join(format!("{NAME}.sock"))
    }

    /// Starts view with `flags` in this side's `work` directory.
    fn launch(&mut self, flags: &[&str], sock: PathBuf) {
        self.view = None;
        let mut cmd = CommandBuilder::new(view_bin());
        cmd.args(flags);
        cmd.arg("-u");
        cmd.arg(self.home.join("init.lua"));
        cmd.cwd(self.home.join("work"));
        let mut path = std::ffi::OsString::new();
        if let Some(far) = &self.far {
            path.push(far.bin.path());
            path.push(":");
        }
        path.push(std::env::var_os("PATH").unwrap_or_default());
        cmd.env("PATH", path);
        for (name, dir) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            let dir = self.home.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            cmd.env(name, dir);
        }
        cmd.env("XDG_RUNTIME_DIR", self.runtime.path());
        cmd.env("XDG_STATE_HOME", self.state_home());
        if let Some(far) = &self.far {
            cmd.env("FAKE_SSH_FAR_RUNTIME", far.runtime.path());
            cmd.env("FAKE_SSH_FAR_STATE", far.runtime.join("state"));
            cmd.env("FAKE_SSH_FORWARD_PIDS", far.forwards());
        }
        let nvim = PathBuf::from("nvim");
        let view =
            testenv::spawning(|| CompatSession::spawn_configured(cmd, COLS, ROWS, nvim, sock))
                .unwrap();
        self.view = Some(view);
    }

    /// Starts view once on [`FILE`] with no session and quits it, so the
    /// launches this side compares are not its first.
    fn warm(&mut self) {
        let sock = self.socket();
        self.launch(&[FILE], sock);
        assert_shows(self, "line 1");
        self.type_keys(":qa!\r");
        let label = self.label;
        let status = self.view().pty().wait_for_exit(host_deadline(BUDGET));
        let code = status.map(|status| status.exit_code());
        assert_eq!(code, Some(0), "{label}: the first launch quits cleanly");
        self.view = None;
    }

    fn view(&mut self) -> &mut CompatSession {
        self.view.as_mut().expect("a view is running")
    }

    fn type_keys(&mut self, keys: &str) {
        self.view().pty().send(keys.as_bytes()).unwrap();
    }

    /// `expr` evaluated by this side's server, retried until it answers
    /// within [`BUDGET`].
    fn probe(&mut self, expr: &str) -> String {
        let deadline = Instant::now() + host_deadline(BUDGET);
        loop {
            match testenv::spawning(|| self.view().probe(expr)) {
                Ok(answer) => return answer,
                Err(err) if Instant::now() >= deadline => {
                    let screen = self.view().pty().screen();
                    panic!(
                        "{}: the server never answered {expr:?}: {err}\n{screen}",
                        self.label
                    );
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Notes the server's pid for the guard, once it answers.
    fn guard_server(&mut self) {
        let pid = self.probe("getpid()").parse().unwrap();
        self.guard.note(pid);
        // the answering server runs under one of these directories, and
        // view's forward or its engine under the other
        for under in &self._under {
            let _ = under.held();
        }
    }

    /// Types `keys`, then a marker command, and waits until the server has
    /// run the marker and the terminal has gone quiet.
    fn drive(&mut self, keys: &[&str], step: usize) {
        for key in keys {
            self.type_keys(key);
        }
        self.type_keys(&format!(":let g:reattach_step = {step}\r"));
        let label = self.label;
        let deadline = Instant::now() + host_deadline(BUDGET);
        while self.probe("get(g:, 'reattach_step', 0)") != step.to_string() {
            assert!(
                Instant::now() < deadline,
                "{label}: the keys of step {step} never ran:\n{}",
                self.view().pty().screen()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        self.settle();
    }

    /// Waits until the terminal has written nothing for [`QUIET`].
    fn settle(&mut self) {
        let deadline = Instant::now() + host_deadline(BUDGET);
        let pty = self.view().pty();
        loop {
            let before = pty.screen_raw().contents_formatted();
            let moved = pty.wait_for_screen(QUIET, |screen| screen.contents_formatted() != before);
            if !moved {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{}: the terminal never went quiet",
                self.label
            );
        }
    }

    /// Detaches from the session and waits for view to exit cleanly.
    fn detach(&mut self) {
        self.type_keys(":View session detach\r");
        let label = self.label;
        let status = self.view().pty().wait_for_exit(host_deadline(BUDGET));
        let code = status.map(|status| status.exit_code());
        assert_eq!(code, Some(0), "{label}: a detach is a clean exit");
    }

    /// Everything [`compare`] holds equal, read from this side.
    fn capture(&mut self) -> Capture {
        let state = self.probe(STATE_EXPR);
        let nvim_grid = self.probe(SCREEN_EXPR);
        let (term, cursor) = self
            .view()
            .pty()
            .with_screen(|screen| (term_rows(screen), screen.cursor_position()));
        Capture {
            state,
            nvim_grid,
            term,
            cursor,
        }
    }
}

/// The buffers, tab pages, windows, cursors, view tops and closed folds of
/// a server, as one JSON string.
const STATE_EXPR: &str = "json_encode({\
'buffers': map(getbufinfo({'buflisted': 1}), \
{_, b -> [fnamemodify(b.name, ':t'), getbufline(b.bufnr, 1, '$'), b.changed]}), \
'tab': tabpagenr(), \
'win': winnr(), \
'mode': mode(1), \
'tabs': map(range(1, tabpagenr('$')), {_, t -> [winlayout(t), \
map(gettabinfo(t)[0].windows, {_, w -> [fnamemodify(bufname(winbufnr(w)), ':t'), \
getcurpos(w)[1:], getwininfo(w)[0].topline, \
win_execute(w, 'echon filter(range(1, line(\"$\")), \"foldclosed(v:val) == v:val\")')]})]})\
})";

/// nvim's own screen inside each window of the current tab page, every
/// cell through `screenstring()`, one row a line. The cells under no window
/// are left out: view draws its window frames there, and nvim never clears
/// what it last put in them.
const SCREEN_EXPR: &str = "join(map(filter(getwininfo(), {_, w -> w.tabnr == tabpagenr()}), \
{_, w -> join(map(range(w.winrow, w.winrow + w.height - 1), \
{_, r -> join(map(range(w.wincol, w.wincol + w.width - 1), \
{_, c -> screenstring(r, c)}), '')}), \"\\n\")}), \"\\n--\\n\")";

/// What one side shows at a settle point.
struct Capture {
    state: String,
    nvim_grid: String,
    term: Vec<Vec<Cell>>,
    cursor: (u16, u16),
}

/// One terminal cell as a person sees it: its text, with an unwritten cell
/// and a written blank alike, and its colours and styles.
#[derive(Debug, Clone, PartialEq)]
struct Cell {
    text: String,
    fg: vt100::Color,
    bg: vt100::Color,
    styles: [bool; 5],
}

/// Every cell of `screen`, row by row.
fn term_rows(screen: &vt100::Screen) -> Vec<Vec<Cell>> {
    (0..ROWS)
        .map(|row| {
            (0..COLS)
                .filter_map(|col| screen.cell(row, col))
                .map(|cell| Cell {
                    text: match cell.contents() {
                        "" => String::from(" "),
                        text => text.to_owned(),
                    },
                    fg: cell.fgcolor(),
                    bg: cell.bgcolor(),
                    styles: [
                        cell.bold(),
                        cell.italic(),
                        cell.underline(),
                        cell.inverse(),
                        cell.dim(),
                    ],
                })
                .collect()
        })
        .collect()
}

/// Fails with both sides' grids when `left` and `twin` differ in anything
/// [`Capture`] holds.
fn compare(at: &str, left: &Capture, twin: &Capture) {
    let mut found = Vec::new();
    if left.state != twin.state {
        found.push(format!(
            "server state:\n  reattached {}\n  twin       {}",
            left.state, twin.state
        ));
    }
    if left.nvim_grid != twin.nvim_grid {
        found.push(format!(
            "nvim's screen:\n--- reattached\n{}\n--- twin\n{}",
            left.nvim_grid, twin.nvim_grid
        ));
    }
    if left.term != twin.term || left.cursor != twin.cursor {
        found.push(format!(
            "terminal (cursor {:?} against {:?}):\n{}",
            left.cursor,
            twin.cursor,
            grid_diff(&left.term, &twin.term)
        ));
    }
    assert!(
        found.is_empty(),
        "{at}: the reattached session differs from its twin\n{}",
        found.join("\n")
    );
}

/// Both terminals' rows as text, a differing row marked and followed by
/// the cells that differ.
fn grid_diff(left: &[Vec<Cell>], twin: &[Vec<Cell>]) -> String {
    let text = |row: &[Cell]| -> String { row.iter().map(|cell| cell.text.as_str()).collect() };
    let mut out = String::new();
    for (n, (a, b)) in left.iter().zip(twin).enumerate() {
        let mark = if a == b { ' ' } else { '!' };
        out.push_str(&format!("{mark}{n:>3} reattached |{}|\n", text(a)));
        if a == b {
            continue;
        }
        out.push_str(&format!("{mark}{n:>3} twin       |{}|\n", text(b)));
        let cells = a.iter().zip(b).enumerate().filter(|(_, (x, y))| x != y);
        for (col, (x, y)) in cells.take(2) {
            out.push_str(&format!("      col {col}: {x:?} against {y:?}\n"));
        }
    }
    out
}

/// Settles both sides and compares them.
fn compare_sides(at: &str, left: &mut Side, twin: &mut Side) {
    left.settle();
    twin.settle();
    let a = left.capture();
    let b = twin.capture();
    compare(at, &a, &b);
}

/// Drives `keys` into both sides as step `step` and compares them.
fn drive_both(at: &str, keys: &[&str], step: usize, left: &mut Side, twin: &mut Side) {
    left.drive(keys, step);
    twin.drive(keys, step);
    compare_sides(at, left, twin);
}

/// Waits until `side`'s terminal shows `text`.
fn assert_shows(side: &mut Side, text: &str) {
    let label = side.label;
    let pty = side.view().pty();
    assert!(
        pty.wait_for(text, host_deadline(BUDGET)),
        "{label}: the screen never showed {text:?}:\n{}",
        pty.screen()
    );
}

/// Starts and quits view once on each side.
fn warmed(left: &mut Side, twin: &mut Side) {
    // the box naming what the config also draws is shown at a machine's
    // first launch alone, and a reattach is never a first launch
    left.warm();
    twin.warm();
}

/// Starts both sides of a session test with `flags` and drives [`BEFORE`].
fn started(left: &mut Side, twin: &mut Side, flags: &[&str]) {
    warmed(left, twin);
    for side in [&mut *left, &mut *twin] {
        let sock = side.socket();
        side.launch(flags, sock);
        assert_shows(side, "line 1");
        side.guard_server();
    }
    drive_both("before the detach", BEFORE, 1, left, twin);
}

#[test]
fn local_reattach_matches_a_never_detached_twin() {
    let mut left = Side::new("ra-local-left", false);
    let mut twin = Side::new("ra-local-twin", false);
    started(&mut left, &mut twin, &["--session", NAME, FILE]);

    left.detach();
    let sock = left.socket();
    left.launch(&["--connect", NAME], sock);
    left.guard_server();
    compare_sides("after the reattach", &mut left, &mut twin);

    drive_both("after the reattach", AFTER, 2, &mut left, &mut twin);
}

#[test]
fn remote_reattach_matches_a_never_detached_twin() {
    let mut left = Side::new("ra-remote-left", true);
    let mut twin = Side::new("ra-remote-twin", true);
    let flags = ["--remote", "devbox", "--session", NAME, FILE];
    started(&mut left, &mut twin, &flags);

    let far = left.far.as_ref().unwrap();
    let first = far.forward_pids();
    let [forward] = first.as_slice() else {
        panic!("one forward expected: {first:?}");
    };
    let _ = Command::new("kill")
        .args(["-KILL", &forward.to_string()])
        .status();
    let deadline = Instant::now() + host_deadline(BUDGET);
    while left.far.as_ref().unwrap().forward_pids().len() < 2 {
        assert!(Instant::now() < deadline, "no forward was opened again");
        std::thread::sleep(Duration::from_millis(20));
    }
    compare_sides("after the dropped forward", &mut left, &mut twin);

    left.detach();
    let sock = left.socket();
    left.launch(&["--connect", "devbox:work"], sock);
    left.guard_server();
    compare_sides("after the reattach", &mut left, &mut twin);

    drive_both("after the reattach", AFTER, 2, &mut left, &mut twin);
}

#[test]
fn restart_reattach_matches_a_fresh_twin() {
    let mut left = Side::new("ra-restart-left", false);
    let mut twin = Side::new("ra-restart-twin", false);
    warmed(&mut left, &mut twin);
    let flags = ["--session", NAME, FILE];
    let sock = left.socket();
    left.launch(&flags, sock);
    assert_shows(&mut left, "line 1");
    let old = left.probe("getpid()");
    left.guard_server();
    left.drive(BEFORE, 1);
    // `silent`: the write is setup, and its messages are no part of the
    // restart; the twin types none
    left.type_keys(":silent wa\r:restart\r");
    let deadline = Instant::now() + host_deadline(BUDGET);
    loop {
        let pid = left.probe("getpid()");
        left.guard.note(pid.parse().unwrap());
        if pid != old {
            break;
        }
        assert!(Instant::now() < deadline, "the server never restarted");
        std::thread::sleep(Duration::from_millis(20));
    }

    for file in [FILE, "other.txt"] {
        let from = left.home.join("work").join(file);
        std::fs::copy(from, twin.home.join("work").join(file)).unwrap();
    }
    let sock = twin.socket();
    twin.launch(&flags, sock);
    assert_shows(&mut twin, "line 1");
    twin.guard_server();
    // a restart draws the replacement's windows in the dead engine's slots
    // until its own layout settles, for `RESTART_LAYOUT_HOLD` at most, so
    // the screens are held equal once it has
    twin.settle();
    let twin_term = twin.capture().term;
    let hold = view_core::model::RESTART_LAYOUT_HOLD + QUIET;
    let deadline = Instant::now() + host_deadline(hold);
    while left.capture().term != twin_term && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    compare_sides("after the restart", &mut left, &mut twin);

    drive_both("after the restart", BEFORE, 1, &mut left, &mut twin);
    drive_both("after the restart", AFTER, 2, &mut left, &mut twin);
}
