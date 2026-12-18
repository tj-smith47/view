#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use super::{media, MediaAction, MEDIA_KEYS};
use crate::events::{UiEvent, WinHandle};
use crate::model::{Focus, Model, OverlayKind};
use crate::msg::{Effect, Key, LoanOutcome, MediaCall, MediaCommand, Msg, RpcCall, TerminalLoan};
use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
use crate::native::media_view::MediaStatus;
use crate::native::open::{MediaMode, OpenConfig};
use crate::update::update;

const MEDIA_WIN: WinHandle = WinHandle(7272);
const MEDIA_GRID: u64 = 12;

/// A session that plays media in `mode`, with the in-pane player present
/// or not.
fn model(mode: MediaMode, pane: bool) -> Model {
    let mut m = Model::new();
    m.open = OpenConfig {
        media: true,
        media_mode: mode,
        ..OpenConfig::default()
    };
    m.media_pane_available = pane;
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    m
}

/// A session whose media tile opens in a window of its own.
fn windowed() -> Model {
    let mut m = model(MediaMode::Pane, true);
    m.surfaces.set_layout(
        NativeSurface::Media,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 40),
    );
    m
}

fn open(m: &mut Model, paths: &[&str]) -> Vec<Effect> {
    update(
        m,
        Msg::OpenPaths {
            paths: paths.iter().map(PathBuf::from).collect(),
        },
    )
}

/// Types `notation` the way the terminal reader names it: a space is the
/// character, and `<` is `<lt>`.
fn press(m: &mut Model, notation: &str) -> Vec<Effect> {
    let typed = match notation {
        "<Space>" => " ",
        "<" => "<lt>",
        _ => notation,
    };
    update(
        m,
        Msg::Key(Key {
            notation: typed.to_string(),
        }),
    )
}

fn started(effects: &[Effect]) -> Option<(u64, Vec<PathBuf>)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Media(MediaCall::Start {
            generation, paths, ..
        }) => Some((*generation, paths.clone())),
        _ => None,
    })
}

fn lends(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::LendTerminal(TerminalLoan::Media { .. })))
}

fn stops(effects: &[Effect], generation: u64) -> bool {
    effects.iter().any(|effect| {
        matches!(effect, Effect::Media(MediaCall::Stop { generation: stopped }) if *stopped == generation)
    })
}

fn reaches_nvim(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Rpc(RpcCall::Input { .. })))
}

fn notices(m: &Model) -> Vec<String> {
    m.engine
        .messages
        .entries
        .iter()
        .filter(|entry| entry.is_native())
        .filter_map(|entry| entry.content().first().map(|(_, line)| line.clone()))
        .collect()
}

fn window_placed() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: MEDIA_GRID,
            width: 40,
            height: 24,
        },
        UiEvent::WinPos {
            grid: MEDIA_GRID,
            win: MEDIA_WIN,
            startrow: 0,
            startcol: 40,
            width: 40,
            height: 24,
        },
        UiEvent::GridCursorGoto {
            grid: MEDIA_GRID,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// A windowed media tile with its window placed and the cursor inside it.
fn focused_windowed_tile(paths: &[&str]) -> Model {
    let mut m = windowed();
    let effects = open(&mut m, paths);
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow {
                generation,
                surface: NativeSurface::Media,
                ..
            }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed tile asks for its window");
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Media,
            win: MEDIA_WIN,
        },
    );
    let _ = update(&mut m, window_placed());
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Media));
    m
}

#[test]
fn opening_audio_in_pane_mode_opens_the_media_tile() {
    for mode in [MediaMode::Pane, MediaMode::Auto] {
        let mut m = model(mode, true);
        let effects = open(&mut m, &["music/a.flac", "b.mp3"]);
        let (generation, paths) = started(&effects).expect("the tile started no run");
        assert_eq!(
            paths,
            [PathBuf::from("music/a.flac"), PathBuf::from("b.mp3")]
        );
        assert!(!lends(&effects), "{mode:?}: the terminal was lent too");
        let state = media(&m).expect("the tile is not open");
        assert_eq!(state.generation(), generation);
        assert!(m.draws_as_overlay(&OverlayKind::Media(state.clone())));
        assert!(matches!(m.focus(), Focus::Native(_)), "{mode:?}");
        assert!(notices(&m).is_empty(), "{mode:?}: {:?}", notices(&m));
    }
}

#[test]
fn handoff_mode_still_lends_the_terminal() {
    for (mode, pane) in [
        (MediaMode::Handoff, true),
        (MediaMode::Handoff, false),
        (MediaMode::Auto, false),
    ] {
        let mut m = model(mode, pane);
        let effects = open(&mut m, &["a.flac"]);
        assert!(lends(&effects), "{mode:?} {pane}: {effects:?}");
        assert!(started(&effects).is_none(), "{mode:?} {pane}");
        assert!(media(&m).is_none(), "{mode:?} {pane}");
        assert!(notices(&m).is_empty(), "{mode:?} {pane}: {:?}", notices(&m));
    }
}

#[test]
fn pane_mode_without_the_pane_lends_the_terminal_with_one_notice() {
    let mut m = model(MediaMode::Pane, false);
    let effects = open(&mut m, &["a.flac", "b.flac"]);
    assert!(lends(&effects), "{effects:?}");
    assert!(media(&m).is_none());
    assert_eq!(
        notices(&m),
        ["Playing media inside a pane needs libmpv, which is not installed. The media plays full screen. Set [media] mode to choose."]
    );
}

#[test]
fn auto_mode_with_a_player_of_its_own_lends_the_terminal() {
    let mut m = model(MediaMode::Auto, true);
    m.open.player = PathBuf::from("vlc");
    let effects = open(&mut m, &["a.flac"]);
    assert!(lends(&effects), "{effects:?}");
    assert!(media(&m).is_none());
}

