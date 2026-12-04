//! The frame's top and bottom rows, and the names set into them.

use unicode_width::UnicodeWidthChar;
use view_core::native::text::{cut_before_mark, text_width, TRUNCATION_MARK};
use view_core::native::views::{Span, StyleRole};

use super::{cells, clip_spans, push_run, sanitize_spans, sanitized, take_cells, BorderSet};
use crate::LayerKind;

/// The frame's top row: the two corners with the title, in the longest form
/// that fits, set into the horizontal run between them.
///
/// The title is blanked here rather than where a [`Body`](super::Body) is
/// built, for the same reason [`fit`](super::fit) blanks a column: this is the one place a title
/// becomes painted cells, so a title carrying a control character cannot
/// reach a row no matter which builder produced it or what a later feature
/// puts in a view's title.
///
/// Three spans when some form of the title fits, one when none does: the
/// label carries [`StyleRole::Title`] so a painter can give it the
/// colorscheme's own float-title style, while the runs on either side of it
/// stay plain and take the frame's. One span for the whole row would force
/// the title to inherit the frame's deliberately dimmed border color --
/// the row's only readable text, painted in the row's least readable style.
pub(super) fn top_edge(width: u16, borders: BorderSet, title: &str) -> Vec<Span> {
    let span = width - 2;
    let (first, last) = title_cells(width);
    let (label, label_cells) = title_label(
        &sanitized(title),
        last.saturating_add(1).saturating_sub(first),
    );
    if label_cells > 0 {
        let lead = borders.top_left.to_string();
        let mut tail = String::new();
        // no wrap: every non-empty label is at most the budget above plus
        // its own two blank columns, which is the whole run at most
        push_run(&mut tail, borders.horizontal, span - label_cells);
        tail.push(borders.top_right);
        vec![
            Span::plain(lead),
            Span::new(label, StyleRole::Title),
            Span::plain(tail),
        ]
    } else {
        let mut edge = String::new();
        edge.push(borders.top_left);
        push_run(&mut edge, borders.horizontal, span);
        edge.push(borders.top_right);
        vec![Span::plain(edge)]
    }
}

/// The first and last cell a name set into a frame edge `width` cells wide
/// may take, as offsets from the edge's left corner: the corner and one
/// blank cell stand on each side of it.
///
/// An overlay's title and a tile's buffer name both read this, so the two
/// names sit the same way when they stand on one row.
#[must_use]
pub const fn title_cells(width: u16) -> (u16, u16) {
    (2, width.saturating_sub(3))
}

/// The label [`top_edge`] sets into an edge with `budget` cells to spare
/// for the title's own text, and that label's own width in cells.
///
/// Degrades in steps rather than in one drop to nothing: the whole title
/// while it fits, otherwise the longest prefix of it that leaves room for
/// [`TRUNCATION_MARK`], and where not one glyph of the title survives that
/// cut, its first word alone -- whole, so it reads as a name rather than as
/// a word broken off mid-syllable. Empty, and only then, when no form of
/// the title fits at all, which is the one case the caller draws an
/// anonymous edge for.
///
/// A box that names itself only above some width is a box a user meets
/// unnamed on the terminal they actually have: the panel's own share of a
/// laptop-width terminal is a narrower edge than its title is long.
///
/// The blank column on each side of the label is part of every non-empty
/// answer, which is why `budget` excludes them: a title abutting the edge
/// glyphs reads as a run of the border rather than as a name set into it.
/// A non-empty answer is therefore always `budget + 2` cells or fewer, and
/// always carries at least one cell the reader can see -- a title of
/// nothing but zero-width marks is no name, and the two blank columns are
/// not worth spending on it.
///
/// One forward pass over the title, whichever tier answers: the cut walks
/// back off the end of the prefix the first pass already measured rather
/// than measuring the title again, and the label is measured once more,
/// at most `budget + 2` cells. This is on the layout pass every framed
/// overlay takes every frame, and the panel's own share of a common
/// terminal is in the cut tier.
pub(super) fn title_label(title: &str, budget: u16) -> (String, u16) {
    let title = title.trim();
    // a lone mark still takes the cell the painter gives its cluster, so
    // what is seen is asked of the characters; the first one usually answers
    if title.chars().all(|ch| ch.width() == Some(0)) {
        return (String::new(), 0);
    }
    let (kept, kept_cells) = take_cells(title, budget);
    // what came back is a prefix, so equal byte lengths mean nothing was
    // cut -- the whole title fit
    if kept.len() == title.len() {
        return measured(format!(" {title} "));
    }
    let (kept, kept_cells) = cut_before_mark(&kept, kept_cells, budget);
    if kept_cells > 0 {
        return measured(format!(" {kept}{TRUNCATION_MARK} "));
    }
    match title.split_whitespace().next().map(|w| (w, cells(w))) {
        // a word can measure a cell wide and still be only a mark (the same
        // reason the whole-title guard above exists), so the visibility
        // check applies here too
        Some((word, word_cells))
            if (1..=budget).contains(&word_cells)
                && !word.chars().all(|ch| ch.width() == Some(0)) =>
        {
            measured(format!(" {word} "))
        }
        _ => (String::new(), 0),
    }
}

/// `label` and the cells the painter gives it, measured on the padded
/// label it paints: a text opening on a mark, a variation selector or a
/// joiner shares one cluster with the blank column before it.
fn measured(label: String) -> (String, u16) {
    let label_cells = cells(&label);
    (label, label_cells)
}

/// The frame's bottom row for `kind`: the edge a stream's view carries set
/// into it, or an unbroken run.
pub(super) fn bottom_row(width: u16, borders: BorderSet, kind: &LayerKind) -> Vec<Span> {
    match kind {
        LayerKind::Stream(view) if !view.edge.is_empty() => {
            labelled_bottom_edge(width, borders, &view.edge)
        }
        _ => vec![Span::plain(bottom_edge(width, borders))],
    }
}

/// The frame's bottom row: two corners and an unbroken horizontal run.
fn bottom_edge(width: u16, borders: BorderSet) -> String {
    let mut line = String::new();
    line.push(borders.bottom_left);
    for _ in 0..width - 2 {
        line.push(borders.horizontal);
    }
    line.push(borders.bottom_right);
    line
}

/// The frame's bottom row with `groups` set into it where a title sits in
/// the top one, a blank cell on each side and a space between groups,
/// clipped to the cells [`title_cells`] leaves.
fn labelled_bottom_edge(width: u16, borders: BorderSet, groups: &[Vec<Span>]) -> Vec<Span> {
    let (first, last) = title_cells(width);
    let room = last.saturating_add(1).saturating_sub(first);
    let mut label: Vec<Span> = Vec::new();
    for group in groups {
        if !label.is_empty() {
            label.push(Span::plain(" "));
        }
        label.extend(sanitize_spans(group));
    }
    let natural: u16 = label
        .iter()
        .map(|span| text_width(&span.text))
        .fold(0, u16::saturating_add);
    let used = natural.min(room);
    let label = if natural > room {
        clip_spans(&label, room)
    } else {
        label
    };
    if used == 0 {
        return vec![Span::plain(bottom_edge(width, borders))];
    }
    let mut line = vec![Span::plain(format!("{} ", borders.bottom_left))];
    line.extend(label);
    let mut tail = String::from(" ");
    push_run(
        &mut tail,
        borders.horizontal,
        width.saturating_sub(4).saturating_sub(used),
    );
    tail.push(borders.bottom_right);
    line.push(Span::plain(tail));
    line
}
