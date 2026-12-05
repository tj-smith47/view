//! Two views attached to one detachable session's server: each keeps what
//! it installed there while the other comes and goes, and a quit in either
//! ends the session.
//!
//! Unix only, as `sessions_live.rs` is: a session's server answers on a
//! Unix socket.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;
use std::time::Duration;

mod common;

use common::sessions::{
    beside, dirs, eventually, init_lua, launch, launch_with, running_process, Launch, ServerGuard,
    BUDGET, MARKER, PICKER,
};
use common::{try_remote_expr, wait_until};
use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

/// A session `work` with its own view, and a second view attached beside it
/// with `--connect`, both showing the buffer. The guard is first, so it
/// runs after both views are dropped.
struct Two {
    guard: ServerGuard,
    pid: u32,
    first: Launch,
    _home: ScratchDir,
    second: PtySession,
}

impl Two {
    fn start(label: &str) -> Self {
        Self::start_with(label, &init_lua())
    }

    /// [`start`](Self::start) with `config` as the first view's config.
    fn start_with(label: &str, config: &str) -> Self {
        let (home, runtime) = dirs(label);
        let mut guard = ServerGuard::new(runtime.path(), "work");
        let mut first = launch_with(home, runtime, &["--session", "work"], ".", config);
        first.assert_shows(MARKER);
        first.assert_shows("╰ 1:1 ");
        let pid = guard.pid().unwrap();
        let (_home, second) = beside(first.runtime.path(), &format!("{label}-2"), &["--connect"]);
        let mut two = Self {
            guard,
            pid,
            first,
            _home,
            second,
        };
        two.second_shows(MARKER);
        assert!(two.uis_become(2), "the second view did not attach");
        assert!(
            eventually(|| two
                .expr("exists('#view_colon_map_' . g:view_channels[-1])")
                .as_deref()
                == Some("1")),
            "the second view never registered its keys"
        );
        two
    }

    fn address(&self) -> String {
        self.first.address("work")
    }

    fn expr(&self, expr: &str) -> Option<String> {
        try_remote_expr(&self.address(), expr)
    }

    fn uis_become(&self, count: usize) -> bool {
        let wanted = count.to_string();
        eventually(|| self.expr("len(nvim_list_uis())").as_deref() == Some(wanted.as_str()))
    }

    fn second_shows(&mut self, text: &str) {
        assert!(
            wait_until(&mut self.second, BUDGET, |s| s.screen().contains(text)),
            "the second view never showed {text:?}:\n{}",
            self.second.screen()
        );
    }

    /// The second view's exit code, once it has exited.
    fn second_exit_code(&mut self) -> u32 {
        let status = self.second.wait_for_exit(host_deadline(BUDGET));
        let screen = self.second.screen();
        status
            .unwrap_or_else(|| panic!("the second view did not exit; screen:\n{screen}"))
            .exit_code()
    }

    /// `keys` typed in the first view open the picker there, and the second
    /// view's screen never shows it.
    fn first_alone_opens(&mut self, keys: &str) {
        opens_alone(&mut self.first.session, &mut self.second, keys);
    }

    /// The first view, left alone on the server, acts on an invocation no
    /// key of its own preceded, and on its own key.
    fn assert_left_alone_acts(&mut self) {
        assert_eq!(
            self.expr("execute('View picker files')").as_deref(),
            Some("")
        );
        self.first.assert_shows(PICKER);
        self.first.type_keys("\x1b");
        assert!(
            wait_until(&mut self.first.session, BUDGET, |s| !s
                .screen()
                .contains(PICKER)),
            "the picker never closed:\n{}",
            self.first.session.screen()
        );
        self.first.type_keys("\\ff");
        self.first.assert_shows(PICKER);
    }

    /// What view installed on the server for every view is still there.
    fn assert_shared_state_kept(&self) {
        assert_eq!(self.expr("exists('g:view')").as_deref(), Some("1"));
        assert_ne!(
            self.expr("maparg('\\ff', 'n')").as_deref().unwrap_or(""),
            "",
            "view's keys went with the other view"
        );
    }

