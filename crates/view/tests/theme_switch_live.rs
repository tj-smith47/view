//! A theme switcher retheming a running view from outside it.
//!
//! A switcher reaches every editor it knows through the editor's own server
//! and runs `:colorscheme` there. This drives the view binary in a pty, finds
//! its engine's server the way a switcher would, changes the colorscheme from
//! a separate `nvim --server` process, and holds the result to a second view
//! launched cold on the new scheme.
//!
//! Unix only: the engine listens on a socket under the runtime directory,
//! which is a named pipe on Windows that no directory listing finds, and the
//! engine's parent is read through `ps`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;
use view_oracle::pty::FRAME_END;
use view_oracle::PtySession;
use view_test_support::reap::Stray;
use view_test_support::{host_deadline, ScratchDir};

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// The buffer line the fixture writes at `VimEnter`, after it has recorded
/// the engine's address, so a screen showing it is a session whose address
/// file is complete.
const MARKER: &str = "THEME SWITCH MARKER";

/// The scheme the running view starts on, and the one the switcher applies.
const BEFORE: &str = "habamax";
const AFTER: &str = "blue";

/// The branch each launch's working directory is checked out on. view shows
/// the branch in the frame's bottom border once a `git` it starts at launch
/// answers, which can be after the scheme is cached, so the chrome a launch
/// settles on is read once this label is in it.
const BRANCH: &str = "theme-switch";

/// How long a launch may take to reach the marker.
const STARTUP_BUDGET: Duration = Duration::from_secs(20);

/// How long the switch may take to reach the screen and the theme cache.
const SWITCH_BUDGET: Duration = Duration::from_secs(10);

/// How long to wait for the frame a cached scheme is painted in before the
/// screen is taken as already showing it. Ending this wait asserts nothing:
/// a screen read too early fails the checks that follow, it never passes them.
const SETTLE_WINDOW: Duration = Duration::from_millis(500);

/// How long the outside `nvim --server` client may run before it is killed.
const CLIENT_BUDGET: Duration = Duration::from_secs(10);

/// Enough to hold the whole session, startup frames included, so the replay
/// starts from an empty terminal and every frame it rebuilds is complete.
const RAW_LIMIT: usize = 8 << 20;

/// One launch: its scratch home, its pty session and the engine it started.
struct Launch {
    home: ScratchDir,
    runtime: ScratchDir,
    session: PtySession,
}

/// What the fixture's `VimEnter` recorded about the engine.
struct EngineFacts {
    servername: String,
    run_dir: String,
    pid: u32,
}

/// A guard killing the engine on drop while its command line still names
/// its socket. The engine runs in a session of its own, so the group kill
/// the pty session sends view does not reach it.
fn engine_guard(engine: &EngineFacts) -> Stray {
    Stray::new(engine.pid, engine.servername.as_str())
}

/// The config line that applies `scheme`.
fn colorscheme(scheme: &str) -> String {
    format!("vim.cmd.colorscheme(\"{scheme}\")\n")
}

/// A config that runs `head`, then records the engine at `VimEnter`.
fn init_lua(head: &str, out: &Path) -> String {
    format!(
        r#"{head}vim.api.nvim_create_autocmd("VimEnter", {{ once = true, callback = function()
  vim.fn.writefile({{ vim.v.servername, vim.fn.stdpath("run"), tostring(vim.fn.getpid()) }}, "{out}")
  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "{MARKER}" }})
end }})
"#,
        out = out.display()
    )
}

