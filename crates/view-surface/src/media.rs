//! The media tile's box: the playing file's name over what the player last
//! said about it.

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
}
