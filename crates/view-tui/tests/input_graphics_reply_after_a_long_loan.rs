//! A graphics answer that reaches view after a terminal loan longer than
//! the probe's hard cap types nothing and upgrades nothing.
//!
//! A real loan (Ctrl-Z, a hand-off to another program) outlasts
//! `PROBE_HARD_CAP`, so by the time the terminal is back the late-reply
//! guard has expired. A reply that turns up then is no answer the probe is
//! still waiting on, and the key decoder consumes the APC whole.
//!
//! Descriptor 0 and the lent flag are process state, so this file holds one
//! test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::fd::AsFd;
use std::time::Duration;
use view_tui::input::{set_lent, InputSource};
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{ProbeOutcome, PROBE_HARD_CAP};

#[test]
fn a_graphics_reply_after_a_long_loan_is_ignored_and_types_nothing() {
    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();
    let mut input = InputSource::open_after_probe(&ProbeOutcome::default()).unwrap();
    let size = TermSizeCell::default();

    set_lent(true);
    std::thread::sleep(PROBE_HARD_CAP + Duration::from_millis(100));
    input.end_loan();

    rustix::io::write(&master, b"\x1b_Gi=31;OK\x1b\\").unwrap();
    assert!(
        common::wait_readable(slave.as_fd()),
        "the pty never delivered the reply"
    );
    let mut after = Vec::new();
    input.drain(&size, |msg| after.push(msg));
    input.drain(&size, |msg| after.push(msg));
    assert!(
        after.is_empty(),
        "a reply nobody is waiting for neither upgrades the session nor reaches the buffer: {after:?}"
    );

    drop(input);
    drop(master);
}