/// Starts the view binary on a config that runs `head` first, with every
/// root it writes under a scratch directory of its own, the runtime
/// directory included, so the server listing below finds this launch's
/// engine and nobody else's. It runs in that directory, a repository on
/// [`BRANCH`], so the branch label it shows is the same on every host.
fn launch(label: &str, head: &str) -> Launch {
    let home = ScratchDir::new(label).unwrap();
    let runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
    let init = home.join("init.lua");
    std::fs::write(&init, init_lua(head, &home.join("vimenter.txt"))).unwrap();
    let status = Command::new("git")
        .current_dir(home.path())
        .args(["init", "-q", "-b", BRANCH])
        .status()
        .expect("git is on PATH for this test's own setup");
    assert!(
        status.success(),
        "git init failed in {}",
        home.path().display()
    );
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_view"));
    cmd.cwd(home.path());
    cmd.args(["--tier", "full", "-u"]);
    cmd.arg(&init);
    for (name, dir) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        let path = home.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        cmd.env(name, path);
    }
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    let mut session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    session.record_raw_output_up_to(RAW_LIMIT);
    session.set_bracketed_frames(true);
    Launch {
        home,
        runtime,
        session,
    }
}

impl Launch {
    fn wait_started(&mut self) -> EngineFacts {
        assert!(
            self.session.wait_for(MARKER, host_deadline(STARTUP_BUDGET)),
            "the session never reached the fixture's marker; screen:\n{}",
            self.session.screen()
        );
        let text = std::fs::read_to_string(self.home.join("vimenter.txt")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let [servername, run_dir, pid] = lines[..] else {
            panic!("the fixture's VimEnter record is malformed: {text:?}");
        };
        EngineFacts {
            servername: servername.to_string(),
            run_dir: run_dir.to_string(),
            pid: pid.parse().unwrap(),
        }
    }
}

/// The one theme cache file view keeps under `home`'s state root, if it has
/// written it.
fn theme_cache(home: &Path) -> Option<String> {
    let entries = std::fs::read_dir(home.join("state").join("view")).ok()?;
    let paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("theme-"))
        })
        .collect();
    let [path] = &paths[..] else {
        return None;
    };
    std::fs::read_to_string(path).ok()
}

/// The parent of `pid`, through `ps`.
fn parent_of(pid: u32) -> Option<u32> {
    let out = Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Whether `pid` is a process that has not exited, through `ps`: a zombie
/// has exited, its parent just has not reaped it yet.
fn running_process(pid: u32) -> bool {
    Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| {
            let stat = String::from_utf8_lossy(&out.stdout);
            !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
        })
}

/// Every server a switcher finds under `runtime`: what its glob of nvim's
/// default addresses, `nvim.*.0`, matches.
fn servers_under(runtime: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(runtime) else {
        return Vec::new();
    };
    let mut found: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("nvim.") && name.ends_with(".0")
        })
        .map(|entry| entry.path().display().to_string())
        .collect();
    found.sort();
    found
}

/// Runs `nvim --server address --remote-expr expr` from a separate process
/// and returns what it printed. Killed and reaped at [`CLIENT_BUDGET`].
fn remote_expr(address: &str, expr: &str) -> String {
    let mut child = Command::new("nvim")
        .args(["--server", address, "--remote-expr", expr])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the nvim client starts");
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut out, mut err) = (String::new(), String::new());
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
        let _ = tx.send((out, err));
    });
    let answer = rx.recv_timeout(host_deadline(CLIENT_BUDGET));
    if answer.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().expect("the nvim client is reaped");
    let (out, err) =
        answer.unwrap_or_else(|_| panic!("`nvim --server {address}` did not answer {expr}"));
    assert!(
        status.success(),
        "`{expr}` over {address} failed: {status}\n{out}{err}"
    );
    out
}

/// Blocks on `session`'s output until `ready` holds, re-checking at each
/// chunk view writes and at least every few milliseconds, so a condition on
/// something besides the screen (another launch, a file) is seen once the
/// screen has gone quiet too.
fn wait_until(
    session: &mut PtySession,
    budget: Duration,
    mut ready: impl FnMut(&mut PtySession) -> bool,
) -> bool {
    let deadline = Instant::now() + host_deadline(budget);
    loop {
        if ready(session) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let mut first = true;
        let _ = session.wait_for_screen(remaining.min(Duration::from_millis(50)), |_| {
            !std::mem::take(&mut first)
        });
    }
}

