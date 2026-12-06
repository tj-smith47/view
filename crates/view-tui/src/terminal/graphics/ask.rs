//! The graphics questions a launch inside tmux asks again until the
//! terminal behind tmux answers.
//!
//! A tmux that reads the probe's wrapped queries in the same read as the
//! pane's alternate-screen entry writes its terminal neither, and no answer
//! ever comes. Captured in `docs/terminal-probe-wire-capture.md`, "Pictures
//! through tmux".

use std::io::Write;
use std::time::{Duration, Instant};

use view_core::model::TermCaps;

/// How long after the probe handed the terminal over each repeat goes out.
const REPEATS: [Duration; 4] = [
    Duration::from_millis(50),
    Duration::from_millis(200),
    Duration::from_millis(650),
    Duration::from_millis(2000),
];

/// How many times a focus gain or a resize starts [`REPEATS`] over once
/// they are spent. Either can follow tmux coming to pass commands on: a
/// terminal attached, a window shown again, or `allow-passthrough` set.
const RESTARTS: usize = 4;

/// The repeats still owed, and since when.
#[derive(Debug, Default)]
pub(super) struct Ask {
    /// When the probe handed the terminal over or the repeats last started
    /// over, `None` where nothing is owed: no wrapped query went out, or
    /// the answer is in.
    since: Option<Instant>,
    /// How many of [`REPEATS`] are behind.
    timed: usize,
    /// How many of [`RESTARTS`] are behind.
    restarts: usize,
}

impl Ask {
    /// Starts the repeats for a probe that wrote its wrapped queries and
    /// handed the terminal over at `now`.
    pub(super) fn start(&mut self, now: Instant) {
        *self = Self {
            since: Some(now),
            ..Self::default()
        };
    }

    /// Ends the repeats for good once `caps` carry an answer: one that came
    /// back through tmux, or a bare one, which means no tmux stands between.
    pub(super) fn follow(&mut self, caps: &TermCaps) {
        if caps.tmux.answered || caps.kitty_graphics {
            self.since = None;
        }
    }

    /// Starts the repeats over from `now` for a focus gain or a resize,
    /// where they are spent and unanswered.
    pub(super) fn changed(&mut self, now: Instant) {
        if self.since.is_some() && self.timed == REPEATS.len() && self.restarts < RESTARTS {
            self.since = Some(now);
            self.timed = 0;
            self.restarts += 1;
        }
    }

    /// Counts the repeats still owed from `now`, for a terminal view has
    /// back after a loan or a held paint. None was written meanwhile.
    pub(super) fn resume(&mut self, now: Instant) {
        if let Some(since) = &mut self.since {
            *since = now;
        }
    }

    /// When the next repeat is due, or `None` when none is owed.
    fn next(&self) -> Option<Instant> {
        let since = self.since?;
        REPEATS.get(self.timed).map(|offset| since + *offset)
    }

    /// How long from `now` until [`write`](Self::write) has something to
    /// write, or `None` when nothing is owed.
    pub(super) fn due(&self, now: Instant) -> Option<Duration> {
        self.next().map(|at| at.saturating_duration_since(now))
    }

