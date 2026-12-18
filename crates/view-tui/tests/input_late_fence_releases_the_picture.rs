//! The temporary-file query's picture outlives the probe while the
//! terminal still owes answers, and goes when the terminal's own fence
//! arrives on the input path.
//!
//! Descriptor 0 is process state, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{EnvHints, Probe, PROBE_DEADLINE};

/// kitty's answer to the synchronized-output query, which proves nothing
/// about the answers behind it.
const AN_ANSWER: &[u8] = b"\x1b[?2026;2$y";

/// kitty's answer to the fence.
const FENCE: &[u8] = b"\x1b[?62;52;c";

/// Disconfirm: the guard leaving the owed picture alone fails the last
/// assertion.
#[test]
fn the_terminals_own_fence_releases_the_owed_picture() {
    use std::os::fd::AsFd;

    let _watchdog = view_test_support::watchdog();
    let scratch = view_test_support::ScratchDir::new("late-fence-picture").unwrap();
    let (master, slave) = common::stdin_pty();
    let pictures = || std::fs::read_dir(scratch.path()).unwrap().count();

    let mut hints = EnvHints::default();
    hints.picture_dir = Some(scratch.path().to_path_buf());
    let probe = Probe::start(common::SlaveSource, &mut Vec::new(), PROBE_DEADLINE, &hints).unwrap();
    let outcome = probe.finish(Duration::ZERO);
    assert!(!outcome.fence_seen, "the terminal answered nothing in time");
    assert_eq!(pictures(), 1, "the owed picture is kept past the probe");

    let mut input = InputSource::open_after_probe(&outcome).unwrap();
    let size = TermSizeCell::default();
    let mut drain = |bytes: &[u8]| {
        rustix::io::write(&master, bytes).unwrap();
        assert!(
            common::wait_readable(slave.as_fd()),
            "the pty delivered nothing"
        );
        input.drain(&size, |_| {});
    };
    drain(AN_ANSWER);
    assert_eq!(pictures(), 1, "an answer ahead of the fence leaves it owed");
    drain(FENCE);
    assert_eq!(pictures(), 0, "the fence proves every answer is in");

    drop(input);
    drop(outcome);
    drop(master);
}
