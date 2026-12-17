//! Fitting a row's spans to a width: the cut, the truncation mark, and
//! two or three columns sharing one row.

use view_core::native::text::TRUNCATION_MARK;
use view_core::native::views::{Span, StyleRole};

use super::{cells, span_cells, take_cells};

/// `spans` truncated or space-padded to exactly `width` display cells,
/// preserving span (and therefore role) boundaries: a span that survives
/// the cut keeps its role, a span cut mid-glyph is dropped from the point
/// of the cut, and any span past the cut is dropped entirely. Padding past
/// the last span's content is always a trailing plain span, never merged
/// into whatever role the row's last real content span carries.
///
/// A row whose text runs past `width` ends in [`TRUNCATION_MARK`], styled
/// as the text before it, so a cut row never reads as whole. The mark
/// follows a word cut short directly and stands a space clear of a word
/// kept whole, so it never sits against text that is whole.
pub(super) fn clip_spans(spans: &[Span], width: u16) -> Vec<Span> {
    let (out, used, cut) = take_spans(spans, width);
    if cut.is_none() || width == 0 {
        return padded(out, used, width);
    }
    let mark = TRUNCATION_MARK.to_string();
    let room = width.saturating_sub(cells(&mark));
    let (out, used) = marked_cut(spans, room, width)
        .or_else(|| marked_cut(spans, room.saturating_sub(1), width))
        .unwrap_or_else(|| (vec![Span::plain(mark.clone())], cells(&mark)));
    padded(out, used, width)
}

/// `spans` cut at `room` cells with the mark after them, or `None` where
/// the cut falls between words and the space before the mark leaves the
/// row wider than `width`.
pub(super) fn marked_cut(spans: &[Span], room: u16, width: u16) -> Option<(Vec<Span>, u16)> {
    let (mut out, mut used, cut) = take_spans(spans, room);
    let mid_word = cut == Some(true);
    if !mid_word {
        // only a plain span's spaces go: a styled one's are its padding
        while let Some(last) = out.last_mut().filter(|last| last.role == StyleRole::Plain) {
            let kept = last.text.trim_end().len();
            used = used.saturating_sub(cells(last.text.get(kept..).unwrap_or_default()));
            last.text.truncate(kept);
            if !last.text.is_empty() {
                break;
            }
            out.pop();
        }
    }
    let role = out.last().map_or(StyleRole::Plain, |last| last.role);
    let spaced = !mid_word
        && out
            .last()
            .and_then(|last| last.text.chars().last())
            .is_some_and(|ch| !ch.is_whitespace());
    let mark = TRUNCATION_MARK.to_string();
    let need = cells(&mark).saturating_add(u16::from(spaced));
    if used.saturating_add(need) > width {
        return None;
    }
    if spaced {
        out.push(Span::plain(" "));
    }
    out.push(Span::new(mark, role));
    Some((out, used.saturating_add(need)))
}

/// `out`, `used` cells wide, padded with a plain span to `width`.
pub(super) fn padded(mut out: Vec<Span>, used: u16, width: u16) -> Vec<Span> {
    if used < width {
        out.push(Span::plain(" ".repeat(usize::from(width - used))));
    }
    out
}

/// The spans of `spans` that fit in `width` cells, the cells they take,
/// and, where visible text was left out, whether the cut fell inside a
/// word (`Some(true)`) or between words (`Some(false)`).
pub(super) fn take_spans(spans: &[Span], width: u16) -> (Vec<Span>, u16, Option<bool>) {
    let mut out: Vec<Span> = Vec::new();
    let mut used = 0_u16;
    let mut first_left: Option<char> = None;
    let mut cut = false;
    for span in spans {
        // a span whose own room is exhausted adds nothing, but carries no
        // meaning that would make a later one unreachable, so the walk goes
        // on rather than stopping at the first span that does not fit
        let (text, took) = take_cells(&span.text, width.saturating_sub(used));
        used = used.saturating_add(took);
        // short-circuits on the first visible character left out, so a long
        // span costs no walk to its end
        let left = span.text.get(text.len()..).unwrap_or_default();
        first_left = first_left.or_else(|| left.chars().next());
        cut = cut || left.chars().any(|ch| !ch.is_whitespace());
        if !text.is_empty() {
            out.push(Span::new(text, span.role));
        }
    }
    let in_word = |ch: Option<char>| ch.is_some_and(|ch| !ch.is_whitespace());
    let last_kept = out.last().and_then(|last| last.text.chars().last());
    let mid_word = in_word(first_left) && in_word(last_kept);
    (out, used, cut.then_some(mid_word))
}

/// Two columns in `width` cells, the second flush right: both whole where
/// they fit; else the first cut, ending in the mark, so the second stays
/// whole while it fits beside a cell of the first; else the second left out
/// and the first alone, marked only where it is cut itself.
pub(super) fn columns(left: &[Span], right: &[Span], width: u16) -> Vec<Span> {
    let (left_cells, right_cells) = (span_cells(left), span_cells(right));
    let gap = gap_before_right(left_cells, right_cells, width);
    if left_cells.saturating_add(gap).saturating_add(right_cells) > width {
        let beside = u16::from(left_cells > 0);
        if right_cells == 0 || right_cells.saturating_add(beside * 2) > width {
            return clip_spans(left, width);
        }
        let mut out = clip_spans(left, width - right_cells - beside);
        if beside > 0 {
            out.push(Span::plain(" "));
        }
        out.extend(right.iter().cloned());
        return out;
    }
    let mut combined = left.to_vec();
    combined.push(Span::plain(" ".repeat(usize::from(gap))));
    combined.extend(right.iter().cloned());
    clip_spans(&combined, width)
}

/// The run of spaces that pushes a `right`-wide column flush against the
/// far edge of a `width`-wide row already carrying `placed` cells.
pub(super) fn gap_before_right(placed: u16, right: u16, width: u16) -> u16 {
    min_gap(
        width.saturating_sub(right).saturating_sub(placed),
        right == 0,
    )
}

/// `gap`, or one cell when the row has no room left and the column that
/// follows has content: two columns running together read as one word, and
/// a single space keeps them apart for the truncation that follows.
pub(super) fn min_gap(gap: u16, next_is_empty: bool) -> u16 {
    if next_is_empty {
        gap
    } else {
        gap.max(1)
    }
}
