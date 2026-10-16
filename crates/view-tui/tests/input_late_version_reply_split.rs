//! `InputSource::open_after_probe` against an XTVERSION answer that arrives
//! after the probe has handed the terminal over, cut in two by the reads
//! that carry it, with the graphics `OK` it decides arriving on a third.
//!
//! The answer is a DCS string, and every byte of it read as keys would type
//! the terminal's name into the buffer. The name is WezTerm's (capture S in
//! `docs/terminal-probe-wire-capture.md`), so the `OK` behind it shows no
//! pictures even though it reaches a later sweep than the name did.
//!
//! Descriptor 0 is process state, so this file holds one test.
//!
//! One wall clock this cannot scale: every phase has to land inside
//! `PROBE_HARD_CAP` of arming the guard, or the guard expires mid-test.
//! The phases are writes and reads, so the margin is three orders of
//! magnitude, and a host that stalls this process for 400ms between two of
//! them fails the test without the code being wrong.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::ProbeOutcome;

/// Capture S's answer, as far into the name as the first read carried.
const VERSION_HEAD: &[u8] = b"\x1bP>|WezTerm 2024";

/// The rest of that answer.
const VERSION_TAIL: &[u8] = b"0203-110809-5046fc22\x1b\\";

/// The graphics `OK` WezTerm sends behind its name.
const GRAPHICS_OK: &[u8] = b"\x1b_Gi=31;OK\x1b\\";

#[test]
fn a_late_version_answer_split_across_two_reads_types_nothing_and_refuses_the_ok_behind_it() {
    use std::os::fd::AsFd;

    // this test fails by blocking, which the watchdog turns into a panic
    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();
    let mut input = InputSource::open_after_probe(&ProbeOutcome::default()).unwrap();
    assert!(input.still_listening(), "no fence, so the guard is armed");
    let size = TermSizeCell::default();

    let mut seen = Vec::new();
    for bytes in [VERSION_HEAD, VERSION_TAIL, GRAPHICS_OK] {
        rustix::io::write(&master, bytes).unwrap();
        assert!(
            common::wait_readable(slave.as_fd()),
            "the pty never delivered {bytes:?}"
        );
        input.drain(&size, |msg| seen.push(msg));
    }
    assert!(
        seen.is_empty(),
        "the name is the terminal's answer and never keys, and the `OK` of \
         a terminal named WezTerm upgrades nothing: {seen:?}"
    );

    rustix::io::write(&master, b"b").unwrap();
    assert!(
        common::wait_readable(slave.as_fd()),
        "the pty never delivered the write after the reply"
    );
    let mut resumed = Vec::new();
    input.drain(&size, |msg| resumed.push(msg));
    assert!(
        matches!(resumed.as_slice(), [Msg::Key(key)] if key.notation == "b"),
        "input after the swept reply must still arrive: {resumed:?}"
    );

    drop(input);
    // a master still open keeps this session's own descriptor 0 alive for
    // whatever the harness does next
    drop(master);
}
