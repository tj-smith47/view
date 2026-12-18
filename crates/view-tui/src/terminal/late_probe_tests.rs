//! A terminal that reads the startup probe after the settle, the way kitty
//! does on a busy host: every answer it gives late leaves the session on
//! exactly what the same answers given in time resolve to.
//!
//! The fake terminal reads the temporary-file query the way kitty does: at
//! the moment it answers, from the file the query names, and with kitty's
//! own error text where that file is gone.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use view_core::model::TermCaps;

use super::Term;
use crate::tiers::{self, EnvHints, Probe, ReplySource};

/// kitty 0.45.0's answer to a temporary-file query naming a missing file,
/// read off a real kitty under Xvfb.
const MISSING_FILE_REPLY: &[u8] = b"\x1b_Gi=32;EBADF:Failed to open file for graphics transmission with error: [2] No such file or directory\x1b\\";

/// kitty 0.45.0's answers to the probe's queries in the order it was asked
/// them, the temporary-file answer read from the file at `picture` when
/// the terminal gets to it. The batch is `docs/terminal-probe-wire-capture.md`
/// section P with the temporary-file answer added in batch order.
fn kitty_answers(picture: &Path) -> Vec<Vec<u8>> {
    let picture_file: &[u8] = if picture.exists() {
        b"\x1b_Gi=32;OK\x1b\\"
    } else {
        MISSING_FILE_REPLY
    };
    [
        &b"\x1b[?2026;2$y"[..],
        b"\x1b[?0u",
        b"\x1bP1$r0;48:2:1:2:3m\x1b\\",
        b"\x1bP>|kitty(0.45.0)\x1b\\",
        b"\x1b_Gi=31;OK\x1b\\",
        picture_file,
        b"\x1b[1;2R",
        b"\x1b[?62;52;c",
    ]
    .into_iter()
    .map(<[u8]>::to_vec)
    .collect()
}

/// The answers of a terminal that keeps 256 colours and draws the box
/// glyph two cells wide: `docs/terminal-probe-wire-capture.md` section E's
/// column-3 report and fence, behind a colour readback answered with a
/// 256-colour background.
fn quantizing_answers(_picture: &Path) -> Vec<Vec<u8>> {
    [&b"\x1bP1$r0;48;5;17m\x1b\\"[..], b"\x1b[1;3R", b"\x1b[?62c"]
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect()
}

/// The answers a terminal gives the probe in batch order, read off the
/// file at the path it is handed when it reaches the temporary-file query.
type Answers = fn(&Path) -> Vec<Vec<u8>>;

/// A terminal that, while the probe still listens, gives the first
/// `in_time` of its answers and then falls silent.
struct AnswersUntil {
    answers: Answers,
    picture: PathBuf,
    in_time: usize,
    asked: bool,
}

impl ReplySource for AnswersUntil {
    fn next_chunk(&mut self, _budget: Duration) -> Option<Vec<u8>> {
        if std::mem::replace(&mut self.asked, true) {
            return None;
        }
        Some((self.answers)(&self.picture)[..self.in_time].concat())
    }
}

/// A frame-probe terminal whose probe, started under `hints` with its
/// picture in `dir`, heard the first `in_time` of `answers` and has been
/// settled, with the outcome and where the picture was written.
fn settled(
    answers: Answers,
    hints: &EnvHints,
    dir: &Path,
    in_time: usize,
) -> (std::mem::ManuallyDrop<Term>, tiers::ProbeOutcome, PathBuf) {
    let hints = EnvHints {
        picture_dir: Some(dir.to_path_buf()),
        ..hints.clone()
    };
    let picture = dir.join(format!(
        "view-{}-{}-probe",
        tiers::PICTURE_FILE_MARK,
        std::process::id()
    ));
    let source = AnswersUntil {
        answers,
        picture: picture.clone(),
        in_time,
        asked: false,
    };
    let mut term = Term::frame_probe(TermCaps::default());
    // a guard that entered no alternate screen writes nothing to the test
    // harness's own terminal, neither the keyboard push nor a teardown;
    // the guard it replaces is forgotten, since dropping it writes one
    std::mem::forget(std::mem::replace(
        &mut term.guard,
        super::TerminalGuard(false),
    ));
    term.probe =
        Some(Probe::start(source, &mut Vec::new(), Duration::from_secs(1), &hints).unwrap());
    let outcome = term.settle_probe().unwrap();
    (term, outcome, picture)
}

