//! A signal delivered while the terminal is lent is judged when the loan
//! ends, before the terminal is taken back: the borrower's interrupt is
//! swallowed even though the loop takes signals only after the loan, and a
//! hangup still reaches the loop.
//!
//! The signal handlers and the lent flag are process state, so this file
//! holds one test.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use rustix::process::{getpid, kill_process, Signal};
use view_tui::input::{is_lent, set_lent, InputSource};

#[test]
fn a_signal_recorded_during_the_loan_is_judged_as_the_loan_ends() {
    let _watchdog = view_test_support::watchdog();
    let (_master, _slave) = common::stdin_pty();
    let mut input = InputSource::open().unwrap();

    set_lent(true);
    kill_process(getpid(), Signal::INT).unwrap();
    assert!(common::wait_readable(input.fatal_fd()));
    input.end_loan();
    assert!(!is_lent());
    assert_eq!(
        input.take_fatal_signal(),
        None,
        "the borrower's interrupt ended the session once the loan was over"
    );

    set_lent(true);
    kill_process(getpid(), Signal::HUP).unwrap();
    assert!(common::wait_readable(input.fatal_fd()));
    input.end_loan();
    assert!(
        common::wait_readable(input.fatal_fd()),
        "a hangup kept for the loop does not wake it"
    );
    assert_eq!(
        input.take_fatal_signal(),
        Some(signal_hook::consts::SIGHUP),
        "a hangup during the loan was lost"
    );
}
