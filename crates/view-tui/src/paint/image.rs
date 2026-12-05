//! A decoded picture drawn into cells. On a terminal that shows pictures
//! each cell is a kitty Unicode placeholder naming the picture and the cell's
//! place in it. Elsewhere it is two pixels to a cell: the upper half block's
//! foreground is the top pixel and its background the bottom.

use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect as TermRect;
use ratatui::style::Color;
use view_core::model::{DecodedImage, TermCaps};
use view_surface::{LayerKind, Rect, Surface};

use super::kitty_diacritics::DIACRITICS;
use super::{Damage, Shadow};

/// The character a kitty Unicode placeholder cell holds.
pub(crate) const PLACEHOLDER: char = '\u{10EEEE}';

/// The most rows or columns a placeholder can number.
pub(crate) const MAX_PLACED: u16 = 297;

/// The half block every picture cell is drawn with.
const UPPER_HALF: &str = "\u{2580}";

/// The half block a cell whose top pixel is transparent is drawn with.
const LOWER_HALF: &str = "\u{2584}";

/// Sample points per axis averaged into one drawn pixel. Bounds the cost of
/// a large picture shown small to a constant per cell.
const SAMPLES: u32 = 4;

/// Whether a picture or a live frame on a terminal with `caps` is drawn in
/// pixels: the terminal holds it and each cell names it. Otherwise it is
/// drawn in half blocks.
#[must_use]
pub fn draws_pixels(caps: TermCaps) -> bool {
    caps.kitty_graphics
}

/// Paints `image` scaled into `area`, on the rows `damage` repaints only.
///
/// With `caps.kitty_graphics` every cell is a placeholder for the picture the
/// terminal holds under `id`, on `backdrop`. Otherwise it is drawn in
/// half blocks: transparent pixels blend over `backdrop` (`0xRRGGBB`), the
/// background of the pane the picture sits in. With no backdrop, a pixel
/// under half opacity shows the terminal's own background and any other is
/// drawn at its own colour.
///
/// `id` is the picture the placeholder cells name: `image.id` for a still
/// picture, and the stream's for a live frame, so its cells stay the same
/// from one frame to the next.
pub(super) fn paint(
    id: u32,
    image: &DecodedImage,
    caps: TermCaps,
    backdrop: Option<u32>,
    area: TermRect,
    damage: &Damage,
    buf: &mut Buffer,
) {
    if draws_pixels(caps) {
        paint_placeholders(id, backdrop, area, damage, buf);
    } else {
        paint_picture(image, backdrop, area, damage, buf);
    }
}

/// Paints `image` in half blocks scaled into `area`, on the rows `damage`
/// repaints only.
fn paint_picture(
    image: &DecodedImage,
    backdrop: Option<u32>,
    area: TermRect,
    damage: &Damage,
    buf: &mut Buffer,
) {
    if area.width == 0 || area.height == 0 || image.width == 0 || image.height == 0 {
        return;
    }
    let rows = u32::from(area.height) * 2;
    for row in 0..area.height {
        if !damage.covers_row_of(area, row) {
            continue;
        }
        for col in 0..area.width {
            let y = u32::from(row) * 2;
            let top = sample(image, backdrop, col, y, area.width, rows);
            let bottom = sample(image, backdrop, col, y + 1, area.width, rows);
            let at = (area.x.saturating_add(col), area.y.saturating_add(row));
            let Some(cell) = buf.cell_mut(at) else {
                continue;
            };
            // the buffer text under a picture with no frame of its own
            // leaves its underline or reverse here
            cell.reset();
            match (top, bottom) {
                (Some(top), bottom) => cell
                    .set_symbol(UPPER_HALF)
                    .set_fg(color(top))
                    .set_bg(bottom.map_or(Color::Reset, color)),
                (None, Some(bottom)) => cell
                    .set_symbol(LOWER_HALF)
                    .set_fg(color(bottom))
                    .set_bg(Color::Reset),
                (None, None) => cell
                    .set_symbol(" ")
                    .set_fg(Color::Reset)
                    .set_bg(Color::Reset),
            };
        }
    }
}

