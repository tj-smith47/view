//! The run's deliverer: offers the page, whether the browser draws it,
//! each frame, each hint answer and each click that found its element gone
//! to the loop, newest first, and acks every frame the browser sent exactly
//! once, when the loop took it or as soon as it was dropped. Frames are
//! offered no faster than the rate the tile shows them at, and the browser
//! draws the next one only once the last is acked.

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use view_core::model::LiveFrame;
use view_core::msg::Msg;
use view_core::native::browser_view::HintTarget;

use super::cdp;
use super::{lock, Shared, RETRY};

/// What the deliverer has to offer the loop: the newest frame not yet
/// taken, with the id its ack carries, and the page as it stands now.
#[derive(Default)]
pub(super) struct Outbox {
    frame: Option<(i64, Vec<u8>)>,
    page: Option<(String, String)>,
    /// Whether the browser draws the page, when it last said so and the
    /// loop has not taken it.
    visible: Option<bool>,
    hints: Option<(u64, Option<Vec<HintTarget>>)>,
    /// A chosen hint's element was gone and nothing was clicked.
    gone: bool,
    closed: bool,
}

/// Releases the browser's next frame after the frame whose event carried
/// `ack`.
fn ack(shared: &Shared, ack: i64) {
    let _ = shared.queue(&cdp::screencast_frame_ack(ack), true);
}

/// Hands a frame to the deliverer. The frame it replaces is acked, and so
/// is this one when the run is stopped or over and nothing will take it.
pub(super) fn post_frame(shared: &Shared, id: i64, jpeg: Vec<u8>) {
    let dropped = {
        let mut outbox = lock(&shared.outbox);
        if outbox.closed || shared.stopped() {
            Some(id)
        } else {
            outbox.frame.replace((id, jpeg)).map(|(old, _)| old)
        }
    };
    shared.offered.notify_all();
    if let Some(dropped) = dropped {
        ack(shared, dropped);
    }
}

/// Hands the page's address and title to the deliverer, replacing the ones
/// not yet taken.
pub(super) fn post_page(shared: &Shared, url: String, title: String) {
    lock(&shared.outbox).page = Some((url, title));
    shared.offered.notify_all();
}

/// Hands the browser's word on whether it draws the page to the deliverer,
/// replacing one not yet taken.
pub(super) fn post_visible(shared: &Shared, visible: bool) {
    lock(&shared.outbox).visible = Some(visible);
    shared.offered.notify_all();
}

/// Hands the answer to hint request `request` to the deliverer, `None`
/// when the page could not be looked at, replacing one not yet taken,
/// which answered a request this one replaced.
pub(super) fn post_hints(shared: &Shared, request: u64, targets: Option<Vec<HintTarget>>) {
    lock(&shared.outbox).hints = Some((request, targets));
    shared.offered.notify_all();
}

/// Tells the deliverer a chosen hint's element was gone and nothing was
/// clicked.
pub(super) fn post_gone(shared: &Shared) {
    lock(&shared.outbox).gone = true;
    shared.offered.notify_all();
}

/// Tells the deliverer the rate it offers frames at changed.
pub(super) fn retuned(shared: &Shared) {
    let _outbox = lock(&shared.outbox);
    shared.offered.notify_all();
}

/// When the frame after one the loop took at `taken` may be offered, at
/// most `fps` frames a second, or `None` where nothing holds it.
fn next_offer(taken: Option<Instant>, fps: Option<u32>) -> Option<Instant> {
    Some(taken? + Duration::from_secs(1) / fps?.max(1))
}

/// Tells the deliverer the run is over.
pub(super) fn close(shared: &Shared) {
    lock(&shared.outbox).closed = true;
    shared.offered.notify_all();
}

pub(super) fn spawn(shared: &Arc<Shared>) -> std::io::Result<()> {
    let shared = Arc::clone(shared);
    view_proc::spawn_thread("view-browser-frames", move || deliver(&shared)).map(drop)
}