/// Blocks until a frame `session` wrote ends with the [`BRANCH`] label in
/// its bottom border, failing the test if none does within the launch's
/// budget.
fn wait_for_branch(session: &mut PtySession) {
    let shown = session.wait_for_frame(host_deadline(STARTUP_BUDGET), |screen, _| {
        screen
            .rows(0, COLS)
            .nth(usize::from(ROWS - 2))
            .is_some_and(|row| row.contains(BRANCH))
    });
    assert!(
        shown,
        "the launch never showed its branch; screen:\n{}",
        session.screen()
    );
}

/// How many frames `stream` closes.
fn frame_ends(stream: &[u8]) -> usize {
    stream
        .windows(FRAME_END.len())
        .filter(|window| *window == FRAME_END)
        .count()
}

/// The chrome of the first frame in `stream`, drawn before view had any
/// scheme's colours.
fn first_frame_chrome(stream: &[u8]) -> Vec<(String, Style)> {
    let mut parser = vt100::Parser::new(ROWS, COLS, 0);
    let end = stream
        .windows(FRAME_END.len())
        .position(|window| window == FRAME_END)
        .map_or(stream.len(), |at| at + FRAME_END.len());
    parser.process(&stream[..end]);
    chrome(parser.screen())
}

/// One cell's style: what a theme decides about it, its text aside.
type Style = (vt100::Color, vt100::Color, bool, bool, bool, bool);

/// The cells the switch has to move as one: view's frame around the window
/// (the top and bottom border rows and the screen's top and bottom rows), its
/// left and right edges down every row, and the first text column beside
/// them. The notification view raises at launch sits inside the window and
/// out of every sampled cell.
fn chrome_cells(cols: u16, rows: u16) -> Vec<(u16, u16)> {
    let mut cells = Vec::new();
    for row in 0..rows {
        let edge = row < 2 || row + 2 >= rows;
        for col in 0..cols {
            if edge || col < 3 || col + 2 >= cols {
                cells.push((row, col));
            }
        }
    }
    cells
}

fn style_sample(screen: &vt100::Screen, cells: &[(u16, u16)]) -> Vec<Style> {
    cells
        .iter()
        .map(|&(row, col)| {
            screen.cell(row, col).map_or(
                (
                    vt100::Color::Default,
                    vt100::Color::Default,
                    false,
                    false,
                    false,
                    false,
                ),
                |cell| {
                    (
                        cell.fgcolor(),
                        cell.bgcolor(),
                        cell.bold(),
                        cell.italic(),
                        cell.underline(),
                        cell.inverse(),
                    )
                },
            )
        })
        .collect()
}

/// The text and style of each chrome cell, for the differential against the
/// cold launch.
fn chrome(screen: &vt100::Screen) -> Vec<(String, Style)> {
    let cells = chrome_cells(COLS, ROWS);
    let styles = style_sample(screen, &cells);
    cells
        .iter()
        .zip(styles)
        .map(|(&(row, col), style)| {
            let text = screen
                .cell(row, col)
                .map_or_else(String::new, |cell| cell.contents().to_string());
            (text, style)
        })
        .collect()
}

/// Where a judged frame's chrome parts from both schemes: how many cells
/// wear each, and the first few that wear the old one or neither.
fn describe(cells: &[(u16, u16)], sample: &[Style], before: &[Style], after: &[Style]) -> String {
    let (mut old, mut new, mut strays) = (0, 0, Vec::new());
    for (i, style) in sample.iter().enumerate() {
        if *style == after[i] {
            new += 1;
        } else {
            if *style == before[i] {
                old += 1;
            }
            strays.push(format!("{:?} {style:?}", cells[i]));
        }
    }
    strays.truncate(6);
    format!(
        "{new} cells in the new scheme, {old} in the old, {} in neither; first strays: {strays:?}",
        sample.len() - new - old
    )
}