/// Video plays in the tile as audio does, a mixed list in one run, where
/// the mode lets the tile play; `handoff` and a missing tile still lend the
/// terminal for it.
#[test]
fn video_opens_in_the_media_tile_when_frames_are_on() {
    for mode in [MediaMode::Pane, MediaMode::Auto] {
        let mut m = model(mode, true);
        let effects = open(&mut m, &["a.flac", "talk.mp4"]);
        let (generation, paths) = started(&effects).expect("the video started no run");
        assert_eq!(paths, [PathBuf::from("a.flac"), PathBuf::from("talk.mp4")]);
        assert!(!lends(&effects), "{mode:?}: {effects:?}");
        assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
    }
    let mut m = model(MediaMode::Handoff, true);
    assert!(lends(&open(&mut m, &["talk.mp4"])));
    assert!(media(&m).is_none());
    let mut m = model(MediaMode::Pane, false);
    let effects = open(&mut m, &["talk.mp4"]);
    assert!(lends(&effects), "{effects:?}");
    assert_eq!(notices(&m).len(), 1, "{:?}", notices(&m));
}

/// The cells a floating tile's picture stands in on a `width` by `height`
/// terminal: its box, less the border on every side and the status row.
fn float_cells(m: &Model, width: u16, height: u16) -> (u32, u32) {
    let size = m.surfaces.layout(NativeSurface::Media).size;
    let share = |total: u16| u32::from(crate::native::geometry::share(total, size));
    (share(width) - 2, share(height) - 3)
}

fn start_of(effects: &[Effect]) -> Option<((u32, u32), u32)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Media(MediaCall::Start { px, fps, .. }) => Some((*px, *fps)),
        _ => None,
    })
}

/// A run is told the frame rate its frames are held to and the pixels the
/// tile shows: 30 frames a second where the terminal reads pictures from
/// this machine's files, 12 over the inline medium and in half blocks. In
/// half blocks the picture is drawn at the two pixels a cell shows, and
/// where the terminal shows pictures at the terminal's own cell size, or
/// ten by twenty where it reports none, held to the pixels its medium
/// carries with the shape kept.
#[test]
fn a_run_is_told_its_frame_cap_and_the_pixels_its_tile_shows() {
    let mut m = model(MediaMode::Pane, true);
    let cells = float_cells(&m, 80, 24);
    assert_eq!(
        start_of(&open(&mut m, &["talk.mp4"])),
        Some(((cells.0, cells.1 * 2), 12))
    );
    let mut m = model(MediaMode::Pane, true);
    m.caps = m
        .caps
        .with_kitty_graphics(true)
        .with_picture_files(true)
        .with_cell_px(Some((9, 19)));
    let px = (cells.0 * 9, cells.1 * 19);
    assert_eq!(start_of(&open(&mut m, &["talk.mp4"])), Some((px, 30)));
    let mut m = model(MediaMode::Pane, true);
    m.caps = m.caps.with_kitty_graphics(true).with_picture_files(true);
    let px = (cells.0 * 10, cells.1 * 20);
    assert_eq!(
        start_of(&open(&mut m, &["talk.mp4"])),
        Some((px, 30)),
        "no cell size reported"
    );
    for (files, cap) in [(false, crate::model::MAX_LIVE_PIXELS), (true, 1280 * 720)] {
        let mut m = model(MediaMode::Pane, true);
        let _ = update(
            &mut m,
            Msg::Resized {
                width: 300,
                height: 90,
            },
        );
        m.caps = m
            .caps
            .with_kitty_graphics(true)
            .with_picture_files(files)
            .with_cell_px(Some((9, 19)));
        let ((w, h), fps) = start_of(&open(&mut m, &["talk.mp4"])).unwrap();
        assert_eq!(fps, if files { 30 } else { 12 });
        let cells = float_cells(&m, 300, 90);
        let (full_w, full_h) = (cells.0 * 9, cells.1 * 19);
        assert!(
            u64::from(full_w) * u64::from(full_h) > cap,
            "the tile is under the cap"
        );
        assert!(u64::from(w) * u64::from(h) <= cap, "{files}: {w}x{h}");
        assert!(
            u64::from(w) * u64::from(h) * 2 > cap,
            "{files}: {w}x{h} is coarser than the cap needs"
        );
        let (fw, fh) = crate::model::fit_pixels(full_w, full_h, cap);
        assert_eq!((w, h), (fw, fh), "{files}: the shape moved");
    }
}

/// A tile in a window of its own that is not on screen yet has its run
/// told it has no pixels, so the run draws nothing until the window is
/// placed.
#[test]
fn a_windowed_tile_off_screen_draws_nothing() {
    let mut m = windowed();
    m.caps = m.caps.with_kitty_graphics(true).with_cell_px(Some((9, 19)));
    let effects = open(&mut m, &["talk.mp4"]);
    assert_eq!(start_of(&effects).map(|(px, _)| px), Some((0, 0)));
}

/// A capability upgrade that arrives after the cell size was read keeps
/// the cell size: the upgrade carries what the probe saw, and the cell size
/// is read where the terminal's size is.
#[test]
fn a_caps_upgrade_keeps_the_cell_size() {
    let mut m = model(MediaMode::Pane, true);
    m.caps = m.caps.with_cell_px(Some((9, 19)));
    let upgraded = crate::model::TermCaps::from_probe(true, true, true).with_kitty_graphics(true);
    let _ = update(&mut m, Msg::CapsAnsweredLate(upgraded));
    assert!(m.caps.kitty_graphics);
    assert_eq!(m.caps.cell_px, Some((9, 19)));
}

/// A file with no picture takes the last one off the tile, and a frame
/// drawn for the file before it that arrives after says so is dropped.
#[test]
fn a_file_with_no_picture_clears_the_last_frame() {
    let mut m = model(MediaMode::Pane, true);
    let (generation, _) = started(&open(&mut m, &["talk.mp4", "a.flac"])).unwrap();
    let frame = || {
        let image = std::sync::Arc::new(crate::model::DecodedImage {
            id: 5,
            width: 1,
            height: 1,
            rgba: std::sync::Arc::new(vec![0; 4]),
        });
        Msg::MediaFrame {
            generation,
            frame: crate::model::LiveFrame::new(5, 1, image),
        }
    };
    let video = MediaStatus {
        video: true,
        ..MediaStatus::default()
    };
    let _ = update(
        &mut m,
        Msg::MediaStatus {
            generation,
            status: video,
        },
    );
    let _ = update(&mut m, frame());
    assert!(media(&m).unwrap().frame().is_some());
    let _ = update(
        &mut m,
        Msg::MediaStatus {
            generation,
            status: MediaStatus::default(),
        },
    );
    assert!(media(&m).unwrap().frame().is_none(), "the frame stayed");
    let _ = update(&mut m, frame());
    assert!(
        media(&m).unwrap().frame().is_none(),
        "a late frame came back"
    );
}

