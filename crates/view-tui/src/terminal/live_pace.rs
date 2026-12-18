//! The rate the terminal takes a live picture at. The loop thread writes
//! every frame itself, so a terminal behind a slow link that takes a second
//! over a frame's bytes holds every key typed meanwhile. Two readings set
//! the rate: how long a write that carried a live picture held the loop,
//! and how long the terminal took to answer a status question sent behind
//! one, which sees the bytes a link holds in its buffers after the write
//! has returned.

use std::time::{Duration, Instant};

use view_surface::{LayerKind, Surface};

/// The share of each second the writes of live pictures may hold the loop
/// thread, as its divisor: a quarter, which leaves the rest to keys.
const SHARE: u32 = 4;

/// The rates below the file medium's own that a bound is rounded down to,
/// so a reading moving a little leaves a run's rate where it is.
const RUNGS: [u32; 6] = [1, 2, 3, 6, 12, 24];

/// How long a slow reading takes to count half as much, so one stall
/// lowers the rate for a few seconds and a slow link keeps it low.
const HALF_LIFE: Duration = Duration::from_secs(1);

/// How long the readings have to allow a higher rate before the rate is
/// raised one rung.
const RAISE_AFTER: Duration = Duration::from_secs(1);

/// How long a status question may go unanswered before the terminal is
/// taken to answer none for the rest of the session.
pub(super) const SILENT_AFTER: Duration = Duration::from_secs(10);

/// Where the status question stands.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// None is waiting for its answer.
    #[default]
    Idle,
    /// One was sent at this instant.
    Asked(Instant),
    /// One went unanswered, and none is sent again.
    Silent,
}

/// What [`Term`](super::Term) knows of its live writes.
#[derive(Debug, Default)]
pub(super) struct LivePace {
    /// The stream and seq of each live picture the last frame showed.
    shown: Vec<(u32, u64)>,
    /// Whether the frame queued last draws, in its cells, a frame of a
    /// stream the one before it did not show.
    advanced_in_cells: bool,
    /// The slowest recent reading, as it stood at `read_at`.
    cost: Duration,
    read_at: Option<Instant>,
    /// The most frames a second the terminal takes, `None` for any rate.
    rate: Option<u32>,
    /// Since when the readings have allowed a rate above `rate`, or when
    /// it last changed.
    steady_since: Option<Instant>,
    probe: Probe,
}

impl LivePace {
    /// Notes which frame of each live stream `surface` shows, and whether
    /// `in_cells`, drawn in the frame's cells.
    pub(super) fn note_shown(&mut self, surface: &Surface, in_cells: bool) {
        let shown: Vec<(u32, u64)> = surface
            .layers
            .iter()
            .filter_map(|layer| match &layer.kind {
                LayerKind::Live(frame) => Some((frame.stream, frame.seq)),
                _ => None,
            })
            .collect();
        self.advanced_in_cells = in_cells && shown.iter().any(|now| !self.shown.contains(now));
        self.shown = shown;
    }

    /// Whether the cells of the frame about to be written carry a new frame
    /// of a live picture.
    pub(super) fn cells_carry(&self) -> bool {
        self.advanced_in_cells
    }

    /// Notes that a write carrying a live picture took `cost`, ending `at`.
    pub(super) fn written(&mut self, cost: Duration, at: Instant) {
        self.read(cost, at);
    }

    /// Whether a status question may be sent behind a live picture at
    /// `now`: none is waiting for its answer, and the terminal has answered
    /// every one asked before.
    pub(super) fn wants_probe(&mut self, now: Instant) -> bool {
        if let Probe::Asked(sent) = self.probe {
            if now.saturating_duration_since(sent) >= SILENT_AFTER {
                self.probe = Probe::Silent;
            }
        }
        self.probe == Probe::Idle
    }

    /// Notes that a status question was sent at `now`.
    pub(super) fn probed(&mut self, now: Instant) {
        self.probe = Probe::Asked(now);
    }

