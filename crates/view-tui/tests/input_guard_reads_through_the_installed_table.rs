//! The late-reply guard names a key through the table the terminal's entry
//! installs, the way the steady decoder does. The table is process state,
//! read once, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};
use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::{TermSizeCell, TerminalGuard};
use view_tui::tiers::ProbeOutcome;

/// The keys `bytes` reach nvim as, written whole or one byte per read.
fn typed(
    master: &rustix::fd::OwnedFd,
    mut input: InputSource,
    bytes: &[u8],
    bytewise: bool,
) -> Vec<String> {
    let size = TermSizeCell::default();
    input.set_escape_timeout(Duration::from_millis(50));
    let mut seen = Vec::new();
    if bytewise {
        for byte in bytes {
            rustix::io::write(master, std::slice::from_ref(byte)).unwrap();
            std::thread::sleep(Duration::from_millis(5));
            input.drain(&size, |msg| seen.push(msg));
        }
    } else {
        rustix::io::write(master, bytes).unwrap();
    }
    let until = Instant::now() + view_test_support::host_deadline(Duration::from_millis(300));
    while Instant::now() < until || input.next_deadline().is_some() {
        input.drain(&size, |msg| seen.push(msg));
        std::thread::sleep(Duration::from_millis(5));
    }
    seen.into_iter()
        .filter_map(|msg| match msg {
            Msg::Key(key) => Some(key.notation),
            _ => None,
        })
        .collect()
}

#[test]
fn an_owed_fence_reads_held_keys_through_the_terminals_entry() {
    let (master, slave) = common::stdin_pty();
    // the terminal's erase character is the key nvim names Backspace
    let mut attrs = rustix::termios::tcgetattr(&slave).unwrap();
    attrs.special_codes[rustix::termios::SpecialCodeIndex::VERASE] = 0x08;
    rustix::termios::tcsetattr(&slave, rustix::termios::OptionalActions::Now, &attrs).unwrap();
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/terminfo");
    // SAFETY: this binary's one test sets these before any thread it
    // starts reads the environment, and the table the guard installs reads
    // them once, so there is nothing to serialize or restore
    #[allow(unsafe_code, clippy::disallowed_methods)]
    unsafe {
        std::env::set_var("TERM", "xterm-256color");
        std::env::set_var("TERMINFO", fixtures);
        std::env::set_var("TERMINFO_DIRS", "");
    }
    let _terminal = TerminalGuard::enter_bare().unwrap();
    let fenced = || ProbeOutcome {
        fence_seen: true,
        cpr_seen: true,
        ..ProbeOutcome::default()
    };
    let owed = ProbeOutcome::default;

    // xterm's entry lists `\x1b[1;2P` as kf13 and `\x1b[1;2R` as kf15
    let steady = |bytes: &[u8]| typed(&master, InputSource::open().unwrap(), bytes, false);
    assert_eq!(steady(b"\x1b[1;2P"), ["<F13>"]);
    assert_eq!(steady(b"\x1b[1;2R"), ["<F15>"]);
    assert_eq!(steady(b"\x08"), ["<BS>"]);
    let behind = |outcome: ProbeOutcome, bytes: &[u8]| {
        typed(
            &master,
            InputSource::open_after_probe(&outcome).unwrap(),
            bytes,
            false,
        )
    };
    let bytewise = |outcome: ProbeOutcome, bytes: &[u8]| {
        typed(
            &master,
            InputSource::open_after_probe(&outcome).unwrap(),
            bytes,
            true,
        )
    };
    assert_eq!(behind(fenced(), b"\x1b[1;2P"), ["<F13>"]);
    assert_eq!(behind(fenced(), b"\x1b[1;2R"), ["<F15>"]);
    assert_eq!(behind(owed(), b"\x1b[1;2P"), ["<F13>"]);
    // a reply typed one byte per read is held whole and then typed
    assert_eq!(bytewise(owed(), b"\x1b[1;2P"), ["<F13>"]);
    assert_eq!(bytewise(fenced(), b"\x1b[1;2P"), ["<F13>"]);
    // the answer an owed fence still waits for, whatever key it also spells
    assert!(behind(owed(), b"\x1b[1;2R").is_empty());
}
