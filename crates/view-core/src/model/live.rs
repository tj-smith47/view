//! A picture that is replaced in place, frame after frame: a video, a
//! page's screencast.

use std::sync::Arc;

use super::DecodedImage;

/// The most base64 one live frame carries where it is written inline. A
/// frame written inline is one write the loop thread makes, and 256 KiB
/// reaches a terminal on the same machine within a couple of milliseconds.
/// The player draws its frames within it, and the terminal side holds every
/// frame it writes to it.
pub const LIVE_BASE64_BUDGET: u64 = 256 * 1024;

/// The most pixels one live frame carries where it is written inline: the
/// RGBA that [`LIVE_BASE64_BUDGET`] holds once encoded.
pub const MAX_LIVE_PIXELS: u64 = LIVE_BASE64_BUDGET / 4 * 3 / 4;

/// The most frames a second a live picture is drawn at where the terminal
/// reads each frame from a file on this machine.
pub const LIVE_FILE_FPS: u32 = 30;

/// `width` by `height` scaled down with its shape kept until it covers at
/// most `max` pixels, each side at least one; a size within `max` comes
/// back as it is.
#[must_use]
pub fn fit_pixels(width: u32, height: u32, max: u64) -> (u32, u32) {
    let area = u64::from(width) * u64::from(height);
    if area <= max {
        return (width, height);
    }
    // the scale in 16.16 fixed point, rounded down so the product of the
    // two sides never passes the cap
    let scale = ((max << 32) / area).isqrt();
    let side = |n: u32| {
        u32::try_from((u64::from(n) * scale) >> 16)
            .unwrap_or(n)
            .max(1)
    };
    (side(width), side(height))
}

/// One frame of a picture that keeps its place on screen while its pixels
/// change.
///
/// `stream` names the picture for as long as it is shown, and is what the
/// terminal is told to draw, so the cells that show it stay the same from
/// one frame to the next. `seq` grows by at least one per frame, and the
/// pixels one seq names never change, since a painter that has drawn a seq
/// draws it again only when something else moves its rows. Two values
/// are equal when they share both, whatever their pixels: comparing a
/// frame's megabytes on every paint would cost what the frame saves.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct LiveFrame {
    /// The picture's id for as long as it is shown, drawn from the same
    /// allocator as [`DecodedImage::id`] so the two never collide.
    pub stream: u32,
    /// This frame's place in the stream.
    pub seq: u64,
    /// This frame's pixels.
    pub image: Arc<DecodedImage>,
}

impl LiveFrame {
    /// Frame `seq` of stream `stream`, showing `image`.
    #[must_use]
    pub fn new(stream: u32, seq: u64, image: Arc<DecodedImage>) -> Self {
        Self { stream, seq, image }
    }
}

impl PartialEq for LiveFrame {
    fn eq(&self, other: &Self) -> bool {
        (self.stream, self.seq) == (other.stream, other.seq)
    }
}

impl Eq for LiveFrame {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;

    use super::*;
    use crate::model::DecodedImage;

    fn image(id: u32, fill: u8) -> Arc<DecodedImage> {
        Arc::new(DecodedImage {
            id,
            width: 1,
            height: 1,
            rgba: Arc::new(vec![fill; 4]),
        })
    }

    #[test]
    fn a_live_frame_equals_by_stream_and_seq_not_pixels() {
        let first = LiveFrame::new(7, 1, image(100, 0));
        assert_eq!(first, LiveFrame::new(7, 1, image(101, 255)));
        assert_ne!(first, LiveFrame::new(7, 2, image(100, 0)));
        assert_ne!(first, LiveFrame::new(8, 1, image(100, 0)));
        assert_eq!(first.stream, 7);
        assert_eq!(first.seq, 1);
        assert_eq!(first.image.id, 100);
    }
}