    /// The server is gone, and its socket and pid file with it.
    fn assert_session_over(&self) {
        assert!(
            eventually(|| !running_process(self.pid)),
            "the server outlived the quit"
        );
        assert!(
            eventually(|| !self.first.socket("work").exists()),
            "the socket was left"
        );
        assert!(
            eventually(|| !self.guard.pid_file.exists()),
            "the pid file was left"
        );
    }
}

#[test]
fn a_quit_after_the_second_view_detaches_ends_the_session() {
    let mut two = Two::start("shared-detach-second");
    two.second.send(b":detach\r").unwrap();
    assert_eq!(two.second_exit_code(), 0, "a detach is a clean exit");
    assert!(two.uis_become(1), "the second view did not leave");
    two.assert_shared_state_kept();
    two.first.type_keys(":qa!\r");
    assert_eq!(two.first.exit_code(), 0, "a quit is a clean exit");
    two.assert_session_over();
}

#[test]
fn a_quit_in_the_first_view_ends_the_session_for_both() {
    let mut two = Two::start("shared-quit-first");
    two.first.type_keys(":qa!\r");
    assert_eq!(two.first.exit_code(), 0, "a quit is a clean exit");
    // the server announces its quit to every view attached, so the second
    // view ends as the one that typed it does, printing nothing
    assert_eq!(two.second_exit_code(), 0, "{}", two.second.screen());
    assert_eq!(
        two.second.screen().trim(),
        "",
        "the second view printed a line on a quit"
    );
    two.assert_session_over();
}

#[test]
fn a_killed_second_view_leaves_the_first_its_session() {
    let mut two = Two::start("shared-kill-second");
    let pid = two.second.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    assert!(two.uis_become(1), "the killed view was not dropped");
    two.assert_shared_state_kept();
    two.first.type_keys("ggIfirst \x1b");
    two.first.assert_shows("first SESSION");
    two.first.type_keys(":qa!\r");
    assert_eq!(two.first.exit_code(), 0, "a quit is a clean exit");
    two.assert_session_over();
}

#[test]
fn the_second_view_keeps_the_session_after_the_first_detaches() {
    let mut two = Two::start("shared-detach-first");
    two.first.type_keys(":detach\r");
    assert_eq!(two.first.exit_code(), 0, "a detach is a clean exit");
    assert!(two.uis_become(1), "the first view did not leave");
    two.assert_shared_state_kept();
    two.second.send(b"ggIsecond \x1b").unwrap();
    two.second_shows("second SESSION");
    two.second.send(b":qa!\r").unwrap();
    assert_eq!(two.second_exit_code(), 0, "{}", two.second.screen());
    two.assert_session_over();
}

#[test]
fn a_joining_view_shows_the_other_tab_page_it_switches_to() {
    let (home, runtime) = dirs("shared-tabs");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut first = launch(home, runtime, &["--session", "work"], ".");
    first.assert_shows(MARKER);
    let _ = guard.pid().unwrap();
    first.type_keys(":tabnew\riTAB TWO TEXT\x1b");
    first.assert_shows("TAB TWO TEXT");
    first.type_keys("gt");
    assert!(
        wait_until(&mut first.session, BUDGET, |s| !s
            .screen()
            .contains("TAB TWO TEXT")),
        "the first tab page never came back:\n{}",
        first.session.screen()
    );
    let (_home, mut second) = beside(first.runtime.path(), "shared-tabs-2", &["--connect"]);
    assert!(
        wait_until(&mut second, BUDGET, |s| s.screen().contains(MARKER)),
        "the second view never showed the buffer:\n{}",
        second.screen()
    );
    second.send(b"gt").unwrap();
    assert!(
        wait_until(&mut second, BUDGET, |s| s.screen().contains("TAB TWO TEXT")),
        "the other tab page's text never reached the joining view:\n{}",
        second.screen()
    );
    first.assert_shows("TAB TWO TEXT");
}

/// How long the view that was not typed in is watched for a picker it must
/// never open.
const SETTLE: Duration = Duration::from_secs(2);

