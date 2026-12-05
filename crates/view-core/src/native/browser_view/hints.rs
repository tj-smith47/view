//! Link hints: the short labels the tile draws over the links, buttons and
//! fields on screen, and where each one stands.

/// The keys a hint label is spelled with: the home row.
pub const HINT_KEYS: [char; 9] = ['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l'];

/// The most hints one page shows. A page that reports more keeps the first
/// in reading order.
pub const MAX_HINTS: usize = 300;

/// A rectangle on the page, in the page's pixels counted from its top left
/// corner.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRect {
    /// The left edge.
    pub x: u32,
    /// The top edge.
    pub y: u32,
    /// The width, at least one pixel.
    pub width: u32,
    /// The height, at least one pixel.
    pub height: u32,
}

impl PageRect {
    /// The rectangle from its corner and size, each side at least one
    /// pixel long.
    #[must_use]
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width: width.max(1),
            height: height.max(1),
        }
    }

    /// The point at the rectangle's centre, in page pixels.
    #[must_use]
    pub fn centre(&self) -> (f64, f64) {
        let mid = |at: u32, length: u32| f64::from(at) + f64::from(length) / 2.0;
        (mid(self.x, self.width), mid(self.y, self.height))
    }
}

/// An element the page labelled: its place in the page's answer, which a
/// click names so the page can look the element up again, and its
/// rectangle.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HintTarget {
    /// The element's place in the page's answer, counted from 0.
    pub element: usize,
    /// Where the element stood when the page answered.
    pub rect: PageRect,
}

impl HintTarget {
    /// The element at place `element` of the page's answer, standing at
    /// `rect`.
    #[must_use]
    pub fn new(element: usize, rect: PageRect) -> Self {
        Self { element, rect }
    }
}

/// One label as the tile draws it: the cell it starts at, counted from the
/// page's top left cell, and the characters still to type.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HintMark {
    /// The column.
    pub col: u16,
    /// The row.
    pub row: u16,
    /// The characters of the label not typed yet.
    pub label: String,
}

/// The length of each of `count` labels: the shortest that gives each its
/// own.
fn label_length(count: usize) -> usize {
    let keys = HINT_KEYS.len();
    let mut length = 1;
    let mut room = keys;
    while room < count {
        length += 1;
        room = room.saturating_mul(keys);
    }
    length
}

/// `count` labels spelled from [`HINT_KEYS`], all of the shortest length
/// that gives each its own, so no label is the start of another, in the
/// order the keys stand on the row.
#[must_use]
pub fn hint_labels(count: usize) -> Vec<String> {
    let keys = HINT_KEYS.len();
    let length = label_length(count);
    (0..count)
        .map(|index| {
            let mut label = vec![HINT_KEYS[0]; length];
            let mut rest = index;
            for slot in label.iter_mut().rev() {
                *slot = HINT_KEYS[rest % keys];
                rest /= keys;
            }
            label.into_iter().collect()
        })
        .collect()
}

/// One hint: the element it clicks, its label and the cell its label
/// starts at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hint {
    pub(super) element: usize,
    pub(super) label: String,
    pub(super) at: (u16, u16),
}

/// The hints for `targets` on a page `px` pixels wide and high over
/// `cells` cells: sorted into reading order, top to bottom then left to
/// right, cut to [`MAX_HINTS`], and labelled in that order.
///
/// A label starts at the cell holding its rectangle's top left corner,
/// moved left to fit inside the page. A label that would cover one placed
/// before it moves right past it. An element whose label has no room on
/// its row gets no label, so every label that clicks is one the tile
/// draws.
pub(super) fn hints(mut targets: Vec<HintTarget>, px: (u32, u32), cells: (u16, u16)) -> Vec<Hint> {
    targets.sort_by_key(|target| (target.rect.y, target.rect.x));
    targets.truncate(MAX_HINTS);
    let width = u16::try_from(label_length(targets.len())).unwrap_or(u16::MAX);
    let mut placed: Vec<(u16, u16)> = Vec::new();
    let drawn: Vec<(usize, (u16, u16))> = targets
        .into_iter()
        .filter_map(|target| {
            let at = place(target.rect, width, px, cells, &placed)?;
            placed.push(at);
            Some((target.element, at))
        })
        .collect();
    // the labels are spelled for the elements that kept a place, so they
    // are never longer than the width those places were found for
    let labels = hint_labels(drawn.len());
    drawn
        .into_iter()
        .zip(labels)
        .map(|((element, at), label)| Hint { element, label, at })
        .collect()
}

