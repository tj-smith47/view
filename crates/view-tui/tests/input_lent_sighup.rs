//! A hangup or a termination still ends the session while the terminal is
//! lent: only the borrower's own interrupt and quit are swallowed.
//!
//! The signal handlers and the lent flag are process state, so this file
//! holds one test.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use rustix::process::{getpid, kill_process, Signal};
use view_tui::input::{set_lent, InputSource};

#[test]
fn sighup_still_ends_view_while_lent() {
    let _watchdog = view_test_support::watchdog();
    let (_master, _slave) = common::stdin_pty();
    let mut input = InputSource::open().unwrap();
    set_lent(true);
    kill_process(getpid(), Signal::HUP).unwrap();
    assert!(common::wait_readable(input.fatal_fd()));
    assert_eq!(input.take_fatal_signal(), Some(signal_hook::consts::SIGHUP));
    set_lent(false);
}