#[test]
fn every_documented_media_key_answers_a_real_keystroke() {
    for &(key, action, _) in MEDIA_KEYS {
        for windowed_tile in [false, true] {
            let mut m = if windowed_tile {
                focused_windowed_tile(&["a.flac", "b.flac"])
            } else {
                let mut m = model(MediaMode::Pane, true);
                let _ = open(&mut m, &["a.flac", "b.flac"]);
                m
            };
            let generation = media(&m).unwrap().generation();
            let effects = press(&mut m, key);
            assert!(!reaches_nvim(&effects), "{key} reached nvim: {effects:?}");
            let place = if windowed_tile {
                "windowed"
            } else {
                "floating"
            };
            match action {
                MediaAction::Command(cmd) => {
                    assert!(
                        effects.iter().any(|effect| matches!(
                            effect,
                            Effect::Media(MediaCall::Command { generation: g, cmd: sent })
                                if *g == generation && *sent == cmd
                        )),
                        "{place} {key}: {effects:?}"
                    );
                    assert!(media(&m).is_some(), "{place} {key} closed the tile");
                }
                MediaAction::Leave if windowed_tile => {
                    assert!(
                        effects
                            .iter()
                            .any(|e| matches!(e, Effect::Rpc(RpcCall::FocusPreviousWindow))),
                        "{place} {key}: {effects:?}"
                    );
                    assert!(media(&m).is_some(), "{place} {key} closed the tile");
                }
                MediaAction::Close | MediaAction::Leave => {
                    assert!(stops(&effects, generation), "{place} {key}: {effects:?}");
                    assert!(media(&m).is_none(), "{place} {key} left the tile open");
                }
            }
        }
    }
}

#[test]
fn the_media_keys_are_mpvs_own_with_n_and_p_stepping_the_list() {
    let read = |key: &str| {
        MEDIA_KEYS
            .iter()
            .find(|(named, ..)| *named == key)
            .map(|&(_, action, _)| action)
    };
    let command = MediaAction::Command;
    assert_eq!(read(" "), Some(command(MediaCommand::TogglePause)));
    assert_eq!(
        read("<Left>"),
        Some(command(MediaCommand::Seek { seconds: -5 }))
    );
    assert_eq!(
        read("<Right>"),
        Some(command(MediaCommand::Seek { seconds: 5 }))
    );
    assert_eq!(
        read("<Up>"),
        Some(command(MediaCommand::Seek { seconds: 60 }))
    );
    assert_eq!(
        read("<Down>"),
        Some(command(MediaCommand::Seek { seconds: -60 }))
    );
    assert_eq!(
        read("9"),
        Some(command(MediaCommand::Volume { percent: -2 }))
    );
    assert_eq!(
        read("0"),
        Some(command(MediaCommand::Volume { percent: 2 }))
    );
    assert_eq!(read("m"), Some(command(MediaCommand::ToggleMute)));
    for (key, delta) in [("n", 1), (">", 1), ("p", -1), ("<", -1)] {
        assert_eq!(
            read(key),
            Some(command(MediaCommand::Step { delta })),
            "{key}"
        );
    }
    assert_eq!(read("q"), Some(MediaAction::Close));
    assert_eq!(read("<Esc>"), Some(MediaAction::Leave));
}

#[test]
fn a_stale_status_is_dropped() {
    let mut m = model(MediaMode::Pane, true);
    let (first, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    let (second, _) = started(&open(&mut m, &["b.flac"])).unwrap();
    let titled = |title: &str| MediaStatus {
        title: title.to_string(),
        ..MediaStatus::default()
    };
    let _ = update(
        &mut m,
        Msg::MediaStatus {
            generation: first,
            status: titled("old"),
        },
    );
    assert!(media(&m).unwrap().status().is_none(), "a stale report drew");
    let _ = update(
        &mut m,
        Msg::MediaStatus {
            generation: second,
            status: titled("new"),
        },
    );
    assert_eq!(
        media(&m).unwrap().status().map(|s| s.title.as_str()),
        Some("new")
    );
    // a closed tile's report reaches nothing
    let _ = press(&mut m, "q");
    let _ = update(
        &mut m,
        Msg::MediaStatus {
            generation: second,
            status: MediaStatus::default(),
        },
    );
    assert!(media(&m).is_none());
}

#[test]
fn opening_media_again_stops_the_run_it_replaces() {
    let mut m = model(MediaMode::Pane, true);
    let (first, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    let effects = open(&mut m, &["b.flac"]);
    assert!(stops(&effects, first), "{effects:?}");
    let (second, _) = started(&effects).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        m.overlays()
            .iter()
            .filter(|o| matches!(o.kind, OverlayKind::Media(_)))
            .count(),
        1,
        "a second open stacked a second tile"
    );
}

#[test]
fn media_ended_closes_the_tile_and_notices_a_failure() {
    let mut m = model(MediaMode::Pane, true);
    let (generation, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    // a stale end closes nothing
    let _ = update(
        &mut m,
        Msg::MediaEnded {
            generation: generation + 1,
            outcome: LoanOutcome::PlayerFailed("gone".to_string()),
        },
    );
    assert!(media(&m).is_some(), "a stale end closed the tile");
    let effects = update(
        &mut m,
        Msg::MediaEnded {
            generation,
            outcome: LoanOutcome::PlayerFailed("no libmpv".to_string()),
        },
    );
    assert!(media(&m).is_none(), "the tile outlived its run");
    assert!(
        !stops(&effects, generation),
        "a run already over was stopped"
    );
    assert_eq!(notices(&m), ["The media player did not start: no libmpv."]);

    // a run that played to its end closes the tile and says nothing
    let mut m = model(MediaMode::Pane, true);
    let (generation, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    let _ = update(
        &mut m,
        Msg::MediaEnded {
            generation,
            outcome: LoanOutcome::PlayerExited { code: Some(0) },
        },
    );
    assert!(media(&m).is_none());
    assert!(notices(&m).is_empty(), "{:?}", notices(&m));
}

#[test]
fn a_windowed_tile_passes_window_chords_to_nvim() {
    let mut m = focused_windowed_tile(&["a.flac"]);
    let mut effects = press(&mut m, "<C-w>");
    effects.extend(press(&mut m, "h"));
    let inputs: Vec<&str> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, ["<C-w>h"]);
    assert!(media(&m).is_some());
    // nothing stands left of the tile, so nvim answers that the cursor
    // stayed
    let _ = crate::update::hand_off::answer_newest_leave(&mut m, Some(MEDIA_WIN));
    let width = m.surfaces.layout(NativeSurface::Media).size;
    let _ = press(&mut m, "<C-w>");
    let effects = press(&mut m, ">");
    assert_ne!(
        m.surfaces.layout(NativeSurface::Media).size,
        width,
        "the resize chord moved nothing: {effects:?}"
    );
}

#[test]
fn closing_the_tile_window_stops_playback() {
    let mut m = focused_windowed_tile(&["a.flac"]);
    let generation = media(&m).unwrap().generation();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: MEDIA_GRID },
            UiEvent::GridDestroy { grid: MEDIA_GRID },
            UiEvent::Flush,
        ]),
    );
    assert!(media(&m).is_none(), "the tile outlived its window");
    assert!(stops(&effects, generation), "{effects:?}");
    assert_eq!(m.engine.grids().native_window(NativeSurface::Media), None);
}

