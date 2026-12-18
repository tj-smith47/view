//! An agent's review carried through `update` and its effects against live
//! engines: bound on one engine, then bound again on the engine that
//! replaces it after a restart or a crash, decided faster than the engine
//! answers, and bound on a file nvim reads with `\r` line ends.
//!
//! The rig plays the executor's part for the review's own calls only: each
//! `Effect::Rpc` the review owes is sent to the engine, and every answer
//! the engine sends back is folded through `update`. A write's answer is
//! folded after the edit it made, the order the loop receives them in,
//! unless a test holds it. A call that reaches an engine already gone fails
//! as it does in the loop, and is dropped.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Instant;

use view_core::model::Model;
use view_core::msg::{Effect, EngineRequest, Msg, ReplyToken, RpcCall};
use view_core::native::ai_panel::{DiffReviewState, ReviewSync};
use view_core::native::diff::{hunk, HunkStatus};
use view_engine::nvim_api::BufWriteOutcome;
use view_engine::process::{Engine, EngineConfig};
use view_engine::DamagePump;
use view_test_support::ScratchDir;

const OLD: &str = "a\nb\nc\nd\ne\nf\ng\n";
/// Two hunks, the first replacing one row with three.
const GROWN: &str = "a\nB1\nB2\nB3\nc\nd\ne\nF\ng\n";

/// One engine with a UI attached and the pump its answers arrive on.
struct Live {
    engine: Engine,
    rx: Receiver<Msg>,
    _pump: DamagePump,
}

