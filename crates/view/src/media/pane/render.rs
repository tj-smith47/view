//! The media tile's pictures: a thread per run that draws the player's
//! frames into memory with libmpv's software renderer and hands them to the
//! loop as live frames on one stream.
//!
//! libmpv's update callback only wakes this thread, and nothing is drawn on
//! the loop thread. A frame that comes sooner after the last one sent than
//! the run's frame cap allows is taken without being drawn, which keeps the
//! player's clock running, and the newest is drawn once the cap allows. A
//! frame the loop's channel refused is drawn again once the cap allows, so a
//! paused picture is never lost to a full channel.

use std::marker::PhantomData;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use view_core::model::{DecodedImage, LiveFrame};
use view_core::msg::Msg;

use super::super::libmpv::{Picture, Player, Source, SwTarget};
use super::{Shared, Sink};

/// How many frame buffers a run keeps for reuse: the loop holds the frame
/// on screen, the painter may hold the one before it while it writes it,
/// and the third is the one drawn into. A buffer still held when its turn
/// comes is left to its holder and a new one takes its place.
pub(super) const RING: usize = 3;

/// What woke the render thread, gathered until it looks.
#[derive(Debug, Default, Clone, Copy)]
struct Wakes {
    update: bool,
    redraw: bool,
    stop: bool,
}

/// Wakes a run's render thread: a new frame, a frame to draw again, or the
/// end.
#[derive(Debug, Default)]
pub(super) struct Signal {
    wakes: Mutex<Wakes>,
    changed: Condvar,
}

impl Signal {
    fn raise(&self, mark: impl FnOnce(&mut Wakes)) {
        mark(&mut self.wakes.lock().unwrap_or_else(PoisonError::into_inner));
        self.changed.notify_all();
    }

    /// A new frame waits in the player. Called from libmpv's thread, so it
    /// takes a lock and notifies and does nothing that could panic.
    fn updated(&self) {
        self.raise(|wakes| wakes.update = true);
    }

    /// The frame shown has to be drawn again: the tile changed size, came
    /// back on screen, or the loop now takes the file's pictures.
    pub(super) fn redraw(&self) {
        self.raise(|wakes| wakes.redraw = true);
    }

    fn stop(&self) {
        self.raise(|wakes| wakes.stop = true);
    }

    /// What woke the thread since it last looked, waiting up to `bound`
    /// (without end for `None`) when nothing has.
    fn wait(&self, bound: Option<Duration>) -> Wakes {
        let mut wakes = self.wakes.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = bound.map(|bound| Instant::now() + bound);
        while !(wakes.update || wakes.redraw || wakes.stop) {
            wakes = match deadline {
                None => self
                    .changed
                    .wait(wakes)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    self.changed
                        .wait_timeout(wakes, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
        let seen = *wakes;
        // a stop stays raised, so a thread that looks again still ends
        *wakes = Wakes {
            stop: seen.stop,
            ..Wakes::default()
        };
        seen
    }
}

/// What a render tick does with the player's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pace {
    /// Draw the newest frame and send it.
    Render,
    /// Take the new frame without drawing it.
    Skip,
    /// Nothing to do.
    Idle,
}

/// Holds a run's frames to its cap, the newest frame winning.
#[derive(Debug)]
pub(super) struct Pacer {
    interval: Duration,
    next: Option<Instant>,
    pending: bool,
    /// Whether the player has had a frame, before which a redraw would
    /// draw a black one.
    seen: bool,
}

impl Pacer {
    /// A pacer letting through at most `fps` frames a second.
    pub(super) fn new(fps: u32) -> Self {
        Self {
            interval: Duration::from_secs(1) / fps.max(1),
            next: None,
            pending: false,
            seen: false,
        }
    }

    /// What to do at `now`, given whether the player has a new frame and
    /// whether the frame shown is to be drawn again since the last call.
    pub(super) fn take(&mut self, frame: bool, redraw: bool, now: Instant) -> Pace {
        self.seen |= frame;
        let fresh = frame || (redraw && self.seen);
        self.pending |= fresh;
        if self.pending && self.next.is_none_or(|next| now >= next) {
            self.pending = false;
            self.next = Some(now + self.interval);
            Pace::Render
        } else if fresh {
            Pace::Skip
        } else {
            Pace::Idle
        }
    }

    /// Holds frames to `fps` a second from here on, the next one counted
    /// from the frame drawn last.
    pub(super) fn retune(&mut self, fps: u32) {
        let interval = Duration::from_secs(1) / fps.max(1);
        if let Some(next) = self.next {
            self.next = next.checked_sub(self.interval).map(|last| last + interval);
        }
        self.interval = interval;
    }

    /// Notes that the frame just drawn was refused by the loop's channel,
    /// so it is drawn again once the cap allows.
    pub(super) fn refused(&mut self) {
        self.pending = true;
    }

    /// How long until a frame held back by the cap is due, or `None` when
    /// none is.
    pub(super) fn wait(&self, now: Instant) -> Option<Duration> {
        self.pending.then(|| {
            self.next
                .map_or(Duration::ZERO, |next| next.saturating_duration_since(now))
        })
    }
}

/// A run's stream of frames: its one id, the seq of the last frame, and the
/// buffers frames are drawn into.
#[derive(Debug)]
pub(super) struct Frames {
    stream: u32,
    seq: u64,
    ring: [Option<Arc<Vec<u8>>>; RING],
    next: usize,
}

impl Frames {
    /// The frames of stream `stream`, none drawn yet.
    pub(super) fn new(stream: u32) -> Self {
        Self {
            stream,
            seq: 0,
            ring: Default::default(),
            next: 0,
        }
    }

    /// The seq of the last frame built, 0 before the first.
    #[cfg(any(test, feature = "bench-taps"))]
    pub(super) fn seq(&self) -> u64 {
        self.seq
    }

    /// The next frame, `px` pixels wide and high, drawn by `draw` into rows
    /// of four bytes a pixel, or `None` when the tile is empty or `draw`
    /// failed. A buffer still held by an earlier frame is let go to its
    /// holder and a new one takes its place, so a frame's pixels never
    /// change once it is sent.
    pub(super) fn build(
        &mut self,
        px: (u32, u32),
        draw: impl FnOnce(u32, u32, &mut [u8]) -> Result<(), String>,
    ) -> Option<LiveFrame> {
        let (width, height) = px;
        let len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if len == 0 {
            return None;
        }
        let slot = &mut self.ring[self.next];
        self.next = (self.next + 1) % RING;
        let mut buffer = slot
            .take()
            .filter(|held| Arc::strong_count(held) == 1)
            .unwrap_or_default();
        let pixels = Arc::get_mut(&mut buffer)?;
        pixels.resize(len, 0);
        let drawn = draw(width, height, pixels).is_ok();
        if drawn {
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel[3] = u8::MAX;
            }
        }
        *slot = Some(Arc::clone(&buffer));
        if !drawn {
            return None;
        }
        self.seq += 1;
        let image = DecodedImage {
            id: self.stream,
            width,
            height,
            rgba: buffer,
        };
        Some(LiveFrame::new(self.stream, self.seq, Arc::new(image)))
    }
}

/// A run's render thread, for as long as its player lives: dropping it
/// stops the thread and waits for it, which frees the render context before
/// the player can be destroyed.
pub(super) struct Renderer<'p> {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    _player: PhantomData<&'p Player>,
}

