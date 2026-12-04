//! The picture viewer: the pictures one open named, which of them shows,
//! and its pixels once they are decoded.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::model::DecodedImage;

/// Process-wide, so a decode a closed viewer asked for never matches the
/// generation of the viewer opened after it.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The viewer's state on the overlay stack, in both placements.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct ImageViewState {
    generation: u64,
    paths: Vec<PathBuf>,
    index: usize,
    image: Option<Arc<DecodedImage>>,
    error: Option<String>,
}

/// What the viewer shows this frame.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct ImageView {
    /// The file name and its place among the open's pictures.
    pub title: String,
    /// Why the picture is not shown, when it could not be decoded.
    pub error: Option<String>,
    /// The picture, once decoded.
    pub image: Option<Arc<DecodedImage>>,
}

impl ImageViewState {
    /// A viewer on the first of `paths`, waiting for its decode, or `None`
    /// for an empty list.
    #[must_use]
    pub fn open(paths: Vec<PathBuf>) -> Option<Self> {
        if paths.is_empty() {
            return None;
        }
        Some(Self {
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            paths,
            index: 0,
            image: None,
            error: None,
        })
    }

    /// The generation the shown picture's decode answers to.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The path of the picture shown.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.paths
            .get(self.index)
            .map_or(Path::new(""), PathBuf::as_path)
    }

    /// Moves `delta` pictures along the open's list, wrapping at either end.
    /// The shown picture stays until the new one's decode answers, so a step
    /// never paints an empty viewer. `false` when the open named one picture
    /// and there is nowhere to move.
    pub fn step(&mut self, delta: isize) -> bool {
        let len = self.paths.len();
        if len < 2 {
            return false;
        }
        let back = delta.unsigned_abs() % len;
        self.index = if delta < 0 {
            (self.index + len - back) % len
        } else {
            (self.index + back) % len
        };
        self.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        self.error = None;
        true
    }

    /// Takes a decode's answer when it is for the picture shown. `false`
    /// for a stale one, which changes nothing.
    pub fn decoded(&mut self, generation: u64, image: Result<Arc<DecodedImage>, String>) -> bool {
        if generation != self.generation {
            return false;
        }
        match image {
            Ok(image) => {
                self.image = Some(image);
                self.error = None;
            }
            Err(error) => {
                self.image = None;
                self.error = Some(error);
            }
        }
        true
    }

    /// The decoded picture, or `None` until it decodes or when it cannot be.
    #[must_use]
    pub fn image(&self) -> Option<&Arc<DecodedImage>> {
        self.image.as_ref()
    }

    /// Appends the viewer's title to `out`: the picture's file name, and its
    /// place in the list when there is more than one.
    pub fn write_title(&self, out: &mut String) {
        use std::fmt::Write as _;
        // writing to a String cannot fail
        let _ = match self.path().file_name() {
            Some(name) => write!(out, "{}", name.to_string_lossy()),
            None => write!(out, "{}", self.path().display()),
        };
        if self.paths.len() > 1 {
            let _ = write!(out, " {}/{}", self.index + 1, self.paths.len());
        }
    }

    /// What the viewer draws.
    #[must_use]
    pub fn view(&self) -> ImageView {
        let mut title = String::new();
        self.write_title(&mut title);
        ImageView {
            title,
            error: self.error.clone(),
            image: self.image.clone(),
        }
    }
}