    /// Notes that the terminal answered a status question at `at`. An
    /// answer with no question waiting is another's, and changes nothing.
    pub(super) fn answered(&mut self, at: Instant) {
        let Probe::Asked(sent) = self.probe else {
            return;
        };
        let delay = at.saturating_duration_since(sent);
        if delay >= SILENT_AFTER {
            self.probe = Probe::Silent;
            return;
        }
        self.probe = Probe::Idle;
        self.read(delay, at);
    }

    /// Whether a question is waiting for an answer that can still come.
    pub(super) fn asked(&self, now: Instant) -> bool {
        matches!(self.probe, Probe::Asked(sent) if now.saturating_duration_since(sent) < SILENT_AFTER)
    }

    /// Forgets the question waiting for its answer, which goes to the
    /// program the terminal is lent to.
    pub(super) fn lent(&mut self) {
        if matches!(self.probe, Probe::Asked(_)) {
            self.probe = Probe::Idle;
        }
    }

    /// The most frames a second the terminal takes a live picture at, as of
    /// `now`, or `None` where it takes them at the highest rate. A slow
    /// reading lowers the rate at once, and the rate climbs one rung for
    /// each second the readings allow a higher one.
    pub(super) fn fps(&mut self, now: Instant) -> Option<u32> {
        let bound = bound_of(self.cost_at(now));
        let mut since = *self.steady_since.get_or_insert(now);
        if level(bound) <= level(self.rate) {
            self.rate = bound;
            self.steady_since = Some(now);
            return self.rate;
        }
        while level(self.rate) < level(bound) && now.saturating_duration_since(since) >= RAISE_AFTER
        {
            let up = RUNGS
                .into_iter()
                .find(|&fps| level(Some(fps)) > level(self.rate));
            self.rate = if level(up) > level(bound) { bound } else { up };
            since += RAISE_AFTER;
        }
        self.steady_since = Some(if self.rate == bound { now } else { since });
        self.rate
    }

    /// Folds a reading of `cost`, taken at `at`, into the slowest recent one.
    fn read(&mut self, cost: Duration, at: Instant) {
        let at = self.read_at.map_or(at, |read| read.max(at));
        self.cost = self.cost_at(at).max(cost);
        self.read_at = Some(at);
    }

    /// The slowest recent reading as it counts at `now`.
    fn cost_at(&self, now: Instant) -> Duration {
        let Some(read) = self.read_at else {
            return Duration::ZERO;
        };
        let halvings = now.saturating_duration_since(read).as_secs_f64() / HALF_LIFE.as_secs_f64();
        self.cost.mul_f64(0.5_f64.powf(halvings))
    }
}

/// A rate as a number to compare, `None` above every other.
fn level(rate: Option<u32>) -> u32 {
    rate.unwrap_or(u32::MAX)
}

