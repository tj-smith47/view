//! The terminal's focus reports in a running view: nvim fires `FocusGained`
//! and `FocusLost`, reads a file changed elsewhere again on the gain, and
//! takes neither report as keys.
//!
//! Each test drives the view binary in a pty on a config that logs each
//! focus autocommand with the mode it fired in, writes the report's bytes
//! to the pty the way a terminal does, and reads the log, the screen and
//! the engine's own answers over its socket.
//!
//! Unix only: the engine answers on a Unix socket.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{try_remote_expr, view_command, wait_until};
use view_oracle::PtySession;
use view_test_support::reap::Stray;
use view_test_support::{settle_mtime, ScratchDir};

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// The line the fixture writes at `VimEnter`.
const MARKER: &str = "FOCUS MARKER";

/// How long a launch, an answer to a report or an exit may take.
const BUDGET: Duration = Duration::from_secs(20);

/// The terminal's report that view's window gained focus.
const GAINED: &str = "\x1b[I";

/// The terminal's report that view's window lost focus.
const LOST: &str = "\x1b[O";

/// One launch: its pty session, a guard on every server listening in its
/// runtime directory, its scratch home and its runtime directory.
struct Launch {
    session: PtySession,
    servers: Stray,
    home: ScratchDir,
    _runtime: ScratchDir,
}

/// A config that shows [`MARKER`] in an unnamed buffer, records the
/// engine's address at `VimEnter`, appends `G` or `L` and the mode to `log`
/// at each focus autocommand, and logs `M` and the mode at `,z`. A half
/// typed mapping waits for its next key however long that takes, so no
/// step depends on `'timeoutlen'`.
fn init_lua(address: &Path, log: &Path) -> String {
    format!(
        r#"vim.o.swapfile = false
vim.o.timeout = false
local function logged(letter)
  return function()
    vim.fn.writefile({{ letter .. vim.api.nvim_get_mode().mode }}, "{log}", "a")
  end
end
vim.api.nvim_create_autocmd("FocusGained", {{ callback = logged("G") }})
vim.api.nvim_create_autocmd("FocusLost", {{ callback = logged("L") }})
vim.keymap.set("n", ",z", logged("M"))
vim.api.nvim_create_autocmd("VimEnter", {{ once = true, callback = function()
  if vim.fn.argc() == 0 then
    vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "{MARKER}" }})
    vim.bo.modified = false
  end
  vim.fn.writefile({{ vim.v.servername }}, "{address}.part")
  vim.fn.rename("{address}.part", "{address}")
end }})
"#,
        log = log.display(),
        address = address.display()
    )
}

/// Starts the view binary outside tmux with every root it writes under
/// scratch directories of its own, editing `file` when one is given, with
/// every byte it writes recorded.
fn launch(label: &str, file: Option<&Path>) -> Launch {
    let home = ScratchDir::new(label).unwrap();
    let runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
    let init = home.join("init.lua");
    std::fs::write(
        &init,
        init_lua(&home.join("address.txt"), &home.join("focus.log")),
    )
    .unwrap();
    let mut cmd = view_command(&home, &init);
    if let Some(file) = file {
        cmd.arg(file);
    }
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    cmd.env_remove("TMUX");
    cmd.env_remove("TMUX_PANE");
    let servers = Stray::holding_dir(runtime.path());
    let mut session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    // `view_command` runs view on the full tier, which brackets every frame
    // whatever the terminal answers
    session.set_bracketed_frames(true);
    session.record_raw_output();
    Launch {
        session,
        servers,
        home,
        _runtime: runtime,
    }
}

impl Launch {
    /// Waits for the session to show `text` and returns its engine's
    /// address.
    fn started(&mut self, text: &str) -> String {
        self.assert_shows(text);
        let record = self.home.join("address.txt");
        assert!(
            wait_until(&mut self.session, BUDGET, |_| record.exists()),
            "the session never recorded its engine; screen:\n{}",
            self.session.screen()
        );
        let _ = self.servers.held();
        std::fs::read_to_string(&record).unwrap().trim().to_owned()
    }

    fn send(&mut self, bytes: &str) {
        self.session.send(bytes.as_bytes()).unwrap();
    }