fn live(setup: &[&str]) -> Live {
    let mut engine = Engine::spawn(EngineConfig::isolated()).expect("spawn engine");
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("attach ui");
    for command in setup {
        engine.handle.command(command).expect("run the setup");
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(4096);
    let (pump, _cutover) = engine.start_pump(tx);
    Live {
        engine,
        rx,
        _pump: pump,
    }
}

/// The model, the engine it is on, and the write answers not yet folded.
struct Rig {
    model: Model,
    live: Live,
    answers: VecDeque<Msg>,
}

impl Rig {
    /// A review of `old` -> `new` on `path`, on a fresh engine.
    fn new(path: &Path, old: &str, new: &str, setup: &[&str]) -> Self {
        let mut model = Model::with_term_size(80, 24);
        let generation = model.next_hidden_generation();
        let review = DiffReviewState::new(
            1,
            path.to_path_buf(),
            generation,
            hunk::diff(Some(old), new),
        );
        model.ai_panel_mut().pending_diff = Some(review.waiting());
        let mut rig = Self {
            model,
            live: live(setup),
            answers: VecDeque::new(),
        };
        rig.started();
        rig
    }

    /// The engine's `VimEnter`, which lets the review bind.
    fn started(&mut self) {
        let effects = view_core::update::update(
            &mut self.model,
            Msg::EngineRequest(EngineRequest::VimEnter {
                token: ReplyToken { msgid: 1 },
                leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
            }),
        );
        self.carry(effects);
    }

    /// Sends the review's calls among `effects` to the engine. A write's
    /// answer is queued for [`Self::answer`].
    fn carry(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            let Effect::Rpc(call) = effect else {
                continue;
            };
            let handle = &self.live.engine.handle;
            match call {
                RpcCall::LoadHidden {
                    path,
                    generation,
                    rows,
                } => {
                    let _ = handle.load_hidden_reading(&path, generation, &rows);
                }
                RpcCall::BufAttach { buf, generation } => {
                    let _ = handle.buf_attach(buf, generation);
                }
                RpcCall::BufDetach { buf } => {
                    let _ = handle.buf_detach(buf);
                }
                RpcCall::ReviewShow {
                    buf,
                    marks,
                    cursor_row,
                    focus,
                    open_target,
                    keys,
                } => {
                    let _ = handle.review_show(buf, &marks, cursor_row, focus, open_target, &keys);
                }
                RpcCall::ReviewClear { buf, keys } => {
                    let _ = handle.review_clear(buf, &keys);
                }
                RpcCall::ReleaseHidden { path } => {
                    let _ = handle.release_hidden(&path);
                }
                RpcCall::BufSetText {
                    buf,
                    edits,
                    undojoin,
                    expected_changedtick,
                    generation,
                } => {
                    self.answers.push_back(
                        match handle.set_buf_text(buf, &edits, undojoin, expected_changedtick) {
                            Ok(BufWriteOutcome::Applied { changedtick }) => Msg::BufWriteApplied {
                                buf,
                                generation,
                                changedtick,
                            },
                            Ok(BufWriteOutcome::BufferAdvanced) => {
                                Msg::BufWriteRefused { buf, generation }
                            }
                            Err(_) => Msg::BufWriteUnconfirmed { buf, generation },
                        },
                    );
                }
                _ => {}
            }
        }
    }

    /// Folds the oldest write answer, after the edit it made when
    /// `after_edit`, and carries what that owes.
    fn answer(&mut self, after_edit: bool) {
        let msg = self
            .answers
            .pop_front()
            .expect("a write waits for its answer");
        if let (true, Msg::BufWriteApplied { changedtick, .. }) = (after_edit, &msg) {
            let tick = *changedtick;
            self.settle("the write's edit is folded", |rig| {
                rig.review()
                    .and_then(|review| review.in_flight.as_ref())
                    .is_none_or(|write| write.seen.is_some_and(|seen| seen >= tick))
            });
        }
        let effects = view_core::update::update(&mut self.model, msg);
        self.carry(effects);
    }

    /// Folds what the engine sends about the review until `done` holds.
    fn settle(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + common::rpc_deadline_for(4);
        while !done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            let msg = self
                .live
                .rx
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("timed out: {what}"));
            if matches!(
                msg,
                Msg::HiddenBufferLoaded { .. }
                    | Msg::BufTextChanged { .. }
                    | Msg::BufDetached { .. }
            ) {
                let effects = view_core::update::update(&mut self.model, msg);
                self.carry(effects);
            }
        }
    }

    fn review(&self) -> Option<&DiffReviewState> {
        self.model.ai_panel().pending_diff.as_ref()
    }

    fn bound(&self) -> bool {
        self.review()
            .is_some_and(|review| review.sync == ReviewSync::Live)
    }

    fn statuses(&self) -> Vec<HunkStatus> {
        self.review()
            .map(|review| review.hunks.iter().map(|hunk| hunk.status).collect())
            .unwrap_or_default()
    }

    /// Presses `verb` and leaves its write's answer queued.
    fn press(&mut self, verb: &str) {
        let effects = view_core::update::update(
            &mut self.model,
            Msg::FeatureInvoke {
                generation: None,
                feature: "review".to_owned(),
                verb: verb.to_owned(),
            },
        );
        self.carry(effects);
    }

    /// Presses `verb` and folds every answer it and what it led to owe.
    fn verb(&mut self, verb: &str) {
        self.press(verb);
        while !self.answers.is_empty() {
            self.answer(true);
        }
    }

    /// Replaces the engine with a fresh one, the old one ended by `end`,
    /// readying the review first as the loop does.
    fn replace(&mut self, end: impl FnOnce(&mut Engine)) {
        end(&mut self.live.engine);
        let effects = view_core::update::forget_engine_reviews(&mut self.model);
        self.carry(effects);
        self.live = live(&[]);
        self.started();
    }

    /// The buffer the review is bound to.
    fn buf(&self) -> u64 {
        self.review().and_then(|review| review.buffer).unwrap().0
    }

    fn lines(&self, buf: u64) -> String {
        self.live
            .engine
            .handle
            .eval_str(&format!("join(getbufline({buf}, 1, '$'), ',')"))
            .unwrap()
    }

    fn save(&self, buf: u64) {
        self.live
            .engine
            .handle
            .command(&format!(
                "lua vim.api.nvim_buf_call({buf}, function() vim.cmd('write') end)"
            ))
            .unwrap();
    }

    fn transcript(&self) -> Vec<String> {
        self.model
            .ai_panel()
            .transcript
            .iter()
            .map(|entry| entry.text.clone())
            .collect()
    }

    fn notices(&self) -> Vec<String> {
        self.model
            .engine
            .messages
            .entries
            .iter()
            .map(|entry| {
                entry
                    .content()
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect()
            })
            .collect()
    }
}

