//! `InputSource::open_after_probe` against a terminal behind tmux whose
//! answer to a wrapped graphics query arrives after the guard is over.
//!
//! tmux drops the wrapped queries the probe writes when it reads them
//! beside the alternate-screen entry, and view asks them again, so the
//! answer comes at any time. It upgrades the session then, and types
//! nothing. A session that sent nothing wrapped has no such answer to
//! take.
//!
//! Descriptor 0 is process state, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::os::fd::AsFd;
use std::time::Duration;
use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{ProbeOutcome, PROBE_HARD_CAP};

/// The terminal's `OK` to the graphics query sent through tmux, with a key
/// typed right behind it.
const OK_THEN_KEY: &[u8] = b"\x1b_Gi=34;OK\x1b\\a";

/// The feature query's answer, cut in two by a read.
const PLACEHOLDERS: (&[u8], &[u8]) = (b"\x1b_Gi=33,e=T", b",U=1;OK\x1b\\");

/// Writes `bytes` to the terminal's far end and returns what one drain of
/// `input` hands the loop.
fn drained(
    input: &mut InputSource,
    master: &rustix::fd::OwnedFd,
    slave: &std::fs::File,
    bytes: &[u8],
) -> Vec<Msg> {
    rustix::io::write(master, bytes).unwrap();
    assert!(
        common::wait_readable(slave.as_fd()),
        "the pty never delivered the bytes"
    );
    let mut msgs = Vec::new();
    input.drain(&TermSizeCell::default(), |msg| msgs.push(msg));
    msgs
}

/// A source whose guard is over, opened for a probe that did or did not
/// send its graphics queries wrapped.
fn past_the_guard(asked_through_tmux: bool) -> InputSource {
    let mut input = InputSource::open_after_probe(&ProbeOutcome {
        fence_seen: true,
        cpr_seen: true,
        asked_through_tmux,
        ..ProbeOutcome::default()
    })
    .unwrap();
    std::thread::sleep(PROBE_HARD_CAP + Duration::from_millis(100));
    let mut msgs = Vec::new();
    input.drain(&TermSizeCell::default(), |msg| msgs.push(msg));
    assert!(msgs.is_empty(), "{msgs:?}");
    assert!(!input.still_listening(), "the guard outlived its cap");
    input
}

#[test]
fn an_answer_through_tmux_after_the_guard_upgrades_the_session_and_types_nothing() {
    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();

    let mut bare = past_the_guard(false);
    let msgs = drained(&mut bare, &master, &slave, OK_THEN_KEY);
    assert!(
        matches!(msgs.as_slice(), [Msg::Key(key)] if key.notation == "a"),
        "nothing went out wrapped, so no answer is owed: {msgs:?}"
    );
    drop(bare);

    let mut input = past_the_guard(true);
    let msgs = drained(&mut input, &master, &slave, OK_THEN_KEY);
    assert!(
        matches!(
            msgs.as_slice(),
            [Msg::CapsAnsweredLate(caps), Msg::Key(key)]
                if caps.tmux.answered && !caps.tmux.placeholders && key.notation == "a"
        ),
        "{msgs:?}"
    );
    // a second `OK`, to a repeat that crossed the first answer
    let msgs = drained(&mut input, &master, &slave, OK_THEN_KEY);
    assert!(
        matches!(msgs.as_slice(), [Msg::Key(key)] if key.notation == "a"),
        "{msgs:?}"
    );
    let msgs = drained(&mut input, &master, &slave, PLACEHOLDERS.0);
    assert!(msgs.is_empty(), "half an answer: {msgs:?}");
    let msgs = drained(&mut input, &master, &slave, PLACEHOLDERS.1);
    assert!(
        matches!(
            msgs.as_slice(),
            [Msg::CapsAnsweredLate(caps)] if caps.tmux.answered && caps.tmux.placeholders
        ),
        "{msgs:?}"
    );

    // an answer whose end never comes types nothing once the key timeout
    // is over, and the key after it arrives as itself
    let msgs = drained(&mut input, &master, &slave, PLACEHOLDERS.0);
    assert!(msgs.is_empty(), "half an answer: {msgs:?}");
    std::thread::sleep(Duration::from_millis(200));
    let mut msgs = Vec::new();
    // the pass the loop makes when the key timeout comes due
    input.drain(&TermSizeCell::default(), |msg| msgs.push(msg));
    assert!(msgs.is_empty(), "the half answer was typed: {msgs:?}");
    let msgs = drained(&mut input, &master, &slave, b"a");
    assert!(
        matches!(msgs.as_slice(), [Msg::Key(key)] if key.notation == "a"),
        "{msgs:?}"
    );

    drop(input);
    drop(master);
}