/// What a render thread sends its frames as.
pub(super) struct Job {
    pub(super) generation: u64,
    pub(super) shared: Arc<Shared>,
    pub(super) sink: Arc<Sink>,
}

impl<'p> Renderer<'p> {
    /// Starts drawing `player`'s frames on a thread of its own, once its
    /// render context is made.
    ///
    /// # Errors
    ///
    /// The host refused the thread, or libmpv refused the render context.
    pub(super) fn start(player: &'p Player, job: Job) -> Result<Self, String> {
        let source = player.picture_source();
        let shared = Arc::clone(&job.shared);
        let (made, answer) = mpsc::channel();
        let thread = view_proc::spawn_thread("media-picture", move || draw(source, job, &made))
            .map_err(|err| format!("the host refused a render thread: {err}"))?;
        let renderer = Self {
            shared,
            thread: Some(thread),
            _player: PhantomData,
        };
        match answer.recv() {
            Ok(Ok(())) => Ok(renderer),
            Ok(Err(why)) => Err(why),
            Err(_) => Err("the render thread stopped unexpectedly".to_owned()),
        }
    }
}

impl Drop for Renderer<'_> {
    fn drop(&mut self) {
        self.shared.picture.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The render thread: makes the render context, answers `made`, and draws
/// until it is stopped. The context is freed when this returns.
fn draw(source: Source, job: Job, made: &mpsc::Sender<Result<(), String>>) {
    let Job {
        generation,
        shared,
        sink,
    } = job;
    let woken = Arc::clone(&shared);
    let picture = match Picture::create(source, Box::new(move || woken.picture.updated())) {
        Ok(picture) => picture,
        Err(why) => {
            let _ = made.send(Err(why));
            return;
        }
    };
    let _ = made.send(Ok(()));
    let mut frames = Frames::new(view_native::image::fresh_id());
    let mut target = SwTarget::default();
    let mut fps = shared.fps.load(Ordering::Relaxed);
    let mut pacer = Pacer::new(fps);
    loop {
        let told = shared.fps.load(Ordering::Relaxed);
        if told != fps {
            fps = told;
            pacer.retune(fps);
        }
        let wakes = shared.picture.wait(pacer.wait(Instant::now()));
        if wakes.stop {
            break;
        }
        let frame = wakes.update && picture.update();
        match pacer.take(frame, wakes.redraw, Instant::now()) {
            Pace::Render => {
                let px = *shared.px.lock().unwrap_or_else(PoisonError::into_inner);
                // drawn into memory this thread keeps aligned and copied
                // once into the frame, whose own buffer has no alignment
                // its type promises
                let drawn = frames.build(px, |width, height, rgba| {
                    picture.render(width, height, &mut target)?;
                    target.copy_into(width, height, rgba);
                    Ok(())
                });
                match drawn {
                    Some(frame) => {
                        if !shared.send(&sink, Msg::MediaFrame { generation, frame }) {
                            pacer.refused();
                        }
                    }
                    // the frame is still taken, or the player waits on it
                    None => {
                        let _ = picture.skip();
                    }
                }
            }
            Pace::Skip => {
                let _ = picture.skip();
            }
            Pace::Idle => {}
        }
    }
}