/// The highest rung whose frames, each costing `cost`, keep the writes to
/// their share of a second, or `None` where the file medium's own rate
/// does.
fn bound_of(cost: Duration) -> Option<u32> {
    let per_second = |fps: u32| cost * SHARE * fps <= Duration::from_secs(1);
    if per_second(view_core::model::LIVE_FILE_FPS) {
        return None;
    }
    Some(
        RUNGS
            .into_iter()
            .rev()
            .find(|&fps| per_second(fps))
            .unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// The instant `ms` milliseconds after `t0`.
    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    /// A reading maps to the highest rate that keeps the writes to their
    /// share of a second, and a slow one lowers it at once.
    #[test]
    fn a_slow_reading_lowers_the_rate_at_once() {
        let t0 = Instant::now();
        let mut pace = LivePace::default();
        assert_eq!(pace.fps(t0), None);
        pace.written(Duration::from_millis(1), t0);
        assert_eq!(pace.fps(t0), None);
        pace.written(Duration::from_millis(20), t0);
        assert_eq!(pace.fps(t0), Some(12));
        pace.written(Duration::from_millis(400), at(t0, 10));
        assert_eq!(pace.fps(at(t0, 10)), Some(1));
    }

    /// A stall counts for a few seconds and no longer, however many fast
    /// frames follow it, and the rate climbs back one rung a second.
    #[test]
    fn a_stall_lowers_the_rate_for_seconds_and_it_climbs_back_a_rung_at_a_time() {
        let t0 = Instant::now();
        let mut pace = LivePace::default();
        pace.written(Duration::from_secs(1), t0);
        assert_eq!(pace.fps(t0), Some(1));
        let mut rates = vec![];
        for tick in 1..=200 {
            let now = at(t0, tick * 50);
            pace.written(Duration::from_micros(100), now);
            let fps = pace.fps(now);
            if rates.last() != Some(&fps) {
                rates.push(fps);
            }
        }
        assert_eq!(
            rates,
            [Some(1), Some(2), Some(3), Some(6), Some(12), Some(24), None],
            "the rate did not climb a rung at a time"
        );
        let mut pace = LivePace::default();
        pace.written(Duration::from_millis(100), t0);
        assert_eq!(pace.fps(t0), Some(2));
        for tick in 1..=24 {
            assert_eq!(
                pace.fps(at(t0, tick * 50)),
                Some(2),
                "the rate climbed before a second of fast readings"
            );
        }
        assert_eq!(pace.fps(at(t0, 1_300)), Some(3));
        assert_eq!(pace.fps(at(t0, 12_000)), None, "a stall counted too long");
    }

    /// A paused video's rate climbs while nothing is played, so the next
    /// one starts at the rate the terminal takes now.
    #[test]
    fn the_rate_climbs_while_nothing_plays() {
        let t0 = Instant::now();
        let mut pace = LivePace::default();
        pace.written(Duration::from_millis(400), t0);
        assert_eq!(pace.fps(t0), Some(1));
        assert_eq!(pace.fps(at(t0, 30_000)), None);
    }

    /// An answer that comes late lowers the rate as a slow write does, and
    /// a question is sent again once the last one is answered.
    #[test]
    fn a_late_answer_lowers_the_rate() {
        let t0 = Instant::now();
        let mut pace = LivePace::default();
        assert!(pace.wants_probe(t0));
        pace.probed(t0);
        assert!(!pace.wants_probe(at(t0, 100)), "two questions outstanding");
        pace.answered(at(t0, 600));
        assert_eq!(pace.fps(at(t0, 600)), Some(1));
        assert!(pace.wants_probe(at(t0, 600)));
    }

    /// A terminal that never answers is asked once, and its rate is the
    /// writes' alone.
    #[test]
    fn a_terminal_that_never_answers_is_asked_once() {
        let t0 = Instant::now();
        let mut pace = LivePace::default();
        pace.probed(t0);
        assert!(!pace.wants_probe(at(t0, 9_999)));
        assert!(!pace.wants_probe(at(t0, 10_000)));
        assert!(!pace.wants_probe(at(t0, 60_000)), "asked again");
        pace.answered(at(t0, 60_000));
        assert_eq!(pace.fps(at(t0, 60_000)), None, "a stale answer counted");
        assert!(
            !pace.wants_probe(at(t0, 60_001)),
            "an answer to no question had the terminal asked again"
        );
    }

    /// An answer no question is waiting for changes nothing, and the one
    /// behind it then answers nothing either.
    #[test]
    fn an_answer_out_of_turn_changes_nothing() {
        let t0 = Instant::now();
        let mut pace = LivePace::default();
        pace.answered(t0);
        assert!(pace.wants_probe(t0));
        pace.probed(at(t0, 10));
        pace.answered(at(t0, 12));
        pace.answered(at(t0, 900));
        assert_eq!(pace.fps(at(t0, 900)), None, "a second answer counted");
        pace.probed(at(t0, 1_000));
        pace.lent();
        pace.answered(at(t0, 4_000));
        assert_eq!(
            pace.fps(at(t0, 4_000)),
            None,
            "an answer during a loan counted"
        );
    }
}
