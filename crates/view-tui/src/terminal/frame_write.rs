//! A queued frame's way to the terminal: its cells, then the pixels of the
//! live pictures it sends again, the status question that times them, and
//! the bookkeeping once all are out.

use std::io::Write;

use super::{Term, SUSPENDED};

impl Term {
    /// Writes the queued frame to `out`: its cells in one write, then the
    /// pixels of the live pictures it re-sends in a second, so a frame that
    /// answers a key reaches the terminal before any picture's bytes do.
    pub(super) fn write_frame<W: Write>(&mut self, out: &mut W) -> std::io::Result<()> {
        self.write_frame_at(out, std::time::Instant::now)
    }

    /// [`write_frame`](Self::write_frame) on the clock `now`. The write
    /// that carries a new frame of a live picture is timed, the picture's
    /// own bytes where they follow the cells and the cells where they draw
    /// it, and a status question goes out behind it for the terminal's
    /// answer to time the bytes still on their way to it.
    pub(super) fn write_frame_at<W: Write>(
        &mut self,
        out: &mut W,
        now: impl Fn() -> std::time::Instant,
    ) -> std::io::Result<()> {
        let pictures = !self.live_buf.is_empty();
        let frame = self.frame_buf.borrow_mut();
        let cells = !frame.is_empty();
        let mut live_written = None;
        if cells {
            let started = (!pictures && self.live_pace.cells_carry()).then(&now);
            out.write_all(&frame)?;
            out.flush()?;
            #[cfg(all(unix, feature = "bench-taps"))]
            crate::tap::tap(crate::tap::TAG_TERM_WRITTEN);
            live_written = started.map(|started| (started, now()));
        }
        drop(frame);
        if pictures {
            let started = now();
            // the pictures' write is a live picture's next frame whatever
            // the cells before it answered, so the bench rows count it
            // apart and never pair it with a keystroke
            #[cfg(all(unix, feature = "bench-taps"))]
            crate::tap::tap(crate::tap::TAG_LIVE_PAINT);
            out.write_all(&self.live_buf)?;
            out.flush()?;
            #[cfg(all(unix, feature = "bench-taps"))]
            crate::tap::tap(crate::tap::TAG_TERM_WRITTEN);
            live_written = Some((started, now()));
        }
        if let Some((started, ended)) = live_written {
            self.live_pace
                .written(ended.saturating_duration_since(started), ended);
            // an answer to a question written during a loan is typed into
            // the program the terminal is lent to
            if !SUSPENDED.load(std::sync::atomic::Ordering::Relaxed)
                && self.live_pace.wants_probe(ended)
            {
                out.write_all(crate::tiers::QUERY_DA1_FENCE)?;
                out.flush()?;
                self.live_pace.probed(ended);
            }
        }
        if cells || pictures {
            self.frame_written(live_written.map_or_else(&now, |(_, ended)| ended));
        }
        Ok(())
    }

    /// The most frames a second this terminal takes a live picture at, as
    /// of `now`, from how long the writes that carried one took and how
    /// late the terminal answered the status questions sent behind them,
    /// or `None` where it takes them at any rate a medium allows. The
    /// caller hands a change of it to the model, which holds a run's frames
    /// and a page's to it.
    #[must_use]
    pub fn live_fps(&mut self, now: std::time::Instant) -> Option<u32> {
        self.live_pace.fps(now)
    }

    /// Notes that the terminal answered a status question at `at`, which
    /// the input source read off the terminal's bytes and kept from the
    /// keys.
    pub fn status_answered(&mut self, at: std::time::Instant) {
        self.live_pace.answered(at);
    }

    /// Whether a status question is waiting for its answer at `now`.
    #[must_use]
    pub fn status_asked(&self, now: std::time::Instant) -> bool {
        self.live_pace.asked(now)
    }

    /// Empties the frame buffer once its bytes reached the terminal at
    /// `now`. A frame that carried a picture gives the buffer back down to
    /// the longest frame that carried none, so one picture's megabytes are
    /// not held for the rest of the session.
    pub(super) fn frame_written(&mut self, now: std::time::Instant) {
        let mut frame = self.frame_buf.borrow_mut();
        if self.transmitted.take_sent() {
            frame.clear();
            frame.shrink_to(self.plain_peak);
        } else {
            self.plain_peak = self.plain_peak.max(frame.len());
            frame.clear();
        }
        drop(frame);
        // kept at its size: a live picture's bytes are bounded and come
        // again with the next frame of it
        self.live_buf.clear();
        self.transmitted.flushed(now);
    }
}
