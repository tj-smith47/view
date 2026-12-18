//! A line yanked in view inside a real tmux lands in tmux's paste buffer,
//! and tmux passes it on to the terminal behind it as an OSC 52 escape.
//!
//! The tmux server is a private one, named for this process, with its
//! socket in a scratch directory, and is ended by that name. The pty
//! session is hermetic, so view runs with a private home and no display,
//! and no system clipboard is reached. A host with no `tmux` says so and
//! passes, and fails instead where [`REQUIRE_TMUX`] is set.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;
use std::time::Duration;

use base64::Engine as _;
use portable_pty::CommandBuilder;
use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

/// How long view may take to show the file, and the copy to reach tmux.
const BUDGET: Duration = Duration::from_secs(20);

/// Set on a host that runs these tests, where a skip would hide them never
/// running.
const REQUIRE_TMUX: &str = "VIEW_TMUX_TEST_REQUIRE";

/// The yanked line. Fifteen bytes, a multiple of three, so its base64 is a
/// prefix of the base64 of the line with the newline a linewise yank adds.
const LINE: &str = "view-tmux-yank.";

/// A private tmux server, ended by its name when dropped.
struct Server {
    name: String,
    sockets: ScratchDir,
}

impl Server {
    fn new() -> Self {
        Self {
            name: format!("view-clip-{}", std::process::id()),
            sockets: ScratchDir::for_sockets("tmuxclip").unwrap(),
        }
    }

    /// `tmux -L <name> -f /dev/null` with `rest`, outside any tmux the host
    /// is in.
    fn command(&self, rest: &[&str]) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.args(["-L", &self.name, "-f", "/dev/null"])
            .args(rest)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env("TMUX_TMPDIR", self.sockets.path());
        cmd
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.command(&["kill-server"]).output();
    }
}

/// Whether this host has `tmux`, printing why not. Where [`REQUIRE_TMUX`]
/// is set a missing one fails the test.
fn has_tmux() -> bool {
    if Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return true;
    }
    let missing = "no tmux on this host, so there is no tmux to copy through";
    assert!(
        std::env::var_os(REQUIRE_TMUX).is_none(),
        "{missing}, and {REQUIRE_TMUX} says this host runs these tests"
    );
    eprintln!("skipped: {missing}");
    false
}

#[test]
fn a_yank_inside_tmux_reaches_its_buffer_and_the_terminal_behind_it() {
    if !has_tmux() {
        return;
    }
    let server = Server::new();
    let files = ScratchDir::new("tmuxclip-file").unwrap();
    let file = files.join("yank.txt");
    std::fs::write(&file, format!("{LINE}\n")).unwrap();

    let mut cmd = CommandBuilder::new("tmux");
    cmd.args(["-L", &server.name, "-f", "/dev/null", "new-session"]);
    cmd.arg(env!("CARGO_BIN_EXE_view"));
    cmd.arg(&file);
    cmd.env_remove("TMUX");
    cmd.env_remove("TMUX_PANE");
    // tmux's own terminal features give an `xterm*` terminal the
    // clipboard, so it writes OSC 52 here with no option set
    cmd.env("TERM", "xterm-256color");
    cmd.env("TMUX_TMPDIR", server.sockets.path());
    let mut session = PtySession::spawn_configured(cmd, 100, 30).unwrap();
    session.record_raw_output();
    assert!(
        session.wait_for(LINE, host_deadline(BUDGET)),
        "view never showed the file; screen:\n{}",
        session.screen()
    );

    session.send(b"\"+yy").unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(LINE);
    assert!(
        session.wait_for_raw(encoded.as_bytes(), host_deadline(BUDGET)),
        "the terminal behind tmux was sent no copy of the line; screen:\n{}",
        session.screen()
    );
    let raw = session.raw_output().to_vec();
    let at = raw
        .windows(encoded.len())
        .position(|w| w == encoded.as_bytes())
        .unwrap();
    let opened = raw[..at].windows(5).rposition(|w| w == b"\x1b]52;");
    assert!(
        opened.is_some_and(|start| at - start < 16),
        "the line reached the terminal outside an OSC 52 escape: {:?}",
        String::from_utf8_lossy(&raw[at.saturating_sub(32)..at])
    );

    let shown = server.command(&["show-buffer"]).output().unwrap();
    assert!(shown.status.success(), "{shown:?}");
    assert_eq!(String::from_utf8_lossy(&shown.stdout).trim_end(), LINE);
    session.kill();
}