/// Leader sequences pass through the tile, and a `<Space>` that begins
/// one comes back to the tile as pause once no sequence follows it.
#[test]
fn a_leader_sequence_passes_through_and_a_lone_space_still_pauses() {
    let leader = || Msg::MappingsClaimed {
        claimed: vec![
            crate::native::mappings::MappingClaim::new("window", "<Space>wz", false)
                .with_keys(Some("<Space>wz".to_string())),
        ],
        colon_mapped: false,
        generation: 0,
    };
    let mut m = focused_windowed_tile(&["a.flac"]);
    let generation = media(&m).unwrap().generation();
    let _ = update(&mut m, leader());
    let mut effects = press(&mut m, "<Space>");
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Media(_))),
        "a <Space> that begins a sequence paused at once: {effects:?}"
    );
    effects.extend(press(&mut m, "w"));
    effects.extend(press(&mut m, "z"));
    let inputs: Vec<&str> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, [" ", "w", "z"], "{effects:?}");
    assert!(!effects.iter().any(|e| matches!(e, Effect::Media(_))));

    let mut m = focused_windowed_tile(&["a.flac"]);
    let generation_two = media(&m).unwrap().generation();
    let _ = update(&mut m, leader());
    let mut effects = press(&mut m, "<Space>");
    effects.extend(press(&mut m, "x"));
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Media(MediaCall::Command { generation: g, cmd: MediaCommand::TogglePause })
                if *g == generation_two
        )),
        "a <Space> no sequence followed did not pause: {effects:?}"
    );
    assert!(!reaches_nvim(&effects), "{effects:?}");
    let _ = generation;
}

/// An engine restart closes the tile's window and leaves the music
/// playing: the tile's state waits out the restart, and the replacement's
/// `VimEnter` opens its window again.
#[test]
fn an_engine_restart_keeps_the_music_playing_and_reopens_the_tile() {
    let mut m = focused_windowed_tile(&["a.flac"]);
    let generation = media(&m).unwrap().generation();
    let closed = crate::update::forget_native_windows(&mut m);
    assert!(!stops(&closed, generation), "the restart stopped the music");
    assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
    m.engine.forget_overlays();
    m.forget_engine_windows();
    let reopened = update(
        &mut m,
        Msg::EngineRequest(crate::msg::EngineRequest::VimEnter {
            token: crate::msg::ReplyToken { msgid: 99 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    );
    assert!(
        reopened.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow {
                surface: NativeSurface::Media,
                enter: false,
                ..
            })
        )),
        "the tile's window was not asked for again: {reopened:?}"
    );
    assert!(
        started(&reopened).is_none(),
        "the reopen started a second run"
    );
    assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
}

/// A DVR branch closes every surface view had open, the media tile in
/// either placement among them, and stops what it was playing.
#[test]
fn a_dvr_branch_closes_the_tile_and_stops_the_music() {
    for windowed_tile in [false, true] {
        let mut m = if windowed_tile {
            focused_windowed_tile(&["a.flac"])
        } else {
            let mut m = model(MediaMode::Pane, true);
            let _ = open(&mut m, &["a.flac"]);
            m
        };
        let generation = media(&m).unwrap().generation();
        let effects = crate::update::prepare_branch(&mut m);
        assert!(media(&m).is_none(), "windowed {windowed_tile}");
        assert!(
            stops(&effects, generation),
            "windowed {windowed_tile}: {effects:?}"
        );
    }
}

/// The placement ring moves an open tile between a float and a window of
/// its own, and the run plays on across each move.
#[test]
fn the_ring_moves_an_open_tile_and_the_music_plays_on() {
    let mut m = model(MediaMode::Pane, true);
    let (generation, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    let mut moved_to_window = false;
    for _ in 0..4 {
        let effects = crate::update::surfaces::cycle_placements(&mut m);
        assert!(!stops(&effects, generation), "{effects:?}");
        assert!(started(&effects).is_none(), "{effects:?}");
        moved_to_window |= effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::Rpc(RpcCall::OpenNativeWindow {
                    surface: NativeSurface::Media,
                    ..
                })
            )
        });
        assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
    }
    assert!(moved_to_window, "no ring stop gave the tile a window");
}