    /// Writes the two wrapped queries once when a repeat is due at `now`.
    /// One write stands for every repeat due by then.
    ///
    /// # Errors
    ///
    /// Returns the error `out` fails a write with.
    pub(super) fn write<W: Write>(&mut self, out: &mut W, now: Instant) -> std::io::Result<()> {
        let Some(since) = self
            .since
            .filter(|_| self.next().is_some_and(|at| at <= now))
        else {
            return Ok(());
        };
        self.timed += REPEATS[self.timed..]
            .iter()
            .take_while(|offset| since + **offset <= now)
            .count();
        crate::tiers::write_tmux_queries(out)?;
        out.flush()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl super::super::Term {
    /// Starts the asks through tmux from `now`, as a launch whose probe
    /// wrote its graphics queries wrapped does.
    #[doc(hidden)]
    pub fn ask_through_tmux_from(&mut self, now: Instant) {
        self.transmitted.ask_again_through_tmux(now);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// The two wrapped queries, as the probe writes them.
    fn queries() -> Vec<u8> {
        let mut out = Vec::new();
        crate::tiers::write_tmux_queries(&mut out).unwrap();
        out
    }

    /// What `ask` writes at `now`.
    fn written(ask: &mut Ask, now: Instant) -> Vec<u8> {
        let mut out = Vec::new();
        ask.write(&mut out, now).unwrap();
        out
    }

    /// Writes every repeat of the run that started at `start` and returns
    /// how many bytes went out.
    fn spend(ask: &mut Ask, start: Instant) -> usize {
        REPEATS
            .iter()
            .map(|offset| written(ask, start + *offset).len())
            .sum()
    }

    #[test]
    fn nothing_is_asked_again_where_no_wrapped_query_went_out() {
        let mut ask = Ask::default();
        let now = Instant::now();
        ask.changed(now);
        assert_eq!(ask.due(now), None);
        assert!(written(&mut ask, now + REPEATS[3]).is_empty());
    }

    #[test]
    fn an_unanswered_query_is_asked_again_at_each_offset_and_then_no_more() {
        let mut ask = Ask::default();
        let start = Instant::now();
        ask.start(start);
        assert_eq!(ask.due(start), Some(REPEATS[0]));
        assert!(
            written(&mut ask, start).is_empty(),
            "before the first offset"
        );
        for offset in REPEATS {
            assert_eq!(
                written(&mut ask, start + offset),
                queries(),
                "at {offset:?}"
            );
            assert!(written(&mut ask, start + offset).is_empty(), "twice");
        }
        assert_eq!(ask.due(start + REPEATS[3]), None, "a fifth is owed");
        assert!(written(&mut ask, start + Duration::from_secs(60)).is_empty());
    }

    #[test]
    fn one_write_stands_for_every_repeat_already_due() {
        let mut ask = Ask::default();
        let start = Instant::now();
        ask.start(start);
        assert_eq!(written(&mut ask, start + REPEATS[2]), queries());
        assert_eq!(
            ask.due(start + REPEATS[2]),
            Some(REPEATS[3] - REPEATS[2]),
            "the offsets passed over are asked for again"
        );
    }

    #[test]
    fn an_answer_ends_the_repeats() {
        for answered in [
            TermCaps::default().with_tmux(true, false),
            TermCaps::default().with_kitty_graphics(true),
        ] {
            let mut ask = Ask::default();
            let start = Instant::now();
            ask.start(start);
            ask.follow(&TermCaps::default());
            assert!(ask.due(start).is_some(), "ended with no answer");
            ask.follow(&answered);
            assert_eq!(ask.due(start), None, "{answered:?}");
            ask.changed(start);
            assert!(written(&mut ask, start + REPEATS[3]).is_empty());
        }
    }

    /// Only the unix input path reads an answer once the probe is over, so
    /// a repeat anywhere else is a query whose answer is typed as keys.
    #[test]
    fn the_repeats_start_only_where_the_input_path_reads_their_answer() {
        let source = include_str!("../../terminal.rs");
        assert!(
            source.contains(concat!(
                "#[cfg(unix)]\n",
                "        if outcome.asked_through_tmux {\n"
            )),
            "the repeats start on a platform whose input path reads no answer"
        );
    }

    #[test]
    fn the_repeats_left_after_a_loan_are_counted_from_its_end() {
        let mut ask = Ask::default();
        let start = Instant::now();
        ask.start(start);
        assert_eq!(written(&mut ask, start + REPEATS[1]), queries());
        let back = start + Duration::from_secs(90);
        ask.resume(back);
        assert_eq!(ask.due(back), Some(REPEATS[2]), "due at once after a loan");
        assert!(written(&mut ask, back).is_empty());
        assert_eq!(written(&mut ask, back + REPEATS[2]), queries());
        assert_eq!(written(&mut ask, back + REPEATS[3]), queries());
        ask.resume(back + Duration::from_secs(90));
        assert_eq!(ask.due(back + Duration::from_secs(90)), None, "a fifth");
        // nothing owed stays nothing owed
        let mut none = Ask::default();
        none.resume(back);
        assert_eq!(none.due(back), None);
    }

    #[test]
    fn a_focus_gain_or_a_resize_starts_the_spent_repeats_over_a_bounded_number_of_times() {
        let mut ask = Ask::default();
        let start = Instant::now();
        ask.start(start);
        // the first frame is a resize, and lands while the repeats run
        ask.changed(start);
        assert_eq!(ask.due(start), Some(REPEATS[0]));
        let mut total = spend(&mut ask, start);
        let mut now = start + REPEATS[3];
        for nth in 0..RESTARTS {
            now += Duration::from_secs(30);
            assert_eq!(ask.due(now), None, "restart {nth} came unasked");
            ask.changed(now);
            assert_eq!(ask.due(now), Some(REPEATS[0]), "restart {nth}");
            total += spend(&mut ask, now);
        }
        ask.changed(now + Duration::from_secs(30));
        assert_eq!(ask.due(now + Duration::from_secs(30)), None, "a fifth");
        assert_eq!(
            total,
            (1 + RESTARTS) * REPEATS.len() * 78,
            "what a terminal that never answers is sent"
        );
    }
}
