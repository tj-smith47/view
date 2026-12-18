//! `InputSource` against a terminal behind tmux whose answers to the
//! wrapped graphics queries arrive among a person's keys and pastes, once
//! the guard is over.
//!
//! An answer is the terminal's wherever it stands between keys, and text
//! wherever it stands inside a paste. It takes no key with it, in front or
//! behind, and half of one holds the keys behind it no longer than a key
//! code waits for its own end.
//!
//! Descriptor 0 is process state, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::os::fd::AsFd;
use std::time::Duration;
use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{ProbeOutcome, PROBE_HARD_CAP};

/// The key timeout every phase runs under.
const WAIT: Duration = Duration::from_millis(100);

/// The terminal's `OK` to the graphics query sent through tmux.
const OK: &[u8] = b"\x1b_Gi=34;OK\x1b\\";

/// The feature query's answer, cut in two by a read.
const PLACEHOLDERS: (&[u8], &[u8]) = (b"\x1b_Gi=33,e=T", b",U=1;OK\x1b\\");

/// The terminal's far end and the source reading it.
struct Rig {
    master: rustix::fd::OwnedFd,
    slave: std::fs::File,
}

impl Rig {
    /// A source whose guard is over, opened for a probe that sent its
    /// graphics queries wrapped.
    fn past_the_guard(&self) -> InputSource {
        let mut input = InputSource::open_after_probe(&ProbeOutcome {
            fence_seen: true,
            cpr_seen: true,
            asked_through_tmux: true,
            ..ProbeOutcome::default()
        })
        .unwrap();
        input.set_escape_timeout(WAIT);
        std::thread::sleep(PROBE_HARD_CAP + Duration::from_millis(100));
        assert!(pass(&mut input).is_empty());
        assert!(!input.still_listening(), "the guard outlived its cap");
        input
    }

    /// Writes `bytes` to the terminal's far end and returns what one drain
    /// of `input` hands the loop.
    fn typed(&self, input: &mut InputSource, bytes: &[u8]) -> Vec<String> {
        rustix::io::write(&self.master, bytes).unwrap();
        assert!(
            common::wait_readable(self.slave.as_fd()),
            "the pty never delivered the bytes"
        );
        pass(input)
    }
}

/// What one drain of `input` hands the loop: each key by its notation, a
/// paste by its text, and an upgrade by what tmux answered.
fn pass(input: &mut InputSource) -> Vec<String> {
    let mut msgs = Vec::new();
    input.drain(&TermSizeCell::default(), |msg| msgs.push(msg));
    msgs.into_iter()
        .map(|msg| match msg {
            Msg::Key(key) => key.notation,
            Msg::Paste(text) => format!("paste {text:?}"),
            Msg::CapsAnsweredLate(caps) => format!(
                "upgrade answered={} placeholders={}",
                caps.tmux.answered, caps.tmux.placeholders
            ),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The pass the loop makes once the key timeout has come due.
fn after_the_wait(input: &mut InputSource) -> Vec<String> {
    std::thread::sleep(WAIT + Duration::from_millis(20));
    pass(input)
}

const UPGRADE: &str = "upgrade answered=true placeholders=false";

#[test]
fn an_answer_through_tmux_takes_no_key_and_no_paste_with_it() {
    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();
    let rig = Rig { master, slave };
    let mut wrong: Vec<String> = Vec::new();
    let mut check = |what: &str, got: Vec<String>, want: &[&str]| {
        if got != want {
            wrong.push(format!("{what}: {got:?}, want {want:?}"));
        }
    };

    // inside a paste the answer's bytes are pasted text
    let mut input = rig.past_the_guard();
    let paste = [b"\x1b[200~x".as_slice(), OK, b"y\x1b[201~"].concat();
    check(
        "an answer inside a paste",
        rig.typed(&mut input, &paste),
        &["paste \"x\\u{1b}_Gi=34;OK\\u{1b}\\\\y\""],
    );
    check("a key after it", rig.typed(&mut input, b"a"), &["a"]);
    // the same bytes between keys are the answer
    let among = [b"a".as_slice(), OK, b"b"].concat();
    check(
        "an answer between keys",
        rig.typed(&mut input, &among),
        &["a", UPGRADE, "b"],
    );
    drop(input);

    // an Escape typed just before the answer stays an Escape
    let mut input = rig.past_the_guard();
    let escaped = [b"\x1b".as_slice(), OK, b"\x1b[A"].concat();
    check(
        "an Escape before an answer",
        rig.typed(&mut input, &escaped),
        &["<Esc>", UPGRADE, "<Up>"],
    );

    // keys typed behind half an answer arrive once its wait is over, all of
    // them and in order
    let mut held = rig.typed(&mut input, PLACEHOLDERS.0);
    let due = input.next_deadline();
    let in_time = due.is_some_and(|due| due <= std::time::Instant::now() + WAIT);
    check(
        "when half an answer is given up on",
        Vec::from_iter((!in_time).then(|| format!("{due:?}"))),
        &[],
    );
    held.extend(rig.typed(&mut input, b"ab"));
    held.extend(rig.typed(&mut input, b"c"));
    held.extend(after_the_wait(&mut input));
    check("keys behind half an answer", held, &["a", "b", "c"]);

    // the second half, later than the key timeout, types nothing
    let mut late = rig.typed(&mut input, PLACEHOLDERS.0);
    late.extend(after_the_wait(&mut input));
    late.extend(rig.typed(&mut input, PLACEHOLDERS.1));
    late.extend(after_the_wait(&mut input));
    check("a second half that came late", late, &[]);
    check("a key after it", rig.typed(&mut input, b"a"), &["a"]);

    // an answer that never ends holds no more than an answer is long: the
    // keys past that are typed at once
    let endless = [PLACEHOLDERS.0, &[b'x'; 300]].concat();
    let mut typed = rig.typed(&mut input, &endless);
    let at_once = typed.len();
    typed.extend(after_the_wait(&mut input));
    if at_once != typed.len() || typed.len() < 150 || typed.iter().any(|key| key != "x") {
        wrong.push(format!(
            "keys behind an answer that never ends: {at_once} at once, {} in all, want \
             every x past the longest answer at once: {:?}",
            typed.len(),
            typed.iter().find(|key| *key != "x")
        ));
    }

    // what a person types that an answer also opens with is read after the
    // key timeout as the keys it spells
    let mut check = |what: &str, got: Vec<String>, want: &[&str]| {
        if got != want {
            wrong.push(format!("{what}: {got:?}, want {want:?}"));
        }
    };
    for (bytes, keys) in [
        (b"\x1b".as_slice(), ["<Esc>"].as_slice()),
        (b"\x1b_G", &["<M-_>", "G"]),
        (b"\x1b_Gi=3", &["<M-_>", "G", "i", "=", "3"]),
    ] {
        check(
            &format!("{bytes:?} before the key timeout"),
            rig.typed(&mut input, bytes),
            &[],
        );
        check(
            &format!("{bytes:?} after the key timeout"),
            after_the_wait(&mut input),
            keys,
        );
    }
    // Alt+_ alone waits for nothing, and neither does a run that leaves the
    // answer's grammar
    check("Alt+_", rig.typed(&mut input, b"\x1b_"), &["<M-_>"]);
    check(
        "Alt+_ and a key in one read",
        rig.typed(&mut input, b"\x1b_x"),
        &["<M-_>", "x"],
    );

    drop(input);
    drop(rig);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