/// The cells a `width` by `height` picture takes inside a `cols` by `rows`
/// box, each cell showing two pixels stacked, scaled to fill the box with
/// its aspect kept. A terminal cell is about twice as tall as it is wide,
/// so a cell's two stacked pixels are square. Never zero while the box and
/// the picture are not empty.
#[must_use]
pub fn fit_cells(width: u32, height: u32, cols: u16, rows: u16) -> (u16, u16) {
    if width == 0 || height == 0 || cols == 0 || rows == 0 {
        return (0, 0);
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let (c, r) = (u64::from(cols), u64::from(rows));
    // the columns the full box height gives, rounded to the nearest cell
    let by_height = (2 * r * w + h / 2) / h;
    let (fit_c, fit_r) = if by_height <= c {
        (by_height, r)
    } else {
        (c, ((c * h + w) / (2 * w)).min(r))
    };
    let narrow = |n: u64| u16::try_from(n.max(1)).unwrap_or(u16::MAX);
    (narrow(fit_c), narrow(fit_r))
}

/// The cells a `width` by `height` picture takes inside a `cols` by `rows`
/// box, each cell covering `cell` pixels, with its aspect kept and each
/// side rounded up: a picture no larger than the box's pixels gets cells
/// that hold all of it unscaled, which a frame drawn at the size it is
/// shown at relies on. Never zero while the box, the cell and the picture
/// are not empty.
#[must_use]
pub fn fit_cells_covering(
    width: u32,
    height: u32,
    cols: u16,
    rows: u16,
    cell: (u32, u32),
) -> (u16, u16) {
    let (cw, ch) = (u64::from(cell.0), u64::from(cell.1));
    if width == 0 || height == 0 || cols == 0 || rows == 0 || cw == 0 || ch == 0 {
        return (0, 0);
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let (c, r) = (u64::from(cols), u64::from(rows));
    // the columns the full box height gives
    let by_height = (r * ch * w).div_ceil(h * cw);
    let (fit_c, fit_r) = if by_height <= c {
        (by_height, r)
    } else {
        (c, (c * cw * h).div_ceil(w * ch).min(r))
    };
    let narrow = |n: u64| u16::try_from(n.max(1)).unwrap_or(u16::MAX);
    (narrow(fit_c), narrow(fit_r))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn image(id: u32) -> Arc<DecodedImage> {
        Arc::new(DecodedImage {
            id,
            width: 2,
            height: 2,
            rgba: Arc::new(vec![0; 16]),
        })
    }

    #[test]
    fn stepping_wraps_and_retires_the_shown_decode() {
        let mut state = ImageViewState::open(vec!["a.png".into(), "b.png".into()]).unwrap();
        let first = state.generation();
        assert!(state.decoded(first, Ok(image(1))));
        assert!(state.step(1));
        assert_eq!(state.path(), Path::new("b.png"));
        assert_eq!(
            state.view().image.map(|shown| shown.id),
            Some(1),
            "the shown picture left before the next one decoded"
        );
        assert!(
            !state.decoded(first, Ok(image(2))),
            "a stale decode was taken"
        );
        assert!(state.decoded(state.generation(), Ok(image(3))));
        assert_eq!(state.view().image.map(|shown| shown.id), Some(3));
        assert!(state.step(1));
        assert_eq!(state.path(), Path::new("a.png"));
        assert!(state.step(-1));
        assert_eq!(state.path(), Path::new("b.png"));
        assert_eq!(state.view().title, "b.png 2/2");
    }

    #[test]
    fn a_step_whose_decode_fails_shows_the_error_in_place_of_the_last_picture() {
        let mut state = ImageViewState::open(vec!["a.png".into(), "b.png".into()]).unwrap();
        assert!(state.decoded(state.generation(), Ok(image(1))));
        assert!(state.step(1));
        assert!(state.decoded(state.generation(), Err("bad".to_string())));
        let view = state.view();
        assert_eq!(view.image, None);
        assert_eq!(view.error.as_deref(), Some("bad"));
    }

    #[test]
    fn one_picture_has_nowhere_to_step() {
        let mut state = ImageViewState::open(vec!["dir/a.png".into()]).unwrap();
        let generation = state.generation();
        assert!(!state.step(1));
        assert_eq!(state.generation(), generation);
        assert_eq!(state.view().title, "a.png");
        assert!(ImageViewState::open(Vec::new()).is_none());
    }

    #[test]
    fn a_fit_keeps_the_aspect_at_two_pixels_per_cell() {
        // a square picture in a wide box: as tall as the box, half as many
        // columns as pixel rows
        assert_eq!(fit_cells(64, 64, 80, 20), (40, 20));
        // a wide picture in a tall box: as wide as the box
        assert_eq!(fit_cells(200, 50, 40, 40), (40, 5));
        assert_eq!(fit_cells(1, 1000, 80, 20), (1, 20));
        assert_eq!(fit_cells(0, 10, 80, 20), (0, 0));
    }

    /// A picture drawn at its box's pixels, for any cell size, takes the
    /// whole box, and a smaller one with the box's shape takes cells that
    /// hold all of its pixels.
    #[test]
    fn a_covering_fit_holds_every_pixel_of_a_picture_drawn_for_its_box() {
        for cell in [(9, 19), (10, 20), (7, 15), (1, 2)] {
            for (cols, rows) in [(78, 21), (40, 10), (157, 37)] {
                let (w, h) = (u32::from(cols) * cell.0, u32::from(rows) * cell.1);
                assert_eq!(
                    fit_cells_covering(w, h, cols, rows, cell),
                    (cols, rows),
                    "{cell:?} {cols}x{rows}"
                );
                let (sw, sh) = (w * 3 / 5 / 16 * 16, h * 3 / 5);
                let (c, r) = fit_cells_covering(sw, sh, cols, rows, cell);
                assert!(c <= cols && r <= rows, "{cell:?} {c}x{r}");
                assert!(
                    u32::from(c) * cell.0 >= sw && u32::from(r) * cell.1 >= sh,
                    "{cell:?}: {sw}x{sh} in {c}x{r} cells"
                );
            }
        }
        assert_eq!(fit_cells_covering(0, 10, 80, 20, (9, 19)), (0, 0));
        assert_eq!(fit_cells_covering(10, 10, 80, 20, (0, 19)), (0, 0));
    }
}
