//! A video playing in a tile, painted through [`Term`]: the bytes the
//! live-tile bench rows read a tile and its frames from, and the bench
//! taps' attribution of the frames it draws.
//!
//! Unix only, as the bench's live-tile rows are: their readers and the
//! taps channel exist there alone, and the full tier sends a frame by file
//! only where the system's temporary directory is one a terminal reads.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use view_core::events::{UiEvent, WinHandle};
use view_core::grid::GridOp;
use view_core::model::{DecodedImage, LiveFrame, Model, TermCaps};
use view_core::msg::{Effect, MediaCall, Msg, RpcCall};
use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
use view_core::native::media_view::MediaStatus;
use view_core::native::open::{MediaMode, OpenConfig};
use view_core::update::update;
use view_surface::Surface;

use super::Term;

/// The stream every frame here belongs to.
const STREAM: u32 = 4242;

/// The window nvim opens for a windowed tile, and its grid.
const MEDIA_WIN: WinHandle = WinHandle(7272);
const MEDIA_GRID: u64 = 12;

/// A full-tier terminal's capabilities, showing pictures when `kitty`.
fn full_tier(kitty: bool) -> TermCaps {
    TermCaps::from_probe(true, true, true)
        .with_kitty_graphics(kitty)
        .with_picture_files(kitty)
}

/// An 80x24 session on `caps` with a video open in the tile, floating or
/// in a window on the right, playing and showing its first frame. Returns
/// the model and the run's generation.
fn playing(caps: TermCaps, windowed: bool) -> (Model, u64) {
    let mut model = Model::new();
    model.caps = caps;
    model.open = OpenConfig {
        media: true,
        media_mode: MediaMode::Pane,
        ..OpenConfig::default()
    };
    model.media_pane_available = true;
    let _ = update(
        &mut model,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    model.engine.apply_grid(GridOp::Resize {
        width: 80,
        height: 24,
    });
    if windowed {
        model.surfaces.set_layout(
            NativeSurface::Media,
            SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 40),
        );
    }
    let effects = update(
        &mut model,
        Msg::OpenPaths {
            paths: vec!["talk.mp4".into()],
        },
    );
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Media(MediaCall::Start { generation, .. }) => Some(*generation),
            _ => None,
        })
        .expect("the video started no run");
    if windowed {
        let window = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Rpc(RpcCall::OpenNativeWindow { generation, .. }) => Some(*generation),
                _ => None,
            })
            .expect("a windowed tile asks for its window");
        let _ = update(
            &mut model,
            Msg::NativeWindowOpened {
                generation: window,
                surface: NativeSurface::Media,
                win: MEDIA_WIN,
            },
        );
        let _ = update(
            &mut model,
            Msg::Redraw(vec![
                UiEvent::GridResize {
                    grid: MEDIA_GRID,
                    width: 40,
                    height: 23,
                },
                UiEvent::WinPos {
                    grid: MEDIA_GRID,
                    win: MEDIA_WIN,
                    startrow: 0,
                    startcol: 40,
                    width: 40,
                    height: 23,
                },
                UiEvent::Flush,
            ]),
        );
    }
    let mut status = MediaStatus::default();
    status.video = true;
    let _ = update(&mut model, Msg::MediaStatus { generation, status });
    advance(&mut model, generation, 1);
    (model, generation)
}

/// Hands the tile frame `seq` of the stream, a picture of one colour per
/// seq.
fn advance(model: &mut Model, generation: u64, seq: u64) {
    let fill = u8::try_from(seq * 37 % 256).unwrap();
    let image = DecodedImage {
        id: STREAM,
        width: 8,
        height: 8,
        rgba: Arc::new([fill, 255 - fill, fill / 2, 255].repeat(64)),
    };
    let frame = LiveFrame::new(STREAM, seq, Arc::new(image));
    let _ = update(model, Msg::MediaFrame { generation, frame });
}

/// One pass of the paint loop over `model`: the frame queued with the
/// model's own damage, then written the way `draw_surface` writes it.
/// Returns the bytes of every write.
fn pass(term: &mut Term, model: &mut Model) -> Vec<u8> {
    let surface = view_surface::render(model);
    pass_over(term, model, &surface)
}

fn pass_over(term: &mut Term, model: &mut Model, surface: &Surface) -> Vec<u8> {
    let damage = model.take_paint_damage();
    term.queue_frame(model, surface, &damage).unwrap();
    let mut out = Vec::new();
    term.write_frame(&mut out).unwrap();
    out
}