/// A remote session's files are on the far machine, so audio opened there
/// plays in no tile and lends no terminal, the same as the hand-off: the
/// command line opens nothing, and the tree and the picker open the file as
/// text in the far nvim.
#[test]
fn a_remote_session_plays_no_audio_in_the_tile() {
    for mode in [MediaMode::Pane, MediaMode::Auto] {
        let mut m = model(mode, true).with_remote(Some("box".to_owned()));
        let effects = open(&mut m, &["a.flac"]);
        assert!(effects.is_empty(), "{mode:?}: {effects:?}");
        let effects = crate::update::open::dispatch(
            &mut m,
            vec![crate::native::open::OpenTarget {
                path: PathBuf::from("a.flac"),
                line: None,
            }],
            crate::msg::OpenIn::Current,
        );
        assert!(started(&effects).is_none(), "{mode:?}: {effects:?}");
        assert!(!lends(&effects), "{mode:?}: {effects:?}");
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Rpc(RpcCall::OpenPicked { .. }))),
            "{mode:?}: the file did not open as text: {effects:?}"
        );
        assert!(media(&m).is_none(), "{mode:?}");
    }
}

fn resizes(effects: &[Effect]) -> Vec<(u64, (u32, u32))> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Media(MediaCall::Resize { generation, px, .. }) => Some((*generation, *px)),
            _ => None,
        })
        .collect()
}

fn stop_count(effects: &[Effect], generation: u64) -> usize {
    effects
        .iter()
        .filter(|effect| {
            matches!(effect, Effect::Media(MediaCall::Stop { generation: stopped }) if *stopped == generation)
        })
        .count()
}

/// A floating tree over `names`, its scan answered, the first row selected.
fn tree_over(m: &mut Model, names: &[&str]) {
    let effects = update(
        m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::TreeScan { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("opening the tree must issue its scan");
    let _ = update(
        m,
        Msg::TreeScanResult {
            generation,
            entries: names
                .iter()
                .map(|name| crate::native::tree::TreeEntry::new((*name).into(), false, 0))
                .collect(),
        },
    );
}

/// A files picker over `labels`, its first result batch applied.
fn picker_over(m: &mut Model, labels: &[&str]) {
    let _ = update(
        m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("the picker is open").generation();
    let _ = update(
        m,
        Msg::PickerResults {
            generation,
            items: labels
                .iter()
                .map(|label| crate::native::picker::PickerItem::new(*label))
                .collect(),
        },
    );
}

/// A recorded tree or picker `<CR>` on audio replayed into a branch plays
/// nothing: the person heard it when they pressed it.
#[test]
fn a_replayed_open_of_audio_plays_nothing() {
    for pane in [true, false] {
        for picker in [false, true] {
            let mut m = model(MediaMode::Pane, pane);
            if picker {
                picker_over(&mut m, &["a.flac"]);
            } else {
                tree_over(&mut m, &["a.flac"]);
            }
            let effects = crate::update::dvr::fold_replayed(&mut m, true, |m| press(m, "<CR>"));
            assert!(
                started(&effects).is_none() && !lends(&effects),
                "pane {pane} picker {picker}: {effects:?}"
            );
            assert!(media(&m).is_none(), "pane {pane} picker {picker}");
            assert!(notices(&m).is_empty(), "pane {pane} picker {picker}");
        }
    }
    // the same keys pressed live play the file
    let mut m = model(MediaMode::Pane, true);
    tree_over(&mut m, &["a.flac"]);
    assert!(started(&press(&mut m, "<CR>")).is_some());
}

#[test]
fn the_pane_unavailable_notice_stands_once_however_often_audio_plays() {
    let mut m = model(MediaMode::Pane, false);
    let _ = open(&mut m, &["a.flac"]);
    let effects = open(&mut m, &["b.flac"]);
    assert!(lends(&effects), "{effects:?}");
    assert_eq!(
        notices(&m),
        ["Playing media inside a pane needs libmpv, which is not installed. The media plays full screen. Set [media] mode to choose."]
    );
}

fn claim(m: &mut Model, feature: &str, keys: &str) {
    let _ = update(
        m,
        Msg::MappingsClaimed {
            claimed: vec![
                crate::native::mappings::MappingClaim::new(feature, keys, false)
                    .with_keys(Some(keys.to_string())),
            ],
            colon_mapped: false,
            generation: 0,
        },
    );
}

fn ring() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "ui".to_string(),
        verb: "cycle_surfaces".to_string(),
    }
}

fn floating_tile() -> (Model, u64) {
    let mut m = model(MediaMode::Pane, true);
    let (generation, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    assert!(matches!(m.focus(), Focus::Native(_)));
    (m, generation)
}

/// The ring's own key sequence typed in a floating tile moves it into a
/// window with the music playing on: nothing leaves the tile first.
#[test]
fn the_ring_invoked_from_a_floating_tile_keeps_the_music() {
    let (mut m, generation) = floating_tile();
    m.engine.mode.current = "normal".to_string();
    claim(&mut m, "ui", "<Space>uc");
    let mut effects = Vec::new();
    for key in ["<Space>", "u", "c"] {
        effects.extend(press(&mut m, key));
    }
    assert_eq!(stop_count(&effects, generation), 0, "{effects:?}");
    let inputs: Vec<&str> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, [" ", "u", "c"], "{effects:?}");
    assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
    let mut windowed_tile = false;
    for _ in 0..4 {
        let effects = update(&mut m, ring());
        assert_eq!(stop_count(&effects, generation), 0, "{effects:?}");
        assert!(started(&effects).is_none(), "{effects:?}");
        assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
        if effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::Rpc(RpcCall::OpenNativeWindow {
                    surface: NativeSurface::Media,
                    ..
                })
            )
        }) {
            windowed_tile = true;
            break;
        }
    }
    assert!(windowed_tile, "no ring stop gave the tile a window");
}

