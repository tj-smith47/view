//! While the terminal is lent its bytes belong to the borrower: the drain
//! reads none of them, and nothing reports input waiting.
//!
//! Descriptor 0 and the lent flag are process state, so this file holds one
//! test.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::fd::AsFd;
use view_core::msg::Msg;
use view_tui::input::{set_lent, InputSource};
use view_tui::terminal::TermSizeCell;

#[test]
fn drain_is_inert_while_lent() {
    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();
    let mut input = InputSource::open().unwrap();
    let size = TermSizeCell::default();
    set_lent(true);
    rustix::io::write(&master, b"\x1b[").unwrap();
    assert!(common::wait_readable(slave.as_fd()));
    let mut drained = Vec::new();
    input.drain(&size, |msg| drained.push(msg));
    assert!(drained.is_empty(), "a lent terminal was read: {drained:?}");
    assert!(!input.has_buffered());
    assert_eq!(input.next_deadline(), None);
    assert!(
        common::wait_readable(slave.as_fd()),
        "the borrower's bytes were consumed"
    );

    set_lent(false);
    rustix::io::write(&master, b"Aa").unwrap();
    input.drain(&size, |msg| drained.push(msg));
    assert!(
        matches!(drained.as_slice(), [Msg::Key(up), Msg::Key(a)]
            if up.notation == "<Up>" && a.notation == "a"),
        "the bytes left on the terminal are read once it is taken back: {drained:?}"
    );
}