/// Fills `area`'s damaged rows with placeholder cells for picture `id`: the
/// foreground carries the id, the underline colour the placement
/// ([`placement_id`]), and the two marks after the placeholder its row and
/// column. A cell past the last numbered row or column is blank.
fn paint_placeholders(
    id: u32,
    backdrop: Option<u32>,
    area: TermRect,
    damage: &Damage,
    buf: &mut Buffer,
) {
    let bg = backdrop.map_or(Color::Reset, color);
    let placement = color(placement_id(area));
    for row in 0..area.height {
        if !damage.covers_row_of(area, row) {
            continue;
        }
        for col in 0..area.width {
            let at = (area.x.saturating_add(col), area.y.saturating_add(row));
            let Some(cell) = buf.cell_mut(at) else {
                continue;
            };
            let mut bytes = [0; 12];
            cell.reset();
            cell.set_symbol(placeholder(row, col, &mut bytes))
                .set_fg(color(id))
                .set_bg(bg)
                .underline_color = placement;
        }
    }
}

/// The placeholder for row `row`, column `col` of a picture, written into
/// `bytes`, or a blank past the last numbered row or column.
fn placeholder(row: u16, col: u16, bytes: &mut [u8; 12]) -> &str {
    let (Some(&row), Some(&col)) = (
        DIACRITICS.get(usize::from(row)),
        DIACRITICS.get(usize::from(col)),
    ) else {
        return " ";
    };
    let mut len = 0;
    for c in [PLACEHOLDER, row, col] {
        len += c.encode_utf8(&mut bytes[len..]).len();
    }
    std::str::from_utf8(&bytes[..len]).unwrap_or(" ")
}

/// The placement a picture shown at `area` is placed under, numbered by
/// where the area starts, so one picture shown in two places is placed
/// twice. Never 0, which names no placement, and at most 24 bits, the
/// underline colour a placeholder carries it in.
pub(crate) fn placement_id(area: TermRect) -> u32 {
    ((u32::from(area.y) & 0x7ff) << 12 | (u32::from(area.x) & 0xfff)) + 1
}

/// Where a windowed picture is drawn in its pane: scaled into `pane` with its
/// aspect kept, centred on both axes. A live frame, with `live_cell` the
/// pixels one cell of it shows, is fitted the way its floating placement
/// is (see [`view_surface::fit_live`]).
pub(super) fn windowed_area(
    image: &DecodedImage,
    pane: TermRect,
    live_cell: Option<(u32, u32)>,
) -> TermRect {
    let pane = Rect::new(pane.y, pane.x, pane.width, pane.height);
    let fitted = match live_cell {
        Some(cell) => view_surface::fit_live(image, pane, cell),
        None => view_surface::fit_picture(image, pane),
    };
    TermRect::new(fitted.col, fitted.row, fitted.width, fitted.height)
}

/// A picture on screen: the id its cells name, the frame it shows when it
/// is replaced in place, its pixels, and the cells it covers.
#[derive(Debug, Clone)]
pub(crate) struct Shown {
    pub(crate) id: u32,
    /// The live frame's seq, or `None` for a still picture.
    pub(crate) seq: Option<u64>,
    pub(crate) image: Arc<DecodedImage>,
    pub(crate) area: TermRect,
}

/// The picture `kind` draws: the id its cells name, the live frame's seq,
/// and its pixels, or `None` for a kind that draws no picture.
pub(super) fn picture_of(kind: &LayerKind) -> Option<(u32, Option<u64>, &Arc<DecodedImage>)> {
    match kind {
        LayerKind::Image(image) => Some((image.id, None, image)),
        LayerKind::Live(frame) => Some((frame.stream, Some(frame.seq), &frame.image)),
        _ => None,
    }
}

