//! Every reply the probe batch can elicit, cut at every byte, arriving
//! behind a fence the probe already had, under nvim's key timeout at 0,
//! 50 ms and 1000 ms; a reply delivered one byte per read; the keys a
//! person can type in the same window, function keys among them, read
//! against the steady-state decoder; a reply stalled past the cap, with the
//! keys typed behind it and a tail later than its last key timeout; and a
//! late name in every order the batch allows.
//!
//! Three fence owners: the terminal itself; the Windows ConPTY of capture
//! AA in `docs/terminal-probe-wire-capture.md`, which answers the fence and
//! lets the terminal in front of it answer behind it; and no fence, the
//! probe's window having closed before one arrived.
//!
//! A cell's outcome depends on gaps measured against the key timeout. The
//! handle reads a byte late without effect, so a run is stretched only where
//! a drain that read nothing may have come after a timeout its gap was meant
//! to stay under, the way a person's late key does. A stretched run is
//! taken again and is graded only where it holds; a cell the host stretched
//! on every run is named and left ungraded, up to [`UNGRADED_CEILING`]. A
//! cell that disagrees with its expectation on a run that kept its gaps is
//! run again before it fails.
//!
//! Descriptor 0 is process state, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};
use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{EnvHints, Probe, ProbeOutcome, PROBE_DEADLINE, PROBE_HARD_CAP};

/// Capture AA up to and including the fence ConPTY answered.
const AA_TO_THE_FENCE: &[u8] =
    b"\x1b[?2026;0$y\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[1;2R\x1b[?61;6;7;21;22;23;24;28;32;42c";

const REPLIES: [(&str, &[u8]); 7] = [
    ("kitty flags", b"\x1b[?0u"),
    ("XTVERSION kitty", b"\x1bP>|kitty(0.45.0)\x1b\\"),
    ("graphics OK", b"\x1b_Gi=31;OK\x1b\\"),
    ("graphics error", b"\x1b_Gi=31;EINVAL:bad\x1b\\"),
    ("DECRQSS ConPTY", b"\x1bP1$r0;48:2::1:2:3m\x1b\\"),
    ("DECRPM", b"\x1b[?2026;2$y"),
    ("DA1 ConPTY", b"\x1b[?61;6;7;21;22;23;24;28;32;42c"),
];

/// The reply heads a keyboard can also send: Escape, and the Alt chords
/// `ESC [`, `ESC P`, `ESC _` with the keys typed after them. Behind a fence
/// the terminal answered itself, such a head waits nvim's key timeout and
/// is then typed. No captured terminal sends anything behind its own fence,
/// so these cells are the documented scope of the terminal-owner rows.
const KEYBOARD_HEADS: [&[u8]; 11] = [
    b"\x1b",
    b"\x1b[",
    b"\x1bP",
    b"\x1bP>",
    b"\x1bP1",
    b"\x1bP1$",
    b"\x1b_",
    b"\x1b_G",
    b"\x1b_Gi",
    b"\x1b_Gi=",
    b"\x1b_Gi=3",
];

const TIMEOUTS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(50),
    Duration::from_millis(1000),
];

const GAPS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(35),
    Duration::from_millis(80),
];

/// The bytes of one read and the gap after it.
type Read<'a> = (&'a [u8], Duration);

/// A stalled reply: its name, its bytes, where the stall cuts it, a key
/// typed behind it, and the keys expected at each of [`TIMEOUTS`].
type Stall = (
    &'static str,
    &'static [u8],
    usize,
    &'static [u8],
    [&'static [&'static str]; 3],
);

/// How often a cell that disagrees with its expectation is run.
const ATTEMPTS: usize = 3;

/// Most runs one cell takes when the host stretches its gaps.
const STRETCHED_RUNS: usize = 12;

/// Most cells left ungraded, 1 % of the reply cells, so a host that
/// stretches nearly everything fails the test where it would grade nothing.
const UNGRADED_CEILING: usize = 26;

/// What [`settled`] made of a cell.
#[derive(Clone, Copy, PartialEq)]
enum Verdict {
    Held,
    Failed,
    /// Every run was stretched.
    Ungraded,
}