/// The cell a label `width` cells wide for `rect` starts at, clear of
/// every label `placed` starts, each as wide as this one.
fn place(
    rect: PageRect,
    width: u16,
    px: (u32, u32),
    cells: (u16, u16),
    placed: &[(u16, u16)],
) -> Option<(u16, u16)> {
    if px.0 == 0 || px.1 == 0 || width > cells.0 || cells.1 == 0 {
        return None;
    }
    let cell = |at: u32, px: u32, cells: u16| -> u16 {
        let cell = u64::from(at) * u64::from(cells) / u64::from(px);
        u16::try_from(cell)
            .unwrap_or(u16::MAX)
            .min(cells.saturating_sub(1))
    };
    let row = cell(rect.y, px.1, cells.1);
    let mut col = cell(rect.x, px.0, cells.0).min(cells.0 - width);
    loop {
        let Some(&(start, _)) = placed
            .iter()
            .find(|&&(start, r)| r == row && start < col + width && col < start + width)
        else {
            return Some((col, row));
        };
        col = start + width;
        if col > cells.0 - width {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn hint_labels_are_home_row_and_prefix_free() {
        assert!(hint_labels(0).is_empty());
        assert_eq!(hint_labels(3), ["a", "s", "d"]);
        assert_eq!(hint_labels(9).len(), 9);
        assert_eq!(hint_labels(9)[8], "l");
        let ten = hint_labels(10);
        assert_eq!(&ten[..3], ["aa", "as", "ad"]);
        assert_eq!(ten[9], "sa");
        for count in [1, 2, 9, 10, 81, 82, MAX_HINTS] {
            let labels = hint_labels(count);
            assert_eq!(labels.len(), count);
            let length = labels[0].len();
            let shortest = (1..).find(|&n| 9_usize.pow(n) >= count).unwrap() as usize;
            assert_eq!(
                length, shortest,
                "{count}: the shortest length that covers it"
            );
            for (i, label) in labels.iter().enumerate() {
                assert_eq!(label.len(), length, "{count}: {label}");
                assert!(label.chars().all(|c| HINT_KEYS.contains(&c)), "{label}");
                for other in &labels[i + 1..] {
                    assert!(!other.starts_with(label.as_str()), "{label} starts {other}");
                }
            }
            let mut sorted = labels.clone();
            let rank = |label: &String| -> Vec<usize> {
                label
                    .chars()
                    .map(|c| HINT_KEYS.iter().position(|&k| k == c).unwrap())
                    .collect()
            };
            sorted.sort_by_key(rank);
            assert_eq!(sorted, labels, "{count}: the order the keys stand in");
        }
    }

    /// Targets for `rects`, each named by its place in the list.
    fn targets(rects: Vec<PageRect>) -> Vec<HintTarget> {
        rects
            .into_iter()
            .enumerate()
            .map(|(element, rect)| HintTarget::new(element, rect))
            .collect()
    }

    #[test]
    fn hints_are_labelled_in_reading_order() {
        let rects = vec![
            PageRect::new(400, 100, 10, 10),
            PageRect::new(10, 100, 10, 10),
            PageRect::new(300, 0, 10, 10),
        ];
        let got = hints(targets(rects), (800, 600), (80, 30));
        let order: Vec<(usize, &str)> = got
            .iter()
            .map(|hint| (hint.element, hint.label.as_str()))
            .collect();
        assert_eq!(order, [(2, "a"), (1, "s"), (0, "d")]);
        assert_eq!(got[0].at, (30, 0));
        assert_eq!(got[1].at, (1, 5));
    }

    #[test]
    fn an_element_whose_label_has_no_room_gets_none() {
        let rects: Vec<PageRect> = (0..12).map(|i| PageRect::new(i, 0, 1, 1)).collect();
        let got = hints(targets(rects), (40, 20), (4, 2));
        // twelve labels of two cells each on a row four cells wide: two
        // places, and the two elements that kept one are labelled anew
        let kept: Vec<(usize, (u16, u16), &str)> = got
            .iter()
            .map(|hint| (hint.element, hint.at, hint.label.as_str()))
            .collect();
        assert_eq!(kept, [(0, (0, 0), "a"), (1, (2, 0), "s")]);
    }

    #[test]
    fn a_tile_too_narrow_for_one_label_labels_nothing() {
        let rects: Vec<PageRect> = (0..10).map(|i| PageRect::new(0, i, 1, 1)).collect();
        assert!(hints(targets(rects), (10, 10), (1, 10)).is_empty());
    }

    #[test]
    fn a_label_at_the_right_edge_moves_left_to_fit() {
        let got = hints(
            targets(vec![PageRect::new(799, 599, 1, 1)]),
            (800, 600),
            (80, 30),
        );
        assert_eq!(got[0].at, (79, 29));
        let many: Vec<PageRect> = (0..10).map(|i| PageRect::new(799, i * 60, 1, 1)).collect();
        let got = hints(targets(many), (800, 600), (80, 30));
        assert_eq!(got[0].at, (78, 0), "two cells wide, inside the page");
    }

    #[test]
    fn a_page_with_no_size_labels_nothing() {
        assert!(hints(targets(vec![PageRect::new(1, 1, 1, 1)]), (0, 0), (0, 0)).is_empty());
    }

    #[test]
    fn the_count_is_capped() {
        let rects: Vec<PageRect> = (0..1000)
            .map(|i| PageRect::new(i % 800, i / 2, 1, 1))
            .collect();
        assert_eq!(
            hints(targets(rects), (800, 600), (800, 600)).len(),
            MAX_HINTS
        );
    }

    #[test]
    fn the_centre_is_the_middle_of_the_rectangle() {
        assert_eq!(PageRect::new(10, 20, 30, 40).centre(), (25.0, 40.0));
        assert_eq!(PageRect::new(10, 20, 3, 0).centre(), (11.5, 20.5));
        assert_eq!(PageRect::new(u32::MAX, 0, 9, 9).centre().0, 4_294_967_299.5);
    }
}