/// Every picture `surface` and the windowed panes `shadow` last laid out put
/// on a `frame`-sized screen, with the cells it covers, at most
/// [`MAX_PLACED`] columns and rows of them. `cell` is the pixels one cell
/// of a live frame shows.
pub(crate) fn shown(
    shadow: &Shadow,
    surface: &Surface,
    frame: TermRect,
    cell: (u32, u32),
) -> Vec<Shown> {
    let floats = surface.layers.iter().filter_map(|layer| {
        let (id, seq, image) = picture_of(&layer.kind)?;
        Some((id, seq, image, super::clip_to_frame(layer.rect, frame)))
    });
    let windows = shadow.native_panes.iter().filter_map(|(pane, kind, _)| {
        let (id, seq, image) = picture_of(kind)?;
        Some((
            id,
            seq,
            image,
            windowed_area(image, *pane, seq.map(|_| cell)),
        ))
    });
    floats
        .chain(windows)
        .filter(|(.., area)| area.width > 0 && area.height > 0)
        .map(|(id, seq, image, area)| Shown {
            id,
            seq,
            image: Arc::clone(image),
            area: TermRect {
                width: area.width.min(MAX_PLACED),
                height: area.height.min(MAX_PLACED),
                ..area
            },
        })
        .collect()
}

/// The colour of drawn pixel (`col`, `y`) on a `cols` by `rows` pixel grid:
/// the mean of up to [`SAMPLES`] squared source pixels spread over the
/// source region it covers, each blended over `backdrop` first. With no
/// backdrop, the alpha-weighted mean, or `None` when the region is under
/// half opaque.
fn sample(
    image: &DecodedImage,
    backdrop: Option<u32>,
    col: u16,
    y: u32,
    cols: u16,
    rows: u32,
) -> Option<u32> {
    let back = backdrop.map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8]);
    let mut sum = [0u64; 3];
    let mut opacity = 0u64;
    let n = each_sample(image, (u32::from(col), u32::from(cols)), (y, rows), |px| {
        let [r, g, b, a] = px;
        let a = u64::from(a);
        opacity += a;
        for (k, (total, fore)) in sum.iter_mut().zip([r, g, b]).enumerate() {
            let fore = u64::from(fore);
            *total += match back {
                Some(back) => (fore * a + u64::from(back[k]) * (255 - a)) / 255,
                None => fore * a,
            };
        }
    });
    let divisor = match back {
        Some(_) => n,
        None if 2 * opacity >= 255 * n => opacity,
        None => return None,
    };
    let [r, g, b] = sum.map(|total| (total / divisor) as u32);
    Some((r << 16) | (g << 8) | b)
}

/// `image` scaled to `width` by `height` pixels as straight RGBA, each pixel
/// sampled the way [`sample`] samples a half block: colour the
/// alpha-weighted mean of its sample points, alpha their mean.
pub(crate) fn resample(image: &DecodedImage, width: u32, height: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0u64; 3];
            let mut opacity = 0u64;
            let n = each_sample(image, (x, width), (y, height), |[r, g, b, a]| {
                opacity += u64::from(a);
                for (total, fore) in sum.iter_mut().zip([r, g, b]) {
                    *total += u64::from(fore) * u64::from(a);
                }
            });
            let colour = sum.map(|total| total.checked_div(opacity).unwrap_or(0) as u8);
            rgba.extend(colour);
            rgba.push(opacity.checked_div(n).unwrap_or(0) as u8);
        }
    }
    rgba
}

/// Hands `take` each sample point of drawn pixel `x.0` of `x.1` across by
/// `y.0` of `y.1` down: up to [`SAMPLES`] per axis spread over the source
/// region the pixel covers. Returns how many were taken.
fn each_sample(
    image: &DecodedImage,
    x: (u32, u32),
    y: (u32, u32),
    mut take: impl FnMut([u8; 4]),
) -> u64 {
    let (w, h) = (image.width, image.height);
    let span = |at: u32, of: u32, size: u32| {
        let start = (u64::from(at) * u64::from(size) / u64::from(of)) as u32;
        let end = ((u64::from(at) + 1) * u64::from(size) / u64::from(of)) as u32;
        (start.min(size - 1), end.max(start + 1).min(size))
    };
    let (x0, x1) = span(x.0, x.1, w);
    let (y0, y1) = span(y.0, y.1, h);
    let steps = |lo: u32, hi: u32| (hi - lo).min(SAMPLES);
    let (sx, sy) = (steps(x0, x1), steps(y0, y1));
    for j in 0..sy {
        let py = y0 + (y1 - y0) * (2 * j + 1) / (2 * sy);
        for i in 0..sx {
            let px = x0 + (x1 - x0) * (2 * i + 1) / (2 * sx);
            take(texel(image, px, py));
        }
    }
    u64::from(sx * sy)
}