/// A Meta chord nvim maps to one of view's verbs, a typed `:` and a click
/// outside the tile, each from a floating tile, leave the music playing.
#[test]
fn keys_and_clicks_that_act_past_a_floating_tile_keep_the_music() {
    let (mut m, generation) = floating_tile();
    m.engine.mode.current = "normal".to_string();
    claim(&mut m, "ui", "<M-h>");
    let effects = press(&mut m, "<M-h>");
    assert_eq!(stop_count(&effects, generation), 0, "{effects:?}");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { notation }) if notation == "<M-h>")),
        "{effects:?}"
    );
    assert_eq!(media(&m).map(|s| s.generation()), Some(generation));

    let effects = press(&mut m, ":");
    assert_eq!(stop_count(&effects, generation), 0, "{effects:?}");
    assert!(media(&m).is_some());

    let (mut m, generation) = floating_tile();
    let click = |action: &str| {
        Msg::Mouse(crate::msg::MouseInput {
            button: "left".to_owned(),
            action: action.to_owned(),
            modifier: String::new(),
            row: 1,
            col: 1,
        })
    };
    let mut effects = update(&mut m, click("press"));
    effects.extend(update(&mut m, click("release")));
    assert_eq!(stop_count(&effects, generation), 0, "{effects:?}");
    assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
    assert!(
        matches!(m.focus(), Focus::Native(_)),
        "the tile keeps the keys"
    );
}

/// A held `<Space>` pauses once nvim's `'timeoutlen'` passes with nothing
/// after it, and waits for the next key where `'timeout'` is off.
#[test]
fn a_held_space_pauses_when_timeoutlen_passes() {
    for windowed_tile in [false, true] {
        let mut m = if windowed_tile {
            focused_windowed_tile(&["a.flac"])
        } else {
            floating_tile().0
        };
        let generation = media(&m).unwrap().generation();
        claim(&mut m, "window", "<Space>wz");
        let effects = press(&mut m, "<Space>");
        assert!(!effects.iter().any(|e| matches!(e, Effect::Media(_))));
        let (after, expiry) = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ScheduleSequenceExpiry { after, generation } => Some((*after, *generation)),
                _ => None,
            })
            .expect("the held space arms no bound");
        assert_eq!(after, crate::msg::DEFAULT_TIMEOUTLEN);
        let effects = update(&mut m, Msg::SequenceExpired { generation: expiry });
        assert!(
            effects.iter().any(|e| matches!(
                e,
                Effect::Media(MediaCall::Command { generation: g, cmd: MediaCommand::TogglePause })
                    if *g == generation
            )),
            "windowed {windowed_tile}: {effects:?}"
        );
        assert!(!reaches_nvim(&effects), "{effects:?}");

        m.submit_hold.learn_user_keys(&[], None);
        let effects = press(&mut m, "<Space>");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::ScheduleSequenceExpiry { .. } | Effect::Media(_))),
            "windowed {windowed_tile}: {effects:?}"
        );
        let effects = press(&mut m, "x");
        assert!(
            effects.iter().any(|e| matches!(
                e,
                Effect::Media(MediaCall::Command {
                    cmd: MediaCommand::TogglePause,
                    ..
                })
            )),
            "windowed {windowed_tile}: {effects:?}"
        );
    }
}

/// A floating tile holds a `<Space>` that begins one of view's own
/// sequences, and the whole sequence goes to nvim with the tile open.
#[test]
fn a_floating_tile_holds_the_space_of_a_leader_invocation() {
    let (mut m, generation) = floating_tile();
    m.engine.mode.current = "normal".to_string();
    claim(&mut m, "window", "<Space>wz");
    let mut effects = press(&mut m, "<Space>");
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Media(_))),
        "{effects:?}"
    );
    effects.extend(press(&mut m, "w"));
    effects.extend(press(&mut m, "z"));
    let inputs: Vec<&str> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, [" ", "w", "z"], "{effects:?}");
    assert_eq!(stop_count(&effects, generation), 0, "{effects:?}");
    assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
}

/// Every kind of reattach leaves a floating tile playing and holding the
/// keyboard, and says nothing.
#[test]
fn every_reattach_keeps_a_floating_tile_playing() {
    use crate::msg::Reattached;
    for leave in [Reattached::Restart, Reattached::Connect, Reattached::Detach] {
        let (mut m, generation) = floating_tile();
        let effects = crate::update::prepare_reattach_after(&mut m, leave);
        assert_eq!(
            stop_count(&effects, generation),
            0,
            "{leave:?}: {effects:?}"
        );
        assert_eq!(media(&m).map(|s| s.generation()), Some(generation));
        assert!(matches!(m.focus(), Focus::Native(_)), "{leave:?}");
        assert!(notices(&m).is_empty(), "{leave:?}: {:?}", notices(&m));
    }
}

/// Closing the tabpage that holds the tile's window stops playback once,
/// whether nvim reports the close or only destroys the grid.
#[test]
fn closing_the_tab_holding_the_tile_stops_playback_once() {
    let hidden = UiEvent::WinHide { grid: MEDIA_GRID };
    for events in [
        vec![
            hidden.clone(),
            UiEvent::WinClose { grid: MEDIA_GRID },
            UiEvent::GridDestroy { grid: MEDIA_GRID },
            UiEvent::Flush,
        ],
        vec![
            hidden.clone(),
            UiEvent::GridDestroy { grid: MEDIA_GRID },
            UiEvent::Flush,
        ],
    ] {
        let mut m = focused_windowed_tile(&["a.flac"]);
        let generation = media(&m).unwrap().generation();
        let effects = update(&mut m, Msg::Redraw(events.clone()));
        assert_eq!(
            stop_count(&effects, generation),
            1,
            "{events:?}: {effects:?}"
        );
        assert!(media(&m).is_none(), "{events:?}");
    }
}

fn placed(width: u64, height: u64) -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: MEDIA_GRID,
            width,
            height,
        },
        UiEvent::WinPos {
            grid: MEDIA_GRID,
            win: MEDIA_WIN,
            startrow: 0,
            startcol: 80 - width,
            width,
            height,
        },
        UiEvent::Flush,
    ])
}

/// The run is told the tile's size in pixels each time the tile's window
/// changes size, and only then.
#[test]
fn a_resized_tile_window_resizes_the_run() {
    let mut m = windowed();
    let effects = open(&mut m, &["a.flac"]);
    let (generation, _) = started(&effects).unwrap();
    let opened = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow { generation, .. }) => Some(*generation),
            _ => None,
        })
        .unwrap();
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: opened,
            surface: NativeSurface::Media,
            win: MEDIA_WIN,
        },
    );
    let effects = update(&mut m, placed(40, 24));
    assert_eq!(resizes(&effects), [(generation, (40, 48))]);
    let effects = update(&mut m, placed(40, 24));
    assert!(resizes(&effects).is_empty(), "{effects:?}");
    let effects = update(&mut m, placed(30, 24));
    assert_eq!(resizes(&effects), [(generation, (30, 48))]);
}

