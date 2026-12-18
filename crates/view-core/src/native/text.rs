//! How many terminal columns a piece of text takes, counted one grapheme
//! cluster at a time.
//!
//! The painter that writes a name into cells and the model that answers
//! which name a column names both spend this one count. A width measured
//! beside the painter and a width measured beside the router are two
//! answers to the same question, and the one nobody looks at is the one
//! that goes wrong.

use unicode_segmentation::{Graphemes, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

use super::views::Span;

/// The cells of `text`, one grapheme cluster each.
///
/// An all-ASCII run is split by byte: every ASCII character is one cluster
/// of one column, and the UAX#29 machine costs more per cell than the
/// write it feeds. Nearly every chrome row view paints is ASCII.
#[must_use]
pub fn clusters(text: &str) -> Clusters<'_> {
    if text.is_ascii() {
        Clusters::Ascii(text, 0)
    } else {
        Clusters::Segmented(text.graphemes(true))
    }
}

/// [`clusters`]'s two walks.
#[non_exhaustive]
pub enum Clusters<'a> {
    /// The run and how far into it the walk has reached.
    Ascii(&'a str, usize),
    /// The UAX#29 walk, for text carrying anything else.
    Segmented(Graphemes<'a>),
}

impl<'a> Iterator for Clusters<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        match self {
            Self::Ascii(text, at) => {
                let run: &'a str = text;
                let next = run.get(*at..at.saturating_add(1))?;
                *at = at.saturating_add(1);
                Some(next)
            }
            Self::Segmented(graphemes) => graphemes.next(),
        }
    }
}

impl DoubleEndedIterator for Clusters<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            Self::Ascii(text, at) => {
                let run: &str = text;
                let end = run.len().checked_sub(1).filter(|end| end >= at)?;
                let (rest, last) = (run.get(..end)?, run.get(end..)?);
                *text = rest;
                Some(last)
            }
            Self::Segmented(graphemes) => graphemes.next_back(),
        }
    }
}

/// The cells one grapheme cluster takes, which is both what a fit check
/// counts and what a run advances by.
///
/// A cluster, whatever its count of characters, because a name reaches
/// view in whatever form the filesystem holds it: macOS hands back `café.rs` as
/// `cafe` and a combining mark, and a mark given a cell of its own both
/// moves every character behind it and reads as a stray accent. `max(1)`
/// is what keeps a cluster that measures nothing from leaving the run
/// standing still.
#[must_use]
pub fn cluster_width(cluster: &str) -> u16 {
    // an ASCII cluster is one byte and one column, which is most of every
    // row a chrome surface paints; the table lookup is for the rest
    if cluster.len() == 1 {
        return 1;
    }
    u16::try_from(UnicodeWidthStr::width(cluster).max(1)).unwrap_or(1)
}

/// One string's width in terminal cells.
#[must_use]
pub fn text_width(text: &str) -> u16 {
    text_width_by(text, cluster_width)
}

/// One string's width in terminal cells, each grapheme cluster measured by
/// `cluster`, saturating at `u16::MAX`.
#[must_use]
pub fn text_width_by(text: &str, cluster: impl Fn(&str) -> u16) -> u16 {
    clusters(text).map(cluster).fold(0, u16::saturating_add)
}

/// One group of spans' width in terminal cells, which is what a row has
/// room for, whatever its count of characters.
#[must_use]
pub fn group_width(group: &[Span]) -> u16 {
    group
        .iter()
        .map(|span| text_width(&span.text))
        .fold(0, u16::saturating_add)
}

/// The glyph a cut text ends with, so a shortened one reads as cut.
pub const TRUNCATION_MARK: char = '…';

/// The longest prefix of `text` that fits in `room` cells.
fn prefix(text: &str, room: u16) -> &str {
    let mut end = 0_usize;
    let mut used = 0_u16;
    for cluster in clusters(text) {
        used = used.saturating_add(cluster_width(cluster));
        if used > room {
            break;
        }
        end = end.saturating_add(cluster.len());
    }
    text.get(..end).unwrap_or_default()
}