/// The frames in `stream` that end after byte `from` and whose chrome is
/// neither `before` nor `after` style for style: a frame that drew part of
/// the chrome in the old theme and part in the new.
///
/// With `arrived`, the text each chrome cell settles on, a cell showing other
/// text is left out of its frame's judgment: what it holds has not arrived
/// yet (the branch label waits on a `git` the editor starts at launch), and
/// a cell is in one scheme or the other only beside the text it settles on.
///
/// The stream is replayed from its first byte into a `cols`x`rows` terminal
/// and sampled at each [`FRAME_END`], so a frame that redraws only the cells
/// that changed is judged on the screen it leaves, which is what a person
/// sees. Returns each offending frame's index among the frames judged.
fn mixed_frames(
    stream: &[u8],
    from: usize,
    cols: u16,
    rows: u16,
    before: &[Style],
    after: &[Style],
    arrived: Option<&[String]>,
) -> (usize, Vec<(usize, String)>) {
    let cells = chrome_cells(cols, rows);
    let mut parser = vt100::Parser::new(rows, cols, 0);
    let mut start = 0;
    let mut judged = 0;
    let mut mixed = Vec::new();
    while let Some(at) = stream[start..]
        .windows(FRAME_END.len())
        .position(|window| window == FRAME_END)
    {
        let end = start + at + FRAME_END.len();
        parser.process(&stream[start..end]);
        start = end;
        if end <= from {
            continue;
        }
        let mut sample = style_sample(parser.screen(), &cells);
        if let Some(arrived) = arrived {
            for (i, &(row, col)) in cells.iter().enumerate() {
                let text = parser.screen().cell(row, col).map(vt100::Cell::contents);
                if text != Some(arrived[i].as_str()) {
                    sample[i] = after[i];
                }
            }
        }
        if sample != before && sample != after {
            mixed.push((judged, describe(&cells, &sample, before, after)));
        }
        judged += 1;
    }
    (judged, mixed)
}

/// Where the first frame of `stream` that draws the tile frame's top-left
/// corner, `corner`, starts. The launch frames from there on are judged.
/// The ones before it show nvim's window grid at the size it started with,
/// before view's frame has room around it, and wear no frame to judge.
fn first_framed(stream: &[u8], cols: u16, rows: u16, corner: &str) -> Option<usize> {
    let mut parser = vt100::Parser::new(rows, cols, 0);
    let mut start = 0;
    while let Some(at) = stream[start..]
        .windows(FRAME_END.len())
        .position(|window| window == FRAME_END)
    {
        let end = start + at + FRAME_END.len();
        parser.process(&stream[start..end]);
        if parser
            .screen()
            .cell(1, 1)
            .is_some_and(|cell| cell.contents() == corner)
        {
            return Some(start);
        }
        start = end;
    }
    None
}

/// Waits until `session` shows its branch and has then written no frame for
/// [`SETTLE_WINDOW`], and returns the chrome it then shows: what a launch or
/// a switch settled on.
fn settled_chrome(session: &mut PtySession) -> Vec<(String, Style)> {
    wait_for_branch(session);
    let deadline = Instant::now() + host_deadline(SWITCH_BUDGET);
    loop {
        let seen = frame_ends(session.raw_output());
        let wrote = wait_until(session, SETTLE_WINDOW, |session| {
            frame_ends(session.raw_output()) > seen
        });
        if !wrote || Instant::now() >= deadline {
            return session.with_screen(chrome);
        }
    }
}

/// The styles of `chrome`'s cells, which is what a frame is judged on.
fn styles(chrome: &[(String, Style)]) -> Vec<Style> {
    chrome.iter().map(|(_, style)| *style).collect()
}

/// The frames of `launch`'s stream, from the first one that draws the tile
/// frame's corner as `settled` draws it, whose chrome is not `settled`'s
/// where it shows `settled`'s text.
fn mixed_launch_frames(
    launch: &mut Launch,
    settled: &[(String, Style)],
) -> (usize, Vec<(usize, String)>) {
    let corner = chrome_cells(COLS, ROWS)
        .iter()
        .position(|&cell| cell == (1, 1))
        .map(|at| settled[at].0.clone())
        .expect("the frame's corner is a sampled cell");
    let stream = launch.session.raw_output().to_vec();
    let from = first_framed(&stream, COLS, ROWS, &corner).expect("the launch never drew its frame");
    let arrived: Vec<String> = settled.iter().map(|(text, _)| text.clone()).collect();
    let settled = styles(settled);
    mixed_frames(
        &stream,
        from,
        COLS,
        ROWS,
        &settled,
        &settled,
        Some(&arrived),
    )
}