impl Verdict {
    /// Whether the cell failed, naming `line` in `ungraded` when the host
    /// stretched every run of it.
    fn failed(self, line: &str, ungraded: &mut Vec<String>) -> bool {
        if self == Verdict::Ungraded {
            ungraded.push(line.to_owned());
        }
        self == Verdict::Failed
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Owner {
    Terminal,
    ConPty,
    /// No fence yet: the probe's window closed before any answer to it.
    Owed,
}

impl Owner {
    fn label(self) -> &'static str {
        match self {
            Owner::Terminal => "terminal",
            Owner::ConPty => "ConPTY",
            Owner::Owed => "owed",
        }
    }
}

fn fenced() -> ProbeOutcome {
    ProbeOutcome {
        fence_seen: true,
        cpr_seen: true,
        ..ProbeOutcome::default()
    }
}

fn keys(seen: &[Msg]) -> Vec<String> {
    seen.iter()
        .filter_map(|msg| match msg {
            Msg::Key(key) => Some(key.notation.clone()),
            Msg::Paste(text) => Some(format!("paste:{text}")),
            _ => None,
        })
        .collect()
}

struct Pty {
    master: rustix::fd::OwnedFd,
    slave: std::fs::File,
    /// Whether a feed since the last [`settled`] run had a gap the host
    /// stretched past the key timeout it was meant to stay under.
    stretched: std::cell::Cell<bool>,
}

impl Pty {
    fn write(&self, bytes: &[u8]) {
        use std::os::fd::AsFd;
        rustix::io::write(&self.master, bytes).unwrap();
        assert!(common::wait_readable(self.slave.as_fd()));
    }

    /// The outcome the probe reaches for `owner`: the terminal's own fence,
    /// a real probe on AA's bytes up to ConPTY's, or no fence at all.
    fn outcome(&self, owner: Owner) -> ProbeOutcome {
        match owner {
            Owner::Terminal => fenced(),
            Owner::Owed => ProbeOutcome::default(),
            Owner::ConPty => {
                self.write(AA_TO_THE_FENCE);
                Probe::start(
                    common::SlaveSource,
                    &mut Vec::new(),
                    PROBE_DEADLINE,
                    &EnvHints::default(),
                )
                .unwrap()
                .finish(Duration::ZERO)
            }
        }
    }

    /// Feeds `reads` with the gap after each, then lets every deadline the
    /// handle asks for pass, and returns everything it delivered.
    fn feed(&self, input: InputSource, timeout: Duration, reads: &[(&[u8], Duration)]) -> Vec<Msg> {
        self.feed_traced(input, timeout, reads).seen
    }

