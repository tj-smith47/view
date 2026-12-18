//! The decisions a person makes on a review while one of its writes waits
//! for nvim's answer: held in the order they were made, and taken once that
//! answer has landed and the write's own edit has been folded.

use super::{DiffReviewState, Refusal};
use crate::msg::Effect;
use crate::native::diff::HunkStatus;

/// One decision a person made on a review, as [`DiffReviewState::decide`]
/// takes it. The index names the hunk the decision was made on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Accept the hunk at the index.
    Accept(usize),
    /// Accept every fresh hunk as one write.
    AcceptAll,
    /// Decline the hunk at the index.
    Reject(usize),
    /// Decline every open hunk.
    RejectAll,
    /// Re-anchor the stale hunk at the index.
    ReDiff(usize),
}

impl Decision {
    fn writes(self) -> bool {
        matches!(self, Self::Accept(_) | Self::AcceptAll)
    }

    /// The decision as a notice names it, its hunk counted from 1.
    #[must_use]
    pub fn words(self) -> String {
        match self {
            Self::Accept(index) => format!("accept hunk {}", index + 1),
            Self::AcceptAll => "accept all".to_owned(),
            Self::Reject(index) => format!("reject hunk {}", index + 1),
            Self::RejectAll => "reject all".to_owned(),
            Self::ReDiff(index) => format!("re-diff hunk {}", index + 1),
        }
    }
}

impl DiffReviewState {
    /// Takes one decision. One made while a write waits for its answer is
    /// held, along with every decision after it, and applied once that
    /// answer lands (see [`Self::replay_held`]); held, it answers no
    /// effects. A decision whose hunk is already held or being written is
    /// ignored the same way, as is an accept-all with no fresh hunk left
    /// that neither covers. Each decision then answers as its own verb does.
    ///
    /// # Errors
    ///
    /// [`Refusal::Left`] once the person has left the review, and otherwise
    /// the decision's own [`Refusal`] when it is applied at once.
    pub fn decide(&mut self, decision: Decision) -> Result<Vec<Effect>, Refusal> {
        if self.leaving {
            return Err(Refusal::Left);
        }
        if self.repeats(decision) {
            return Ok(Vec::new());
        }
        if !self.held.is_empty() || (decision.writes() && self.in_flight.is_some()) {
            self.held.push_back(decision);
            return Ok(Vec::new());
        }
        self.apply(decision)
    }

    fn apply(&mut self, decision: Decision) -> Result<Vec<Effect>, Refusal> {
        match decision {
            Decision::Accept(index) => self.accept(index),
            Decision::AcceptAll => self.accept_all(),
            Decision::Reject(index) => self.reject(index).map(|()| Vec::new()),
            Decision::RejectAll => self.reject_all().map(|()| Vec::new()),
            Decision::ReDiff(index) => self.re_diff(index).map(|()| Vec::new()),
        }
    }

    /// Whether `decision` asks again for what a held decision or the write
    /// on the wire already does.
    fn repeats(&self, decision: Decision) -> bool {
        match decision {
            Decision::Accept(index) | Decision::Reject(index) => self.is_claimed(index),
            Decision::ReDiff(_) | Decision::RejectAll => self.held.contains(&decision),
            Decision::AcceptAll => {
                (self.in_flight.is_some() || !self.held.is_empty())
                    && !self.hunks.iter().enumerate().any(|(index, hunk)| {
                        hunk.status == HunkStatus::Fresh && !self.is_claimed(index)
                    })
            }
        }
    }

    /// Applies the held decisions in order until one of them puts a write
    /// on the wire, answering their effects and the refusals they met.
    /// Called once a write's answer has landed, or been refused.
    pub fn replay_held(&mut self) -> (Vec<Effect>, Vec<Refusal>) {
        let (mut effects, mut refusals) = (Vec::new(), Vec::new());
        while self.in_flight.is_none() {
            let Some(decision) = self.held.pop_front() else {
                break;
            };
            match self.apply(decision) {
                Ok(more) => effects.extend(more),
                Err(why) => refusals.push(why),
            }
        }
        (effects, refusals)
    }

    /// The decisions waiting for a write's answer, oldest first.
    #[must_use]
    pub fn held(&self) -> &std::collections::VecDeque<Decision> {
        &self.held
    }