    fn assert_shows(&mut self, text: &str) {
        let shown = wait_until(&mut self.session, BUDGET, |session| {
            session.screen().contains(text)
        });
        assert!(
            shown,
            "the screen never showed {text:?}:\n{}",
            self.session.screen()
        );
    }

    /// The focus autocommands logged so far, one entry each.
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.home.join("focus.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Waits until the log holds exactly `want`.
    fn assert_logged(&mut self, want: &[&str]) {
        let log = self.home.join("focus.log");
        let logged = || -> Vec<String> {
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        };
        let reached = wait_until(&mut self.session, BUDGET, |_| logged() == want);
        assert!(
            reached,
            "the focus log is {:?}, not {want:?}; screen:\n{}",
            self.log(),
            self.session.screen()
        );
    }

    /// Quits view with `:qa!` and waits for it to exit.
    fn quit(&mut self) {
        self.send("\x1b:qa!\r");
        self.assert_exited();
    }

    fn assert_exited(&mut self) {
        assert!(
            self.session
                .wait_for_exit(view_test_support::host_deadline(BUDGET))
                .is_some(),
            "view did not exit; screen:\n{}",
            self.session.screen()
        );
    }
}

/// What the engine at `address` answers `expr` with.
fn answer(address: &str, expr: &str) -> String {
    try_remote_expr(address, expr).unwrap_or_else(|| panic!("the engine never answered {expr}"))
}

/// Waits until the engine at `address` answers `expr` with `want`. A report
/// written straight behind a key reaches nvim's event queue while the key
/// is still in its input buffer, and one behind a lone `ESC` is read with
/// it, so each test waits for nvim to have taken the keys before it.
fn settle(view: &mut Launch, address: &str, expr: &str, want: &str) {
    let reached = wait_until(&mut view.session, BUDGET, |_| {
        try_remote_expr(address, expr).as_deref() == Some(want)
    });
    assert!(
        reached,
        "{expr} is {:?}, not {want:?}; screen:\n{}",
        try_remote_expr(address, expr),
        view.session.screen()
    );
}

/// Where `needle` first starts in `haystack`.
fn first(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|at| at == needle)
}

/// Where `needle` last starts in `haystack`.
fn last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|at| at == needle)
}

/// A file outside the folder view runs in, holding `original text`, older
/// than a write made after this returns, and the scratch directory it is
/// in.
fn outside_file(label: &str) -> (ScratchDir, PathBuf) {
    let dir = ScratchDir::new(label).unwrap();
    let path = dir.path().join("elsewhere.txt");
    std::fs::write(&path, "original text\n").unwrap();
    settle_mtime();
    (dir, path)
}

#[test]
fn a_focus_report_fires_its_autocommand_once() {
    let mut view = launch("focus-autocmd", None);
    let _ = view.started(MARKER);
    view.send(GAINED);
    view.assert_logged(&["Gn"]);
    view.send(LOST);
    view.assert_logged(&["Gn", "Ln"]);
    // a key typed behind the reports is answered after them, so nothing
    // more is on its way to the log once it shows
    view.send("ggIafter \x1b");
    view.assert_shows(&format!("after {MARKER}"));
    assert_eq!(view.log(), ["Gn", "Ln"]);
    view.quit();
}

#[test]
fn a_file_changed_elsewhere_is_read_again_on_the_focus_gain() {
    let (_dir, path) = outside_file("focus-elsewhere");
    let mut view = launch("focus-reload", Some(&path));
    let address = view.started("original text");
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    view.send(LOST);
    view.assert_logged(&["Ln"]);
    assert_eq!(
        answer(&address, "getline(1)"),
        "original text",
        "nothing reads the file while view is not looked at"
    );
    view.send(GAINED);
    view.assert_shows("changed elsewhere");
    assert_eq!(answer(&address, "getline(1)"), "changed elsewhere");
    assert_eq!(answer(&address, "&modified"), "0");
    view.quit();
}

/// A word of view's own question about a buffer with unsaved text whose
/// file changed that nvim's question does not use. One word, since the
/// question wraps wherever the path's length puts the break.
const QUESTION: &str = "discard";

