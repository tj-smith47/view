#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{viewer, IMAGE_VIEW_KEYS};
use crate::events::{UiEvent, WinHandle};
use crate::model::{DecodedImage, Focus, Model, OverlayKind};
use crate::msg::{Effect, ImageUse, Key, Msg, RpcCall};
use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
use crate::native::open::OpenConfig;
use crate::update::update;

const IMAGE_WIN: WinHandle = WinHandle(7171);
const IMAGE_GRID: u64 = 11;

fn model() -> Model {
    let mut m = Model::new();
    m.open = OpenConfig {
        image: true,
        ..OpenConfig::default()
    };
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    m
}

fn windowed() -> Model {
    let mut m = model();
    m.surfaces.set_layout(
        NativeSurface::Image,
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

fn press(m: &mut Model, notation: &str) -> Vec<Effect> {
    update(
        m,
        Msg::Key(Key {
            notation: notation.to_string(),
        }),
    )
}

/// The one viewer decode `effects` asks for, as its generation and path.
fn decode_asked(effects: &[Effect]) -> (u64, PathBuf) {
    let asked: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::DecodeImage {
                generation,
                path,
                purpose: ImageUse::Viewer,
            } => Some((*generation, path.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(asked.len(), 1, "{effects:?}");
    asked.into_iter().next().unwrap()
}

fn picture(id: u32) -> Arc<DecodedImage> {
    Arc::new(DecodedImage {
        id,
        width: 2,
        height: 2,
        rgba: Arc::new(vec![255; 16]),
    })
}

fn decoded(m: &mut Model, generation: u64, image: Result<Arc<DecodedImage>, String>) {
    let _ = update(
        m,
        Msg::ImageDecoded {
            generation,
            purpose: ImageUse::Viewer,
            image,
        },
    );
}

#[test]
fn opening_an_image_shows_the_viewer_and_requests_a_decode() {
    let mut m = model();
    let effects = open(&mut m, &["shots/a.png"]);
    let (generation, path) = decode_asked(&effects);
    assert_eq!(path, Path::new("shots/a.png"));
    let state = viewer(&m).expect("the viewer is open");
    assert_eq!(state.generation(), generation);
    assert_eq!(state.view().title, "a.png");
    assert!(m.draws_as_overlay(&OverlayKind::Image(state.clone())));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::OpenNativeWindow { .. }))),
        "a float asked for a window: {effects:?}"
    );
    decoded(&mut m, generation, Ok(picture(5)));
    assert_eq!(
        viewer(&m).unwrap().view().image.map(|image| image.id),
        Some(5)
    );
}

#[test]
fn n_and_p_step_through_the_images_of_one_open() {
    let mut m = model();
    let _ = open(&mut m, &["a.png", "b.jpg", "c.gif"]);
    let (_, path) = decode_asked(&press(&mut m, "n"));
    assert_eq!(path, Path::new("b.jpg"));
    assert_eq!(viewer(&m).unwrap().view().title, "b.jpg 2/3");
    let (_, path) = decode_asked(&press(&mut m, "p"));
    assert_eq!(path, Path::new("a.png"));
    let (_, path) = decode_asked(&press(&mut m, "p"));
    assert_eq!(path, Path::new("c.gif"), "p did not wrap to the last");
    let (_, path) = decode_asked(&press(&mut m, "n"));
    assert_eq!(path, Path::new("a.png"), "n did not wrap to the first");
}

#[test]
fn q_closes_the_viewer() {
    for key in ["q", "<Esc>"] {
        let mut m = model();
        let _ = open(&mut m, &["a.png"]);
        let effects = press(&mut m, key);
        assert!(viewer(&m).is_none(), "{key} left the viewer open");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. }))),
            "{key} reached nvim: {effects:?}"
        );
    }
}

#[test]
fn every_documented_viewer_key_answers_a_real_keystroke() {
    for &(key, ..) in IMAGE_VIEW_KEYS {
        let mut m = model();
        let _ = open(&mut m, &["a.png", "b.png"]);
        let effects = press(&mut m, key);
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. }))),
            "{key} was forwarded to nvim: {effects:?}"
        );
    }
}

