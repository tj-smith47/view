//! A picture decoded off the paint loop, ready to hand to the terminal.

use std::sync::Arc;

/// A decoded picture: 8-bit RGBA, rows top to bottom, no padding.
///
/// `id` is a 24-bit number no other picture among the last 16,777,215
/// decodes in this process carries. Two values are equal when they share an
/// id, which is the same decode among the last 16,777,215. `Debug` prints
/// the id and the dimensions and leaves the pixels out.
#[derive(Clone)]
pub struct DecodedImage {
    /// Unique among the last 16,777,215 decodes, never 0, never above
    /// `0xFF_FFFF`.
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes.
    pub rgba: Arc<Vec<u8>>,
}

impl PartialEq for DecodedImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for DecodedImage {}

impl std::fmt::Debug for DecodedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedImage")
            .field("id", &self.id)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}