/// `text` cut to end in [`TRUNCATION_MARK`] within `budget` cells, for a
/// text that runs on past what is shown. The mark follows a word cut short
/// directly and stands a space clear of a word kept whole, so it never sits
/// against text that is whole. Empty when no visible cell fits.
#[must_use]
pub fn cut_with_mark(text: &str, budget: u16) -> String {
    let room = budget.saturating_sub(text_width(&TRUNCATION_MARK.to_string()));
    for room in [room, room.saturating_sub(1)] {
        let head = prefix(text, room);
        let kept = head.trim_end();
        if kept.is_empty() {
            continue;
        }
        let rest = text.get(head.len()..).unwrap_or_default();
        let whole = kept.len() < head.len() || rest.chars().next().is_none_or(char::is_whitespace);
        if !whole {
            return format!("{kept}{TRUNCATION_MARK}");
        }
        if text_width(kept).saturating_add(2) <= budget {
            return format!("{kept} {TRUNCATION_MARK}");
        }
    }
    String::new()
}

/// What separates two entries of a key legend.
pub const LEGEND_GAP: &str = "  ";

/// The leading run of `entries` that fits whole in `room` cells, set
/// [`LEGEND_GAP`] apart. The run ends at the first entry that does not fit,
/// so the order a legend lists its keys in is the order they are dropped
/// in, last first, and no entry is ever cut.
#[must_use]
pub fn fitting<'a>(entries: &[&'a str], room: u16) -> Vec<&'a str> {
    let gap = text_width(LEGEND_GAP);
    let mut used = 0_u16;
    let mut kept = Vec::new();
    for entry in entries {
        let width = text_width(entry);
        let next = if kept.is_empty() {
            width
        } else {
            used.saturating_add(gap).saturating_add(width)
        };
        if next > room {
            break;
        }
        used = next;
        kept.push(*entry);
    }
    kept
}

/// `entries` as one legend row of at most `room` cells: the last entry,
/// the way out, always, and before it as many of the others, first to
/// last, as fit whole. A dropped entry leaves no part of itself behind.
#[must_use]
pub fn legend(entries: &[&str], room: u16) -> String {
    let Some((way_out, rest)) = entries.split_last() else {
        return String::new();
    };
    let room = room
        .saturating_sub(text_width(way_out))
        .saturating_sub(text_width(LEGEND_GAP));
    let mut kept = fitting(rest, room);
    kept.push(way_out);
    kept.join(LEGEND_GAP)
}

/// The end of `text` that fits in `room` cells, led by [`TRUNCATION_MARK`]
/// when it is cut, or empty when not even the mark fits. The mark stands a
/// space clear of a first word kept whole, as [`cut_with_mark`] places it.
#[must_use]
pub fn keep_end(text: &str, room: u16) -> String {
    if text_width(text) <= room {
        return text.to_owned();
    }
    let mut cells = text_width(&TRUNCATION_MARK.to_string());
    let mut start = text.len();
    for cluster in clusters(text).rev() {
        let next = cells.saturating_add(cluster_width(cluster));
        if next > room {
            break;
        }
        cells = next;
        start = start.saturating_sub(cluster.len());
    }
    if cells > room {
        return String::new();
    }
    let tail = text.get(start..).unwrap_or_default();
    let before = text.get(..start).unwrap_or_default();
    if !before.ends_with(char::is_whitespace) && !tail.starts_with(char::is_whitespace) {
        return format!("{TRUNCATION_MARK}{tail}");
    }
    let tail = tail.trim_start();
    if text_width(tail).saturating_add(2) <= room {
        return format!("{TRUNCATION_MARK} {tail}");
    }
    // no room for the space: the tail gives up its first cell, which cuts
    // that word, or leaves the next one whole with room for the space
    let rest = clusters(tail)
        .next()
        .and_then(|first| tail.get(first.len()..))
        .unwrap_or_default();
    if rest.starts_with(char::is_whitespace) {
        format!("{TRUNCATION_MARK} {}", rest.trim_start())
    } else {
        format!("{TRUNCATION_MARK}{rest}")
    }
}