#[test]
fn a_stale_decode_is_dropped() {
    let mut m = model();
    let (first, _) = decode_asked(&open(&mut m, &["a.png", "b.png"]));
    let (second, _) = decode_asked(&press(&mut m, "n"));
    decoded(&mut m, first, Ok(picture(1)));
    assert_eq!(
        viewer(&m).unwrap().view().image,
        None,
        "a stale decode drew"
    );
    decoded(&mut m, second, Ok(picture(2)));
    assert_eq!(
        viewer(&m).unwrap().view().image.map(|image| image.id),
        Some(2)
    );
    // a closed viewer's decode reaches nothing
    let _ = press(&mut m, "q");
    decoded(&mut m, second, Ok(picture(3)));
    assert!(viewer(&m).is_none());
}

#[test]
fn a_step_keeps_the_shown_picture_until_the_next_one_decodes() {
    let mut m = model();
    let (first, _) = decode_asked(&open(&mut m, &["a.png", "b.png"]));
    decoded(&mut m, first, Ok(picture(1)));
    let (second, _) = decode_asked(&press(&mut m, "n"));
    let shown = || viewer(&m).unwrap().view().image.map(|image| image.id);
    assert_eq!(shown(), Some(1), "the viewer went empty until the decode");
    decoded(&mut m, second, Ok(picture(2)));
    assert_eq!(
        viewer(&m).unwrap().view().image.map(|image| image.id),
        Some(2)
    );
}

#[test]
fn a_decode_error_shows_in_the_viewer_not_as_a_panic() {
    let mut m = model();
    let (generation, _) = decode_asked(&open(&mut m, &["broken.png"]));
    decoded(
        &mut m,
        generation,
        Err("not a picture view can read".into()),
    );
    let view = viewer(&m).unwrap().view();
    assert_eq!(view.error.as_deref(), Some("not a picture view can read"));
    assert_eq!(view.image, None);
}

fn window_placed() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: IMAGE_GRID,
            width: 40,
            height: 24,
        },
        UiEvent::WinPos {
            grid: IMAGE_GRID,
            win: IMAGE_WIN,
            startrow: 0,
            startcol: 40,
            width: 40,
            height: 24,
        },
        UiEvent::GridCursorGoto {
            grid: IMAGE_GRID,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// A windowed viewer with its window placed and the cursor inside it.
fn focused_windowed_viewer(paths: &[&str]) -> Model {
    let mut m = windowed();
    let effects = open(&mut m, paths);
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow { generation, .. }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed viewer asks for its window");
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Image,
            win: IMAGE_WIN,
        },
    );
    let _ = update(&mut m, window_placed());
    m
}

#[test]
fn a_windowed_viewer_escape_returns_to_the_previous_window() {
    let mut m = focused_windowed_viewer(&["a.png", "b.png"]);
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Image));
    let effects = press(&mut m, "<Esc>");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::FocusPreviousWindow))),
        "{effects:?}"
    );
    assert!(viewer(&m).is_some(), "<Esc> closed a windowed viewer");
    // a key behind the `<Esc>` is nvim's once nvim has answered the
    // leave, and the viewer's own keys come back once the cursor is in its
    // window again
    assert!(press(&mut m, "n").is_empty());
    let answered = update(
        &mut m,
        Msg::WindowLeft {
            win: Some(WinHandle(1)),
        },
    );
    assert!(
        matches!(&answered[..], [Effect::Rpc(RpcCall::Input { notation })] if notation == "n"),
        "{answered:?}"
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 1,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let _ = update(&mut m, window_placed());
    let (_, path) = decode_asked(&press(&mut m, "n"));
    assert_eq!(path, Path::new("b.png"));
    let effects = press(&mut m, "q");
    assert!(viewer(&m).is_none());
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == IMAGE_WIN.0
        )),
        "q left the window standing: {effects:?}"
    );
}

#[test]
fn a_windowed_viewer_forwards_window_chords_to_nvim() {
    let mut m = focused_windowed_viewer(&["a.png"]);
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
    assert!(viewer(&m).is_some());
    // nothing stands left of the viewer, so nvim answers that the cursor
    // stayed
    let _ = update(
        &mut m,
        Msg::WindowLeft {
            win: Some(IMAGE_WIN),
        },
    );
    let width = m.surfaces.layout(NativeSurface::Image).size;
    let _ = press(&mut m, "<C-w>");
    let effects = press(&mut m, ">");
    assert_ne!(
        m.surfaces.layout(NativeSurface::Image).size,
        width,
        "the resize chord moved nothing: {effects:?}"
    );
}