/// `keys` typed in `typed` open the picker on its screen while `other`'s
/// screen never shows it, and an `<Esc>` closes it again.
fn opens_alone(typed: &mut PtySession, other: &mut PtySession, keys: &str) {
    typed.send(keys.as_bytes()).unwrap();
    assert!(
        wait_until(typed, BUDGET, |s| s.screen().contains(PICKER)),
        "{keys:?} never opened the picker in the view it was typed in:\n{}\nthe other view:\n{}",
        typed.screen(),
        other.screen()
    );
    assert!(
        !wait_until(other, SETTLE, |s| s.screen().contains(PICKER)),
        "{keys:?} opened the picker in the view it was not typed in:\n{}",
        other.screen()
    );
    typed.send(b"\x1b").unwrap();
    assert!(
        wait_until(typed, BUDGET, |s| !s.screen().contains(PICKER)),
        "the picker never closed:\n{}",
        typed.screen()
    );
}

#[test]
fn a_view_key_acts_only_in_the_view_it_was_typed_in() {
    let mut two = Two::start("shared-key-own");
    two.first_alone_opens("\\ff");
    opens_alone(&mut two.second, &mut two.first.session, "\\ff");
}

#[test]
fn a_view_command_acts_only_in_the_view_it_was_typed_in() {
    let mut two = Two::start("shared-command-own");
    two.first_alone_opens(":View picker files\r");
}

#[test]
fn a_view_key_acts_after_the_view_that_registered_last_detaches() {
    let mut two = Two::start("shared-key-detach");
    two.second.send(b":detach\r").unwrap();
    assert_eq!(two.second_exit_code(), 0, "a detach is a clean exit");
    assert!(two.uis_become(1), "the second view did not leave");
    two.assert_left_alone_acts();
}

#[test]
fn a_view_key_acts_after_the_view_that_registered_last_is_killed() {
    let mut two = Two::start("shared-key-kill");
    let pid = two.second.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    assert!(two.uis_become(1), "the killed view was not dropped");
    two.assert_left_alone_acts();
}

/// Counts, while more than one view is in the record, every delete and
/// every set of a key spelling `ff`, through wrappers around
/// `vim.keymap.del` and `vim.keymap.set` that the registration calls.
const COUNT_KEY_EDITS: &str = "luaeval(\"(function() \
     _G.view_test_dels, _G.view_test_sets = 0, 0 \
     local del, set = vim.keymap.del, vim.keymap.set \
     local function shared() return #(vim.g.view_channels or {}) > 1 end \
     vim.keymap.del = function(mode, lhs, ...) \
       if shared() and lhs:find('ff') then _G.view_test_dels = _G.view_test_dels + 1 end \
       return del(mode, lhs, ...) end \
     vim.keymap.set = function(mode, lhs, ...) \
       if shared() and lhs:find('ff') then _G.view_test_sets = _G.view_test_sets + 1 end \
       return set(mode, lhs, ...) end \
     return 1 end)()\")";

#[test]
fn the_first_views_keys_stay_mapped_while_a_second_view_joins() {
    let (home, runtime) = dirs("shared-join-keys");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut first = launch(home, runtime, &["--session", "work"], ".");
    first.assert_shows(MARKER);
    let _ = guard.pid().unwrap();
    let address = first.address("work");
    assert!(
        eventually(
            || try_remote_expr(&address, "maparg('\\ff', 'n')").is_some_and(|rhs| !rhs.is_empty())
        ),
        "the first view never registered its keys"
    );
    assert_eq!(
        try_remote_expr(&address, COUNT_KEY_EDITS).as_deref(),
        Some("1")
    );
    let (_home, mut second) = beside(first.runtime.path(), "shared-join-keys-2", &["--connect"]);
    let mut absent = 0;
    let registered = eventually(|| {
        if try_remote_expr(&address, "maparg('\\ff', 'n')").is_some_and(|rhs| rhs.is_empty()) {
            absent += 1;
        }
        try_remote_expr(&address, "luaeval('_G.view_test_sets')").is_some_and(|sets| sets != "0")
    });
    assert!(registered, "the second view never registered its keys");
    assert_eq!(absent, 0, "the first view's keys were gone during the join");
    assert_eq!(
        try_remote_expr(&address, "luaeval('_G.view_test_dels')").as_deref(),
        Some("0"),
        "the join removed view's keys while the first view was attached"
    );
    opens_alone(&mut first.session, &mut second, "\\ff");
}