fn fixture(label: &str, bytes: &[u8]) -> (ScratchDir, PathBuf) {
    let scratch = ScratchDir::new(label).unwrap();
    let path = scratch.path().join("proposed.txt");
    std::fs::write(&path, bytes).unwrap();
    (scratch, path)
}

/// Quits the engine with its unsaved text, as a restart that ran no save
/// does.
fn quit(engine: &mut Engine) {
    let _ = engine.handle.command("qa!");
    assert!(
        engine.handle.wait_until_settled(common::rpc_deadline()),
        "the engine never closed its channel"
    );
}

/// Kills the engine's process, as a crash does.
fn crash(engine: &mut Engine) {
    let pid = engine.pid();
    let _ = engine.kill_exit();
    assert!(!common::pid_running(pid), "the engine still runs");
}

/// An engine restarted after a hunk was accepted and never saved comes back
/// without it, and the review closes naming the hunk it lost.
#[test]
fn a_restart_that_lost_an_accepted_hunk_closes_the_review_naming_it() {
    let (_scratch, path) = fixture("review-rebind-lost", OLD.as_bytes());
    let mut rig = Rig::new(&path, OLD, GROWN, &[]);
    rig.settle("the review binds", Rig::bound);
    let buf = rig.buf();
    rig.verb("accept");
    assert_eq!(rig.lines(buf), "a,B1,B2,B3,c,d,e,f,g", "the accept wrote");

    rig.replace(quit);
    rig.settle("the review closes", |rig| rig.review().is_none());
    assert!(
        rig.transcript().iter().any(
            |line| line.contains("no longer holds the changes") && line.contains("hunk 1 of 2")
        ),
        "{:?}",
        rig.transcript()
    );
}

/// An accept that added rows, saved, then an engine ended by `end`: the
/// review binds on the replacement with the open hunk on the rows the
/// accept moved it to, and its accept writes there.
fn an_accepted_and_saved_hunk_above_an_open_one_survives(label: &str, end: fn(&mut Engine)) {
    let (_scratch, path) = fixture(label, OLD.as_bytes());
    let mut rig = Rig::new(&path, OLD, GROWN, &[]);
    rig.settle("the review binds", Rig::bound);
    rig.verb("accept");
    rig.save(rig.buf());

    rig.replace(end);
    rig.settle("the review binds again", Rig::bound);
    assert_eq!(rig.statuses(), [HunkStatus::Accepted, HunkStatus::Fresh]);
    let buf = rig.buf();
    rig.verb("accept");
    assert_eq!(rig.lines(buf), "a,B1,B2,B3,c,d,e,F,g");
    assert!(rig.review().is_none(), "both accepts were answered");
}

#[test]
fn a_restart_binds_the_open_hunk_below_an_accepted_and_saved_one_on_its_moved_rows() {
    an_accepted_and_saved_hunk_above_an_open_one_survives("review-rebind-kept", quit);
}

#[test]
fn a_crash_binds_the_open_hunk_below_an_accepted_and_saved_one_on_its_moved_rows() {
    an_accepted_and_saved_hunk_above_an_open_one_survives("review-rebind-crash", crash);
}