#[test]
fn closing_the_picture_tile_with_c_w_q_closes_the_viewer() {
    let mut m = focused_windowed_viewer(&["a.png", "b.png"]);
    let mut effects = press(&mut m, "<C-w>");
    effects.extend(press(&mut m, "q"));
    let inputs: Vec<&str> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, ["<C-w>q"], "the chord did not reach nvim whole");
    assert!(viewer(&m).is_some(), "the viewer closed before nvim did");
    // nvim closes the window and says so with `win_close` then
    // `grid_destroy`
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: IMAGE_GRID },
            UiEvent::GridDestroy { grid: IMAGE_GRID },
            UiEvent::Flush,
        ]),
    );
    assert!(viewer(&m).is_none(), "the viewer outlived its window");
    assert_eq!(
        m.engine.grids().native_window(NativeSurface::Image),
        None,
        "the closed window is still claimed"
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::OpenNativeWindow { .. }))),
        "the close reopened the tile: {effects:?}"
    );
    assert_ne!(m.focus(), Focus::Pane(NativeSurface::Image));
    let effects = press(&mut m, "n");
    assert!(
        matches!(&effects[..], [Effect::Rpc(RpcCall::Input { notation })] if notation == "n"),
        "a key after the close went to the viewer: {effects:?}"
    );
}

#[test]
fn the_image_surface_round_trips_overlay_and_window() {
    let mut m = model();
    let _ = open(&mut m, &["a.png"]);
    let state = viewer(&m).unwrap().clone();
    assert!(m.draws_as_overlay(&OverlayKind::Image(state.clone())));
    m.surfaces.set_layout(
        NativeSurface::Image,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 40),
    );
    assert!(!m.draws_as_overlay(&OverlayKind::Image(state)));
    let effects = open(&mut m, &["b.png"]);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::OpenNativeWindow { .. }))),
        "{effects:?}"
    );
    assert_eq!(
        m.overlays()
            .iter()
            .filter(|o| matches!(o.kind, OverlayKind::Image(_)))
            .count(),
        1,
        "a second open stacked a second viewer"
    );
}

#[test]
fn a_ring_step_or_toggle_gives_an_unsized_viewer_each_placements_own_share() {
    let mut m = model();
    let _ = open(&mut m, &["a.png"]);
    let layout = |m: &Model| m.surfaces.layout(NativeSurface::Image);
    assert_eq!(layout(&m).size, 70);
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ui".to_string(),
            verb: "cycle_surfaces".to_string(),
        },
    );
    assert!(layout(&m).windowed(), "{effects:?}");
    assert_eq!(layout(&m).size, 50, "the window took the float's share");
    let _ = m.surfaces.toggle_placement(NativeSurface::Image);
    assert!(!layout(&m).windowed());
    assert_eq!(layout(&m).size, 70, "the float kept the window's share");
    let _ = m.surfaces.toggle_placement(NativeSurface::Image);
    assert_eq!(layout(&m).size, 50);

    m.surfaces.set_layout(
        NativeSurface::Image,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 40),
    );
    let _ = m.surfaces.toggle_placement(NativeSurface::Image);
    assert_eq!(layout(&m).size, 40, "a resized share was replaced");
    for _ in 0..3 {
        let _ = m.surfaces.advance_ring();
        assert_eq!(layout(&m).size, 40, "a resized share was replaced");
    }
}

#[test]
fn a_floating_viewer_holds_the_toasts_it_paints_over() {
    let mut m = model();
    let _ = open(&mut m, &["a.png"]);
    assert!(
        m.engine.messages.paused(),
        "a notice would expire under the float"
    );
    let _ = press(&mut m, "q");
    assert!(!m.engine.messages.paused());
    let m = focused_windowed_viewer(&["a.png"]);
    assert!(
        !m.engine.messages.paused(),
        "a viewer in its own window covers no toast"
    );
}

