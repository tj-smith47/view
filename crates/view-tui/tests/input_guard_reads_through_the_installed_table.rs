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
use view_tui::tiers::{ProbeOutcome, PROBE_HARD_CAP};

const KEY_TIMEOUT: Duration = Duration::from_millis(50);

/// The keys `bytes` reach nvim as, written whole, or one byte per read with
/// `pause` between writing each byte and the drain that reads it.
fn typed(
    master: &rustix::fd::OwnedFd,
    slave: &std::fs::File,
    mut input: InputSource,
    bytes: &[u8],
    pause: Option<Duration>,
) -> Vec<String> {
    use std::os::fd::AsFd;
    let size = TermSizeCell::default();
    input.set_escape_timeout(KEY_TIMEOUT);
    let mut seen = Vec::new();
    if let Some(pause) = pause {
        // every drain takes the byte written before it, so the handle never
        // finds the terminal empty with a run held and the key timeout past,
        // which is the one way a host's stall can split the run
        for byte in bytes {
            rustix::io::write(master, std::slice::from_ref(byte)).unwrap();
            std::thread::sleep(pause);
            assert!(common::wait_readable(slave.as_fd()));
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

/// Escape and then `j` a key timeout later, behind a guard that holds runs
/// to its cap, driven only by the deadlines the handle hands out: the wake
/// at the key timeout is what lets a drain see the gap, so `j` is a key of
/// its own.
fn slow_keys_wake_at_the_key_timeout(
    master: &rustix::fd::OwnedFd,
    slave: &std::fs::File,
    outcome: &ProbeOutcome,
) {
    use std::os::fd::AsFd;
    let size = TermSizeCell::default();
    let opened = Instant::now();
    let mut input = InputSource::open_after_probe(outcome).unwrap();
    let cap = opened..Instant::now();
    input.set_escape_timeout(KEY_TIMEOUT);
    let mut seen = Vec::new();
    rustix::io::write(master, b"\x1b").unwrap();
    assert!(common::wait_readable(slave.as_fd()));
    input.drain(&size, |msg| seen.push(msg));
    let read = Instant::now();
    let due = input.next_deadline().expect("a held Escape is due");
    assert!(
        due <= read + KEY_TIMEOUT && due < cap.start + PROBE_HARD_CAP / 2,
        "a held Escape is due at the key timeout, {:?} after its read",
        due.saturating_duration_since(read)
    );
    std::thread::sleep(due.saturating_duration_since(Instant::now()));
    input.drain(&size, |msg| seen.push(msg));
    assert!(seen.is_empty(), "the held Escape was typed early: {seen:?}");
    let due = input.next_deadline().expect("a held Escape is due");
    assert!(
        (cap.start + PROBE_HARD_CAP..=cap.end + PROBE_HARD_CAP).contains(&due),
        "after the empty sweep the held Escape is due at the cap"
    );
    rustix::io::write(master, b"j").unwrap();
    assert!(common::wait_readable(slave.as_fd()));
    input.drain(&size, |msg| seen.push(msg));
    let keys: Vec<_> = seen
        .into_iter()
        .filter_map(|msg| match msg {
            Msg::Key(key) => Some(key.notation),
            _ => None,
        })
        .collect();
    assert_eq!(keys, ["<Esc>", "j"]);
}

/// A key timeout raised after an empty sweep found the old one lapsed asks
/// for a sweep at the new one before the run can be typed as lapsed.
fn a_raised_key_timeout_asks_for_a_new_sweep(master: &rustix::fd::OwnedFd, slave: &std::fs::File) {
    use std::os::fd::AsFd;
    let size = TermSizeCell::default();
    let mut input = InputSource::open_after_probe(&ProbeOutcome::default()).unwrap();
    input.set_escape_timeout(KEY_TIMEOUT);
    let mut seen = Vec::new();
    rustix::io::write(master, b"\x1b").unwrap();
    assert!(common::wait_readable(slave.as_fd()));
    input.drain(&size, |msg| seen.push(msg));
    let due = input.next_deadline().expect("a held Escape is due");
    std::thread::sleep(due.saturating_duration_since(Instant::now()));
    input.drain(&size, |msg| seen.push(msg));
    let capped = input.next_deadline().expect("a held Escape is due");
    input.set_escape_timeout(KEY_TIMEOUT * 4);
    let due = input.next_deadline().expect("a held Escape is due");
    assert!(
        due < capped,
        "the lapse seen under the old key timeout outlived the raise"
    );
    while let Some(due) = input.next_deadline() {
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        input.drain(&size, |msg| seen.push(msg));
    }
    assert!(
        matches!(seen.as_slice(), [Msg::Key(key)] if key.notation == "<Esc>"),
        "{seen:?}"
    );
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
    let steady = |bytes: &[u8]| typed(&master, &slave, InputSource::open().unwrap(), bytes, None);
    assert_eq!(steady(b"\x1b[1;2P"), ["<F13>"]);
    assert_eq!(steady(b"\x1b[1;2R"), ["<F15>"]);
    assert_eq!(steady(b"\x08"), ["<BS>"]);
    let behind = |outcome: ProbeOutcome, bytes: &[u8], pause: Option<Duration>| {
        let input = InputSource::open_after_probe(&outcome).unwrap();
        typed(&master, &slave, input, bytes, pause)
    };
    assert_eq!(behind(fenced(), b"\x1b[1;2P", None), ["<F13>"]);
    assert_eq!(behind(fenced(), b"\x1b[1;2R", None), ["<F15>"]);
    assert_eq!(behind(owed(), b"\x1b[1;2P", None), ["<F13>"]);
    // a reply typed one byte per read is held whole and then typed, and so
    // is one whose every byte had arrived a key timeout before view's loop
    // came round to read it
    for outcome in [owed as fn() -> ProbeOutcome, fenced] {
        // six reads a key timeout apart still fit inside the cap
        for pause in [
            Duration::from_millis(5),
            KEY_TIMEOUT + Duration::from_millis(5),
        ] {
            assert_eq!(
                behind(outcome(), b"\x1b[1;2P", Some(pause)),
                ["<F13>"],
                "one byte per read, each read {pause:?} after its byte arrived"
            );
        }
    }
    // the answer an owed fence still waits for, whatever key it also spells
    assert!(behind(owed(), b"\x1b[1;2R", None).is_empty());
    let conpty = ProbeOutcome {
        fence_from_conpty: true,
        ..fenced()
    };
    for outcome in [owed(), conpty] {
        slow_keys_wake_at_the_key_timeout(&master, &slave, &outcome);
    }
    a_raised_key_timeout_asks_for_a_new_sweep(&master, &slave);
}