/// A terminal resize resizes a floating tile's run, once per new size.
#[test]
fn a_terminal_resize_resizes_a_floating_tiles_run() {
    let (mut m, generation) = floating_tile();
    let resized = Msg::Resized {
        width: 120,
        height: 40,
    };
    let effects = update(&mut m, resized.clone());
    let cells = float_cells(&m, 120, 40);
    assert_eq!(resizes(&effects), [(generation, (cells.0, cells.1 * 2))]);
    assert!(resizes(&update(&mut m, resized)).is_empty());
}

/// The ring moving the tile into a window and back out resizes the run
/// to each placement's own size.
#[test]
fn the_ring_resizes_the_run_to_each_placement() {
    let (mut m, generation) = floating_tile();
    let cells = float_cells(&m, 80, 24);
    let float_px = (cells.0, cells.1 * 2);
    let mut seen = Vec::new();
    for _ in 0..8 {
        if seen.contains(&(generation, (40, 48))) && !m.surfaces.windowed(NativeSurface::Media) {
            break;
        }
        let effects = update(&mut m, ring());
        seen.extend(resizes(&effects));
        if let Some(opened) = effects.iter().find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow {
                generation,
                surface: NativeSurface::Media,
                ..
            }) => Some(*generation),
            _ => None,
        }) {
            let _ = update(
                &mut m,
                Msg::NativeWindowOpened {
                    generation: opened,
                    surface: NativeSurface::Media,
                    win: MEDIA_WIN,
                },
            );
            seen.extend(resizes(&update(&mut m, placed(40, 24))));
        }
    }
    assert!(
        seen.contains(&(generation, (40, 48))),
        "the window's size never reached the run: {seen:?}"
    );
    assert_eq!(
        seen.last(),
        Some(&(generation, float_px)),
        "the float's size never came back: {seen:?}"
    );
}

/// A libmpv that is on the host and cannot be loaded hands the run's own
/// paths to the full-screen player and clears the tile for the session: in
/// `auto` with nothing said beyond the handoff, in `pane` with the notice
/// that the tile is unavailable, carrying the loader's reason, once. The
/// next open goes straight to the full-screen player.
#[test]
fn a_libmpv_that_does_not_load_hands_the_run_to_the_full_screen_player() {
    for mode in [MediaMode::Auto, MediaMode::Pane] {
        let mut m = model(mode, true);
        let (generation, paths) = started(&open(&mut m, &["a.flac", "b.flac"])).unwrap();
        let effects = update(
            &mut m,
            Msg::MediaEnded {
                generation,
                outcome: LoanOutcome::PaneUnavailable("wrong ELF class".to_string()),
            },
        );
        assert!(media(&m).is_none(), "{mode:?}: the tile stayed open");
        assert!(!m.media_pane_available, "{mode:?}");
        let lent: Vec<Vec<PathBuf>> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::LendTerminal(TerminalLoan::Media { paths, .. }) => Some(paths.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(lent, [paths], "{mode:?}");
        let said = match mode {
            MediaMode::Pane => vec![
                "Playing media inside a pane needs libmpv, which did not load (wrong ELF class). \
                 The media plays full screen. Set [media] mode to choose."
                    .to_string(),
            ],
            _ => Vec::new(),
        };
        assert_eq!(notices(&m), said, "{mode:?}");

        let next = open(&mut m, &["c.flac"]);
        assert!(started(&next).is_none(), "{mode:?}: the tile opened again");
        assert!(lends(&next), "{mode:?}");
        assert_eq!(notices(&m), said, "{mode:?}: the notice changed");
    }
}

/// A resize that leaves the terminal's cell count unchanged, folded after
/// the cell's size in pixels changed, as a font size change does, resizes
/// the media run and the browser to the new pixels.
#[test]
fn a_cell_size_change_at_the_same_cell_count_resizes_both_tiles() {
    use crate::msg::BrowserCall;
    let mut m = model(MediaMode::Pane, true);
    m.caps = m
        .caps
        .with_kitty_graphics(true)
        .with_cell_px(Some((10, 20)));
    let (generation, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "browser".to_owned(),
            verb: "open docs.rs".to_owned(),
        },
    );
    let page = m
        .overlays()
        .iter()
        .find_map(|o| match &o.kind {
            OverlayKind::Browser(state) => Some(state.generation()),
            _ => None,
        })
        .expect("the browser tile is open");
    let cells = float_cells(&m, 80, 24);
    m.caps = m.caps.with_cell_px(Some((12, 20)));
    let effects = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    assert_eq!(
        resizes(&effects),
        [(generation, super::cells_px(&m, Some(cells)))],
        "{effects:?}"
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Browser(BrowserCall::Resize { generation, .. }) if *generation == page
        )),
        "{effects:?}"
    );
}

