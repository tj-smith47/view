//! A stand-in for the tile's player in the bench build: frames of one solid
//! colour, a new colour each frame, sent at the rate `VIEW_LIVE_STUB_FPS`
//! names, through the [`Msg::MediaFrame`] path a playing video uses.
//!
//! It opens no library and decodes nothing, so a bench cell holding a tile
//! live times view's own frame path and no decoder's. The variable is read
//! only by a build with the `bench-taps` feature, the build the bench
//! measures, so the shipped binary has none of this compiled in.

use std::sync::{mpsc, Arc, PoisonError};
use std::time::{Duration, Instant};

use view_core::msg::Msg;
use view_core::native::media_view::MediaStatus;

use super::render::Frames;
use super::{PaneRun, Shared, Sink};

/// The rate `VIEW_LIVE_STUB_FPS` asks for, read once per process, or `None`
/// when it is unset, zero or not a number.
#[cfg(feature = "bench-taps")]
pub(super) fn fps() -> Option<u32> {
    static FPS: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *FPS.get_or_init(|| parse(std::env::var("VIEW_LIVE_STUB_FPS").ok().as_deref()))
}

fn parse(value: Option<&str>) -> Option<u32> {
    value?.trim().parse().ok().filter(|fps| *fps > 0)
}

/// The rate a stub run sends at: the rate asked for, held to the frame cap
/// the run was started with, as a player's frames are.
pub(super) fn rate(asked: u32, cap: u32) -> u32 {
    asked.min(cap)
}

/// Starts a run that plays nothing and sends a frame of the tile's size
/// `fps` times a second until it is stopped. The tile's size is read at
/// each frame, as the renderer reads it.
///
/// # Errors
///
/// The host refused the worker thread.
pub(super) fn start(
    generation: u64,
    px: (u32, u32),
    fps: u32,
    sink: Sink,
) -> std::io::Result<PaneRun> {
    // a stub run takes no keys, so its orders go nowhere
    let (orders, _) = mpsc::channel();
    let (finished, done) = mpsc::channel::<()>();
    let shared = Arc::new(Shared {
        px: std::sync::Mutex::new(px),
        ..Shared::default()
    });
    let worker = Arc::clone(&shared);
    view_proc::spawn_thread("media-stub", move || {
        play(generation, fps, &worker, &sink, Instant::now, |deadline| {
            wait_until(&worker, deadline)
        });
        drop(finished);
    })?;
    Ok(PaneRun {
        generation,
        orders,
        shared,
        done,
    })
}

/// Sends the status saying the file has a picture, then a frame at every
/// tick of `fps` until `wait` answers that the run was stopped. `now` and
/// `wait` are the clock, so a test can run the schedule without waiting.
fn play(
    generation: u64,
    fps: u32,
    shared: &Shared,
    sink: &Sink,
    now: impl Fn() -> Instant,
    mut wait: impl FnMut(Instant) -> bool,
) {
    let mut status = MediaStatus::default();
    status.video = true;
    status.count = 1;
    shared.send_until_taken(sink, &Msg::MediaStatus { generation, status });
    let interval = Duration::from_secs(1) / fps.max(1);
    let mut frames = Frames::new(view_native::image::fresh_id());
    let mut next = now();
    while wait(next) {
        let px = *shared.px.lock().unwrap_or_else(PoisonError::into_inner);
        let shade = frames.seq();
        let frame = frames.build(px, |_, _, rgba| {
            fill(rgba, shade);
            Ok(())
        });
        if let Some(frame) = frame {
            let _ = shared.send(sink, Msg::MediaFrame { generation, frame });
        }
        // a tick missed by more than its interval is dropped, as a player
        // drops a late frame, so a stall is never followed by a burst
        next = (next + interval).max(now());
    }
}

/// Paints every pixel of `rgba` one colour picked by `seq`, so each frame
/// differs from the one before it on screen.
fn fill(rgba: &mut [u8], seq: u64) {
    let shade = |mul: u64| (seq.wrapping_mul(mul) % 256) as u8;
    let colour = [shade(37), shade(101), shade(211), u8::MAX];
    for pixel in rgba.as_chunks_mut::<4>().0 {
        *pixel = colour;
    }
}