/// A files picker over `labels`, with its first result batch applied, and
/// the effects that batch asked for.
fn picker_over(m: &mut Model, labels: &[&str]) -> Vec<Effect> {
    let _ = update(
        m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("the picker is open").generation();
    update(
        m,
        Msg::PickerResults {
            generation,
            items: labels
                .iter()
                .map(|label| crate::native::picker::PickerItem::new(*label))
                .collect(),
        },
    )
}

/// The one picker preview decode `effects` asks for.
fn preview_decode_asked(effects: &[Effect]) -> (u64, PathBuf) {
    match effects {
        [Effect::DecodeImage {
            generation,
            path,
            purpose: ImageUse::PickerPreview,
        }] => (*generation, path.clone()),
        other => panic!("expected one picker preview decode, got {other:?}"),
    }
}

fn preview_decoded(m: &mut Model, generation: u64, image: Result<Arc<DecodedImage>, String>) {
    let _ = update(
        m,
        Msg::ImageDecoded {
            generation,
            purpose: ImageUse::PickerPreview,
            image,
        },
    );
}

fn previewed_picture(m: &mut Model) -> Option<u32> {
    m.picker_mut()
        .and_then(|p| p.view().picture)
        .map(|image| image.id)
}

#[test]
fn moving_onto_an_image_requests_a_picture_preview() {
    let mut m = model();
    let first = picker_over(&mut m, &["a.rs", "b.png"]);
    assert!(
        matches!(
            first.as_slice(),
            [Effect::Rpc(RpcCall::PreviewBufferWindow { .. })]
        ),
        "{first:?}"
    );
    let (generation, path) = preview_decode_asked(&press(&mut m, "<Down>"));
    assert!(path.ends_with("b.png"), "{path:?}");
    preview_decoded(&mut m, generation, Ok(picture(8)));
    assert_eq!(previewed_picture(&mut m), Some(8));
    let view = m.picker_mut().unwrap().view();
    assert!(view.preview.is_empty(), "text stayed under the picture");
}

#[test]
fn moving_onto_a_video_requests_nothing() {
    let mut m = model();
    m.open.media = true;
    let _ = picker_over(&mut m, &["a.rs", "c.mp4"]);
    let effects = press(&mut m, "<Down>");
    assert!(effects.is_empty(), "{effects:?}");
    let view = m.picker_mut().unwrap().view();
    assert_eq!(
        &*view.preview,
        [crate::update::picker_keys::media_preview()]
    );
    assert!(view.picture.is_none());
}

#[test]
fn moving_off_an_image_drops_its_late_decode() {
    let mut m = model();
    let (generation, _) = preview_decode_asked(&picker_over(&mut m, &["b.png", "c.png"]));
    let _ = preview_decode_asked(&press(&mut m, "<Down>"));
    preview_decoded(&mut m, generation, Ok(picture(8)));
    assert_eq!(previewed_picture(&mut m), None, "a late decode was shown");
    let (_, path) = preview_decode_asked(&press(&mut m, "<Up>"));
    assert!(path.ends_with("b.png"), "{path:?}");
    let (_, path) = preview_decode_asked(&press(&mut m, "<Down>"));
    assert!(
        path.ends_with("c.png"),
        "a late decode was kept as another picture"
    );
    assert_eq!(previewed_picture(&mut m), None);
}

#[test]
fn a_picture_preview_that_cannot_decode_says_why() {
    let mut m = model();
    let (generation, _) = preview_decode_asked(&picker_over(&mut m, &["b.png"]));
    preview_decoded(&mut m, generation, Err("not a picture".to_string()));
    let view = m.picker_mut().unwrap().view();
    assert_eq!(&*view.preview, ["not a picture".to_string()]);
    assert!(view.picture.is_none());
}

/// A floating tree open over `names`, its scan answered, the far host's
/// listing in a remote session, the selection on the first row.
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
            Effect::TreeScan { generation, .. }
            | Effect::Rpc(RpcCall::ListFarTree { generation, .. }) => Some(*generation),
            _ => None,
        })
        .expect("opening the tree must issue its scan");
    let listing = if m.remote.is_some() {
        Msg::FarTreeScanResult {
            generation,
            root: "/far".to_string(),
            entries: names
                .iter()
                .map(|name| crate::native::tree::TreeEntry::new((*name).into(), false, 0))
                .collect(),
            truncated: false,
        }
    } else {
        Msg::TreeScanResult {
            generation,
            entries: names
                .iter()
                .map(|name| crate::native::tree::TreeEntry::new((*name).into(), false, 0))
                .collect(),
        }
    };
    let _ = update(m, listing);
}

