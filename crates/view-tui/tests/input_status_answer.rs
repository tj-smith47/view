//! The terminal's answer to the status question view sends behind a live
//! picture: read off the terminal's bytes as the instant it came, and never
//! as a key, whole among keys or cut between two reads.
//!
//! Descriptor 0 is process state, so this file holds one test.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::fd::AsFd;
use std::time::Duration;

use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;

/// What `bytes`, written to the terminal, drain to.
fn typed(
    input: &mut InputSource,
    master: &rustix::fd::OwnedFd,
    slave: &std::fs::File,
    bytes: &[u8],
) -> Vec<String> {
    rustix::io::write(master, bytes).unwrap();
    assert!(common::wait_readable(slave.as_fd()));
    let mut drained = Vec::new();
    input.drain(&TermSizeCell::default(), |msg| drained.push(msg));
    drained
        .into_iter()
        .map(|msg| match msg {
            Msg::Key(key) => key.notation,
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_status_answer_is_read_as_its_instant_and_never_as_keys() {
    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();
    let mut input = InputSource::open().unwrap();
    assert_eq!(input.take_status_answer(), None);

    let keys = typed(&mut input, &master, &slave, b"a\x1b[?62;22cb");
    assert_eq!(keys, ["a", "b"], "the answer was typed");
    assert!(
        input.take_status_answer().is_some(),
        "the answer was not read"
    );
    assert_eq!(input.take_status_answer(), None, "one answer read twice");

    // a key code whose rest is late is read as the keys it spells at once
    // here, and an answer cut between two reads still waits for its end
    input.set_escape_timeout(Duration::ZERO);
    let keys = typed(&mut input, &master, &slave, b"\x1b[?62;");
    assert_eq!(
        keys,
        ["<M-[>", "?", "6", "2", ";"],
        "with no question waiting these are a person's keys"
    );
    input.expect_status_answer(true);
    let keys = typed(&mut input, &master, &slave, b"\x1b[?62;");
    assert!(keys.is_empty(), "half an answer was typed: {keys:?}");
    assert!(input.next_deadline().is_some());
    let keys = typed(&mut input, &master, &slave, b"22cx");
    assert_eq!(keys, ["x"], "the end of the answer was typed");
    assert!(
        input.take_status_answer().is_some(),
        "the cut answer was not read"
    );

    drop(input);
    drop(master);
}