/// Waits until `deadline` or a stop, answering whether the run goes on.
fn wait_until(shared: &Shared, deadline: Instant) -> bool {
    let mut stopped = shared
        .stopped
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    while !*stopped {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        stopped = shared
            .stopping
            .wait_timeout(stopped, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    false
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::cell::{Cell, RefCell};
    use std::sync::Mutex;

    use super::*;

    fn collecting() -> (Sink, Arc<Mutex<Vec<Msg>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&seen);
        let sink: Sink = Box::new(move |msg| {
            into.lock().unwrap().push(msg);
            true
        });
        (sink, seen)
    }

    /// The schedule, run on a clock the test moves: one deadline per tick
    /// of the asked rate, a frame per tick with its seq one past the last,
    /// at the tile's size, and nothing once the run is stopped.
    #[test]
    fn the_stub_sends_a_frame_per_tick_with_rising_seq_until_stopped() {
        let shared = Shared {
            px: Mutex::new((8, 4)),
            ..Shared::default()
        };
        let (sink, seen) = collecting();
        let origin = Instant::now();
        let clock = Cell::new(origin);
        let deadlines = RefCell::new(Vec::new());
        let ticks = 5;
        play(
            9,
            30,
            &shared,
            &sink,
            || clock.get(),
            |deadline| {
                clock.set(deadline);
                deadlines.borrow_mut().push(deadline);
                if deadlines.borrow().len() > ticks {
                    shared.stop();
                }
                !shared.stopped()
            },
        );
        let interval = Duration::from_secs(1) / 30;
        let expected: Vec<Instant> = (0..=ticks)
            .map(|n| origin + interval * u32::try_from(n).unwrap())
            .collect();
        assert_eq!(*deadlines.borrow(), expected, "one deadline per tick");

        let seen = seen.lock().unwrap();
        assert!(
            matches!(
                seen.first(),
                Some(Msg::MediaStatus { generation: 9, status }) if status.video
            ),
            "the run says the file has a picture first: {seen:?}"
        );
        let frames: Vec<_> = seen
            .iter()
            .filter_map(|msg| match msg {
                Msg::MediaFrame {
                    generation: 9,
                    frame,
                } => Some(frame.clone()),
                _ => None,
            })
            .collect();
        let seqs: Vec<u64> = frames.iter().map(|frame| frame.seq).collect();
        assert_eq!(
            seqs,
            [1, 2, 3, 4, 5],
            "a frame per tick, none after the stop"
        );
        assert!(frames.iter().all(|frame| {
            (frame.image.width, frame.image.height) == (8, 4) && frame.stream == frames[0].stream
        }));
        assert_ne!(
            frames[0].image.rgba[..4],
            frames[1].image.rgba[..4],
            "each frame is a new colour"
        );
    }

    /// A stall longer than the interval is followed by the next tick from
    /// the moment it ended, never by the ticks it missed.
    #[test]
    fn a_stall_drops_the_ticks_it_missed() {
        let shared = Shared {
            px: Mutex::new((2, 2)),
            ..Shared::default()
        };
        let (sink, seen) = collecting();
        let origin = Instant::now();
        let interval = Duration::from_secs(1) / 10;
        let stall = interval * 5;
        let clock = Cell::new(origin);
        let deadlines = RefCell::new(Vec::new());
        play(
            1,
            10,
            &shared,
            &sink,
            || clock.get(),
            |deadline| {
                deadlines.borrow_mut().push(deadline);
                // the first frame's send stalls the clock past five ticks
                let at = if deadlines.borrow().len() == 1 {
                    deadline + stall
                } else {
                    deadline
                };
                clock.set(at);
                deadlines.borrow().len() < 3
            },
        );
        assert_eq!(
            *deadlines.borrow(),
            [origin, origin + stall, origin + stall + interval]
        );
        let frames = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|msg| matches!(msg, Msg::MediaFrame { .. }))
            .count();
        assert_eq!(frames, 2);
    }

    /// The real thread: frames reach the sink with rising seq, and once the
    /// tile stops the run its thread ends and nothing more is sent.
    #[test]
    fn a_stub_run_streams_and_ends_with_the_tile() {
        let (tx, rx) = mpsc::channel();
        let run = start(4, (6, 6), 200, Box::new(move |msg| tx.send(msg).is_ok())).unwrap();
        let deadline = view_test_support::host_deadline(Duration::from_secs(5));
        let mut seqs = Vec::new();
        while seqs.len() < 3 {
            match rx.recv_timeout(deadline) {
                Ok(Msg::MediaFrame {
                    generation: 4,
                    frame,
                }) => seqs.push(frame.seq),
                Ok(Msg::MediaStatus { generation: 4, .. }) => {}
                other => panic!("expected a frame of run 4, got {other:?}"),
            }
        }
        assert!(seqs.windows(2).all(|pair| pair[1] > pair[0]), "{seqs:?}");
        run.stop();
        assert!(run.wait_done(deadline), "the stub thread outlived its stop");
        // the thread dropped the sink as it ended, so the channel drains to
        // a disconnect with nothing but the run's own messages in it
        loop {
            match rx.recv_timeout(deadline) {
                Ok(Msg::MediaFrame { .. } | Msg::MediaStatus { .. }) => {}
                Ok(msg) => panic!("{msg:?}"),
                Err(err) => {
                    assert_eq!(err, mpsc::RecvTimeoutError::Disconnected);
                    break;
                }
            }
        }
    }

    /// The status a run opens with is offered again while the loop's
    /// channel is full, until it is taken, and a stopped run stops offering
    /// it.
    #[test]
    fn the_opening_status_is_offered_until_taken_or_the_run_stops() {
        let shared = Shared::default();
        let offers = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&offers);
        let refusing: Sink = Box::new(move |msg| {
            let mut seen = seen.lock().unwrap();
            seen.push(msg);
            seen.len() > 2
        });
        play(1, 30, &shared, &refusing, Instant::now, |_| false);
        let offers = offers.lock().unwrap();
        assert_eq!(offers.len(), 3, "two refusals, then taken: {offers:?}");
        assert!(offers
            .iter()
            .all(|msg| matches!(msg, Msg::MediaStatus { generation: 1, .. })));

        let stopped = Shared::default();
        stopped.stop();
        let (sink, sent) = collecting();
        play(1, 30, &stopped, &sink, Instant::now, |_| false);
        assert!(sent.lock().unwrap().is_empty(), "a stopped run sent");
    }

    #[test]
    fn the_stub_never_outpaces_the_runs_frame_cap() {
        assert_eq!(rate(30, 12), 12);
        assert_eq!(rate(30, 30), 30);
        assert_eq!(rate(10, 30), 10);
    }

    #[test]
    fn only_a_positive_whole_number_turns_the_stub_on() {
        assert_eq!(parse(Some("30")), Some(30));
        assert_eq!(parse(Some(" 12 ")), Some(12));
        for off in [None, Some(""), Some("0"), Some("-3"), Some("fast")] {
            assert_eq!(parse(off), None, "{off:?}");
        }
    }
}