/// The capabilities a session ends on when the terminal gives the first
/// `in_time` of `answers` inside the probe's window and the rest after the
/// settle, folded the way the input path's late-reply guard folds them.
fn session_caps(answers: Answers, hints: &EnvHints, in_time: usize) -> TermCaps {
    let scratch = view_test_support::ScratchDir::new("late-probe").unwrap();
    let (_term, outcome, picture) = settled(answers, hints, scratch.path(), in_time);
    let late = answers(&picture)[in_time..].concat();
    let replies = tiers::scan_replies(&late, !outcome.cpr_seen);
    let refused = replies.pictures_refused(outcome.pictures_refused);
    replies.upgraded(outcome.caps, refused)
}

/// Every split of a terminal's answers between the probe's window and the
/// input path ends on the capabilities all of them in time give: kitty's
/// yes to every question, the medium of a live frame included, and a
/// terminal's no to colour and box drawing that the environment had
/// claimed.
///
/// Disconfirm: the settle removing the temporary-file query's picture
/// while its answer is still owed fails kitty's splits at or before that
/// answer, on `picture_files`; a late no read as no answer fails the
/// quantizing terminal's first split, on `truecolor` and `unicode_boxes`.
#[test]
fn every_answer_given_late_ends_where_it_ends_in_time() {
    let claimed = EnvHints {
        colorterm: Some("truecolor".to_owned()),
        locale: Some("en_US.UTF-8".to_owned()),
        ..EnvHints::default()
    };
    let terminals: [(&str, Answers, EnvHints); 3] = [
        ("kitty", kitty_answers, EnvHints::default()),
        ("kitty under claiming hints", kitty_answers, claimed.clone()),
        (
            "a quantizing screen under claiming hints",
            quantizing_answers,
            claimed,
        ),
    ];
    for (label, answers, hints) in terminals {
        let count = answers(Path::new("")).len();
        let in_time = session_caps(answers, &hints, count);
        for split in 0..count {
            assert_eq!(
                session_caps(answers, &hints, split),
                in_time,
                "{label}: the first {split} answers in time and the rest after the settle"
            );
        }
    }
    let kitty = session_caps(kitty_answers, &EnvHints::default(), 8);
    assert!(
        kitty.kitty_graphics && kitty.picture_files && kitty.kitty_kbd && kitty.sync,
        "the in-time arm resolves kitty: {kitty:?}"
    );
    let quantizing = session_caps(quantizing_answers, &EnvHints::default(), 3);
    assert!(
        !quantizing.truecolor && !quantizing.unicode_boxes,
        "the in-time arm resolves the screen's no: {quantizing:?}"
    );
}

/// The settle keeps the temporary-file query's picture while the fence is
/// owed and removes it once the fence proves every answer is in, and the
/// teardown removes a picture still kept, whoever else holds it.
///
/// Disconfirm: `restore_now` leaving the owed picture alone fails the
/// second assertion, since the outcome still holds it and the leaked
/// terminal never drops.
#[test]
fn the_settle_keeps_the_picture_only_while_its_answer_is_owed() {
    for (in_time, kept) in [(0, true), (5, true), (8, false)] {
        let scratch = view_test_support::ScratchDir::new("late-probe-file").unwrap();
        let (mut term, outcome, picture) =
            settled(kitty_answers, &EnvHints::default(), scratch.path(), in_time);
        assert_eq!(picture.exists(), kept, "{in_time} answers in time");
        term.restore_now();
        assert!(
            !picture.exists(),
            "{in_time} answers in time: the picture outlived the teardown"
        );
        drop(outcome);
    }
}

/// An abort no destructor sees removes the picture still owed, through the
/// `SIGABRT` handler that hands the terminal back.
///
/// Disconfirm: the handler leaving the picture alone fails the empty-
/// directory assertion.
#[test]
fn an_abort_removes_the_owed_picture() {
    if let Some(dir) = std::env::var_os(super::tests::ABORT_CASE) {
        let (_term, _outcome, picture) =
            settled(kitty_answers, &EnvHints::default(), Path::new(&dir), 0);
        assert!(picture.exists());
        println!("<kept>");
        super::restore_on_abort(false, None);
        std::process::abort();
    }
    let scratch = view_test_support::ScratchDir::new("late-probe-abort").unwrap();
    let stdout = super::tests::aborted_child(
        "terminal::late_probe_tests::an_abort_removes_the_owed_picture",
        scratch.path().to_str().unwrap(),
    );
    assert!(
        super::tests::holds(&stdout, b"<kept>"),
        "the child never kept a picture: {}",
        String::from_utf8_lossy(&stdout)
    );
    let left: Vec<_> = std::fs::read_dir(scratch.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}