/// The hover timer `effects` arms, as its generation and delay.
fn hover_armed(effects: &[Effect]) -> Option<(u64, std::time::Duration)> {
    effects.iter().find_map(|effect| match effect {
        Effect::ScheduleTreeHover { generation, after } => Some((*generation, *after)),
        _ => None,
    })
}

/// What the hover timer's firing asks for: the one hover decode, if any.
fn hover_due(m: &mut Model, generation: u64) -> Option<(u64, PathBuf)> {
    let effects = update(m, Msg::TreeHoverDue { generation });
    effects.iter().find_map(|effect| match effect {
        Effect::DecodeImage {
            generation,
            path,
            purpose: ImageUse::TreeHover,
        } => Some((*generation, path.clone())),
        _ => None,
    })
}

fn hover_decoded(m: &mut Model, generation: u64, image: Result<Arc<DecodedImage>, String>) {
    let _ = update(
        m,
        Msg::ImageDecoded {
            generation,
            purpose: ImageUse::TreeHover,
            image,
        },
    );
}

fn hovered_picture(m: &mut Model) -> Option<u32> {
    m.tree_mut()
        .and_then(|tree| tree.hover().map(|image| image.id))
}

/// Rests on `names[1]` and lets its hover decode answer with picture `id`.
fn hovering(names: &[&str], id: u32) -> Model {
    let mut m = model();
    tree_over(&mut m, names);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let (generation, _) = hover_due(&mut m, generation).expect("the picture is decoded");
    hover_decoded(&mut m, generation, Ok(picture(id)));
    assert_eq!(hovered_picture(&mut m), Some(id));
    m
}

#[test]
fn resting_on_an_image_schedules_a_hover() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png"]);
    let (generation, after) =
        hover_armed(&press(&mut m, "<Down>")).expect("resting on a picture arms the hover");
    assert_eq!(after, std::time::Duration::from_millis(300));
    let (decode, path) = hover_due(&mut m, generation).expect("the rest asks for the picture");
    assert!(path.ends_with("a.png"), "{path:?}");
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "nothing shows before it decodes"
    );
    hover_decoded(&mut m, decode, Ok(picture(4)));
    assert_eq!(hovered_picture(&mut m), Some(4));
    assert!(
        hover_armed(&press(&mut m, "<Up>")).is_none(),
        "a text file arms nothing"
    );
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "moving the selection closes it"
    );
}

/// Every key that moves the tree's selection rests the picture preview the
/// way the arrows do: from the first row for a key moving down, from the
/// last for one moving up, each landing on a picture arms the hover.
#[test]
fn every_tree_movement_key_rests_the_preview_the_arrows_do() {
    let names: Vec<String> = (0..30).map(|i| format!("p{i:02}.png")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let down = ["j", "<Down>", "<C-d>", "<PageDown>", "G", "<End>"];
    let up = ["k", "<Up>", "<C-u>", "<PageUp>", "gg", "<Home>"];
    for (keys, seat) in [(down, None), (up, Some("G"))] {
        for key in keys {
            let mut m = model();
            tree_over(&mut m, &names);
            if let Some(seat) = seat {
                let _ = press(&mut m, seat);
            }
            let presses: Vec<&str> = if key.starts_with('<') {
                vec![key]
            } else {
                key.char_indices()
                    .map(|(at, ch)| &key[at..at + ch.len_utf8()])
                    .collect()
            };
            let mut effects = Vec::new();
            for notation in presses {
                effects = press(&mut m, notation);
            }
            assert!(
                hover_armed(&effects).is_some(),
                "`{key}` moved the selection without resting the preview: {effects:?}"
            );
        }
    }
}

#[test]
fn moving_before_the_delay_cancels_it() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png", "b.md"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let _ = press(&mut m, "<Down>");
    assert_eq!(
        hover_due(&mut m, generation),
        None,
        "the timer left behind asks nothing"
    );
    assert_eq!(hovered_picture(&mut m), None);
}

#[test]
fn moving_off_a_picture_drops_its_late_decode() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png", "b.md"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let (decode, _) = hover_due(&mut m, generation).expect("the picture is asked for");
    let _ = press(&mut m, "<Down>");
    hover_decoded(&mut m, decode, Ok(picture(9)));
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "a decode for a row left shows nothing"
    );
}