/// The full tier draws the tile as placeholder cells and sends each
/// frame's pixels by file after them. The bench rows' readers find the
/// tile in those cells and count one transmission per frame, none for a
/// pass that draws no new frame, and no tile on a screen without one.
#[test]
fn the_bench_rows_find_the_tile_and_count_its_frames_in_the_full_tiers_bytes() {
    use view_bench::scenarios::live_tile::{tile_drawn, Transmits};

    let scratch = view_test_support::ScratchDir::new("live-tile-bytes").unwrap();
    let caps = full_tier(true);
    let (mut model, generation) = playing(caps, true);
    let mut term = Term::frame_probe(caps);
    term.picture_dir = Some(scratch.path().to_path_buf());
    let mut bytes = Vec::new();
    for seq in 2..=3 {
        bytes.extend(pass(&mut term, &mut model));
        term.transmitted.wait_for_live_builds();
        bytes.extend(pass(&mut term, &mut model));
        advance(&mut model, generation, seq);
    }
    bytes.extend(pass(&mut term, &mut model));
    term.transmitted.wait_for_live_builds();
    bytes.extend(pass(&mut term, &mut model));

    let mut screen = vt100::Parser::new(24, 80, 0);
    screen.process(&bytes);
    assert!(tile_drawn(screen.screen()));
    let text = String::from_utf8_lossy(&bytes);
    let by_file = format!("i={STREAM},t=t,");
    assert_eq!(
        text.matches(&by_file).count(),
        3,
        "three frames sent by file: {text:?}"
    );
    let mut transmits = Transmits::default();
    assert_eq!(transmits.count(&bytes), 3);

    bytes.extend(pass(&mut term, &mut model));
    bytes.extend(pass(&mut term, &mut model));
    assert_eq!(
        transmits.count(&bytes),
        3,
        "a stalled stream counts nothing"
    );

    let mut absent = Model::new();
    absent.caps = caps;
    let _ = update(
        &mut absent,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let mut bare = Term::frame_probe(caps);
    let mut screen = vt100::Parser::new(24, 80, 0);
    screen.process(&pass(&mut bare, &mut absent));
    assert!(!tile_drawn(screen.screen()));
}

/// The bench taps' live-paint attribution, on a terminal drawing the tile
/// in half blocks, floating and windowed: a frame advancing the stream
/// alone is announced; one that also carries grid damage, one that adds a
/// toast on a row the picture covers, and one that changes nothing are
/// not.
#[cfg(feature = "bench-taps")]
#[test]
fn only_a_frame_that_advances_the_stream_and_changes_nothing_beside_it_is_a_live_paint() {
    for windowed in [false, true] {
        let caps = full_tier(false);
        let (mut model, generation) = playing(caps, windowed);
        let mut term = Term::frame_probe(caps);
        let _ = pass(&mut term, &mut model);
        assert!(!term.live_repaint, "windowed {windowed}: the tile opening");
        let picture = super::super::paint::image::shown(
            &term.shadow,
            &view_surface::render(&model),
            ratatui::layout::Rect::new(0, 0, 80, 24),
            caps.picture_cell_px(),
        )
        .first()
        .map(|shown| shown.area)
        .expect("the tile shows a picture");
        let floating = view_surface::render(&model)
            .layers
            .iter()
            .any(|layer| matches!(layer.kind, view_surface::LayerKind::Live(_)));
        assert_eq!(floating, !windowed, "the picture is drawn where asked");
        assert!(
            picture.x >= 12,
            "windowed {windowed}: room beside the picture"
        );

        advance(&mut model, generation, 2);
        let _ = pass(&mut term, &mut model);
        assert!(
            term.live_repaint,
            "windowed {windowed}: the next frame alone"
        );

        advance(&mut model, generation, 3);
        model.engine.apply_grid(GridOp::PutLine {
            row: 0,
            col_start: 0,
            cells: vec![("k".into(), 0, 1)],
        });
        let damage = model.take_paint_damage();
        assert!(!damage.rows.is_empty() || damage.full);
        let surface = view_surface::render(&model);
        term.queue_frame(&model, &surface, &damage).unwrap();
        term.write_frame(&mut Vec::new()).unwrap();
        assert!(!term.live_repaint, "windowed {windowed}: with grid damage");

        advance(&mut model, generation, 4);
        let mut surface = view_surface::render(&model);
        surface.layers.push(view_surface::Layer::new(
            view_surface::Rect::new(picture.y, 0, 10, 3),
            view_surface::LayerKind::Toast {
                lines: vec![vec![view_core::native::views::Span::plain("toast")]],
                slot: 0,
                x_offset: 0,
                left_corner: false,
                paused: false,
            },
            caps,
        ));
        let _ = pass_over(&mut term, &mut model, &surface);
        assert!(
            !term.live_repaint,
            "windowed {windowed}: a toast on the picture's row"
        );

        let _ = pass(&mut term, &mut model);
        let _ = pass(&mut term, &mut model);
        assert!(!term.live_repaint, "windowed {windowed}: an empty frame");
    }
}
