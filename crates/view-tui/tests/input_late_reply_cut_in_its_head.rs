//! `InputSource::open_after_probe` against a late answer that a read cuts
//! inside its first bytes: `ESC`, `ESC P`, `ESC P >` for XTVERSION, and the
//! same plus `ESC P 1 $` for the DECRQSS readback.
//!
//! Each of those runs is also a keypress (Escape, Alt+Shift+P, then `>`),
//! so typing it on arrival would type the rest of the answer behind it as
//! keys. The guard holds the run for the read that decides it; a run that
//! no read completes is typed as the keypress it spells once the cap
//! passes, or nvim's key timeout once the fence is in, and the handle asks
//! to be woken for that.
//!
//! Descriptor 0 is process state, so this file holds one test, and each
//! cut opens a fresh handle on the same pty.
//!
//! One wall clock this cannot scale: every phase of a cut has to land inside
//! `PROBE_HARD_CAP` of arming its guard, or the guard expires mid-cut. The
//! phases are writes and reads, so the margin is three orders of magnitude,
//! and a host that stalls this process for 400ms between two of them fails
//! the test without the code being wrong.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{ProbeOutcome, PROBE_HARD_CAP};

/// Capture S's name, with the graphics `OK` it decides behind it.
const XTVERSION_THEN_OK: &[u8] =
    b"\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\\x1b_Gi=31;OK\x1b\\";

/// A truecolor readback, the other DCS answer in the batch.
const DECRQSS: &[u8] = b"\x1bP1$r48;2;1;2;3m\x1b\\";

/// The DA1 fence, which shortens the hold on a run a keyboard can make.
const FENCE: &[u8] = b"\x1b[?62c";

#[test]
fn a_late_answer_cut_inside_its_first_bytes_types_nothing() {
    use std::os::fd::AsFd;

    // this test fails by blocking, which the watchdog turns into a panic
    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();
    let size = TermSizeCell::default();
    let write = |bytes: &[u8]| {
        rustix::io::write(&master, bytes).unwrap();
        assert!(
            common::wait_readable(slave.as_fd()),
            "the pty never delivered {bytes:?}"
        );
    };
    let drained = |input: &mut InputSource| {
        let mut seen = Vec::new();
        input.drain(&size, |msg| seen.push(msg));
        seen
    };

    for (reply, cuts) in [(XTVERSION_THEN_OK, 1..=3), (DECRQSS, 1..=4)] {
        for cut in cuts {
            let (head, tail) = reply.split_at(cut);
            let mut input = InputSource::open_after_probe(&ProbeOutcome::default()).unwrap();
            write(head);
            let early = drained(&mut input);
            assert!(early.is_empty(), "{head:?} typed {early:?}");
            assert!(
                input.next_deadline().is_some(),
                "{head:?}: a held run asks to be woken at the cap"
            );
            write(tail);
            let answered = drained(&mut input);
            if reply == XTVERSION_THEN_OK {
                assert!(
                    answered.is_empty(),
                    "{head:?}: the name types nothing, and WezTerm's `OK` \
                     upgrades nothing: {answered:?}"
                );
            } else {
                assert!(
                    matches!(answered.as_slice(), [Msg::CapsAnsweredLate(caps)] if caps.truecolor),
                    "{head:?}: the readback is an answer and types nothing: {answered:?}"
                );
            }
            write(FENCE);
            assert!(drained(&mut input).is_empty());
            assert!(
                input.still_listening(),
                "{head:?}: the guard listens to the cap"
            );
            write(head);
            let mut typed = drained(&mut input);
            if let Some(due) = input.next_deadline() {
                // a lone `ESC` is Escape once nvim's key timeout passes
                std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
                typed.extend(drained(&mut input));
            }
            let keys: Vec<_> = typed
                .iter()
                .filter_map(|msg| match msg {
                    Msg::Key(key) => Some(key.notation.clone()),
                    _ => None,
                })
                .collect();
            // Escape alone, else Alt+Shift+P and the head's later bytes
            let expected: Vec<_> = if cut == 1 {
                vec!["<Esc>".to_owned()]
            } else {
                std::iter::once("<M-P>".to_owned())
                    .chain(head[2..].iter().map(|&b| char::from(b).to_string()))
                    .collect()
            };
            assert_eq!(keys, expected, "{head:?} behind the fence is a keypress");
        }
    }

    let mut input = InputSource::open_after_probe(&ProbeOutcome::default()).unwrap();
    let opened = std::time::Instant::now();
    write(b"\x1bP");
    assert!(drained(&mut input).is_empty());
    // the handle wakes at the key timeout, to see whether the rest of the
    // run arrived by then, and then at the cap
    let mut typed = Vec::new();
    let mut wakes = 0;
    let mut last = None;
    while let Some(due) = input.next_deadline() {
        wakes += 1;
        last = Some(due);
        std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
        typed.extend(drained(&mut input));
        if wakes == 1 {
            assert!(typed.is_empty(), "the key timeout typed the run: {typed:?}");
            assert!(input.still_listening(), "the guard listens to the cap");
        }
    }
    assert_eq!(wakes, 2, "one wake at the key timeout and one at the cap");
    assert!(
        last.is_some_and(|due| due <= opened + PROBE_HARD_CAP),
        "the last wake is the cap"
    );
    assert!(
        matches!(typed.as_slice(), [Msg::Key(key)] if key.notation == "<M-P>"),
        "a cut no read completes is the keypress it spells: {typed:?}"
    );
    assert!(!input.still_listening());

    drop(input);
    // a master still open keeps this session's own descriptor 0 alive for
    // whatever the harness does next
    drop(master);
}