    /// [`Pty::feed`], with when its last key was delivered.
    fn feed_traced(
        &self,
        mut input: InputSource,
        timeout: Duration,
        reads: &[(&[u8], Duration)],
    ) -> Fed {
        let size = TermSizeCell::default();
        input.set_escape_timeout(timeout);
        let start = Instant::now();
        let guarded = input.still_listening();
        let mut fed = Fed {
            seen: Vec::new(),
            last_write: Instant::now(),
            last_key: None,
        };
        let drain = |input: &mut InputSource, fed: &mut Fed| {
            let before = keys(&fed.seen).len();
            input.drain(&size, |msg| fed.seen.push(msg));
            if keys(&fed.seen).len() > before {
                fed.last_key = Some((Instant::now(), input.still_listening()));
            }
        };
        // the handle tells a late byte from a late read by a drain that
        // finds nothing once a run's key timeout has passed. `opened` is the
        // instant before the drain that took the last write, with the gap
        // meant since, so the span to after a drain that took no write bounds
        // how long past that read it looked. `capped` is the same from the
        // first drain after a gap meant to outlast the cap, the drain that
        // starts the guard's one key timeout more, which the next write's
        // drain has to land inside. Either decides a key only when a write
        // follows it, so it stretches the run then
        let lapse = |meant: Duration, at: Instant| {
            (!timeout.is_zero() && meant < timeout && at.elapsed() >= timeout).then(|| {
                format!(
                    "a {meant:?} gap measured as up to {:?} against a {timeout:?} key timeout",
                    at.elapsed()
                )
            })
        };
        let mut opened: Option<(Instant, Duration)> = None;
        let mut capped: Option<(Instant, Duration)> = None;
        let mut late: Option<String> = None;
        let mut meant_total = Duration::ZERO;
        for (bytes, gap) in reads {
            let wrote = !bytes.is_empty();
            if wrote {
                self.write(bytes);
                fed.last_write = Instant::now();
            }
            let before = Instant::now();
            drain(&mut input, &mut fed);
            if wrote {
                let past_cap = capped.take().and_then(|(at, meant)| lapse(meant, at));
                // a write meant to arrive inside the cap that is read after
                // it reaches a guard the host let expire
                let expired =
                    (guarded && meant_total < PROBE_HARD_CAP && start.elapsed() > PROBE_HARD_CAP)
                        .then(|| {
                            format!(
                                "a write meant {meant_total:?} in read {:?} in, past the cap",
                                start.elapsed()
                            )
                        });
                if let Some(why) = late.take().or(past_cap).or(expired) {
                    eprintln!("STRETCH {why}");
                    self.stretched.set(true);
                }
                opened = Some((before, Duration::ZERO));
            } else if let Some((at, meant)) = opened {
                late = late.or_else(|| lapse(meant, at));
            }
            std::thread::sleep(*gap);
            meant_total += *gap;
            let before = Instant::now();
            drain(&mut input, &mut fed);
            if let Some((_, meant)) = &mut capped {
                *meant += *gap;
            }
            if let Some((at, meant)) = &mut opened {
                *meant += *gap;
                late = late.or_else(|| lapse(*meant, *at));
                if *meant > PROBE_HARD_CAP && capped.is_none() {
                    capped = Some((before, Duration::ZERO));
                }
            }
        }
        // these drains read nothing more, so they decide no key; a wake late
        // by half the cap can only move the last key out of the window the
        // prompt cells grade. Only the sleep's own overshoot is the host's:
        // a deadline already past when the drain before it ended is the
        // product's, and only the first may be, since only the drain before
        // the first wake can have read the bytes it dates
        let mut drained = Instant::now();
        let mut first = true;
        while let Some(due) = input.next_deadline() {
            assert!(
                first || due >= drained,
                "a deadline {:?} past when the drain before it ended",
                drained - due
            );
            let asked = Instant::now();
            std::thread::sleep(due.saturating_duration_since(asked));
            let late = Instant::now() - due.max(asked);
            if late >= PROBE_HARD_CAP / 2 {
                eprintln!("STRETCH a deadline woken {late:?} late");
                self.stretched.set(true);
            }
            drain(&mut input, &mut fed);
            drained = Instant::now();
            first = false;
        }
        fed
    }

    /// The keys `reads` type through a guard behind `outcome`.
    fn typed(
        &self,
        outcome: &ProbeOutcome,
        timeout: Duration,
        reads: &[(&[u8], Duration)],
    ) -> Vec<String> {
        self.typed_traced(outcome, timeout, reads).0
    }