#[test]
fn an_outside_colorscheme_change_rethemes_a_running_view() {
    let mut running = launch("theme-switch-running", &colorscheme(BEFORE));
    let mut cold = launch("theme-switch-cold", &colorscheme(AFTER));
    let engine = running.wait_started();
    let view_pid = running.session.pid().expect("view's pid");
    let _engine_guard = engine_guard(&engine);
    let cold_engine = cold.wait_started();
    let _cold_guard = engine_guard(&cold_engine);

    // the address a switcher finds: the only default address under this
    // launch's runtime directory, named for the engine's pid and leading to
    // the socket in the directory named for view's own pid, served by an
    // engine view itself started
    let runtime = running.runtime.path().display().to_string();
    assert_eq!(
        engine.run_dir, runtime,
        "stdpath('run') is not the runtime directory view was given"
    );
    assert_eq!(
        engine.servername,
        format!("{runtime}/view/{view_pid}.0/nvim.sock"),
        "the engine's server is not in the directory view owns"
    );
    let default_address = format!("{runtime}/nvim.{}.0", engine.pid);
    assert_eq!(
        servers_under(running.runtime.path()),
        vec![default_address.clone()],
        "a switcher's glob of the runtime directory finds more or less than this engine"
    );
    assert_eq!(
        remote_expr(&default_address, "getpid()").trim(),
        engine.pid.to_string(),
        "the engine at the default address is not the one view started"
    );
    assert_eq!(
        parent_of(engine.pid),
        Some(view_pid),
        "the engine at that address is not view's child"
    );

    // the scheme the running view settled on: view caches a scheme once its
    // colours are applied and paints them in the same loop pass, so the
    // screen is read after the cache exists and after the frame that pass
    // owes, if it had not already been written
    let home = running.home.path().to_path_buf();
    assert!(
        wait_until(&mut running.session, STARTUP_BUDGET, |_| theme_cache(&home)
            .is_some()),
        "the running view never cached its launch scheme"
    );
    let cache_before = theme_cache(&home).unwrap_or_default();
    let cached_at = running.session.raw_output().len();
    let _ = wait_until(&mut running.session, SETTLE_WINDOW, |session| {
        frame_ends(&session.raw_output()[cached_at..]) > 0
    });
    wait_for_branch(&mut running.session);
    let switch_at = running.session.raw_output().len();
    let before_chrome = running.session.with_screen(chrome);
    assert_ne!(
        before_chrome,
        first_frame_chrome(running.session.raw_output()),
        "the running view still shows the chrome it drew before any scheme was applied"
    );

    let addresses = servers_under(running.runtime.path());
    for address in &addresses {
        remote_expr(address, &format!("execute('colorscheme {AFTER}')"));
    }

    // the cold launch has settled once it has cached the scheme it applied;
    // the running view has settled once its chrome is the cold launch's
    let settled = wait_until(&mut running.session, SWITCH_BUDGET, |session| {
        if theme_cache(&cold.home).is_none() {
            return false;
        }
        let want = cold.session.with_screen(chrome);
        want != before_chrome && session.with_screen(chrome) == want
    });
    let after_chrome = cold.session.with_screen(chrome);
    assert!(
        settled,
        "the running view never drew the chrome a cold `{AFTER}` launch draws\nrunning:\n{}\ncold:\n{}",
        running.session.screen(),
        cold.session.screen()
    );
    assert_ne!(
        before_chrome, after_chrome,
        "the two schemes draw the same chrome, so this test reads nothing"
    );

    // nothing restarted
    assert!(running_process(view_pid), "view exited during the switch");
    assert_eq!(
        remote_expr(&engine.servername, "getpid()").trim(),
        engine.pid.to_string(),
        "a different engine answers at the address after the switch"
    );
    assert_eq!(
        parent_of(engine.pid),
        Some(view_pid),
        "the engine is no longer view's child"
    );

    // the cache now holds what a cold launch on the new scheme writes
    let mut cache_after = String::new();
    let rewritten = wait_until(&mut running.session, SWITCH_BUDGET, |_| {
        let (Some(mine), Some(theirs)) = (theme_cache(&running.home), theme_cache(&cold.home))
        else {
            return false;
        };
        cache_after = mine;
        cache_after == theirs
    });
    assert!(
        rewritten && cache_after != cache_before,
        "the theme cache was not rewritten to the `{AFTER}` theme\nbefore:\n{cache_before}\nafter:\n{cache_after}"
    );

    // smoothness: every frame view wrote from the switch on shows the chrome
    // wholly in one scheme or wholly in the other. The three judgments are
    // reported together, so one run says which of them mixed
    let mut mixes = Vec::new();
    let before_styles = styles(&before_chrome);
    let after_styles = styles(&after_chrome);
    let stream = running.session.raw_output().to_vec();
    let (judged, mixed) = mixed_frames(
        &stream,
        switch_at,
        COLS,
        ROWS,
        &before_styles,
        &after_styles,
        None,
    );
    assert!(judged > 0, "no frame was written after the switch");
    if !mixed.is_empty() {
        mixes.push(format!(
            "of the {judged} frames written after the outside switch, these drew the chrome in neither scheme alone: {mixed:#?}"
        ));
    }

    // a launch: from the first frame that draws the tile frame, every frame
    // the cold launch wrote wears the scheme's chrome whole
    let (judged, mixed) = mixed_launch_frames(&mut cold, &after_chrome);
    assert!(judged > 0, "no launch frame drew the frame");
    if !mixed.is_empty() {
        mixes.push(format!(
            "of the {judged} launch frames from the first framed one, these drew part of the chrome outside `{AFTER}`: {mixed:#?}"
        ));
    }

    // a `:colorscheme` typed inside view: the line is entered and drawn,
    // and every frame from the keypress that runs it is one scheme whole
    let line = format!(":colorscheme {BEFORE}");
    running.session.send(line.as_bytes()).unwrap();
    assert!(
        running
            .session
            .wait_for(&line, host_deadline(SWITCH_BUDGET)),
        "the typed command line never showed; screen:\n{}",
        running.session.screen()
    );
    let entered_at = running.session.raw_output().len();
    running.session.send(b"\r").unwrap();
    let typed_back = wait_until(&mut running.session, SWITCH_BUDGET, |session| {
        session.with_screen(chrome) == before_chrome
    });
    assert!(
        typed_back,
        "the typed `:colorscheme {BEFORE}` never drew the chrome the running view started in\n{}",
        running.session.screen()
    );
    let stream = running.session.raw_output().to_vec();
    let (judged, mixed) = mixed_frames(
        &stream,
        entered_at,
        COLS,
        ROWS,
        &after_styles,
        &before_styles,
        None,
    );
    assert!(judged > 0, "no frame was written after the typed command");
    if !mixed.is_empty() {
        mixes.push(format!(
            "of the {judged} frames written after the typed command, these drew the chrome in neither scheme alone: {mixed:#?}"
        ));
    }
    assert!(mixes.is_empty(), "{}", mixes.join("\n"));
}