/// Whether the space at byte `at` of `line` joins a diff stat's two counts,
/// `+N -M`, which a wrap moves as one word.
fn joins_stat(line: &str, at: usize) -> bool {
    let counts = |token: Option<&str>| {
        token.is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
    };
    let before = line.get(..at).and_then(|s| s.rsplit(' ').next());
    let after = line
        .get(at.saturating_add(1)..)
        .and_then(|s| s.split(' ').next());
    counts(before.and_then(|t| t.strip_prefix('+')))
        && counts(after.and_then(|t| t.strip_prefix('-')))
}

/// One line broken into rows of at most `width` cells: at the last space
/// that fits, and at the cell where a word is wider than the row. A diff
/// stat (`+1 -1`) counts as one word. A line keeps at least one row, so an
/// empty line stays a row.
#[must_use]
pub fn wrap_line(line: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0_usize;
    // where the last row starts in `line`: every row is the run of `line`
    // from here to the cluster being placed
    let mut row_start = 0_usize;
    let mut at = 0_usize;
    for cluster in clusters(line) {
        let cells = usize::from(cluster_width(cluster));
        let here = at;
        at = at.saturating_add(cluster.len());
        if used > 0 && used.saturating_add(cells) > width {
            if cluster == " " && !joins_stat(line, here) {
                rows.push(String::new());
                row_start = at;
                used = 0;
                continue;
            }
            // the unfinished word moves down with the break, and the space
            // before it goes, since a row ending in one reads as nothing
            let carried = rows.last_mut().and_then(|row| {
                let space = row
                    .rmatch_indices(' ')
                    .map(|(space, _)| space)
                    .find(|&space| {
                        space > 0 && !joins_stat(line, row_start.saturating_add(space))
                    })?;
                let word = row.split_off(space.saturating_add(1));
                row.truncate(space);
                Some((space, word))
            });
            match carried {
                Some((space, word)) => {
                    row_start = row_start.saturating_add(space).saturating_add(1);
                    used = usize::from(text_width(&word));
                    rows.push(word);
                }
                None if cluster == " " => {
                    rows.push(String::new());
                    row_start = at;
                    used = 0;
                    continue;
                }
                None => {
                    rows.push(String::new());
                    row_start = here;
                    used = 0;
                }
            }
        }
        if let Some(row) = rows.last_mut() {
            row.push_str(cluster);
        }
        used = used.saturating_add(cells);
    }
    rows
}