/// A view editing a file outside its folder with unsaved text in the
/// buffer, the file changed since, and the engine's address.
fn unsaved_over_a_changed_file(label: &str) -> (Launch, String, ScratchDir, PathBuf) {
    let (dir, path) = outside_file(label);
    let mut view = launch(label, Some(&path));
    let address = view.started("original text");
    view.send("ggIunsaved \x1b");
    settle(
        &mut view,
        &address,
        "mode(1) . getline(1)",
        "nunsaved original text",
    );
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    (view, address, dir, path)
}

/// Waits for view's question to leave the screen.
fn assert_answered(view: &mut Launch) {
    let gone = wait_until(&mut view.session, BUDGET, |session| {
        !session.screen().contains(QUESTION)
    });
    assert!(gone, "the question stayed:\n{}", view.session.screen());
}

/// No file watcher runs here, so the gain alone finds the change. nvim's
/// own question would hold every other request until a key answered it;
/// view's holds nothing, so the engine answers a second client meanwhile.
#[test]
fn unsaved_text_over_a_file_changed_elsewhere_gets_views_question_and_is_kept() {
    let (mut view, address, _dir, _path) = unsaved_over_a_changed_file("focus-unsaved");
    view.send(GAINED);
    view.assert_shows(QUESTION);
    assert_eq!(answer(&address, "mode(1)"), "n", "nvim waits on nothing");
    assert!(!view.session.screen().contains("W12"));
    view.send("k");
    assert_answered(&mut view);
    assert_eq!(answer(&address, "getline(1)"), "unsaved original text");
    assert_eq!(answer(&address, "&modified"), "1");
    assert_eq!(view.log(), ["Gn"]);
    view.quit();
}

#[test]
fn answering_reload_reads_the_changed_file_over_the_unsaved_text() {
    let (mut view, address, _dir, _path) = unsaved_over_a_changed_file("focus-discard");
    view.send(GAINED);
    view.assert_shows(QUESTION);
    view.send("r");
    settle(&mut view, &address, "getline(1)", "changed elsewhere");
    assert_eq!(answer(&address, "&modified"), "0");
    view.quit();
}

/// `l` is the key nvim's own question takes as "Load File". Typed behind
/// the report it is the motion it always is, and the unsaved text stays.
#[test]
fn a_key_typed_straight_behind_the_gain_answers_no_question() {
    let (mut view, address, _dir, _path) = unsaved_over_a_changed_file("focus-typed");
    view.send(&format!("{GAINED}l"));
    let settled = wait_until(&mut view.session, BUDGET, |session| {
        session.screen().contains(QUESTION)
            || try_remote_expr(&address, "getline(1)").as_deref() == Some("changed elsewhere")
    });
    assert!(settled, "{}", view.session.screen());
    assert_eq!(answer(&address, "getline(1)"), "unsaved original text");
    assert_eq!(answer(&address, "&modified"), "1");
    assert_eq!(
        answer(&address, "col('.')"),
        "9",
        "the key moved the cursor"
    );
    view.assert_shows(QUESTION);
    view.send("k");
    assert_answered(&mut view);
    view.quit();
}

/// Reading a pipe nothing writes to never returns, so a path that became
/// one is left alone and the editor goes on taking keys.
#[test]
fn a_file_replaced_by_a_pipe_leaves_the_editor_answering() {
    let (_dir, path) = outside_file("focus-pipe");
    let mut view = launch("focus-pipe", Some(&path));
    let address = view.started("original text");
    std::fs::remove_file(&path).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo refused to create the pipe");
    view.send(GAINED);
    view.assert_logged(&["Gn"]);
    view.send("ggIstill here \x1b");
    view.assert_shows("still here original text");
    assert_eq!(answer(&address, "&modified"), "1");
    view.quit();
}

/// A buffer with nothing unsaved is read again whatever `autoread` says,
/// which is what the file watcher's check does with one.
#[test]
fn a_file_changed_elsewhere_is_read_again_with_autoread_off() {
    let (_dir, path) = outside_file("focus-noautoread");
    let mut view = launch("focus-noautoread", Some(&path));
    let address = view.started("original text");
    view.send(":set noautoread\r");
    settle(&mut view, &address, "&autoread", "0");
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    view.send(GAINED);
    view.assert_shows("changed elsewhere");
    assert_eq!(answer(&address, "&modified"), "0");
    assert!(!view.session.screen().contains("W11"));
    view.quit();
}