/// The picture viewer, the media tile and the browser each open under a
/// prompt standing on top, which keeps the keyboard, at their own
/// surface's floating share.
#[test]
fn every_tile_opens_under_a_topmost_prompt_at_its_own_share() {
    use crate::native::geometry::OverlayBox;
    let prompt = || {
        OverlayKind::Prompt(crate::native::prompt::PromptState::ai_trust_prompt(
            PathBuf::from("/p"),
            "open".to_owned(),
            "Trust?".to_owned(),
        ))
    };
    type Opens = fn(&mut Model);
    let opens: [(&str, NativeSurface, Opens); 3] = [
        ("image", NativeSurface::Image, |m| {
            let _ = open(m, &["a.png"]);
        }),
        ("media", NativeSurface::Media, |m| {
            let _ = open(m, &["a.flac"]);
        }),
        ("browser", NativeSurface::Browser, |m| {
            let _ = update(
                m,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "browser".to_owned(),
                    verb: "open docs.rs".to_owned(),
                },
            );
        }),
    ];
    let is = |kind: &OverlayKind, surface: NativeSurface| match kind {
        OverlayKind::Image(_) => surface == NativeSurface::Image,
        OverlayKind::Media(_) => surface == NativeSurface::Media,
        OverlayKind::Browser(_) => surface == NativeSurface::Browser,
        _ => false,
    };
    for (name, surface, opened) in opens {
        let mut m = model(MediaMode::Pane, true);
        m.open.image = true;
        m.surfaces.set_layout(
            surface,
            SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::Center, 70),
        );
        let _ = m.push_overlay(OverlayBox::new(20, 20), prompt());
        opened(&mut m);
        let kinds: Vec<&OverlayKind> = m.overlays().iter().map(|o| &o.kind).collect();
        assert_eq!(kinds.len(), 2, "{name}: {kinds:?}");
        assert!(is(kinds[0], surface), "{name}: {kinds:?}");
        assert!(matches!(kinds[1], OverlayKind::Prompt(_)), "{name}");
        assert_eq!(
            m.overlays()[0].geometry,
            OverlayBox::new(70, 70),
            "{name}: the tile's share"
        );
    }
}

/// A run whose player found no sound device says so once, however many
/// statuses repeat it, and a run with sound says nothing. The next run says
/// it again.
#[test]
fn a_run_with_no_sound_device_says_so_once() {
    let mut m = model(MediaMode::Pane, true);
    let status = |silent: bool| MediaStatus {
        position_ms: 1_000,
        silent,
        ..MediaStatus::default()
    };
    let (generation, _) = started(&open(&mut m, &["a.flac"])).unwrap();
    let _ = update(
        &mut m,
        Msg::MediaStatus {
            generation,
            status: status(false),
        },
    );
    assert!(notices(&m).is_empty(), "{:?}", notices(&m));
    for _ in 0..3 {
        let _ = update(
            &mut m,
            Msg::MediaStatus {
                generation,
                status: status(true),
            },
        );
    }
    assert_eq!(notices(&m), [super::NO_SOUND_NOTICE]);
    let (next, _) = started(&open(&mut m, &["b.flac"])).unwrap();
    assert_ne!(next, generation);
    let _ = update(
        &mut m,
        Msg::MediaStatus {
            generation: next,
            status: status(true),
        },
    );
    assert_eq!(
        notices(&m),
        [super::NO_SOUND_NOTICE, super::NO_SOUND_NOTICE]
    );
}

fn inputs(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect()
}

/// The tile's own `<Esc>` leaves at once where the user maps a sequence
/// that begins with it (a common `<Esc><Esc>` that dismisses
/// notifications), in either placement, and the key typed next goes where
/// the keyboard went: to nvim once nvim has answered the leave from a
/// window of its own.
#[test]
fn esc_leaves_at_once_where_a_mapping_begins_with_it() {
    let mut m = focused_windowed_tile(&["a.flac"]);
    m.submit_hold.learn_user_keys(
        &["<Esc><Esc>".to_string()],
        Some(crate::msg::DEFAULT_TIMEOUTLEN),
    );
    let effects = press(&mut m, "<Esc>");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::FocusPreviousWindow))),
        "the <Esc> waited for a second key: {effects:?}"
    );
    assert!(media(&m).is_some(), "<Esc> closed a windowed tile");
    let effects = press(&mut m, "O");
    assert!(effects.is_empty(), "ahead of the leave: {effects:?}");
    let effects =
        crate::update::hand_off::answer_newest_leave(&mut m, Some(crate::events::WinHandle(1)));
    assert_eq!(inputs(&effects), ["O"], "{effects:?}");
    assert!(!effects.iter().any(|e| matches!(e, Effect::Media(_))));

    let (mut m, generation) = floating_tile();
    m.submit_hold.learn_user_keys(
        &["<Esc><Esc>".to_string()],
        Some(crate::msg::DEFAULT_TIMEOUTLEN),
    );
    let effects = press(&mut m, "<Esc>");
    assert!(stops(&effects, generation), "{effects:?}");
    assert!(media(&m).is_none());
}

/// The frame caps the run is told on the resizes in `effects`.
fn retuned(effects: &[Effect]) -> Vec<u32> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Media(MediaCall::Resize { fps, .. }) => Some(*fps),
            _ => None,
        })
        .collect()
}

/// A tile small enough that neither medium's pixel bound holds its frame,
/// open on a video on a terminal that draws pictures inline.
fn small_inline_tile() -> Model {
    let mut m = model(MediaMode::Pane, true);
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 30,
            height: 12,
        },
    );
    m.caps = m.caps.with_kitty_graphics(true).with_cell_px(Some((9, 19)));
    let effects = open(&mut m, &["talk.mp4"]);
    let (px, fps) = start_of(&effects).unwrap();
    assert_eq!(fps, 12);
    assert!(u64::from(px.0) * u64::from(px.1) < crate::model::MAX_LIVE_PIXELS);
    m
}

/// A terminal that says late that it reads this machine's files moves the
/// run to the frame rate files carry, though the tile's pixels stay.
#[test]
fn a_late_capability_answer_moves_the_runs_frame_rate() {
    let mut m = small_inline_tile();
    let upgraded = m.caps.with_picture_files(true);
    let effects = update(&mut m, Msg::CapsAnsweredLate(upgraded));
    assert_eq!(retuned(&effects), [30], "{effects:?}");
}

/// A terminal slow to take live pictures holds the run to the rate it
/// takes them at, told on the message that says so, and the run goes back
/// to its cap once the terminal is fast again.
#[test]
fn a_slow_terminal_holds_the_run_to_the_rate_it_takes_frames_at() {
    let mut m = small_inline_tile();
    let effects = update(&mut m, Msg::LiveRate(Some(3)));
    assert_eq!(retuned(&effects), [3], "{effects:?}");
    let effects = update(&mut m, Msg::LiveRate(Some(24)));
    assert_eq!(retuned(&effects), [12], "{effects:?}");
    let effects = update(&mut m, Msg::LiveRate(None));
    assert!(retuned(&effects).is_empty(), "{effects:?}");
}