/// Pixel (`x`, `y`) as red, green, blue and alpha.
fn texel(image: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
    let at = (y as usize * image.width as usize + x as usize) * 4;
    match image.rgba.get(at..at + 4) {
        Some(&[r, g, b, a]) => [r, g, b, a],
        _ => [0; 4],
    }
}

fn color(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;

    use super::*;

    /// A 2 by 2 picture: red, green over blue, white.
    fn quadrants() -> DecodedImage {
        DecodedImage {
            id: 1,
            width: 2,
            height: 2,
            rgba: Arc::new(vec![
                255, 0, 0, 255, 0, 255, 0, 255, //
                0, 0, 255, 255, 255, 255, 255, 255,
            ]),
        }
    }

    #[test]
    fn half_blocks_carry_top_and_bottom_pixels() {
        let area = TermRect::new(1, 1, 2, 1);
        let mut buf = Buffer::empty(TermRect::new(0, 0, 4, 3));
        paint_picture(&quadrants(), Some(0), area, &Damage::full(), &mut buf);
        let left = &buf[(1, 1)];
        assert_eq!(left.symbol(), UPPER_HALF);
        assert_eq!(left.fg, Color::Rgb(255, 0, 0));
        assert_eq!(left.bg, Color::Rgb(0, 0, 255));
        let right = &buf[(2, 1)];
        assert_eq!(right.fg, Color::Rgb(0, 255, 0));
        assert_eq!(right.bg, Color::Rgb(255, 255, 255));
        for (x, y) in [(0, 1), (3, 1), (1, 0), (1, 2)] {
            assert_eq!(
                buf[(x, y)].symbol(),
                " ",
                "drew outside its rect at {x},{y}"
            );
        }
    }

    /// A picture with no frame under it, the tree's preview, stands over
    /// buffer text, and none of that text's attributes reach its cells.
    #[test]
    fn a_picture_takes_none_of_the_attributes_under_it() {
        use ratatui::style::Modifier;

        let area = TermRect::new(0, 0, 2, 1);
        for kitty in [false, true] {
            let mut buf = Buffer::empty(TermRect::new(0, 0, 2, 1));
            for col in 0..2 {
                buf[(col, 0)].modifier = Modifier::UNDERLINED | Modifier::REVERSED;
            }
            let caps = TermCaps::default().with_kitty_graphics(kitty);
            let image = quadrants();
            paint(
                image.id,
                &image,
                caps,
                Some(0),
                area,
                &Damage::full(),
                &mut buf,
            );
            for col in 0..2 {
                assert_eq!(buf[(col, 0)].modifier, Modifier::empty(), "kitty {kitty}");
            }
        }
    }

    #[test]
    fn placeholder_cells_encode_row_column_and_id() {
        let kitty = TermCaps::default().with_kitty_graphics(true);
        let image = DecodedImage {
            id: 0x12_3456,
            ..quadrants()
        };
        let area = TermRect::new(1, 1, 3, 2);
        let mut buf = Buffer::empty(TermRect::new(0, 0, 5, 4));
        paint(
            image.id,
            &image,
            kitty,
            Some(0x0a_0b0c),
            area,
            &Damage::full(),
            &mut buf,
        );
        for row in 0..2 {
            for col in 0..3 {
                let cell = &buf[(1 + col, 1 + row)];
                let symbol: String = [
                    PLACEHOLDER,
                    DIACRITICS[usize::from(row)],
                    DIACRITICS[usize::from(col)],
                ]
                .into_iter()
                .collect();
                assert_eq!(cell.symbol(), symbol, "({col},{row})");
                assert_eq!(cell.fg, Color::Rgb(0x12, 0x34, 0x56));
                assert_eq!(cell.bg, Color::Rgb(0x0a, 0x0b, 0x0c));
                // placement (1 << 12 | 1) + 1, by where the area starts
                assert_eq!(cell.underline_color, Color::Rgb(0, 0x10, 0x02));
            }
        }
        for (x, y) in [(0, 1), (4, 1), (1, 0), (1, 3)] {
            assert_eq!(
                buf[(x, y)].symbol(),
                " ",
                "drew outside its rect at {x},{y}"
            );
        }

        let wide = TermRect::new(0, 0, MAX_PLACED + 1, 1);
        let mut buf = Buffer::empty(wide);
        paint(
            image.id,
            &image,
            kitty,
            None,
            wide,
            &Damage::full(),
            &mut buf,
        );
        assert!(buf[(MAX_PLACED - 1, 0)].symbol().starts_with(PLACEHOLDER));
        assert_eq!(
            buf[(MAX_PLACED, 0)].symbol(),
            " ",
            "a column no mark numbers"
        );
        assert_eq!(
            ratatui::buffer::CellWidth::cell_width(&buf[(0, 0)]),
            1,
            "a placeholder is one column"
        );
    }

    #[test]
    fn a_large_picture_shown_small_averages_and_blends_its_alpha() {
        // 8 by 8, left half opaque black, right half fully transparent
        let mut rgba = Vec::new();
        for _ in 0..8 {
            for x in 0..8 {
                rgba.extend_from_slice(if x < 4 {
                    &[0, 0, 0, 255]
                } else {
                    &[9, 9, 9, 0]
                });
            }
        }
        let image = DecodedImage {
            id: 2,
            width: 8,
            height: 8,
            rgba: Arc::new(rgba),
        };
        let mut buf = Buffer::empty(TermRect::new(0, 0, 1, 1));
        paint_picture(
            &image,
            Some(0x00ff_ffff),
            TermRect::new(0, 0, 1, 1),
            &Damage::full(),
            &mut buf,
        );
        // half black, half the white backdrop
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(127, 127, 127));
    }

    /// One column, four pixel rows: transparent, a quarter, three quarters
    /// and fully opaque red.
    fn fading_red() -> DecodedImage {
        DecodedImage {
            id: 3,
            width: 1,
            height: 4,
            rgba: Arc::new(vec![
                255, 0, 0, 0, 255, 0, 0, 64, //
                255, 0, 0, 192, 255, 0, 0, 255,
            ]),
        }
    }

    #[test]
    fn with_no_backdrop_a_faint_pixel_shows_the_terminal_and_a_solid_one_its_colour() {
        let mut buf = Buffer::empty(TermRect::new(0, 0, 1, 2));
        paint_picture(
            &fading_red(),
            None,
            TermRect::new(0, 0, 1, 2),
            &Damage::full(),
            &mut buf,
        );
        let faint = &buf[(0, 0)];
        assert_eq!(faint.symbol(), " ");
        assert_eq!(faint.bg, Color::Reset, "a transparent pixel turned black");
        let solid = &buf[(0, 1)];
        assert_eq!(solid.symbol(), UPPER_HALF);
        assert_eq!(solid.fg, Color::Rgb(255, 0, 0));
        assert_eq!(solid.bg, Color::Rgb(255, 0, 0));
    }

    #[test]
    fn with_no_backdrop_a_transparent_top_draws_the_lower_half_alone() {
        let image = DecodedImage {
            id: 4,
            width: 1,
            height: 2,
            rgba: Arc::new(vec![0, 0, 0, 0, 0, 0, 255, 255]),
        };
        let mut buf = Buffer::empty(TermRect::new(0, 0, 1, 1));
        paint_picture(
            &image,
            None,
            TermRect::new(0, 0, 1, 1),
            &Damage::full(),
            &mut buf,
        );
        let cell = &buf[(0, 0)];
        assert_eq!(cell.symbol(), LOWER_HALF);
        assert_eq!(cell.fg, Color::Rgb(0, 0, 255));
        assert_eq!(cell.bg, Color::Reset);
    }

    #[test]
    fn with_a_backdrop_every_pixel_blends_over_it() {
        let mut buf = Buffer::empty(TermRect::new(0, 0, 1, 2));
        paint_picture(
            &fading_red(),
            Some(0x0000_00ff),
            TermRect::new(0, 0, 1, 2),
            &Damage::full(),
            &mut buf,
        );
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(0, 0, 255));
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(64, 0, 191));
        assert_eq!(buf[(0, 1)].bg, Color::Rgb(255, 0, 0));
    }
}