#[test]
fn a_focus_report_types_nothing_in_any_mode() {
    let mut view = launch("focus-modes", None);
    let address = view.started(MARKER);
    let line = "mode(1) . getline(1)";
    // insert mode: the reports land between typed text and stay out of it
    view.send("ggOabc");
    settle(&mut view, &address, line, "iabc");
    view.send(GAINED);
    view.assert_logged(&["Gi"]);
    view.send(LOST);
    view.assert_logged(&["Gi", "Li"]);
    view.send("def\x1b");
    settle(&mut view, &address, line, "nabcdef");
    // an operator waiting for its motion still takes the motion
    view.send("Ione two \x1b");
    settle(&mut view, &address, line, "none two abcdef");
    view.send("0d");
    settle(&mut view, &address, "mode(1)", "no");
    view.send(GAINED);
    view.assert_logged(&["Gi", "Li", "Gno"]);
    view.send("w");
    settle(&mut view, &address, line, "ntwo abcdef");
    // a mapping half typed still completes, and nvim fires the autocommand
    // once the mapping has: it takes no call while it waits for the
    // mapping's next key. Read off the log, since nvim stops answering a
    // second client that asks while a mapping waits
    view.send(",");
    view.send(LOST);
    view.send("z");
    view.assert_logged(&["Gi", "Li", "Gno", "Mn", "Ln"]);
    // a command line being typed keeps its text and runs as typed
    view.send(":let g:typed = 'a");
    settle(
        &mut view,
        &address,
        "mode(1) . getcmdline()",
        "clet g:typed = 'a",
    );
    view.send(GAINED);
    view.assert_logged(&["Gi", "Li", "Gno", "Mn", "Ln", "Gc"]);
    view.send("b'\r");
    settle(&mut view, &address, "get(g:, 'typed', '')", "ab");
    // a count typed across a report is one count, and nvim fires the
    // autocommand once the counted command has started, in whichever mode
    // that command has reached
    view.send("2");
    view.send(LOST);
    view.send("ix\x1b");
    settle(&mut view, &address, line, "nxxtwo abcdef");
    let log = view.home.join("focus.log");
    let entries = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
    };
    assert!(
        wait_until(&mut view.session, BUDGET, |_| entries() == 7),
        "{:?}",
        view.log()
    );
    assert!(view.log()[6].starts_with('L'), "{:?}", view.log());
    view.quit();
}

#[test]
fn a_focus_report_reaches_no_program_in_a_terminal_buffer_as_keys() {
    let mut view = launch("focus-terminal", None);
    let address = view.started(MARKER);
    view.send(":terminal cat\r");
    settle(&mut view, &address, "mode(1) . &buftype", "ntterminal");
    view.send("iab");
    settle(&mut view, &address, "mode(1) . getline(1)", "tab");
    view.send(GAINED);
    view.assert_logged(&["Gt"]);
    view.send(LOST);
    view.assert_logged(&["Gt", "Lt"]);
    view.send("c\r");
    // the line as typed, then the line `cat` wrote back
    settle(&mut view, &address, "join(getline(1, 2), '|')", "abc|abc");
    view.send("\x1c\x0e");
    settle(&mut view, &address, "mode(1)", "nt");
    view.quit();
}

/// A `:restart` keeps the terminal, so its reports go to the engine that
/// replaced the one they were asked for under.
#[test]
fn a_restarted_engine_is_told_of_the_next_focus_change() {
    let mut view = launch("focus-restart", None);
    let old = view.started(MARKER);
    let old_pid = answer(&old, "getpid()");
    std::fs::remove_file(view.home.join("address.txt")).unwrap();
    view.send(":restart\r");
    let new = view.started(MARKER);
    settle(&mut view, &new, "mode(1)", "n");
    assert_ne!(answer(&new, "getpid()"), old_pid, "the engine was replaced");
    assert_eq!(view.log(), Vec::<String>::new(), "nothing is replayed");
    view.send(GAINED);
    view.assert_logged(&["Gn"]);
    view.quit();
}

