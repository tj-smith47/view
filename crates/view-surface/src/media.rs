//! The media tile's box, the playing file's name over what the player last
//! said about it, and the browser tile's, the page's title over its
//! address.

use view_core::native::browser_view::BrowserState;
use view_core::native::geometry::interior_text_width;
use view_core::native::media_view::MediaViewState;
use view_core::native::views::{PaletteRow, PaletteView};

/// The tile's box `width` cells wide: titled with the playing file's name,
/// over one row of its status fitted inside the border, the way its frame
/// edge reads it under tiles.
#[must_use]
pub fn media_frame(state: &MediaViewState, width: u16) -> PaletteView {
    let mut title = String::new();
    state.write_title(&mut title);
    let line: Vec<String> = state
        .edge_groups(interior_text_width(width))
        .iter()
        .map(|group| group.iter().map(|span| span.text.as_str()).collect())
        .collect();
    PaletteView::new(title).with_rows(vec![PaletteRow::new(line.join(" "))])
}

/// The browser tile's box `width` cells wide: the page's title on its top
/// edge and the page's address on its bottom one, the way its frame edges
/// read under tiles, with every row inside the border left to the page, or
/// to the line saying the browser holds the page hidden.
#[must_use]
pub fn browser_frame(state: &BrowserState, width: u16) -> PaletteView {
    let mut title = String::new();
    state.write_title(&mut title);
    let (first, last) = crate::overlay::title_cells(width);
    let room = last.saturating_add(1).saturating_sub(first);
    let rows = state
        .hidden_line()
        .map(PaletteRow::new)
        .into_iter()
        .collect();
    PaletteView::new(title)
        .with_rows(rows)
        .with_edge(state.edge_groups(room))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use view_core::native::media_view::MediaStatus;
    use view_core::native::text::text_width;

    use super::*;

    #[test]
    fn the_box_names_the_file_and_fits_its_status_inside_the_border() {
        let mut state = MediaViewState::open(vec!["music/talk.flac".into()]).unwrap();
        let before = media_frame(&state, 40);
        assert_eq!(before.title, "talk.flac");
        assert_eq!(before.rows[0].label, "talk.flac");
        let mut status = MediaStatus::default();
        status.title = "日本語のタイトル".to_owned();
        status.position_ms = 61_000;
        status.duration_ms = Some(120_000);
        status.volume = 70;
        status.count = 1;
        assert!(state.take_status(state.generation(), status));
        for width in [8_u16, 12, 20, 30, 60] {
            let view = media_frame(&state, width);
            let line = &view.rows[0].label;
            assert!(
                text_width(line) <= interior_text_width(width),
                "{width}: {line:?} overflows"
            );
        }
        assert_eq!(
            media_frame(&state, 60).rows[0].label,
            "▶ 01:01 / 02:00 日本語のタイトル vol 70%"
        );
    }

    #[test]
    fn the_browser_box_names_the_page_on_its_top_edge_and_the_address_on_its_bottom() {
        use crate::overlay::{rows, BorderSet};
        use crate::LayerKind;
        let read = |state: &BrowserState, width: u16| -> Vec<String> {
            let kind = LayerKind::Stream(browser_frame(state, width));
            rows(width, 6, &kind, BorderSet::ROUNDED)
                .lines
                .iter()
                .map(|line| line.iter().map(|span| span.text.as_str()).collect())
                .collect()
        };
        let mut state = BrowserState::open("https://docs.rs/std/collections".to_owned());
        assert!(state.take_page(
            state.generation(),
            "https://docs.rs/std/collections".to_owned(),
            "std::collections - Rust".to_owned()
        ));
        let lines = read(&state, 40);
        assert!(lines[0].contains("std::collections - Rust"), "{lines:?}");
        assert!(!lines[0].contains("https://"), "{lines:?}");
        assert_eq!(lines[1].trim_matches(['│', ' ']), "", "{lines:?}");
        assert_eq!(lines[5], "╰ https://docs.rs/std/collections ─────╯");
        for width in [2_u16, 4, 8, 12, 20] {
            for line in read(&state, width) {
                assert_eq!(text_width(&line), width, "{width}: {line:?}");
            }
        }
        assert_eq!(read(&state, 12)[5], "╰ https:/… ╯");
    }

    #[test]
    fn a_page_the_browser_holds_hidden_says_so_until_it_draws() {
        use view_core::model::{DecodedImage, LiveFrame};
        let mut state = BrowserState::open("https://example.com/".to_owned());
        let _ = state.note_size((800, 480), (80, 48), (80, 24));
        assert!(browser_frame(&state, 40).rows.is_empty());
        assert!(state.take_visible(state.generation(), false));
        let rows = browser_frame(&state, 40).rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].label.contains("not drawing"), "{rows:?}");
        assert!(rows[0].label.contains("800 by 480"), "{rows:?}");
        assert!(!state.take_visible(state.generation() + 1, true), "stale");
        assert!(state.take_visible(state.generation(), true));
        assert!(browser_frame(&state, 40).rows.is_empty());
        assert!(state.take_visible(state.generation(), false));
        let image = DecodedImage {
            id: 1,
            width: 2,
            height: 2,
            rgba: std::sync::Arc::new(vec![0; 16]),
        };
        let frame = LiveFrame::new(1, 1, std::sync::Arc::new(image));
        assert!(state.take_frame(state.generation(), frame));
        assert!(
            browser_frame(&state, 40).rows.is_empty(),
            "a page drawn once shows its last frame"
        );
    }
}