/// `spans` broken into rows the way [`wrap_line`] breaks their joined text,
/// each piece keeping the role of the span it came from.
#[must_use]
pub fn wrap_spans(spans: &[Span], width: usize) -> Vec<Vec<Span>> {
    let text: String = spans.iter().map(|span| span.text.as_str()).collect();
    let mut from = 0_usize;
    wrap_line(&text, width)
        .iter()
        .map(|row| {
            // a row is a run of the text, past the spaces the wrap dropped
            let start = text
                .get(from..)
                .and_then(|rest| rest.find(row.as_str()))
                .map_or(from, |offset| from.saturating_add(offset));
            let end = start.saturating_add(row.len());
            from = end;
            let mut piece = Vec::new();
            let mut span_at = 0_usize;
            for span in spans {
                let (lo, hi) = (span_at, span_at.saturating_add(span.text.len()));
                span_at = hi;
                let cut = span
                    .text
                    .get(start.max(lo).saturating_sub(lo)..end.min(hi).saturating_sub(lo));
                if let Some(cut) = cut.filter(|cut| !cut.is_empty() && lo < end && hi > start) {
                    piece.push(Span::new(cut, span.role));
                }
            }
            piece
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The case the measure exists for: a decomposed accent is one cluster
    /// of one cell, and takes no cell of its own.
    #[test]
    fn a_decomposed_accent_takes_no_cell_of_its_own() {
        assert_eq!(text_width("cafe\u{301}.rs"), 7);
        assert_eq!(text_width("café.rs"), 7);
        assert_eq!(clusters("cafe\u{301}.rs").count(), 7);
    }

    #[test]
    fn a_wide_glyph_takes_two_cells_and_a_zero_width_cluster_takes_one() {
        assert_eq!(text_width("日本"), 4);
        assert_eq!(cluster_width("\u{301}"), 1);
    }

    #[test]
    fn an_ascii_run_walks_one_byte_per_cell() {
        assert_eq!(clusters("main.rs").collect::<Vec<_>>().len(), 7);
        assert_eq!(text_width("main.rs"), 7);
    }

    #[test]
    fn a_walk_from_both_ends_meets_once_in_the_middle() {
        for text in ["abc", "a❤\u{fe0f}c"] {
            let mut walk = clusters(text);
            assert_eq!(walk.next(), Some("a"), "{text:?}");
            assert_eq!(walk.next_back(), Some("c"), "{text:?}");
            assert!(walk.next_back().is_some(), "{text:?}");
            assert_eq!((walk.next(), walk.next_back()), (None, None), "{text:?}");
        }
    }

    /// The mark follows a word cut short and stands a space clear of a
    /// word kept whole, at the end and at the start alike.
    #[test]
    fn the_mark_never_sits_against_a_whole_word() {
        for (text, budget, cut) in [
            ("x\u{2764}\u{fe0f}yz", 4, "x\u{2764}\u{fe0f}\u{2026}"),
            ("x\u{2764}\u{fe0f}yz", 3, "x\u{2026}"),
            ("ab cd", 4, "ab \u{2026}"),
            ("ab cd", 3, "a\u{2026}"),
            ("abc de", 5, "abc \u{2026}"),
            ("abc de", 4, "ab\u{2026}"),
            ("the change renames", 20, "the change renames \u{2026}"),
            ("the change renames", 19, "the change rename\u{2026}"),
            ("abc", 1, ""),
        ] {
            assert_eq!(cut_with_mark(text, budget), cut, "{text:?} at {budget}");
            assert!(text_width(&cut_with_mark(text, budget)) <= budget);
        }
        assert_eq!(keep_end("abc de", 4), "\u{2026} de");
        assert_eq!(keep_end("abc de", 3), "\u{2026}e");
        assert_eq!(keep_end("ab cd/ef", 6), "\u{2026}d/ef");
        assert_eq!(keep_end("a bc def", 6), "\u{2026}c def");
        assert_eq!(keep_end("a bc def", 5), "\u{2026} def");
    }

    /// A diff stat moves to the next row whole at every width it fits in,
    /// and every other space still breaks.
    #[test]
    fn a_diff_stat_wraps_as_one_word() {
        let line = "view-ai-stub-diff.txt +12 -3 and more";
        for width in 6..=40 {
            let rows = wrap_line(line, width);
            assert!(
                rows.iter()
                    .all(|row| row.contains("+12") == row.contains("-3")),
                "at {width}: {rows:?}"
            );
            if width >= 21 {
                assert_eq!(rows.join(" "), line, "at {width}: {rows:?}");
            }
        }
        assert_eq!(wrap_line("a +1 -2", 5), ["a", "+1 -2"]);
        assert_eq!(wrap_line("a +1 b", 4), ["a +1", "b"]);
        assert_eq!(wrap_line("a 1 -2", 4), ["a 1", "-2"]);
    }

    /// Each wrapped piece keeps the style of the span it was cut from.
    #[test]
    fn wrapped_spans_keep_their_roles() {
        use super::super::views::StyleRole;
        let spans = [
            Span::new("Review ", StyleRole::Plain),
            Span::new("src/a.rs", StyleRole::File),
            Span::new(": hunk 1/2", StyleRole::Plain),
        ];
        assert_eq!(
            wrap_spans(&spans, 12),
            vec![
                vec![Span::new("Review", StyleRole::Plain)],
                vec![
                    Span::new("src/a.rs", StyleRole::File),
                    Span::new(":", StyleRole::Plain),
                ],
                vec![Span::new("hunk 1/2", StyleRole::Plain)],
            ]
        );
    }
}