/// Yanks the cursor line to the `+` register and puts it back below in the
/// view `session`, and asserts the line is there twice with no error on
/// screen.
fn assert_clipboard_round_trip(session: &mut PtySession) {
    session.send(b"gg\"+yy\"+p").unwrap();
    assert!(
        wait_until(session, BUDGET, |s| s.screen().matches(MARKER).count() >= 2),
        "the line never came back from the clipboard:\n{}",
        session.screen()
    );
    let screen = session.screen();
    assert!(
        !screen.contains("E5108") && !screen.contains("Error") && !screen.contains("channel"),
        "the clipboard raised an error:\n{screen}"
    );
}

#[test]
fn connect_keeps_the_clipboard_working() {
    let (home, runtime) = dirs("shared-clip-connect");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut first = launch(home, runtime, &["--session", "work"], ".");
    first.assert_shows(MARKER);
    let _ = guard.pid().unwrap();
    first.type_keys("\"+yy");
    first.type_keys(":detach\r");
    assert_eq!(first.exit_code(), 0, "a detach is a clean exit");
    let address = first.address("work");
    assert!(
        eventually(|| try_remote_expr(&address, "exists('g:clipboard')").as_deref() == Some("0")),
        "the last view to leave kept its clipboard provider"
    );
    let (_home, mut second) = beside(
        first.runtime.path(),
        "shared-clip-connect-2",
        &["--connect"],
    );
    assert!(
        wait_until(&mut second, BUDGET, |s| s.screen().contains(MARKER)),
        "the connected view never showed the buffer:\n{}",
        second.screen()
    );
    assert_clipboard_round_trip(&mut second);
}

#[test]
fn a_yank_in_the_second_view_works_after_the_first_left() {
    let mut two = Two::start("shared-clip-second");
    two.first.type_keys(":detach\r");
    assert_eq!(two.first.exit_code(), 0, "a detach is a clean exit");
    assert!(two.uis_become(1), "the first view did not leave");
    assert_clipboard_round_trip(&mut two.second);
}

/// A default session, a view with its own editor, joined by a view through
/// its socket path that leaves by `:detach`, then by one that is killed:
/// each leave keeps the first view's keys and `g:view`, the first view's
/// key still acts there, and its `:qa!` still exits 0.
#[test]
fn connect_by_path_to_a_default_session_keeps_its_keys() {
    let (home, runtime) = dirs("shared-default-path");
    let served = home.join("served");
    let config = format!(
        "{}vim.api.nvim_create_autocmd('VimEnter', {{ once = true, callback = function()\n  \
         vim.fn.writefile({{ vim.v.servername }}, '{}')\nend }})\n",
        common::sessions::init_lua(),
        served.display()
    );
    let mut first = common::sessions::launch_with(home, runtime, &[], ".", &config);
    first.assert_shows(MARKER);
    let mut address = String::new();
    assert!(
        eventually(|| {
            address = std::fs::read_to_string(&served).unwrap_or_default();
            !address.trim().is_empty()
        }),
        "the default session never wrote its address"
    );
    let address = address.trim().to_owned();
    let mapped = || try_remote_expr(&address, "maparg('\\ff', 'n')").is_some_and(|r| !r.is_empty());
    assert!(
        eventually(mapped),
        "the first view never registered its keys"
    );
    let uis = |n: &str| {
        eventually(|| try_remote_expr(&address, "len(nvim_list_uis())").as_deref() == Some(n))
    };
    for (label, killed) in [
        ("shared-default-path-2", false),
        ("shared-default-path-3", true),
    ] {
        let (_home, mut second) = beside(first.runtime.path(), label, &["--connect", &address]);
        assert!(
            wait_until(&mut second, BUDGET, |s| s.screen().contains(MARKER)),
            "the guest never showed the buffer:\n{}",
            second.screen()
        );
        assert!(uis("2"), "the guest did not attach");
        if killed {
            let pid = second.pid().unwrap();
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        } else {
            second.send(b":detach\r").unwrap();
            let status = second.wait_for_exit(host_deadline(BUDGET));
            assert_eq!(status.map(|s| s.exit_code()), Some(0), "the guest's detach");
        }
        assert!(uis("1"), "the guest did not leave");
        assert!(
            mapped(),
            "the guest's leave took the first view's keys (killed: {killed})"
        );
        assert_eq!(
            try_remote_expr(&address, "exists('g:view')").as_deref(),
            Some("1"),
            "the guest's leave unset g:view (killed: {killed})"
        );
    }
    first.type_keys("\\ff");
    first.assert_shows(PICKER);
    first.type_keys("\x1b:qa!\r");
    assert_eq!(first.exit_code(), 0, "the default session's quit is clean");
}