/// A config that sets no colorscheme launches in nvim's default one, and
/// from the first frame that draws the tile frame every frame wears the
/// chrome the launch settles on: the accent the frame keeps is there from
/// that first frame.
#[test]
fn a_launch_with_no_colorscheme_draws_its_frame_in_one_scheme_from_the_first() {
    let mut plain = launch("theme-launch-plain", "");
    let engine = plain.wait_started();
    let _guard = engine_guard(&engine);
    let settled = settled_chrome(&mut plain.session);
    let (judged, mixed) = mixed_launch_frames(&mut plain, &settled);
    assert!(judged > 0, "no launch frame drew the frame");
    assert!(
        mixed.is_empty(),
        "of the {judged} launch frames from the first framed one, these drew the chrome unlike the settled launch: {mixed:#?}"
    );
}

/// A user `ColorScheme` handler that clears `Normal`'s background, the way a
/// transparent terminal setup does, is part of the scheme view paints: the
/// launch and an outside switch each draw it whole, with no frame showing
/// the scheme's own background under the chrome first.
#[test]
fn a_user_colorscheme_handler_is_painted_with_the_scheme_it_follows() {
    let transparent = "vim.api.nvim_create_autocmd(\"ColorScheme\", { callback = function()\n  vim.cmd(\"hi Normal guibg=NONE\")\nend })\n";
    let mut running = launch(
        "theme-user-handler",
        &format!("{transparent}{}", colorscheme(BEFORE)),
    );
    let mut cold = launch(
        "theme-user-handler-cold",
        &format!("{transparent}{}", colorscheme(AFTER)),
    );
    let engine = running.wait_started();
    let _engine_guard = engine_guard(&engine);
    let cold_engine = cold.wait_started();
    let _cold_guard = engine_guard(&cold_engine);

    let mut mixes = Vec::new();
    let before = settled_chrome(&mut running.session);
    let (judged, mixed) = mixed_launch_frames(&mut running, &before);
    assert!(judged > 0, "no launch frame drew the frame");
    if !mixed.is_empty() {
        mixes.push(format!(
            "of the {judged} launch frames from the first framed one, these drew the chrome unlike the settled launch: {mixed:#?}"
        ));
    }

    let after = settled_chrome(&mut cold.session);
    assert_ne!(
        styles(&before),
        styles(&after),
        "the two schemes draw the same chrome, so this test reads nothing"
    );
    let switch_at = running.session.raw_output().len();
    remote_expr(
        &engine.servername,
        &format!("execute('colorscheme {AFTER}')"),
    );
    let settled = wait_until(&mut running.session, SWITCH_BUDGET, |session| {
        session.with_screen(chrome) == after
    });
    assert!(
        settled,
        "the running view never drew the chrome a cold `{AFTER}` launch with the same handler draws\nrunning:\n{}\ncold:\n{}",
        running.session.screen(),
        cold.session.screen()
    );
    let stream = running.session.raw_output().to_vec();
    let (judged, mixed) = mixed_frames(
        &stream,
        switch_at,
        COLS,
        ROWS,
        &styles(&before),
        &styles(&after),
        None,
    );
    assert!(judged > 0, "no frame was written after the switch");
    if !mixed.is_empty() {
        mixes.push(format!(
            "of the {judged} frames written after the outside switch, these drew the chrome in neither scheme alone: {mixed:#?}"
        ));
    }
    assert!(mixes.is_empty(), "{}", mixes.join("\n"));
}

