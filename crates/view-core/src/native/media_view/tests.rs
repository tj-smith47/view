#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::native::text::group_width;

fn playing() -> MediaViewState {
    let mut state = MediaViewState::open(vec!["music/talk.flac".into(), "b.flac".into()]).unwrap();
    let status = MediaStatus {
        title: "A Talk".to_string(),
        position_ms: 83_000,
        duration_ms: Some(296_000),
        volume: 80,
        count: 2,
        ..MediaStatus::default()
    };
    assert!(state.take_status(state.generation(), status));
    state
}

/// The cells a run of groups takes with one blank between each.
fn run_width(groups: &[Vec<Span>]) -> u16 {
    let gaps = u16::try_from(groups.len().saturating_sub(1)).unwrap();
    groups.iter().map(|group| group_width(group)).sum::<u16>() + gaps
}

fn texts(groups: &[Vec<Span>]) -> Vec<String> {
    groups
        .iter()
        .map(|group| group.iter().map(|span| span.text.as_str()).collect())
        .collect()
}

#[test]
fn the_full_status_reads_time_title_volume_and_place() {
    assert_eq!(
        texts(&playing().edge_groups(80)),
        ["▶ 01:23 / 04:56", "A Talk", "vol 80%", "1/2"]
    );
}

#[test]
fn a_tile_with_no_status_shows_its_file_name() {
    let state = MediaViewState::open(vec!["music/talk.flac".into()]).unwrap();
    assert_eq!(texts(&state.edge_groups(80)), ["talk.flac"]);
    let mut title = String::new();
    state.write_title(&mut title);
    assert_eq!(title, "talk.flac");
}

#[test]
fn paused_muted_and_unknown_length_each_read_in_their_own_words() {
    let mut state = MediaViewState::open(vec!["a.mp3".into()]).unwrap();
    let status = MediaStatus {
        position_ms: 3_725_000,
        paused: true,
        muted: true,
        volume: 55,
        count: 1,
        ..MediaStatus::default()
    };
    assert!(state.take_status(state.generation(), status));
    assert_eq!(
        texts(&state.edge_groups(80)),
        ["⏸ 1:02:05", "a.mp3", "vol 55% muted"]
    );
}

#[test]
fn narrow_edges_drop_place_then_volume_then_title_then_time() {
    let state = playing();
    let cases: [(u16, &[&str]); 7] = [
        (80, &["▶ 01:23 / 04:56", "A Talk", "vol 80%", "1/2"]),
        (30, &["▶ 01:23 / 04:56", "A Talk", "vol 80%"]),
        (22, &["▶ 01:23 / 04:56", "A Talk"]),
        (20, &["▶ 01:23 / 04:56", "A T…"]),
        (16, &["▶ 01:23 / 04:56"]),
        (5, &["▶"]),
        (0, &[]),
    ];
    for (budget, expected) in cases {
        let groups = state.edge_groups(budget);
        assert_eq!(texts(&groups), expected, "budget {budget}");
        assert!(run_width(&groups) <= budget, "budget {budget}: overflow");
    }
}

#[test]
fn a_wide_character_title_is_cut_by_cells_and_never_overflows() {
    let mut state = MediaViewState::open(vec!["a.flac".into()]).unwrap();
    let status = MediaStatus {
        title: "日本語のタイトル".to_string(),
        position_ms: 1_000,
        duration_ms: Some(2_000),
        count: 1,
        volume: 100,
        ..MediaStatus::default()
    };
    assert!(state.take_status(state.generation(), status));
    for budget in 0..=60 {
        let groups = state.edge_groups(budget);
        assert!(
            run_width(&groups) <= budget,
            "budget {budget}: {:?} overflows",
            texts(&groups)
        );
        assert!(
            texts(&groups).iter().all(|text| !text.contains('\n')),
            "budget {budget}: a group wraps"
        );
    }
    let cut = texts(&state.edge_groups(22));
    assert_eq!(cut, ["▶ 00:01 / 00:02", "日本…"]);
}

#[test]
fn a_stale_report_or_frame_is_dropped() {
    let mut state = MediaViewState::open(vec!["a.flac".into()]).unwrap();
    let stale = state.generation() + 1;
    assert!(!state.take_status(stale, MediaStatus::default()));
    assert!(state.status().is_none());
    let image = std::sync::Arc::new(crate::model::DecodedImage {
        id: 1,
        width: 1,
        height: 1,
        rgba: std::sync::Arc::new(vec![0; 4]),
    });
    assert!(!state.take_frame(stale, LiveFrame::new(9, 1, std::sync::Arc::clone(&image))));
    assert!(state.frame().is_none());
    assert!(state.take_frame(state.generation(), LiveFrame::new(9, 1, image)));
    assert_eq!(state.frame().map(|frame| frame.seq), Some(1));
}

#[test]
fn a_place_at_the_end_of_the_counter_range_draws_without_overflow() {
    let mut state = MediaViewState::open(vec!["a.flac".into()]).unwrap();
    let status = MediaStatus {
        index: usize::MAX,
        count: usize::MAX,
        ..MediaStatus::default()
    };
    assert!(state.take_status(state.generation(), status));
    let groups = state.edge_groups(u16::MAX);
    assert!(texts(&groups).iter().any(|text| text.contains('/')));
}
