//! Opening and dropping the input handle over and over holds the process's
//! descriptor count flat, under a descriptor limit that a leak of a few per
//! open exhausts within the loop.
//!
//! The descriptor limit, the signal handlers and descriptor 0 are process
//! state, so this file holds one test.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
use view_tui::input::InputSource;

fn open_descriptors() -> usize {
    std::fs::read_dir("/dev/fd").unwrap().count()
}

#[test]
fn reopening_the_input_handle_leaks_no_descriptor() {
    let _watchdog = view_test_support::watchdog();
    let (_master, _slave) = common::stdin_pty();
    let before = open_descriptors();
    let limit = getrlimit(Resource::Nofile);
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(u64::try_from(before).unwrap() + 32),
            maximum: limit.maximum,
        },
    )
    .unwrap();
    for round in 0..256 {
        match InputSource::open() {
            Ok(input) => drop(input),
            Err(err) => panic!("open {round} failed: {err}"),
        }
        assert_eq!(
            open_descriptors(),
            before,
            "open {round} left descriptors behind once dropped"
        );
    }
}
