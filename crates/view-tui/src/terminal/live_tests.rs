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

/// How a simulated terminal answers the status question.
#[derive(Clone, Copy)]
enum Answers {
    /// Each one this long after it was asked.
    After(std::time::Duration),
    /// Never.
    Never,
    /// Each one at once and again right behind, and once before any was
    /// asked.
    Twice,
}

/// A terminal on a simulated clock shared with `Term::write_frame_at`: a
/// write carrying a picture's bytes takes `cost`, any other but the status
/// question takes `cells`, and the questions it was asked are kept for the
/// driver to answer.
struct SimTerminal {
    clock: std::rc::Rc<std::cell::Cell<std::time::Instant>>,
    cost: std::time::Duration,
    cells: std::time::Duration,
    asked: Vec<std::time::Instant>,
}

impl std::io::Write for SimTerminal {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let picture = buf.windows(3).any(|window| window == b"\x1b_G");
        if buf == crate::tiers::QUERY_DA1_FENCE {
            self.asked.push(self.clock.get());
        } else if picture {
            self.clock.set(self.clock.get() + self.cost);
        } else {
            self.clock.set(self.clock.get() + self.cells);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What a run of `frames` frames, one every twelfth of a second and each
/// with a line of text that changes, says on a terminal whose writes take
/// `cost`, its writes of cells alone `cells`, and that answers as `answers`
/// says: the rate it then takes live pictures at, and how many questions it
/// was asked.
fn after_frames(
    caps: TermCaps,
    (cost, cells): (std::time::Duration, std::time::Duration),
    answers: Answers,
    frames: u64,
) -> (Option<u32>, usize) {
    let scratch = view_test_support::ScratchDir::new("live-pace").unwrap();
    let (mut model, generation) = playing(caps, false);
    let mut term = Term::frame_probe(caps);
    term.picture_dir = Some(scratch.path().to_path_buf());
    let clock = std::rc::Rc::new(std::cell::Cell::new(std::time::Instant::now()));
    let mut out = SimTerminal {
        clock: std::rc::Rc::clone(&clock),
        cost,
        cells,
        asked: Vec::new(),
    };
    if let Answers::Twice = answers {
        term.status_answered(clock.get());
    }
    let mut answered = 0;
    for seq in 2..frames + 2 {
        advance(&mut model, generation, seq);
        model.engine.apply_grid(GridOp::PutLine {
            row: 0,
            col_start: 0,
            cells: vec![(seq.to_string(), 0, 1)],
        });
        let surface = view_surface::render(&model);
        let damage = model.take_paint_damage();
        term.queue_frame(&model, &surface, &damage).unwrap();
        term.write_frame_at(&mut out, || clock.get()).unwrap();
        term.transmitted.wait_for_live_builds();
        clock.set(clock.get() + std::time::Duration::from_secs(1) / 12);
        while let Some(&asked) = out.asked.get(answered) {
            let at = match answers {
                Answers::After(late) if asked + late <= clock.get() => asked + late,
                Answers::Twice => asked,
                Answers::After(_) | Answers::Never => break,
            };
            term.status_answered(at);
            if let Answers::Twice = answers {
                term.status_answered(at);
            }
            answered += 1;
        }
        let _ = term.live_fps(clock.get());
    }
    (term.live_fps(clock.get()), out.asked.len())
}

/// The rate after frames 2 to 9 on a terminal whose every write takes
/// `cost` and that answers each status question at once.
fn rate_after_slow_writes(caps: TermCaps, cost: std::time::Duration) -> Option<u32> {
    after_frames(
        caps,
        (cost, cost),
        Answers::After(std::time::Duration::ZERO),
        8,
    )
    .0
}

/// On a terminal that shows pictures, a frame's cells are no live picture's
/// write: slow ones, a still picture's bytes among them, leave the rate
/// alone.
#[test]
fn a_slow_write_of_cells_beside_a_picture_leaves_the_rate_alone() {
    let caps = full_tier(true).with_picture_files(false);
    let fast = std::time::Duration::from_micros(100);
    let slow = std::time::Duration::from_millis(40);
    let now = Answers::After(std::time::Duration::ZERO);
    let (fps, _) = after_frames(caps, (fast, slow), now, 8);
    assert_eq!(fps, None, "slow cells beside a picture lowered the rate");
}

/// The terminal's two media: half blocks, and pictures written inline.
fn media() -> [TermCaps; 2] {
    [full_tier(false), full_tier(true).with_picture_files(false)]
}

/// A terminal whose writes return at once but whose answer comes late,
/// the bytes waiting in a slow link's buffers, takes frames at the rate
/// the delay allows, and is asked one question at a time.
#[test]
fn a_terminal_that_answers_late_lowers_the_rate() {
    let fast = std::time::Duration::from_micros(100);
    for caps in media() {
        let late = Answers::After(std::time::Duration::from_millis(800));
        let (fps, asked) = after_frames(caps, (fast, fast), late, 24);
        assert_eq!(
            fps,
            Some(1),
            "{caps:?}: an 800 ms answer left the rate at {fps:?}"
        );
        assert!(asked <= 3, "{caps:?}: {asked} questions in two seconds");
    }
}

/// A terminal that never answers is asked once in all, and the rate is
/// the writes' alone.
#[test]
fn a_terminal_that_never_answers_is_asked_once() {
    let fast = std::time::Duration::from_micros(100);
    for caps in media() {
        let (fps, asked) = after_frames(caps, (fast, fast), Answers::Never, 12 * 15);
        assert_eq!(fps, None, "{caps:?}");
        assert_eq!(asked, 1, "{caps:?}: asked again after no answer");
    }
}

/// An answer no question waits for, before the first and behind each
/// one, changes nothing, and each frame's question is answered in turn.
#[test]
fn answers_out_of_turn_change_nothing() {
    let fast = std::time::Duration::from_micros(100);
    for caps in media() {
        let (fps, asked) = after_frames(caps, (fast, fast), Answers::Twice, 24);
        assert_eq!(fps, None, "{caps:?}");
        assert_eq!(asked, 24, "{caps:?}");
    }
}

/// A terminal that takes long over each live frame's write is said to
/// take frames at a rate that leaves the loop free for most of each
/// second, in half blocks and inline, and a fast one bounds nothing.
#[test]
fn a_terminal_slow_to_take_live_frames_lowers_their_rate() {
    for caps in media() {
        let slow = rate_after_slow_writes(caps, std::time::Duration::from_millis(40));
        assert!(
            slow.is_some_and(|fps| fps <= 6),
            "{caps:?}: a 40 ms write per frame left the rate at {slow:?}"
        );
        let fast = rate_after_slow_writes(caps, std::time::Duration::from_micros(100));
        assert_eq!(fast, None, "{caps:?}: a fast terminal was bounded");
    }
}

/// A windowed tile whose frame does not fill its window, as one drawn for
/// the window's size before a resize, shows nothing of what the editor
/// drew under the window in the margins around the picture.
#[test]
fn a_windowed_live_tiles_margins_show_nothing_from_under_its_window() {
    for kitty in [false, true] {
        let caps = full_tier(kitty).with_picture_files(false);
        let (mut model, _) = playing(caps, true);
        for row in 0..23 {
            model.engine.apply_grid(GridOp::PutLine {
                row,
                col_start: 40,
                cells: vec![("X".into(), 0, 40)],
            });
        }
        let mut term = Term::frame_probe(caps);
        let mut screen = vt100::Parser::new(24, 80, 0);
        screen.process(&pass(&mut term, &mut model));
        let leaked: Vec<(u16, u16)> = (0..23)
            .flat_map(|row| (40..80).map(move |col| (row, col)))
            .filter(|&(row, col)| {
                screen
                    .screen()
                    .cell(row, col)
                    .is_some_and(|cell| cell.contents() == "X")
            })
            .collect();
        assert!(
            leaked.is_empty(),
            "kitty {kitty}: the editor's text shows beside the picture at {leaked:?}"
        );
    }
}