#[cfg(test)]
mod checker {
    use super::*;

    const W: u16 = 8;
    const H: u16 = 6;

    /// One whole frame painting every cell: the chrome cells in
    /// `chrome_bg`, the rest in black, inside one synchronized update.
    fn frame(chrome_bg: impl Fn(u16, u16) -> (u8, u8, u8)) -> Vec<u8> {
        let cells = chrome_cells(W, H);
        let mut out = b"\x1b[?2026h".to_vec();
        for row in 0..H {
            for col in 0..W {
                let (r, g, b) = if cells.contains(&(row, col)) {
                    chrome_bg(row, col)
                } else {
                    (0, 0, 0)
                };
                out.extend_from_slice(
                    format!("\x1b[{};{}H\x1b[48;2;{r};{g};{b}m ", row + 1, col + 1).as_bytes(),
                );
            }
        }
        out.extend_from_slice(FRAME_END);
        out
    }

    fn sample_of(stream: &[u8]) -> Vec<Style> {
        let mut parser = vt100::Parser::new(H, W, 0);
        parser.process(stream);
        style_sample(parser.screen(), &chrome_cells(W, H))
    }

    fn judged_and_mixed(
        stream: &[u8],
        from: usize,
        before: &[Style],
        after: &[Style],
    ) -> (usize, Vec<usize>) {
        let (judged, mixed) = mixed_frames(stream, from, W, H, before, after, None);
        (judged, mixed.into_iter().map(|(frame, _)| frame).collect())
    }