    /// Takes every held decision off the review, oldest first. The caller
    /// says which decisions were not applied.
    pub fn drop_held(&mut self) -> Vec<Decision> {
        self.held.drain(..).collect()
    }

    /// Takes the held accepts and accept-alls off the review, oldest first,
    /// keeping the rest in their order.
    pub(super) fn drop_held_writes(&mut self) -> Vec<Decision> {
        let (writes, kept) = self.held.drain(..).partition(|decision| decision.writes());
        self.held = kept;
        writes.into_iter().collect()
    }

    /// Whether the hunk at `index` still waits for a decision: open, and
    /// named by no held one.
    #[must_use]
    pub fn is_undecided(&self, index: usize) -> bool {
        self.hunks
            .get(index)
            .is_some_and(|hunk| hunk.status.is_open())
            && !self.is_claimed(index)
    }

    /// Whether the hunk at `index` is being written, or a held decision
    /// decides it.
    pub(super) fn is_claimed(&self, index: usize) -> bool {
        let Some(hunk) = self.hunks.get(index) else {
            return false;
        };
        self.in_flight
            .as_ref()
            .is_some_and(|write| write.hunks.contains(&index))
            || self.held.iter().any(|decision| match *decision {
                Decision::Accept(at) | Decision::Reject(at) => at == index,
                Decision::AcceptAll => hunk.status == HunkStatus::Fresh,
                Decision::RejectAll => hunk.status.is_open(),
                Decision::ReDiff(_) => false,
            })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::PathBuf;

    use super::*;
    use crate::msg::{BufferHandle, LegendFit, RpcCall, TextEdit};
    use crate::native::ai_panel::ReviewSync;
    use crate::native::diff::{hunk, BufTextChangedEvent};

    const OLD: &str = "a\nb\nc\nd\ne\nf\ng\n";
    /// Two hunks that keep the row count.
    const KEPT: &str = "a\nB\nc\nd\ne\nF\ng\n";
    /// Two hunks, the first replacing one row with three.
    const GROWN: &str = "a\nB1\nB2\nB3\nc\nd\ne\nF\ng\n";
    const BUF: BufferHandle = BufferHandle(9);

    fn review(new: &str) -> DiffReviewState {
        let mut state =
            DiffReviewState::new(1, PathBuf::from("/w/a.rs"), 3, hunk::diff(Some(OLD), new));
        let rows = state.proposed_rows();
        assert_eq!(state.bind(3, Some(BUF), 11, &rows).len(), 1);
        state
    }

    /// The tick a single write names, and its `undojoin`.
    fn written(effects: &[Effect]) -> Option<(u64, bool, &[TextEdit])> {
        match effects {
            [Effect::Rpc(RpcCall::BufSetText {
                expected_changedtick: Some(tick),
                undojoin,
                edits,
                ..
            })] => Some((*tick, *undojoin, edits)),
            _ => None,
        }
    }

    /// nvim's report of the first hunk's write: row 1 replaced by `lines`.
    fn first_written(lines: &[&str], changedtick: u64) -> BufTextChangedEvent {
        BufTextChangedEvent {
            buf: BUF,
            generation: 3,
            firstline: 1,
            lastline: 2,
            linedata: lines.iter().map(|line| (*line).to_owned()).collect(),
            changedtick,
            desynced: false,
        }
    }

    fn header_rows(state: &DiffReviewState) -> Vec<String> {
        state
            .marks()
            .into_iter()
            .find(|mark| mark.current)
            .and_then(|mark| mark.header.first().cloned())
            .map(|fit: LegendFit| fit.rows)
            .unwrap_or_default()
    }

    /// A second accept made while the first write waits for its answer is
    /// held, and written once that answer lands and its edit is folded,
    /// naming the tick the first write produced.
    #[test]
    fn a_second_accept_waits_for_the_first_writes_answer() {
        let mut state = review(KEPT);
        let first = state.decide(Decision::Accept(0)).unwrap();
        assert_eq!(written(&first).map(|w| (w.0, w.1)), Some((11, false)));
        assert!(state.decide(Decision::Accept(1)).unwrap().is_empty());
        assert_eq!(state.held(), &[Decision::Accept(1)]);
        assert_eq!(state.hunks[1].status, HunkStatus::Fresh);
        assert!(!state.is_undecided(1), "a held hunk is decided");
        assert!(!state.is_finished());

        state.apply_change(&first_written(&["B"], 12));
        state.note_write_applied(BUF, 3, 12);
        let (effects, refusals) = state.replay_held();
        assert_eq!(written(&effects).map(|w| (w.0, w.1)), Some((12, true)));
        assert!(refusals.is_empty());
        assert!(state.held().is_empty());
        assert!(!state.is_finished(), "the second write waits");
        state.note_write_applied(BUF, 3, 13);
        assert!(state.replay_held().0.is_empty());
        assert!(state.is_finished());
    }

    /// The held accept below a hunk that adds rows is written where the
    /// first write's edit moved it, once that edit is folded.
    #[test]
    fn a_held_accept_below_a_grown_hunk_writes_the_rows_the_first_write_moved_it_to() {
        let mut state = review(GROWN);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        let _ = state.decide(Decision::Accept(1)).unwrap();
        state.apply_change(&first_written(&["B1", "B2", "B3"], 12));
        state.note_write_applied(BUF, 3, 12);
        let (effects, _) = state.replay_held();
        let (tick, _, edits) = written(&effects).expect("the held accept writes");
        assert_eq!(tick, 12);
        assert_eq!(edits[0].start_row, 7, "row 5 moved down by two");
    }

    /// An answer that lands before the first write's edit is folded leaves
    /// that write unconfirmed and takes no held decision: the rows those
    /// decisions name are still where the write left them.
    #[test]
    fn an_answer_before_the_first_writes_edit_takes_no_held_decision() {
        let mut state = review(GROWN);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        let _ = state.decide(Decision::Accept(1)).unwrap();
        state.note_write_applied(BUF, 3, 12);
        assert!(state.write_unconfirmed(BUF, 3));
        let (effects, refusals) = state.replay_held();
        assert!(effects.is_empty() && refusals.is_empty(), "{effects:?}");
        let (reread, dropped) = state.rebind_here(4);
        assert_eq!(dropped, [Decision::Accept(1)]);
        assert!(state.held().is_empty());
        assert!(reread
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::LoadHidden { .. }))));
        assert!(state.has_unconfirmed_write());
    }

    /// With nothing held, an answer whose edit was not folded still leaves
    /// the write unconfirmed while a hunk below it is undecided: that hunk
    /// names rows the write moved. No accept writes until the file is read
    /// again.
    #[test]
    fn an_answer_before_its_edit_with_a_hunk_still_undecided_is_unconfirmed() {
        let mut state = review(GROWN);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        state.note_write_applied(BUF, 3, 12);
        assert!(state.write_unconfirmed(BUF, 3));
        assert!(state.decide(Decision::Accept(1)).unwrap().is_empty());
        let (reread, dropped) = state.rebind_here(4);
        assert_eq!(dropped, [Decision::Accept(1)]);
        assert!(reread
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::LoadHidden { .. }))));
        assert_eq!(
            state.decide(Decision::Accept(1)).err(),
            Some(Refusal::NotLive)
        );
    }

    /// The same answer for the last write the review owed is taken: nothing
    /// is left to write over the rows it moved, and the review finishes.
    #[test]
    fn an_answer_before_its_edit_for_the_last_write_finishes_the_review() {
        let mut state = review(GROWN);
        let _ = state.decide(Decision::Reject(1)).unwrap();
        let _ = state.decide(Decision::Accept(0)).unwrap();
        state.note_write_applied(BUF, 3, 12);
        assert!(!state.write_unconfirmed(BUF, 3));
        assert!(state.is_finished());
    }

    /// A refused write drops the accepts held behind it and keeps the
    /// rejects, which [`DiffReviewState::replay_held`] then applies.
    #[test]
    fn a_refused_write_drops_the_held_writes_and_keeps_the_held_rejects() {
        let mut state = DiffReviewState::new(
            1,
            PathBuf::from("/w/a.rs"),
            3,
            hunk::diff(
                Some("a\nb\nc\nd\ne\nf\ng\nh\ni\n"),
                "a\nB\nc\nd\ne\nF\ng\nh\nI\n",
            ),
        );
        let rows = state.proposed_rows();
        let _ = state.bind(3, Some(BUF), 11, &rows);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        let _ = state.decide(Decision::Accept(1)).unwrap();
        let _ = state.decide(Decision::Reject(2)).unwrap();
        let dropped = state.note_write_refused(BUF, 3);
        assert_eq!(dropped, [Decision::Accept(1)]);
        assert_eq!(state.held(), &[Decision::Reject(2)]);
        let (effects, refusals) = state.replay_held();
        assert!(effects.is_empty() && refusals.is_empty());
        let statuses: Vec<HunkStatus> = state.hunks.iter().map(|hunk| hunk.status).collect();
        assert_eq!(
            statuses,
            [HunkStatus::Stale, HunkStatus::Fresh, HunkStatus::Rejected]
        );
        assert!(state.is_undecided(1));
    }

    /// An accept-all made while a write waits is held, and once applied
    /// takes only the hunks still fresh.
    #[test]
    fn an_accept_all_during_a_pending_write_writes_the_rest_after_its_answer() {
        let mut state = review(KEPT);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        assert!(state.decide(Decision::AcceptAll).unwrap().is_empty());
        assert!(!state.is_undecided(1));
        state.apply_change(&first_written(&["B"], 12));
        state.note_write_applied(BUF, 3, 12);
        let (effects, refusals) = state.replay_held();
        let (tick, _, edits) = written(&effects).expect("the held accept-all writes");
        assert_eq!(tick, 12);
        assert!(refusals.is_empty());
        assert_eq!(edits.len(), 1, "only the hunk still fresh is written");
    }

    /// A reject writes nothing and touches no hunk the pending write
    /// carries, so it applies at once; one made behind a held decision
    /// waits its turn.
    #[test]
    fn a_reject_during_a_pending_write_applies_at_once_unless_something_is_held() {
        let mut state = review(KEPT);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        assert!(state.decide(Decision::Reject(1)).unwrap().is_empty());
        assert_eq!(state.hunks[1].status, HunkStatus::Rejected);
        assert!(state.held().is_empty());
        assert!(!state.is_finished(), "the write still waits");
        state.note_write_applied(BUF, 3, 12);
        assert!(state.is_finished());

        let mut state = review(KEPT);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        let _ = state.decide(Decision::Accept(1)).unwrap();
        let _ = state.decide(Decision::RejectAll).unwrap();
        assert_eq!(state.held(), &[Decision::Accept(1), Decision::RejectAll]);
        assert_eq!(state.hunks[1].status, HunkStatus::Fresh);
    }

    /// A decision whose hunk is already held or being written is ignored,
    /// and so is an accept-all with every fresh hunk already covered. The
    /// held hunk's header says it is queued and offers no decision key.
    #[test]
    fn a_repeated_decision_is_ignored_and_a_held_hunk_says_it_is_queued() {
        let mut state = review(KEPT);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        assert!(state.decide(Decision::Accept(0)).unwrap().is_empty());
        let _ = state.decide(Decision::Accept(1)).unwrap();
        for again in [
            Decision::Accept(1),
            Decision::Reject(1),
            Decision::AcceptAll,
            Decision::Accept(0),
        ] {
            assert!(state.decide(again).unwrap().is_empty());
        }
        assert_eq!(state.held(), &[Decision::Accept(1)]);
        state.cursor = 1;
        let rows = header_rows(&state);
        assert_eq!(rows.first().map(String::as_str), Some("hunk 2/2 -- queued"));
        assert!(
            rows.iter().all(|row| !row.contains("accept")),
            "a queued hunk offers no decision: {rows:?}"
        );
    }

    /// Once the person has left the review, no decision is taken.
    #[test]
    fn a_decision_after_the_review_was_left_is_refused() {
        let mut state = review(KEPT);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        state.leaving = true;
        assert!(matches!(
            state.decide(Decision::Accept(1)),
            Err(Refusal::Left)
        ));
        assert!(matches!(
            state.decide(Decision::RejectAll),
            Err(Refusal::Left)
        ));
        assert!(state.held().is_empty());
        assert_eq!(state.hunks[1].status, HunkStatus::Fresh);
    }

    /// An engine replaced under held decisions drops them and answers
    /// them, so the caller can say which to make again.
    #[test]
    fn an_unbind_answers_the_decisions_it_dropped() {
        let mut state = review(KEPT);
        let _ = state.decide(Decision::Accept(0)).unwrap();
        let _ = state.decide(Decision::Accept(1)).unwrap();
        assert_eq!(state.unbind(5), [Decision::Accept(1)]);
        assert_eq!(state.sync, ReviewSync::Rebinding);
        assert!(state.held().is_empty());
    }
}