/// A one-pixel PNG.
const PIXEL_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// The character a picture's cells are drawn with.
const PICTURE_CELL: char = '\u{10EEEE}';

/// `typed` opens `file` and shows it in view's picture viewer, with no
/// error on its screen.
fn opens_picture(typed: &mut PtySession, file: &str) {
    typed.send(format!(":e {file}\r").as_bytes()).unwrap();
    assert!(
        wait_until(typed, BUDGET, |s| s.screen().contains(PICTURE_CELL)),
        "the picture never reached the view it was opened in:\n{}",
        typed.screen()
    );
    assert!(
        !typed.screen().contains("Invalid channel"),
        "{}",
        typed.screen()
    );
}

/// A picture opened in one of two views opens in that view's viewer and
/// in no other; after the second view, the last to register the hand-off,
/// leaves, a picture opened in the first still reaches the first.
#[test]
fn a_picture_opens_in_the_view_it_was_opened_in() {
    let mut two = Two::start("shared-open-left");
    for file in ["one.png", "two.png"] {
        std::fs::write(two.first.home.join(file), PIXEL_PNG).unwrap();
    }
    opens_picture(&mut two.first.session, "one.png");
    assert!(
        !wait_until(&mut two.second, SETTLE, |s| s
            .screen()
            .contains(PICTURE_CELL)),
        "the other view opened the picture too:\n{}",
        two.second.screen()
    );
    two.second.send(b":detach\r").unwrap();
    assert_eq!(two.second_exit_code(), 0, "a detach is a clean exit");
    assert!(two.uis_become(1), "the second view did not leave");
    two.first.type_keys("\x1b");
    assert!(
        wait_until(&mut two.first.session, BUDGET, |s| !s
            .screen()
            .contains(PICTURE_CELL)),
        "the viewer never closed:\n{}",
        two.first.session.screen()
    );
    opens_picture(&mut two.first.session, "two.png");
}

/// The notice view raises when something else takes `vim.notify`.
const NOTIFY_TAKEN: &str = "draws the message area";

/// A view joining a server reads the message-area hold the first view put
/// there as view's own and raises no notice for it; once the joining view,
/// the last to set the hold, has left, a plugin taking `vim.notify` is
/// reported to the view that is left.
#[test]
fn the_message_area_hold_reports_to_the_views_attached() {
    let mut two = Two::start("shared-notify-hold");
    assert!(
        !wait_until(&mut two.second, SETTLE, |s| s
            .screen()
            .contains(NOTIFY_TAKEN)),
        "the joining view read view's own hold as a plugin's:\n{}",
        two.second.screen()
    );
    two.second.send(b":detach\r").unwrap();
    assert_eq!(two.second_exit_code(), 0, "a detach is a clean exit");
    assert!(two.uis_become(1), "the second view did not leave");
    assert!(
        !two.first.session.screen().contains(NOTIFY_TAKEN),
        "{}",
        two.first.session.screen()
    );
    assert_eq!(
        two.expr("execute('lua vim.notify = function() end')")
            .as_deref(),
        Some("")
    );
    two.first.assert_shows(NOTIFY_TAKEN);
}