#[test]
fn hover_preview_ms_zero_never_schedules() {
    let mut m = model();
    m.open.tree_hover = std::time::Duration::ZERO;
    tree_over(&mut m, &["notes.md", "a.png"]);
    assert_eq!(hover_armed(&press(&mut m, "<Down>")), None);
}

#[test]
fn a_hover_closes_when_the_tree_closes() {
    let mut m = hovering(&["notes.md", "a.png"], 5);
    let _ = press(&mut m, "<Esc>");
    assert!(m.tree_mut().is_none(), "<Esc> closes the floating tree");
    tree_over(&mut m, &["notes.md", "a.png"]);
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "a reopened tree shows no hover"
    );
}

#[test]
fn a_timer_armed_before_the_tree_closed_previews_nothing_after() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png"]);
    let (stale, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let _ = press(&mut m, "<Esc>");
    tree_over(&mut m, &["notes.md", "a.png"]);
    let _ = press(&mut m, "<Down>");
    assert_eq!(
        hover_due(&mut m, stale),
        None,
        "the closed tree's timer asks nothing"
    );
}

#[test]
fn opening_the_picture_closes_its_hover() {
    let mut m = hovering(&["notes.md", "a.png"], 6);
    let _ = open(&mut m, &["a.png"]);
    assert!(viewer(&m).is_some(), "the viewer opened");
    assert_eq!(hovered_picture(&mut m), None);
}

/// A surface opened above the tree takes the keyboard from it, and the
/// tree's picture preview closes with it as it does when the tree closes.
/// A rest whose timer fires, or whose decode lands, behind that surface
/// previews nothing.
#[test]
fn a_hover_closes_when_a_surface_opens_above_the_tree() {
    for (feature, verb) in [("picker", "files"), ("notifications", "history")] {
        let invoke = || Msg::FeatureInvoke {
            generation: None,
            feature: feature.to_string(),
            verb: verb.to_string(),
        };
        let mut m = hovering(&["notes.md", "a.png"], 3);
        let _ = update(&mut m, invoke());
        assert_ne!(m.focus(), Focus::Engine, "{feature} took no keyboard");
        assert_eq!(hovered_picture(&mut m), None, "{feature} left the hover up");

        let mut m = model();
        tree_over(&mut m, &["notes.md", "a.png"]);
        let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
        let _ = update(&mut m, invoke());
        assert_eq!(hover_due(&mut m, generation), None, "{feature}");
        assert_eq!(hovered_picture(&mut m), None, "{feature}");

        let mut m = model();
        tree_over(&mut m, &["notes.md", "a.png"]);
        let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
        let (decode, _) = hover_due(&mut m, generation).expect("the picture is asked for");
        let _ = update(&mut m, invoke());
        hover_decoded(&mut m, decode, Ok(picture(5)));
        assert_eq!(hovered_picture(&mut m), None, "{feature}: a late decode");
    }
}

/// The tree's scan answered again with `names`, as a create, rename or
/// delete answers it.
fn rescan(m: &mut Model, names: &[&str]) {
    let tree = m.tree_mut().expect("the tree is open");
    let generation = tree.request_rescan();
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

/// A rescan that leaves the selection's row on another file closes the
/// picture beside it.
#[test]
fn a_rescan_that_moves_the_selection_closes_the_hover() {
    let mut m = hovering(&["notes.md", "a.png", "b.md"], 8);
    rescan(&mut m, &["notes.md", "b.md"]);
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "a.png is still shown beside b.md"
    );
    rescan(&mut m, &["notes.md", "b.md", "c.md"]);
    assert_eq!(hovered_picture(&mut m), None);
}

/// A rescan that keeps the selection on the same file keeps its picture.
#[test]
fn a_rescan_that_keeps_the_selection_keeps_the_hover() {
    let mut m = hovering(&["notes.md", "a.png"], 8);
    rescan(&mut m, &["notes.md", "a.png", "z.md"]);
    assert_eq!(hovered_picture(&mut m), Some(8));
}

/// A timer or a decode for the row a rescan moved the selection off
/// previews nothing, even when the row now holds another picture.
#[test]
fn a_rest_a_rescan_moved_previews_nothing() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png", "c.png"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    rescan(&mut m, &["notes.md", "c.png"]);
    assert_eq!(
        hover_due(&mut m, generation),
        None,
        "c.png decoded for a.png's rest"
    );

    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png", "c.png"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let (decode, path) = hover_due(&mut m, generation).expect("the picture is asked for");
    assert!(path.ends_with("a.png"), "{path:?}");
    rescan(&mut m, &["notes.md", "c.png"]);
    hover_decoded(&mut m, decode, Ok(picture(9)));
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "a.png's pixels shown beside c.png"
    );
}