#[test]
fn focus_reports_are_asked_for_at_launch_and_given_up_at_exit() {
    let mut view = launch("focus-bytes", None);
    let _ = view.started(MARKER);
    view.quit();
    let raw = view.session.raw_output().to_vec();
    let on = first(&raw, b"\x1b[?1004h").expect("view never asked for focus reports");
    let screen = first(&raw, b"\x1b[?1049h").expect("view entered the alternate screen");
    assert!(screen < on, "nvim asks once it is on the alternate screen");
    let off = last(&raw, b"\x1b[?1004l").expect("view left focus reports on");
    let back = last(&raw, b"\x1b[?1049l").expect("view left the alternate screen");
    assert!(on < off && off < back, "on {on}, off {off}, back {back}");
}

/// `<C-z>` suspends view. The pty has no shell to stop it for, so it
/// takes the terminal back at once: the reports are given up for the
/// suspend and asked for again after it, and one sent then reaches nvim.
#[test]
fn focus_reports_are_given_up_for_a_suspend_and_asked_for_again_after_it() {
    const ON: &[u8] = b"\x1b[?1004h";
    const OFF: &[u8] = b"\x1b[?1004l";
    let mut view = launch("focus-suspend", None);
    let _ = view.started(MARKER);
    view.send("\x1a");
    let asked_again = wait_until(&mut view.session, BUDGET, |session| {
        let raw = session.raw_output();
        let Some(on) = first(raw, ON) else {
            return false;
        };
        let Some(off) = first(&raw[on..], OFF) else {
            return false;
        };
        first(&raw[on + off..], ON).is_some()
    });
    assert!(
        asked_again,
        "no ask, give-up, ask in order; screen:\n{}",
        view.session.screen()
    );
    view.send(GAINED);
    view.assert_logged(&["Gn"]);
    view.quit();
}

/// A gain marks the screen for one paint pass, in every terminal. With
/// nothing changed on it, that pass and the autocommand's write nothing.
#[test]
fn a_focus_change_with_nothing_changed_writes_no_bytes() {
    let mut view = launch("focus-bytes-idle", None);
    let address = view.started(MARKER);
    view.send(GAINED);
    view.assert_logged(&["Gn"]);
    view.send("ggIx\x1b");
    settle(
        &mut view,
        &address,
        "mode(1) . getline(1)",
        &format!("nx{MARKER}"),
    );
    // nvim answers the settle once it has taken `<Esc>`, and the text was on
    // screen from the insert on: the frame that takes the mode word off the
    // tile's edge and steps its position back to `1:1` can come after both,
    // and its first cells can satisfy the screen while its tail is unread
    let left_insert =
        view.session
            .wait_for_frame(view_test_support::host_deadline(BUDGET), |screen, _| {
                let screen = screen.contents();
                screen.contains(&format!("x{MARKER}"))
                    && !screen.contains("INSERT")
                    && screen.contains(" 1:1 ")
            });
    assert!(
        left_insert,
        "the screen never left insert mode:\n{}",
        view.session.screen()
    );
    let before = view.session.raw_output().len();
    view.send(LOST);
    view.assert_logged(&["Gn", "Ln"]);
    view.send(GAINED);
    view.assert_logged(&["Gn", "Ln", "Gn"]);
    // the check behind the gain is answered before this request is
    settle(&mut view, &address, "mode(1)", "n");
    let written = view.session.raw_output()[before..].to_vec();
    assert!(
        written.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&written)
    );
    view.quit();
}

#[test]
fn focus_reports_are_given_up_when_view_is_ended_by_a_signal() {
    let mut view = launch("focus-signal", None);
    let _ = view.started(MARKER);
    let pid = view.session.pid().unwrap();
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status();
    view.assert_exited();
    let raw = view.session.raw_output().to_vec();
    let on = first(&raw, b"\x1b[?1004h").expect("view never asked for focus reports");
    let off = last(&raw, b"\x1b[?1004l").expect("view left focus reports on");
    assert!(on < off, "on {on}, off {off}");
}