    /// [`Pty::typed`], with whether the last key was delivered promptly:
    /// inside the guard's window, and less than half the cap after the
    /// last write. Held to the cap, a three-byte run typed 20 ms apart
    /// arrives more than 340 ms after its last byte.
    fn typed_traced(
        &self,
        outcome: &ProbeOutcome,
        timeout: Duration,
        reads: &[(&[u8], Duration)],
    ) -> (Vec<String>, Option<Duration>, bool) {
        let fed = self.feed_traced(
            InputSource::open_after_probe(outcome).unwrap(),
            timeout,
            reads,
        );
        let (delay, prompt) = match fed.last_key {
            Some((at, in_window)) => {
                let delay = at - fed.last_write.min(at);
                (Some(delay), in_window && delay < PROBE_HARD_CAP / 2)
            }
            None => (None, false),
        };
        (keys(&fed.seen), delay, prompt)
    }
}

/// What [`Pty::feed_traced`] saw: every message, the instant of the last
/// write, and the instant the last key arrived with whether the guard was
/// still listening then.
struct Fed {
    seen: Vec<Msg>,
    last_write: Instant,
    last_key: Option<(Instant, bool)>,
}

/// Runs `cell` until `holds` accepts what it returns, at most
/// [`ATTEMPTS`] times among the runs whose gaps the host kept, and returns
/// the last result with its verdict. A run the host stretched is retaken
/// without grading where `retake_stretched` says so, and is otherwise
/// accepted when it holds. A cell the host stretched on every one of
/// [`STRETCHED_RUNS`] runs is [`Verdict::Ungraded`].
fn settled<T>(
    pty: &Pty,
    retake_stretched: bool,
    mut cell: impl FnMut() -> T,
    holds: impl Fn(&T) -> bool,
) -> (T, Verdict) {
    let mut kept = 0;
    let mut runs = 0;
    loop {
        let last = cell();
        runs += 1;
        let stretched = pty.stretched.take();
        if !(stretched && retake_stretched) && holds(&last) {
            return (last, Verdict::Held);
        }
        kept += usize::from(!stretched);
        if kept == ATTEMPTS {
            return (last, Verdict::Failed);
        }
        if runs == STRETCHED_RUNS {
            let verdict = if kept > 0 {
                Verdict::Failed
            } else {
                Verdict::Ungraded
            };
            return (last, verdict);
        }
    }
}

#[test]
fn every_reply_cut_anywhere_behind_an_answered_fence_types_only_its_documented_scope() {
    let (master, slave) = common::stdin_pty();
    let pty = Pty {
        master,
        slave,
        stretched: std::cell::Cell::new(false),
    };
    let ms = Duration::from_millis;
    let mut failures = Vec::new();
    let mut ungraded = Vec::new();

    // every reply cut at every byte: behind ConPTY's fence, or while the
    // fence is owed, nothing is typed; behind the terminal's own, a head a
    // keyboard can send is typed when the key timeout passes before its
    // tail arrives. While the fence is owed the CPR answer is still wanted,
    // so it is cut at every byte there too
    let mut cells = 0;
    let mut scope = 0;
    for owner in [Owner::Terminal, Owner::ConPty, Owner::Owed] {
        let cpr: &[(&str, &[u8])] = if owner == Owner::Owed {
            &[("CPR row 1 col 2", b"\x1b[1;2R")]
        } else {
            &[]
        };
        for &(name, reply) in REPLIES.iter().chain(cpr) {
            for cut in 1..reply.len() {
                let (head, tail) = reply.split_at(cut);
                for timeout in TIMEOUTS {
                    for gap in GAPS {
                        // behind a fence the terminal does not own, a tail
                        // inside 50 ms reads at the 1 s timeout as it does at
                        // the 50 ms one
                        if owner != Owner::Terminal && timeout == TIMEOUTS[2] && gap < TIMEOUTS[1] {
                            continue;
                        }
                        cells += 1;
                        let in_scope = owner == Owner::Terminal
                            && KEYBOARD_HEADS.contains(&head)
                            && (timeout.is_zero() || gap > timeout);
                        scope += usize::from(in_scope);
                        let (typed, verdict) = settled(
                            &pty,
                            false,
                            || {
                                let outcome = pty.outcome(owner);
                                pty.typed(&outcome, timeout, &[(head, gap), (tail, ms(0))])
                            },
                            |typed| typed.is_empty() != in_scope,
                        );
                        let label = owner.label();
                        let line = format!(
                            "{label} fence: {name} cut {cut} ({:?}) timeout {timeout:?} \
                             gap {gap:?}: {typed:?}",
                            String::from_utf8_lossy(head)
                        );
                        if !typed.is_empty() {
                            eprintln!("LEAK {line}");
                        }
                        if verdict.failed(&line, &mut ungraded) {
                            failures.push(format!("reply cell, in scope {in_scope}: {line}"));
                        }
                    }
                }
            }
        }
    }
    eprintln!("reply cells: {cells}, documented scope: {scope}");
    assert_eq!(cells, 2611, "the population is every cut of every reply");
    assert_eq!(
        scope, 100,
        "the documented scope is 25 heads at 4 cells each"
    );

    // a reply delivered one byte per read behind every owner: a gap longer
    // than the key timeout types the run held so far, so with no key
    // timeout the whole reply is typed, as the steady decoder types it
    let bytewise: [(&str, &[u8]); 2] = [
        ("DECRPM", b"\x1b[?2026;2$y"),
        ("XTVERSION", b"\x1bP>|kitty(0.45.0)\x1b\\"),
    ];
    for (name, reply) in bytewise {
        let reads_at = |gap| -> Vec<Read> { reply.chunks(1).map(|byte| (byte, gap)).collect() };
        for gap in [ms(0), ms(60)] {
            for timeout in [TIMEOUTS[0], TIMEOUTS[1]] {
                let reads = reads_at(gap);
                let lapses = timeout.is_zero() || gap > timeout;
                let want = if lapses {
                    keys(&pty.feed(InputSource::open().unwrap(), timeout, &reads))
                } else {
                    Vec::new()
                };
                // with no key timeout and no gap the run is typed as it
                // arrives, well before the cap
                let prompt_due = timeout.is_zero() && gap.is_zero();
                for owner in [Owner::Terminal, Owner::ConPty, Owner::Owed] {
                    let ((typed, delay, prompt), verdict) = settled(
                        &pty,
                        false,
                        || pty.typed_traced(&pty.outcome(owner), timeout, &reads),
                        |(typed, _, prompt)| typed == &want && (*prompt || !prompt_due),
                    );
                    let line = format!(
                        "{} fence: {name} one byte per read, gap {gap:?} timeout {timeout:?}: \
                         {typed:?}, last key {delay:?} after the last byte, prompt {prompt}",
                        owner.label()
                    );
                    eprintln!("BYTEWISE {line}");
                    if verdict.failed(&line, &mut ungraded) || want.is_empty() == lapses {
                        failures.push(format!("one byte per read: {line}, want {want:?}"));
                    }
                }
            }
        }
    }

    // keystrokes in the window behind every fence owner, against the
    // steady-state decoder fed the same reads with the same gaps; the chain
    // rows are the winserver captures of kitty -> ssh -> ConPTY -> ssh
    // (`chain-push`, its second run cut at an `ESC` 35 ms apart, and
    // `chain-legacy`, unpushed); the function keys are those captured beside
    // the CPR answer they can share bytes with
    let typed: [(&str, Vec<Read>); 24] = [
        ("Esc", vec![(b"\x1b", ms(0))]),
        ("Esc then j 20 ms", vec![(b"\x1b", ms(20)), (b"j", ms(0))]),
        ("Esc then j 80 ms", vec![(b"\x1b", ms(80)), (b"j", ms(0))]),
        ("Esc then : 80 ms", vec![(b"\x1b", ms(80)), (b":", ms(0))]),
        (
            "Esc [ then A (arrow cut)",
            vec![(b"\x1b[", ms(10)), (b"A", ms(0))],
        ),
        ("Alt+[", vec![(b"\x1b[", ms(0))]),
        ("Alt+Shift+P", vec![(b"\x1bP", ms(0))]),
        (
            "Alt+Shift+P then x",
            vec![(b"\x1bP", ms(10)), (b"x", ms(0))],
        ),
        ("Alt+_", vec![(b"\x1b_", ms(0))]),
        (
            "paste",
            vec![(b"\x1b[200~hi", ms(10)), (b" there\x1b[201~", ms(0))],
        ),
        (
            "chain-push",
            vec![(b"\x1b[27ua\x1b[112;4u\x1b[13;2u\x1b[1;5D", ms(0))],
        ),
        (
            "chain-push, second run cut",
            vec![
                (b"\x1b[27ua\x1b[112;4u\x1b", ms(35)),
                (b"[13;2u\x1b[1;5D", ms(0)),
            ],
        ),
        (
            "chain-legacy",
            vec![(b"\x1ba\x1b[112;4u\r\x1b[1;5D", ms(0))],
        ),
        (
            "Esc [ ? typed 20 ms apart",
            vec![(b"\x1b", ms(20)), (b"[", ms(20)), (b"?", ms(0))],
        ),
        (
            "Esc [ ? then j",
            vec![
                (b"\x1b", ms(20)),
                (b"[", ms(20)),
                (b"?", ms(20)),
                (b"j", ms(0)),
            ],
        ),
        (
            "Alt+Shift+P > | hi typed fast",
            vec![
                (b"\x1b", ms(10)),
                (b"P", ms(10)),
                (b">", ms(10)),
                (b"|", ms(10)),
                (b"h", ms(10)),
                (b"i", ms(0)),
            ],
        ),
        ("Shift-F3 tmux", vec![(b"\x1b[1;2R", ms(0))]),
        ("Ctrl-F3 tmux", vec![(b"\x1b[1;5R", ms(0))]),
        ("F3", vec![(b"\x1bOR", ms(0))]),
        ("Shift-F3 kitty", vec![(b"\x1b[13;2~", ms(0))]),
        ("Ctrl-F3 kitty", vec![(b"\x1b[13;5~", ms(0))]),
        (
            "Shift-F3 tmux cut",
            vec![(b"\x1b[1;", ms(10)), (b"2R", ms(0))],
        ),
        ("Alt-F3 tmux", vec![(b"\x1b[1;3R", ms(0))]),
        (
            "Alt-F3 tmux cut",
            vec![(b"\x1b[1;", ms(10)), (b"3R", ms(0))],
        ),
    ];
    // the cells where the guard does better than the steady decoder, which
    // reads `ESC [ ? j` as one unknown sequence and types nothing
    let better = |name: &str, timeout: Duration| name == "Esc [ ? then j" && !timeout.is_zero();
    // the cells where the guard reads tmux's Shift-F3 or Alt-F3, whole or
    // cut, as the CPR answer an owed fence still waits for, where the
    // steady decoder types the key
    let cpr_answer = |name: &str, owner: Owner| {
        (name.starts_with("Shift-F3 tmux") || name.starts_with("Alt-F3 tmux"))
            && owner == Owner::Owed
    };
    // what the steady decoder types for the function keys, with no
    // terminfo entry installed: the cut one forced at no key timeout
    let function_key = |name: &str, timeout: Duration| -> Option<&[&str]> {
        Some(match name {
            "Shift-F3 tmux" | "Shift-F3 kitty" => &["<S-F3>"],
            "Ctrl-F3 tmux" | "Ctrl-F3 kitty" => &["<C-F3>"],
            "F3" => &["<F3>"],
            "Shift-F3 tmux cut" if timeout.is_zero() => &["<M-[>", "1", ";", "2", "R"],
            "Shift-F3 tmux cut" => &["<S-F3>"],
            "Alt-F3 tmux" => &["<M-F3>"],
            "Alt-F3 tmux cut" if timeout.is_zero() => &["<M-[>", "1", ";", "3", "R"],
            "Alt-F3 tmux cut" => &["<M-F3>"],
            _ => return None,
        })
    };
    // runs typed one byte per read, which with no key timeout are typed as
    // they arrive
    let bytewise = |name: &str, timeout: Duration| {
        timeout.is_zero()
            && matches!(
                name,
                "Esc [ ? typed 20 ms apart" | "Esc [ ? then j" | "Alt+Shift+P > | hi typed fast"
            )
    };
    for (name, reads) in &typed {
        for timeout in TIMEOUTS {
            let steady = keys(&pty.feed(InputSource::open().unwrap(), timeout, reads));
            // the steady run shared by every owner's first run counts as
            // stretched in each of them
            let steady_stretched = pty.stretched.take();
            for owner in [Owner::Terminal, Owner::ConPty, Owner::Owed] {
                let mut first = Some(steady.clone());
                // both decoders read a stretched gap the same way, so a
                // stretched pair that agrees is retaken
                let ((guarded, steady, delay, prompt), verdict) = settled(
                    &pty,
                    true,
                    || {
                        let outcome = pty.outcome(owner);
                        let (guarded, delay, prompt) = pty.typed_traced(&outcome, timeout, reads);
                        let steady = match first.take() {
                            Some(steady) => {
                                pty.stretched.set(pty.stretched.get() || steady_stretched);
                                steady
                            }
                            None => keys(&pty.feed(InputSource::open().unwrap(), timeout, reads)),
                        };
                        (guarded, steady, delay, prompt)
                    },
                    |(guarded, steady, _, prompt)| {
                        let steady_holds =
                            function_key(name, timeout).is_none_or(|want| steady == want);
                        let typed_holds = if better(name, timeout) {
                            steady.is_empty() && guarded == &["j"]
                        } else if cpr_answer(name, owner) {
                            guarded.is_empty()
                        } else {
                            guarded == steady
                        };
                        steady_holds && typed_holds && (*prompt || !bytewise(name, timeout))
                    },
                );
                let line = format!(
                    "{} fence: {name} timeout {timeout:?}: steady {steady:?} guard {guarded:?}, \
                     last key {delay:?} after the last byte, prompt {prompt}",
                    owner.label()
                );
                eprintln!("KEYS {line}");
                if verdict.failed(&line, &mut ungraded) {
                    failures.push(format!("keystroke cell: {line}"));
                }
                if *name == "chain-push" && guarded != ["<Esc>", "a", "<M-P>", "<S-CR>", "<C-Left>"]
                {
                    failures.push(format!("kitty reports through ConPTY: {line}"));
                }
            }
        }
    }

    // a lone Escape: behind the terminal's fence it is typed once the key
    // timeout passes, inside the window when that is shorter than the cap;
    // behind ConPTY's, or while the fence is owed, it is held until the cap
    // whatever the timeout
    for owner in [Owner::Terminal, Owner::ConPty, Owner::Owed] {
        for timeout in TIMEOUTS {
            let outcome = pty.outcome(owner);
            let mut input = InputSource::open_after_probe(&outcome).unwrap();
            input.set_escape_timeout(timeout);
            let size = TermSizeCell::default();
            let mut seen = Vec::new();
            input.drain(&size, |msg| seen.push(msg));
            seen.clear();
            pty.write(b"\x1b");
            input.drain(&size, |msg| seen.push(msg));
            // a held Escape that asks to be woken at no time is never
            // typed, and the cell below names it
            while keys(&seen).is_empty() {
                let Some(due) = input.next_deadline() else {
                    break;
                };
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                input.drain(&size, |msg| seen.push(msg));
            }
            let in_window = input.still_listening();
            let line = format!(
                "{} fence timeout {timeout:?}: {:?}, typed inside the window {in_window}",
                owner.label(),
                keys(&seen)
            );
            eprintln!("ESC {line}");
            let want = owner == Owner::Terminal && timeout < PROBE_HARD_CAP;
            if keys(&seen) != ["<Esc>"] || in_window != want {
                failures.push(format!("Escape: {line}"));
            }
        }
    }

    // a reply stalled at a head only the terminal sends, its tail one read
    // past the cap: the head is given one more key timeout, so a tail
    // inside it completes the answer and is dropped with it, and a key
    // typed behind the head is typed. With no key timeout the tail is
    // typed, as the steady decoder types it
    let stalls: [Stall; 4] = [
        (
            "DECRPM",
            b"\x1b[?2026;2$y",
            8,
            b"",
            [&["2", "$", "y"], &[], &[]],
        ),
        (
            "DECRPM at its introducer",
            b"\x1b[?2026;2$y",
            3,
            b"",
            [&["2", "0", "2", "6", ";", "2", "$", "y"], &[], &[]],
        ),
        (
            "XTVERSION",
            b"\x1bP>|kitty(0.45.0)\x1b\\",
            7,
            b"",
            [
                &["t", "y", "(", "0", ".", "4", "5", ".", "0", ")", "<M-\\>"],
                &[],
                &[],
            ],
        ),
        (
            "DECRPM, then a key",
            b"\x1b[?2026;",
            8,
            b"j",
            [&["j"], &["j"], &["j"]],
        ),
    ];
    for owner in [Owner::Terminal, Owner::ConPty, Owner::Owed] {
        for (name, reply, cut, key, want) in stalls {
            let (head, tail) = reply.split_at(cut);
            for (timeout, want) in TIMEOUTS.into_iter().zip(want) {
                let mut reads = vec![(head, PROBE_HARD_CAP + ms(20))];
                if !tail.is_empty() {
                    reads.push((tail, ms(0)));
                }
                if !key.is_empty() {
                    reads.push((key, ms(0)));
                }
                let (typed, verdict) = settled(
                    &pty,
                    false,
                    || pty.typed(&pty.outcome(owner), timeout, &reads),
                    |typed| typed == want,
                );
                let line = format!(
                    "{} fence: {name} cut {cut} timeout {timeout:?}: {typed:?}",
                    owner.label()
                );
                eprintln!("STALL {line}");
                if verdict.failed(&line, &mut ungraded) {
                    failures.push(format!("stalled reply: {line}, want {want:?}"));
                }
            }
        }
    }

    // a key typed during that one key timeout more: behind a stalled CSI
    // head it leaves the answer's grammar and is typed; behind a stalled
    // DCS or APC string, a byte the string can carry is swallowed with it
    // and an `ESC` that is no string terminator aborts it. The overtime is
    // the same behind every owner, since a run only the terminal sends is
    // held to the cap whoever answered the fence
    let heads: [(&str, &[u8], bool); 4] = [
        ("DECRPM", b"\x1b[?2026;", false),
        ("XTVERSION", b"\x1bP>|kit", true),
        ("DECRQSS", b"\x1bP1$r0;48", true),
        ("graphics", b"\x1b_Gi=31;", true),
    ];
    let behind: [(&[u8], &str, bool); 7] = [
        (b"j", "j", true),
        (b"\r", "<CR>", true),
        (b"\x03", "<C-c>", true),
        (b"\x1b", "<Esc>", true),
        (b"\x1b:", "<M-:>", false),
        (b"\x1b[A", "<Up>", false),
        (b"\x7f", "<BS>", true),
    ];
    for owner in [Owner::Terminal, Owner::ConPty, Owner::Owed] {
        for (head_name, head, string) in heads {
            for (key, notation, carried) in behind {
                for timeout in TIMEOUTS {
                    // the overtime lasts one key timeout whatever its length,
                    // so the 1 s column reads as the 50 ms one
                    if timeout == TIMEOUTS[2] {
                        continue;
                    }
                    let want: &[&str] = if string && carried && !timeout.is_zero() {
                        &[]
                    } else {
                        &[notation]
                    };
                    let (typed, verdict) = settled(
                        &pty,
                        false,
                        || {
                            let outcome = pty.outcome(owner);
                            pty.typed(
                                &outcome,
                                timeout,
                                &[(head, PROBE_HARD_CAP + ms(20)), (key, ms(0))],
                            )
                        },
                        |typed| typed == want,
                    );
                    let line = format!(
                        "{} fence: {head_name} stalled, then {notation}, timeout {timeout:?}: \
                         {typed:?}",
                        owner.label()
                    );
                    eprintln!("STALL {line}");
                    if verdict.failed(&line, &mut ungraded) {
                        failures.push(format!("key in the overtime: {line}, want {want:?}"));
                    }
                }
            }
        }
    }

    // a tail later than the cap plus one key timeout finds the guard gone
    // and is typed, as the steady decoder types it. The 1 s timeout only
    // moves the tail later, so it reads as the 50 ms one
    for owner in [Owner::Terminal, Owner::ConPty, Owner::Owed] {
        for timeout in &TIMEOUTS[..2] {
            let timeout = *timeout;
            let reads: [Read; 3] = [
                (b"\x1b[?2026;", PROBE_HARD_CAP + ms(20)),
                (b"", timeout + ms(60)),
                (b"2$y", ms(0)),
            ];
            let want: &[&str] = &["2", "$", "y"];
            let (typed, verdict) = settled(
                &pty,
                false,
                || pty.typed(&pty.outcome(owner), timeout, &reads),
                |typed| typed == want,
            );
            let line = format!(
                "{} fence: DECRPM, tail past the overtime, timeout {timeout:?}: {typed:?}",
                owner.label()
            );
            eprintln!("STALL {line}");
            if verdict.failed(&line, &mut ungraded) {
                failures.push(format!("late tail: {line}, want {want:?}"));
            }
        }
    }

    // a late name, every order and cut the batch allows, then the OK. The
    // batch asks for the name first, so no captured path delivers the OK
    // ahead of it; out of order, the OK read first turns pictures on and
    // the name read after it cannot take them back
    let name = &b"\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\"[..];
    let ok = &b"\x1b_Gi=31;OK\x1b\\"[..];
    let both = [name, ok].concat();
    for (label, outcome, reads, shows) in [
        (
            "name cut by the settle, OK behind",
            ProbeOutcome {
                partial_reply: name[..9].to_vec(),
                ..fenced()
            },
            vec![(&name[9..], ms(0)), (ok, ms(0))],
            false,
        ),
        (
            "name and OK in one read",
            fenced(),
            vec![(&both[..], ms(0))],
            false,
        ),
        (
            "OK before the name (out of order)",
            fenced(),
            vec![(ok, ms(0)), (name, ms(0))],
            true,
        ),
    ] {
        let seen = pty.feed(
            InputSource::open_after_probe(&outcome).unwrap(),
            ms(50),
            &reads,
        );
        let on = seen
            .iter()
            .any(|m| matches!(m, Msg::CapsAnsweredLate(c) if c.kitty_graphics));
        eprintln!("NAME {label}: pictures {on}, keys {:?}", keys(&seen));
        if on != shows || !keys(&seen).is_empty() {
            failures.push(format!("late name, {label}: pictures {on}, {seen:?}"));
        }
    }

    drop(pty);
    assert!(
        failures.is_empty(),
        "{} cells disagree with their expectation on runs that kept their gaps:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        ungraded.len() <= UNGRADED_CEILING,
        "{} cells the host stretched on every run, past the {UNGRADED_CEILING} allowed:\n{}",
        ungraded.len(),
        ungraded.join("\n")
    );
}
