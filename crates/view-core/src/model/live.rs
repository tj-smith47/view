//! A picture that is replaced in place, frame after frame: a video, a
//! page's screencast.

use std::sync::Arc;

use super::DecodedImage;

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
