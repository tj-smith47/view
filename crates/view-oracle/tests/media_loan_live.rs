//! The loop keeps consuming the engine's traffic while a media player has
//! the terminal: the real binary in a pty, the committed stand-in player
//! holding the terminal, and an engine timer changing the buffer the whole
//! time.
//!
//! Unix only, like every other leg that spawns the binary in a pty.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use view_oracle::{PtySession, QueryPolicy};

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// What the loop writes to `VIEW_LOG` for each engine batch it folds. The
/// reader thread writes none of these, so each one is the loop consuming.
const FOLDED: &str = " engine redraw batch=";

/// Folded batches the loan has to see before the player is let go: well
/// over the 64 messages the loop's channel holds, so the engine was never
/// held behind a full channel.
const FOLDED_DURING_LOAN: usize = 200;

const STARTED: &str = " loan player started pid=";
const TAKEN_BACK: &str = " loan terminal taken back";

fn budget() -> Duration {
    view_test_support::host_deadline(Duration::from_secs(20))
}

fn fake_mpv() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures/fake-mpv")
        .canonicalize()
        .expect("the stand-in player is committed")
}

/// The batches folded after the player started and before the terminal
/// came back, and whether it has come back.
fn folded_during_loan(log: &str) -> (usize, bool) {
    let Some((_, loan)) = log.split_once(STARTED) else {
        return (0, false);
    };
    let (during, back) = loan
        .split_once(TAKEN_BACK)
        .map_or((loan, false), |(during, _)| (during, true));
    (during.matches(FOLDED).count(), back)
}

/// A session whose player holds the terminal, with an engine timer
/// changing the buffer the whole time, and the path of its `VIEW_LOG`.
fn playing(label: &str) -> (common::ScratchPaths, PtySession, PathBuf) {
    let paths = common::ScratchPaths::new(label);
    let tree = paths.isolated_home.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(tree.join("clip.mp4"), b"").unwrap();
    let log = paths.isolated_home.join("view.log");

    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    cmd.cwd(&tree);
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    let config = common::xdg_home(&paths.isolated_home, "XDG_CONFIG_HOME").join("view/view.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!("\n[media]\nplayer = {:?}\n", fake_mpv()));
    std::fs::write(&config, text).unwrap();
    cmd.env("VIEW_LOG", &log);
    cmd.args([
        "-c",
        "call timer_start(10, {-> append(line('$'), 'changed during playback')}, {'repeat': -1})",
        "clip.mp4",
    ]);
    let mut session = PtySession::spawn_configured_with(cmd, COLS, ROWS, QueryPolicy::AnswerDa1)
        .expect("PtySession::spawn_configured_with against target/debug/view");
    assert!(
        session.wait_for("FAKE-MPV PLAYING", budget()),
        "the player never got the terminal; screen:\n{}",
        session.screen()
    );
    (paths, session, log)
}

/// Quits the session and asserts it ended as a quit does, with its engine.
fn quits(mut session: PtySession, log: &Path) {
    session.send(b"\x1b:qa!\r").unwrap();
    let status = session.wait_for_exit(budget());
    assert!(
        status
            .as_ref()
            .is_some_and(portable_pty::ExitStatus::success),
        "view did not quit cleanly ({status:?}); log:\n{}",
        std::fs::read_to_string(log).unwrap()
    );
}

#[test]
fn the_loop_folds_engine_traffic_while_the_player_runs() {
    let (_paths, mut session, log) = playing("media-loan-live");
    let deadline = Instant::now() + budget();
    loop {
        let (folded, back) = folded_during_loan(&std::fs::read_to_string(&log).unwrap());
        assert!(!back, "the player left before its key");
        if folded >= FOLDED_DURING_LOAN {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the loop folded {folded} engine batches while the player ran; log:\n{}",
            std::fs::read_to_string(&log).unwrap()
        );
        // keeps the pty drained, so nothing view or the player writes stalls
        let _ = session.screen();
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(50)));
    }

    session.send(b"q").unwrap();
    assert!(
        session.wait_for("changed during playback", budget()),
        "the editor frame never came back; screen:\n{}",
        session.screen()
    );
    assert!(folded_during_loan(&std::fs::read_to_string(&log).unwrap()).1);
    quits(session, &log);
}

/// Ctrl-C typed to the player is the player's. The terminal turns it into
/// `SIGINT` for its foreground job, and an engine that received it would
/// exit and take the session with it.
#[test]
fn ctrl_c_during_playback_ends_the_player_and_the_editor_stays() {
    let (_paths, mut session, log) = playing("media-loan-ctrl-c");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        !folded_during_loan(&logged).1,
        "the player left before the interrupt; log:\n{logged}"
    );
    session.send(b"\x03").unwrap();
    assert!(
        session.wait_for("changed during playback", budget()),
        "the editor frame never came back; screen:\n{}\nlog:\n{}",
        session.screen(),
        std::fs::read_to_string(&log).unwrap()
    );
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains(" loan returned PlayerExited { code: Some(130) }"),
        "the player did not end by the interrupt; log:\n{logged}"
    );
    quits(session, &log);
}