/// A `:restart` typed in one view puts both views on the restarted server,
/// each with the keys and the screen view sets up there. After the
/// `:restart` the session's buffers come back, as in bare nvim of 0.12.6.
#[test]
fn a_restart_in_one_view_restarts_both() {
    let flag = ScratchDir::for_sockets("shared-restart-flag").unwrap();
    let flag = flag.join("restarting");
    // the restarted server's startup waits for both views, so each one's
    // reattach runs before its `VimEnter`. An engine whose `:restart`
    // restores the session loads before.txt again, on either side of that
    // `VimEnter`, so the marker is set again once the session has loaded
    let config = format!(
        "if vim.uv.fs_stat({flag:?}) then\n\
         \x20 vim.wait({}, function() return #vim.api.nvim_list_uis() >= 2 end, 5)\n\
         \x20 vim.api.nvim_create_autocmd('SessionLoadPost', {{ callback = function()\n\
         \x20   vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ {MARKER:?} }})\n\
         \x20   vim.bo.modified = false\n\
         \x20 end }})\n\
         end\n{}",
        host_deadline(BUDGET).as_millis(),
        init_lua()
    );
    let mut two = Two::start_with("shared-restart", &config);
    two.first.type_keys("ggIbefore \x1b:w before.txt\r");
    two.first.assert_shows("before SESSION");
    two.second_shows("before SESSION");
    std::fs::write(&flag, "").unwrap();
    let old = two.pid;
    two.first.type_keys(":restart\r");
    let address = two.address();
    let mut new = None;
    assert!(
        eventually(|| {
            new = common::pid_at(&address).filter(|new| *new != old);
            new.is_some()
        }),
        "the restart left the server"
    );
    two.guard.note(new.unwrap_or(old));
    assert!(
        two.uis_become(2),
        "a view was left off the restarted server"
    );
    for chan in ["g:view_channels[0]", "g:view_channels[1]"] {
        assert!(
            eventually(|| two
                .expr(&format!("exists('#view_colon_map_' . {chan})"))
                .as_deref()
                == Some("1")),
            "the view on {chan} was not set up on the restarted server"
        );
    }
    for (which, screen) in [
        ("first", &mut two.first.session),
        ("second", &mut two.second),
    ] {
        assert!(
            wait_until(screen, BUDGET, |s| {
                let text = s.screen();
                text.contains(MARKER) && !text.contains("before SESSION")
            }),
            "the {which} view never showed the restarted server:\n{}",
            screen.screen()
        );
    }
}

/// Arms a `User ViewBusy` autocommand on the server that waits, inside
/// `vim.wait`, until fewer than two UIs are attached and a key is typed, or
/// `{bound}` milliseconds pass, marking `g:view_busy` 1 on entry and 2 on
/// return, and fires it from a timer so the expression answers first. The
/// key it waits for is read before nvim next waits for one, so no
/// `SafeState` runs between the wait and the key.
const BUSY_AUTOCMD: &str = "luaeval(\"(function() \
     vim.api.nvim_create_autocmd('User', { pattern = 'ViewBusy', callback = function() \
       vim.g.view_busy = 1 \
       vim.wait({bound}, function() \
         return #vim.api.nvim_call_function('nvim_list_uis', {}) < 2 \
           and vim.fn.getchar(1) ~= 0 end, 10) \
       vim.g.view_busy = 2 \
     end }) \
     vim.defer_fn(function() vim.cmd('doautocmd User ViewBusy') end, 0) \
     return 1 end)()\")";

