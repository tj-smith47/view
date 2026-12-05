//! The browser tile's link hints, drawn as cells over its page. Each label's
//! cells replace the picture's there: half blocks are overwritten, and a
//! kitty placeholder cell that holds a letter shows the letter, since the
//! terminal draws the picture only in the cells that name it.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect as TermRect;
use view_core::native::browser_view::HintMark;
use view_core::theme::{ResolvedStyle, Theme};

use super::text::{clusters, set_cluster};
use super::{ratatui_style, Damage};

/// Paints `marks` at their cells counted from `area`'s top left, on the
/// rows `damage` repaints, cut at `area`'s edges.
pub(super) fn paint(
    marks: &[HintMark],
    theme: &Theme,
    area: TermRect,
    damage: &Damage,
    buf: &mut Buffer,
) {
    let style = ratatui_style(label_style(theme));
    for mark in marks {
        if mark.row >= area.height || !damage.covers_row_of(area, mark.row) {
            continue;
        }
        let row = area.y.saturating_add(mark.row);
        for (offset, cluster) in (mark.col..area.width).zip(clusters(&mark.label)) {
            let x = area.x.saturating_add(offset);
            if buf.cell((x, row)).is_some() {
                set_cluster(buf, x, row, cluster, style);
            }
        }
    }
}

/// A label's look: the theme's accent as the fill, under the page's own
/// background colour as the letters, bold. A theme with no accent colour
/// of its own shows its emphasis swapped.
fn label_style(theme: &Theme) -> ResolvedStyle {
    let accent = theme.accent();
    let Some(fill) = accent.fg else {
        return ResolvedStyle {
            reverse: !accent.reverse,
            bold: true,
            ..accent
        };
    };
    ResolvedStyle {
        fg: theme.bg.or(theme.float_bg()),
        bg: Some(fill),
        bold: true,
        ..ResolvedStyle::default()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn mark(col: u16, row: u16, label: &str) -> HintMark {
        let mut mark = HintMark::default();
        mark.col = col;
        mark.row = row;
        mark.label = label.to_owned();
        mark
    }

    #[test]
    fn a_label_replaces_the_cells_under_it_and_stops_at_the_edge() {
        let area = TermRect::new(2, 1, 6, 3);
        let mut buf = Buffer::empty(TermRect::new(0, 0, 10, 5));
        for cell in buf.content.iter_mut() {
            cell.set_symbol("\u{10EEEE}");
        }
        let marks = [mark(0, 0, "as"), mark(5, 2, "dk"), mark(0, 3, "hj")];
        paint(&marks, &Theme::default(), area, &Damage::full(), &mut buf);
        let at = |x: u16, y: u16| buf.cell((x, y)).unwrap().symbol().to_owned();
        assert_eq!((at(2, 1), at(3, 1)), ("a".to_owned(), "s".to_owned()));
        assert_eq!(at(7, 3), "d", "cut at the right edge");
        assert_eq!(at(8, 3), "\u{10EEEE}", "nothing past the area");
        assert_eq!(at(2, 4), "\u{10EEEE}", "a row past the area draws nothing");
        assert_eq!(at(4, 1), "\u{10EEEE}");
    }
}