/// A rest whose row stopped being a picture before its timer fired asks
/// for no decode.
#[test]
fn a_rest_classifies_its_row_again_when_it_fires() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    m.open.image = false;
    assert_eq!(
        hover_due(&mut m, generation),
        None,
        "a text row was decoded"
    );
}

/// `<Down>` held on the last row reaches no new row, so it arms no second
/// timer and asks for the picture once.
#[test]
fn a_held_key_at_the_last_picture_decodes_once() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png"]);
    let armed: Vec<u64> = (0..3)
        .filter_map(|_| hover_armed(&press(&mut m, "<Down>")).map(|(generation, _)| generation))
        .collect();
    let decodes: Vec<_> = armed
        .iter()
        .filter_map(|&generation| hover_due(&mut m, generation))
        .collect();
    assert_eq!(armed.len(), 1, "timers armed: {armed:?}");
    assert_eq!(decodes.len(), 1, "decodes asked: {decodes:?}");
}

/// A timer whose rest is gone wakes the loop and repaints nothing.
#[test]
fn a_stale_hover_timer_marks_nothing_dirty() {
    let mut m = model();
    tree_over(&mut m, &["notes.md", "a.png", "b.md"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let _ = press(&mut m, "<Down>");
    m.dirty = false;
    assert_eq!(hover_due(&mut m, generation), None);
    assert!(!m.dirty, "a stale timer asked for a repaint");
}

/// Under `--remote` a picture or a video in the picker previews as text and
/// the tree arms no hover, since `<CR>` opens every path as text there.
#[test]
fn a_remote_session_previews_every_path_as_text() {
    let mut m = model();
    m.open.media = true;
    m.remote = Some("host".to_string());
    let _ = picker_over(&mut m, &["a.rs", "b.png", "c.mp4"]);
    for _ in 0..2 {
        let effects = press(&mut m, "<Down>");
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::PreviewBufferWindow { .. })]
            ),
            "{effects:?}"
        );
    }
    let mut m = model();
    m.remote = Some("host".to_string());
    tree_over(&mut m, &["notes.md", "a.png"]);
    assert_eq!(hover_armed(&press(&mut m, "<Down>")), None);
}

/// Every Buffers result reads as text through nvim, picture and media names
/// alike, since `<CR>` switches to that buffer as text.
#[test]
fn a_buffer_result_previews_as_text_whatever_its_name() {
    let mut m = model();
    m.open.media = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "buffers".to_string(),
        },
    );
    let generation = m.picker_mut().expect("the picker is open").generation();
    let first = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![
                crate::native::picker::PickerItem::listed_buffer(1, "shot.png".to_string()),
                crate::native::picker::PickerItem::listed_buffer(2, "/work/b.png".to_string()),
                crate::native::picker::PickerItem::listed_buffer(3, "/work/c.mp4".to_string()),
            ],
        },
    );
    let rest = [press(&mut m, "<Down>"), press(&mut m, "<Down>")];
    for (name, effects) in ["shot.png", "/work/b.png", "/work/c.mp4"]
        .iter()
        .zip(std::iter::once(&first).chain(rest.iter()))
    {
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::PreviewBufferWindow { .. })]
            ),
            "the buffer {name} did not preview as text: {effects:?}"
        );
    }
}

/// A tree open in a window of its own over `names`, its scan answered and
/// the cursor in it.
fn windowed_tree_over(m: &mut Model, names: &[&str]) {
    const TREE_WIN: WinHandle = WinHandle(4242);
    const TREE_GRID: u64 = 9;
    m.surfaces.set_layout(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
    );
    let effects = update(
        m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let (opened, scan) = effects
        .iter()
        .fold((None, None), |(opened, scan), effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow { generation, .. }) => (Some(*generation), scan),
            Effect::TreeScan { generation, .. } => (opened, Some(*generation)),
            _ => (opened, scan),
        });
    let _ = update(
        m,
        Msg::NativeWindowOpened {
            generation: opened.expect("the tree asks for a window"),
            surface: NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(
        m,
        Msg::TreeScanResult {
            generation: scan.expect("opening the tree must issue its scan"),
            entries: names
                .iter()
                .map(|name| crate::native::tree::TreeEntry::new((*name).into(), false, 0))
                .collect(),
        },
    );
    let _ = update(
        m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: TREE_GRID,
                width: 24,
                height: 24,
            },
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 24,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: TREE_GRID,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Tree));
}