/// Offers the page and each frame to the loop until the run ends. A frame
/// is decoded here, offered until the loop takes it or a newer one arrives,
/// and acked either way. A frame still waiting when the run ends is acked
/// then.
fn deliver(shared: &Shared) {
    let stream = view_native::image::fresh_id();
    let mut seq = 0_u64;
    let mut taken = None;
    loop {
        let (page, visible, hints, gone, frame) = {
            let mut outbox = lock(&shared.outbox);
            loop {
                let held = next_offer(taken, *lock(&shared.fps))
                    .filter(|&at| at > Instant::now() && outbox.frame.is_some());
                if outbox.page.is_some()
                    || outbox.visible.is_some()
                    || outbox.hints.is_some()
                    || outbox.gone
                    || (outbox.frame.is_some() && held.is_none())
                    || outbox.closed
                    || shared.stopped()
                {
                    break;
                }
                outbox = match held {
                    Some(at) => {
                        shared
                            .offered
                            .wait_timeout(outbox, at.saturating_duration_since(Instant::now()))
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                    None => shared
                        .offered
                        .wait(outbox)
                        .unwrap_or_else(PoisonError::into_inner),
                };
            }
            if outbox.closed || shared.stopped() {
                let left = outbox.frame.take();
                drop(outbox);
                if let Some((id, _)) = left {
                    ack(shared, id);
                }
                return;
            }
            let page = outbox.page.take();
            let visible = outbox.visible.take();
            let hints = outbox.hints.take();
            let gone = std::mem::take(&mut outbox.gone);
            // a frame stays in the outbox while anything else is offered,
            // where a newer one replaces it and has it acked: one held
            // here behind a message the loop keeps refusing would stall
            // the browser's frames
            let others = page.is_some() || visible.is_some() || hints.is_some() || gone;
            let due = next_offer(taken, *lock(&shared.fps)).is_none_or(|at| at <= Instant::now());
            let frame = if others || !due {
                None
            } else {
                outbox.frame.take()
            };
            (page, visible, hints, gone, frame)
        };
        if let Some((url, title)) = page {
            offer(
                shared,
                |outbox| outbox.page.is_some(),
                |shared| {
                    shared.send(Msg::BrowserPage {
                        generation: shared.generation,
                        url: url.clone(),
                        title: title.clone(),
                    })
                },
            );
        }
        if let Some(visible) = visible {
            offer(
                shared,
                |outbox| outbox.visible.is_some(),
                |shared| {
                    shared.send(Msg::BrowserVisible {
                        generation: shared.generation,
                        visible,
                    })
                },
            );
        }
        if let Some((request, targets)) = hints {
            offer(
                shared,
                |outbox| outbox.hints.is_some(),
                |shared| {
                    shared.send(Msg::BrowserHints {
                        generation: shared.generation,
                        request,
                        hints: targets.clone(),
                    })
                },
            );
        }
        if gone {
            offer(
                shared,
                |outbox| outbox.gone,
                |shared| {
                    shared.send(Msg::BrowserHintGone {
                        generation: shared.generation,
                    })
                },
            );
        }
        let Some((id, jpeg)) = frame else {
            continue;
        };
        if let Some(image) = decode(shared, stream, &jpeg) {
            seq += 1;
            let frame = LiveFrame::new(stream, seq, Arc::new(image));
            offer(
                shared,
                |outbox| outbox.frame.is_some(),
                |shared| {
                    shared.send(Msg::BrowserFrame {
                        generation: shared.generation,
                        frame: frame.clone(),
                    })
                },
            );
            // counted from when the loop took it, so the next is offered a
            // whole interval after the loop could draw this one
            taken = Some(Instant::now());
        }
        ack(shared, id);
    }
}

/// Calls `send` until it answers true, the run stops, or `superseded`
/// says the outbox holds a newer message of the same kind.
fn offer(shared: &Shared, superseded: fn(&Outbox) -> bool, send: impl Fn(&Shared) -> bool) {
    loop {
        if send(shared) {
            return;
        }
        let outbox = lock(&shared.outbox);
        if superseded(&outbox) || outbox.closed {
            return;
        }
        let _ = shared
            .offered
            .wait_timeout(outbox, RETRY)
            .unwrap_or_else(PoisonError::into_inner);
        if shared.stopped() {
            return;
        }
    }
}

/// The frame `jpeg` as picture `stream`, or `None` for one that does not
/// decode or covers more pixels than the frame limits the tile asked for.
/// A frame of any shape inside them is kept, and drawn fitted to the tile.
fn decode(shared: &Shared, stream: u32, jpeg: &[u8]) -> Option<view_core::model::DecodedImage> {
    let image = view_native::image::decode_jpeg_bytes(stream, jpeg, || shared.stopped()).ok()?;
    let (width, height) = lock(&shared.geometry).frame_size();
    // a pixel each way for the rounding of the browser's scale-down
    let area = |w: u32, h: u32| u64::from(w) * u64::from(h);
    (area(image.width, image.height) <= area(width + 1, height + 1)).then_some(image)
}