    const OLD: (u8, u8, u8) = (28, 28, 28);
    const NEW: (u8, u8, u8) = (0, 0, 135);

    #[test]
    fn a_frame_drawing_part_of_the_chrome_in_each_scheme_is_reported() {
        let old = frame(|_, _| OLD);
        let new = frame(|_, _| NEW);
        let mixed = frame(|row, _| if row < H / 2 { NEW } else { OLD });
        let before = sample_of(&old);
        let after = sample_of(&new);

        let clean = [old.clone(), new.clone(), new.clone()].concat();
        assert_eq!(
            judged_and_mixed(&clean, old.len(), &before, &after),
            (2, vec![]),
            "a switch drawn whole in one frame is not a mix"
        );

        let planted = [old.clone(), mixed, new].concat();
        assert_eq!(
            judged_and_mixed(&planted, old.len(), &before, &after),
            (2, vec![0]),
            "the frame drawing the top half new and the bottom half old is a mix"
        );
    }

    #[test]
    fn a_launch_is_judged_from_its_first_frame_drawing_the_corner() {
        let unframed = frame(|_, _| NEW);
        let mut framed = frame(|_, _| NEW);
        let close = framed.len() - FRAME_END.len();
        framed.splice(close..close, b"\x1b[2;2H\xe2\x94\x8c".iter().copied());
        let stream = [unframed.clone(), framed].concat();
        assert_eq!(
            first_framed(&stream, W, H, "\u{250c}"),
            Some(unframed.len()),
            "the frame drawing the corner is the first judged"
        );
        assert_eq!(first_framed(&unframed, W, H, "\u{250c}"), None);
    }

    #[test]
    fn a_launch_cell_is_judged_only_beside_the_text_it_settles_on() {
        let settled_frame = frame(|_, _| NEW);
        let mut parser = vt100::Parser::new(H, W, 0);
        parser.process(&settled_frame);
        let arrived: Vec<String> = chrome_cells(W, H)
            .iter()
            .map(|&(row, col)| {
                parser
                    .screen()
                    .cell(row, col)
                    .map_or_else(String::new, |cell| cell.contents().to_string())
            })
            .collect();
        let settled = sample_of(&settled_frame);
        let with_cell = |text: &str| {
            let mut planted = frame(|_, _| NEW);
            let close = planted.len() - FRAME_END.len();
            let (r, g, b) = OLD;
            let cell = format!("\x1b[1;2H\x1b[48;2;{r};{g};{b}m{text}");
            planted.splice(close..close, cell.bytes());
            [planted, settled_frame.clone()].concat()
        };
        let judge = |stream: &[u8]| {
            let (judged, mixed) = mixed_frames(stream, 0, W, H, &settled, &settled, Some(&arrived));
            (
                judged,
                mixed
                    .into_iter()
                    .map(|(frame, _)| frame)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            judge(&with_cell("X")),
            (2, vec![]),
            "a cell still showing text the launch replaces is not a mix"
        );
        assert_eq!(
            judge(&with_cell(" ")),
            (2, vec![0]),
            "a cell showing its settled text in another scheme is a mix"
        );
    }

    #[test]
    fn frames_before_the_switch_are_not_judged() {
        let old = frame(|_, _| OLD);
        let startup = frame(|_, _| (9, 9, 9));
        let new = frame(|_, _| NEW);
        let before = sample_of(&old);
        let after = sample_of(&new);
        let stream = [startup.clone(), old, new].concat();
        let from = stream.len() - frame(|_, _| NEW).len();
        assert_eq!(
            judged_and_mixed(&stream, from, &before, &after),
            (1, vec![]),
            "the startup frame ahead of the switch is neither scheme and is not judged"
        );
    }
}