/// Two accepts pressed before the first is answered: the second is
/// written once the first write's answer and edit are folded, on the rows
/// that edit moved it to.
#[test]
fn a_second_accept_pressed_before_the_first_is_answered_writes_the_moved_rows() {
    let (_scratch, path) = fixture("review-held", OLD.as_bytes());
    let mut rig = Rig::new(&path, OLD, GROWN, &[]);
    rig.settle("the review binds", Rig::bound);
    let buf = rig.buf();
    rig.press("accept");
    rig.press("accept");
    assert_eq!(rig.answers.len(), 1, "the second accept is held");
    while !rig.answers.is_empty() {
        rig.answer(true);
    }
    assert_eq!(rig.lines(buf), "a,B1,B2,B3,c,d,e,F,g");
    assert!(rig.review().is_none());
}

/// The first write's answer folded before its edit: the held accept is
/// not written over rows that edit moved, the review reads the file again,
/// says which decision to make again, and that decision then writes the
/// right rows.
#[test]
fn an_answer_folded_before_its_edit_reads_the_file_again_and_writes_nothing_wrong() {
    let (_scratch, path) = fixture("review-held-unseen", OLD.as_bytes());
    let mut rig = Rig::new(&path, OLD, GROWN, &[]);
    rig.settle("the review binds", Rig::bound);
    let buf = rig.buf();
    rig.press("accept");
    rig.press("accept");
    rig.answer(false);
    assert!(rig.answers.is_empty(), "nothing more was written");
    rig.settle("the review binds again", Rig::bound);
    assert_eq!(rig.lines(buf), "a,B1,B2,B3,c,d,e,f,g");
    assert_eq!(rig.statuses(), [HunkStatus::Accepted, HunkStatus::Fresh]);
    assert!(
        rig.notices()
            .iter()
            .any(|text| text == "This decision was not applied: accept hunk 2. Make it again."),
        "{:?}",
        rig.notices()
    );
    rig.verb("accept");
    assert_eq!(rig.lines(buf), "a,B1,B2,B3,c,d,e,F,g");
}

/// The same order with nothing held: the hunk still open below the write
/// names rows its edit moved, so the review reads the file again before
/// that hunk's accept writes, and the accept then writes the right rows.
#[test]
fn an_answer_folded_before_its_edit_with_nothing_held_reads_the_file_again() {
    let (_scratch, path) = fixture("review-unseen", OLD.as_bytes());
    let mut rig = Rig::new(&path, OLD, GROWN, &[]);
    rig.settle("the review binds", Rig::bound);
    let buf = rig.buf();
    rig.press("accept");
    rig.answer(false);
    assert!(!rig.bound(), "the review reads the file again");
    rig.settle("the review binds again", Rig::bound);
    assert_eq!(rig.lines(buf), "a,B1,B2,B3,c,d,e,f,g");
    assert_eq!(rig.statuses(), [HunkStatus::Accepted, HunkStatus::Fresh]);
    assert!(
        rig.notices()
            .iter()
            .any(|text| text.contains("lost track of a change it wrote")),
        "{:?}",
        rig.notices()
    );
    rig.verb("accept");
    assert_eq!(rig.lines(buf), "a,B1,B2,B3,c,d,e,F,g");
    assert!(rig.review().is_none(), "both accepts were answered");
}

/// A file nvim reads with `\r` line ends binds fresh, takes the accepted
/// row, and is saved with `\r` line ends.
#[test]
fn a_mac_file_binds_fresh_and_is_saved_in_its_own_line_ends() {
    let (_scratch, path) = fixture("review-mac", b"a\rb\rc\r");
    let mut rig = Rig::new(
        &path,
        "a\rb\rc\r",
        "a\rB\rc\r",
        &["set fileformats=unix,dos,mac"],
    );
    rig.settle("the review binds", Rig::bound);
    let review = rig.review().unwrap();
    assert_eq!(review.hunks.len(), 1);
    assert_eq!(review.hunks[0].status, HunkStatus::Fresh);

    let buf = rig.buf();
    rig.verb("accept");
    assert_eq!(rig.lines(buf), "a,B,c");
    rig.save(buf);
    assert_eq!(std::fs::read(&path).unwrap(), b"a\rB\rc\r");
}