/// A rest armed in a windowed tree just before `<Esc>` leaves it asks for
/// nothing when its timer fires, and a decode asked for before leaving
/// shows nothing when it lands.
#[test]
fn a_rest_armed_before_leaving_a_windowed_tree_previews_nothing() {
    let mut m = model();
    windowed_tree_over(&mut m, &["notes.md", "a.png"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let _ = press(&mut m, "<Esc>");
    assert_eq!(m.focus(), Focus::Engine);
    assert_eq!(
        hover_due(&mut m, generation),
        None,
        "the timer decoded behind <Esc>"
    );

    let mut m = model();
    windowed_tree_over(&mut m, &["notes.md", "a.png"]);
    let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
    let (decode, _) = hover_due(&mut m, generation).expect("the picture is asked for");
    let _ = press(&mut m, "<Esc>");
    hover_decoded(&mut m, decode, Ok(picture(4)));
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "a late decode showed behind <Esc>"
    );
}

/// A windowed tree holding the keyboard keeps the picture beside it through
/// any update, and loses it once the keyboard leaves: `<Esc>` handing the
/// keys to nvim, or a picker opened over it.
#[test]
fn a_windowed_tree_keeps_its_hover_while_it_holds_the_keys() {
    let shown = || {
        let mut m = model();
        windowed_tree_over(&mut m, &["notes.md", "a.png"]);
        let (generation, _) = hover_armed(&press(&mut m, "<Down>")).expect("a hover is armed");
        let (decode, _) = hover_due(&mut m, generation).expect("the picture is asked for");
        hover_decoded(&mut m, decode, Ok(picture(6)));
        m
    };
    let mut m = shown();
    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::Flush]));
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Tree));
    assert_eq!(
        hovered_picture(&mut m),
        Some(6),
        "the tree holding the keys closed its hover"
    );

    let mut m = shown();
    let _ = press(&mut m, "<Esc>");
    assert_eq!(hovered_picture(&mut m), None, "<Esc> left the hover up");

    let mut m = shown();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    assert_ne!(m.focus(), Focus::Pane(NativeSurface::Tree));
    assert_eq!(
        hovered_picture(&mut m),
        None,
        "a picker over the windowed tree left the hover up"
    );
}

/// A DVR branch, a `:connect` and a reattach after `:detach` each close a
/// viewer in a window of its own, which takes no keyboard and so sits under
/// no pop.
#[test]
fn a_branch_a_connect_or_a_detach_closes_a_windowed_viewer() {
    use crate::msg::Reattached;
    for leave in [None, Some(Reattached::Connect), Some(Reattached::Detach)] {
        let mut m = focused_windowed_viewer(&["a.png"]);
        assert!(viewer(&m).is_some());
        let _ = match leave {
            Some(leave) => crate::update::prepare_reattach_after(&mut m, leave),
            None => crate::update::prepare_branch(&mut m),
        };
        assert!(viewer(&m).is_none(), "{leave:?}");
    }
}

/// The viewer's `<Esc>` leaves its window at once where the user maps a
/// sequence that begins with it, and the key typed next goes to nvim once
/// nvim has answered the leave.
#[test]
fn esc_leaves_the_viewer_at_once_where_a_mapping_begins_with_it() {
    let mut m = focused_windowed_viewer(&["a.png", "b.png"]);
    m.submit_hold.learn_user_keys(
        &["<Esc><Esc>".to_string()],
        Some(crate::msg::DEFAULT_TIMEOUTLEN),
    );
    let effects = press(&mut m, "<Esc>");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::FocusPreviousWindow))),
        "{effects:?}"
    );
    assert!(press(&mut m, "O").is_empty(), "ahead of the leave");
    let answered = update(
        &mut m,
        Msg::WindowLeft {
            win: Some(WinHandle(1)),
        },
    );
    assert!(
        matches!(&answered[..], [Effect::Rpc(RpcCall::Input { notation })] if notation == "O"),
        "{answered:?}"
    );
}
