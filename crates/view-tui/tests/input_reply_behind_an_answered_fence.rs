//! `InputSource::open_after_probe` on a terminal whose DA1 fence was
//! answered by something between it and view, with the terminal's own
//! answers arriving behind that fence.
//!
//! Capture AA in `docs/terminal-probe-wire-capture.md`: a Windows ConPTY
//! answers the fence itself, and the kitty in front of it answers the two
//! queries ConPTY passes through after it, `\x1b[?0u` and its XTVERSION.
//!
//! Descriptor 0 is process state, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;
use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{EnvHints, Probe, ProbeOutcome, PROBE_DEADLINE, PROBE_HARD_CAP};

/// Capture AA up to and including the fence ConPTY answered.
const AA_TO_THE_FENCE: &[u8] =
    b"\x1b[?2026;0$y\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[1;2R\x1b[?61;6;7;21;22;23;24;28;32;42c";

/// What capture AA received behind the fence.
const AA_BEHIND_THE_FENCE: &[u8] = b"\x1b[?0u\x1bP>|kitty(0.45.0)\x1b\\";

/// A graphics `OK`, which shows pictures only under a name that draws
/// placeholder cells.
const GRAPHICS_OK: &[u8] = b"\x1b_Gi=31;OK\x1b\\";

/// The probe outcome of a terminal whose fence arrived in time, with the
/// picture refusal `TERM_PROGRAM` left it with.
fn fenced(pictures_refused: bool) -> ProbeOutcome {
    ProbeOutcome {
        fence_seen: true,
        cpr_seen: true,
        pictures_refused,
        ..ProbeOutcome::default()
    }
}

#[test]
fn answers_behind_a_fence_answered_on_the_terminals_behalf_type_nothing() {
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
    let keys = |seen: &[Msg]| -> Vec<String> {
        seen.iter()
            .filter_map(|msg| match msg {
                Msg::Key(key) => Some(key.notation.clone()),
                _ => None,
            })
            .collect()
    };

    write(AA_TO_THE_FENCE);
    let probe = Probe::start(
        common::SlaveSource,
        &mut Vec::new(),
        PROBE_DEADLINE,
        &EnvHints::default(),
    )
    .unwrap();
    let outcome = probe.finish(Duration::ZERO);
    assert!(outcome.fence_seen, "ConPTY's fence reached the probe");
    assert!(
        outcome.fence_from_conpty,
        "ConPTY's own DA1 parameters mark the fence as answered on the terminal's behalf"
    );
    assert!(!outcome.caps.kitty_kbd, "ConPTY answered no keyboard flags");
    let mut input = InputSource::open_after_probe(&outcome).unwrap();
    let opened = std::time::Instant::now();
    assert!(
        input.still_listening(),
        "a fence in time still arms the guard"
    );

    // whole in one read, then cut where the DCS head opens, the way a link
    // may deliver it; a keystroke behind each
    let (flags_and_esc_p, rest) = AA_BEHIND_THE_FENCE.split_at(8);
    let mut seen = Vec::new();
    for reads in [
        &[AA_BEHIND_THE_FENCE, b"j"][..],
        &[flags_and_esc_p, rest, b"k"],
    ] {
        for bytes in reads {
            write(bytes);
            input.drain(&size, |msg| seen.push(msg));
        }
    }
    assert_eq!(
        keys(&seen),
        ["j", "k"],
        "the front terminal's answers type nothing: {seen:?}"
    );
    assert!(
        matches!(seen.first(), Some(Msg::CapsAnsweredLate(caps)) if caps.kitty_kbd),
        "the keyboard flags read behind the fence upgrade the session: {seen:?}"
    );

    // behind ConPTY's fence the terminal may still be answering, so even a
    // zero key timeout holds a run that opens like an answer until the cap
    input.set_escape_timeout(Duration::ZERO);
    write(b"\x1bP");
    let mut typed = Vec::new();
    input.drain(&size, |msg| typed.push(msg));
    assert!(
        typed.is_empty(),
        "`ESC P` behind ConPTY's fence waits: {typed:?}"
    );
    assert!(
        input.next_deadline().is_some(),
        "a held run asks to be woken"
    );
    // the handle wakes at the key timeout, to see whether the rest of the
    // run arrived by then, and then at the cap
    let mut wakes = 0;
    let mut last = None;
    while let Some(due) = input.next_deadline() {
        wakes += 1;
        last = Some(due);
        std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
        input.drain(&size, |msg| typed.push(msg));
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
    assert!(!input.still_listening(), "the run was held until the cap");
    assert_eq!(keys(&typed), ["<M-P>"], "Alt+Shift+P once the cap passes");
    drop(input);

    // behind a fence the terminal answered, a keypress that opens like an
    // answer waits nvim's key timeout, and no longer
    let mut input = InputSource::open_after_probe(&fenced(false)).unwrap();
    write(b"\x1bP");
    let mut typed = Vec::new();
    input.drain(&size, |msg| typed.push(msg));
    assert!(
        typed.is_empty(),
        "`ESC P` may still open an answer: {typed:?}"
    );
    let due = input.next_deadline().expect("a held run asks to be woken");
    std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
    input.drain(&size, |msg| typed.push(msg));
    assert_eq!(
        keys(&typed),
        ["<M-P>"],
        "Alt+Shift+P once the timeout passes"
    );
    input.set_escape_timeout(Duration::ZERO);
    write(b"\x1bP");
    let mut typed = Vec::new();
    input.drain(&size, |msg| typed.push(msg));
    assert_eq!(
        keys(&typed),
        ["<M-P>"],
        "with no key timeout, Alt+Shift+P behind the fence is typed on the \
         read that brings it"
    );
    assert!(input.still_listening(), "the guard listens to the cap");
    drop(input);

    // a name read late decides a later `OK` the way an in-time one does, in
    // both directions: kitty's lifts `TERM_PROGRAM`'s refusal, WezTerm's
    // refuses what `TERM_PROGRAM` left open
    for (refused, name, shows) in [
        (true, &b"\x1bP>|kitty(0.45.0)\x1b\\"[..], true),
        (
            false,
            b"\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\",
            false,
        ),
    ] {
        let mut input = InputSource::open_after_probe(&fenced(refused)).unwrap();
        let mut seen = Vec::new();
        for bytes in [name, GRAPHICS_OK] {
            write(bytes);
            input.drain(&size, |msg| seen.push(msg));
        }
        let pictures = seen
            .iter()
            .any(|msg| matches!(msg, Msg::CapsAnsweredLate(caps) if caps.kitty_graphics));
        assert_eq!(pictures, shows, "{name:?} then `OK`: {seen:?}");
        assert!(keys(&seen).is_empty(), "{name:?} typed keys: {seen:?}");
    }

    // a paste still arriving when the cap passes goes on to the key path
    // whole, closer and all
    let mut input = InputSource::open_after_probe(&fenced(false)).unwrap();
    write(b"\x1b[200~abc");
    let mut pasted = Vec::new();
    input.drain(&size, |msg| pasted.push(msg));
    std::thread::sleep(PROBE_HARD_CAP);
    input.drain(&size, |msg| pasted.push(msg));
    assert!(!input.still_listening(), "the cap has passed");
    write(b"def\x1b[201~");
    input.drain(&size, |msg| pasted.push(msg));
    assert!(
        matches!(pasted.as_slice(), [Msg::Paste(text)] if text == "abcdef"),
        "a paste the cap cut is delivered whole: {pasted:?}"
    );
    drop(input);

    // a master still open keeps this session's own descriptor 0 alive for
    // whatever the harness does next
    drop(master);
}
