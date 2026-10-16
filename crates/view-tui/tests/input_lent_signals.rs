//! A program the terminal is lent to keeps `ISIG`, so its `<C-c>` and
//! `<C-\>` reach view's process group as `SIGINT` and `SIGQUIT`. While the
//! terminal is lent, both are swallowed, and no number of them delivered
//! before the loop takes one ends the process from the signal handler.
//!
//! The signal handlers and the lent flag are process state, so this file
//! holds one test.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use rustix::process::{getpid, kill_process, Signal};
use view_tui::input::{set_lent, InputSource};

#[test]
fn a_lent_terminal_swallows_sigint_and_sigquit() {
    let _watchdog = view_test_support::watchdog();
    let (_master, _slave) = common::stdin_pty();
    let mut input = InputSource::open().unwrap();
    set_lent(true);
    // all three before any take: a second-delivery shutdown armed on either
    // signal ends this process from the handler at the second delivery
    for signal in [Signal::INT, Signal::INT, Signal::QUIT] {
        kill_process(getpid(), signal).unwrap();
    }
    assert!(
        common::wait_readable(input.fatal_fd()),
        "the signals never reached the fatal-signal pipe"
    );
    assert_eq!(
        input.take_fatal_signal(),
        None,
        "an interrupt ended a session whose terminal is lent"
    );
    set_lent(false);
}