/// nvim drops a UI whose channel closes while an autocommand reaching the
/// event loop runs, and fires no `UILeave` for it, so the record keeps
/// the killed view's channel and the view left is never told it is alone.
/// A key typed in the view left while the record still names the killed
/// view acts, the record is cut on the way, and an invocation no key
/// preceded acts after it.
#[test]
fn a_view_key_acts_after_the_view_that_registered_last_dies_inside_an_autocommand() {
    let mut two = Two::start("shared-key-busy");
    let bound = host_deadline(BUDGET).as_millis().to_string();
    assert_eq!(
        two.expr(&BUSY_AUTOCMD.replace("{bound}", &bound))
            .as_deref(),
        Some("1")
    );
    assert!(
        eventually(|| two.expr("get(g:, 'view_busy', 0)").as_deref() == Some("1")),
        "the autocommand never started"
    );
    let pid = two.second.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    assert!(two.uis_become(1), "the killed view was not dropped");
    assert_eq!(
        two.expr("len(g:view_channels)").as_deref(),
        Some("2"),
        "nvim ran the killed view's UILeave inside the autocommand"
    );
    two.first.type_keys("\\ff");
    two.first.assert_shows(PICKER);
    assert_eq!(
        two.expr("get(g:, 'view_busy', 0)").as_deref(),
        Some("2"),
        "the key was read outside the autocommand"
    );
    assert!(
        eventually(|| two.expr("len(g:view_channels)").as_deref() == Some("1")),
        "the record kept the killed view"
    );
    two.first.type_keys("\x1b");
    assert!(
        wait_until(&mut two.first.session, BUDGET, |s| !s
            .screen()
            .contains(PICKER)),
        "the picker never closed:\n{}",
        two.first.session.screen()
    );
    assert_eq!(
        two.expr("execute('View picker files')").as_deref(),
        Some("")
    );
    two.first.assert_shows(PICKER);
}

/// Arms a `BufWritePre` autocommand on the server that waits, inside
/// `vim.wait`, until no UI is attached or `{bound}` milliseconds pass,
/// marking `g:view_busy` 1 on entry and 2 on return: a format on save
/// waiting on its language server.
const FORMAT_ON_SAVE: &str = "luaeval(\"(function() \
     vim.api.nvim_create_autocmd('BufWritePre', { callback = function() \
       vim.g.view_busy = 1 \
       vim.wait({bound}, function() \
         return #vim.api.nvim_call_function('nvim_list_uis', {}) == 0 end, 10) \
       vim.g.view_busy = 2 \
     end }) \
     return 1 end)()\")";

/// The only view on a session, killed while a format on save waits, leaves
/// the session's server running with the person's keys, clipboard and
/// `g:view` as they were before view, as a view that leaves any other way
/// does.
#[test]
fn the_last_view_killed_during_a_format_on_save_leaves_the_session_as_it_found_it() {
    let (home, runtime) = dirs("shared-format-save");
    let mut guard = ServerGuard::new(runtime.path(), "work");
    let mut first = launch(home, runtime, &["--session", "work"], ".");
    first.assert_shows(MARKER);
    let pid = guard.pid().unwrap();
    let address = first.address("work");
    let expr = |expr: &str| try_remote_expr(&address, expr);
    assert!(
        eventually(|| expr("maparg('\\ff', 'n')").is_some_and(|rhs| !rhs.is_empty())),
        "the view never registered its keys"
    );
    let bound = host_deadline(BUDGET).as_millis().to_string();
    assert_eq!(
        expr(&FORMAT_ON_SAVE.replace("{bound}", &bound)).as_deref(),
        Some("1")
    );
    first.type_keys(":w saved.txt\r");
    assert!(
        eventually(|| expr("get(g:, 'view_busy', 0)").as_deref() == Some("1")),
        "the write never started"
    );
    let view = first.session.pid().unwrap();
    let _ = Command::new("kill")
        .args(["-KILL", &view.to_string()])
        .status();
    assert!(
        eventually(|| expr("get(g:, 'view_busy', 0)").as_deref() == Some("2")),
        "the write never finished"
    );
    assert!(
        eventually(|| expr("exists('g:view')").as_deref() == Some("0")),
        "g:view outlived the last view"
    );
    assert_eq!(expr("maparg('\\ff', 'n')").as_deref(), Some(""));
    assert_eq!(expr("exists('g:clipboard')").as_deref(), Some("0"));
    assert!(running_process(pid), "the session's server ended");
}
