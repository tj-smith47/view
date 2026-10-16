//! A hangup delivered while the terminal is lent still ends view when the
//! borrower's interrupt arrives after it in the same loan.
//!
//! The signal handlers, the lent flag and the repeat-signal exit a first
//! hangup arms are process state, so this file holds one test.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use signal_hook::consts::{SIGHUP, SIGINT};
use signal_hook::low_level::raise;
use view_tui::input::{set_lent, InputSource};

#[test]
fn an_interrupt_after_a_hangup_during_the_loan_does_not_overwrite_it() {
    let _watchdog = view_test_support::watchdog();
    let (_master, _slave) = common::stdin_pty();
    let mut input = InputSource::open().unwrap();

    // a stopped process gets its pending signals at `SIGCONT` lowest number
    // first, so a hangup ahead of the borrower's interrupt is the usual order.
    // `raise` runs each handler on this thread before it returns, where a
    // process-directed `kill` may land the interrupt after the take.
    set_lent(true);
    raise(SIGHUP).unwrap();
    raise(SIGINT).unwrap();
    assert!(common::wait_readable(input.fatal_fd()));
    input.end_loan();
    assert_eq!(
        input.take_fatal_signal(),
        Some(SIGHUP),
        "an interrupt after a hangup during the loan kept view running"
    );
}
