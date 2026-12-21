#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use crate::events::{UiEvent, WinHandle};
use crate::model::{Focus, Model};
use crate::msg::{Effect, Key, Msg, RpcCall};
use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
use crate::native::open::{MediaMode, OpenConfig};
use crate::native::supervision::WedgeKind;
use crate::update::update;

pub(crate) const CODE_GRID: u64 = 2;
pub(crate) const CODE_WIN: WinHandle = WinHandle(1000);
pub(crate) const TILE_GRID: u64 = 14;
pub(crate) const TILE_WIN: WinHandle = WinHandle(7400);

/// Every tile that opens in a window of its own and closes on `q`.
const TILES: [NativeSurface; 3] = [
    NativeSurface::Image,
    NativeSurface::Media,
    NativeSurface::Browser,
];

fn code_window(width: u64) -> Vec<UiEvent> {
    vec![
        UiEvent::GridResize {
            grid: CODE_GRID,
            width,
            height: 24,
        },
        UiEvent::WinPos {
            grid: CODE_GRID,
            win: CODE_WIN,
            startrow: 0,
            startcol: 0,
            width,
            height: 24,
        },
    ]
}

/// A session showing one window of code across the whole screen, that
/// opens pictures and media in tiles.
pub(crate) fn session() -> Model {
    let mut m = Model::new();
    m.open = OpenConfig {
        image: true,
        media: true,
        media_mode: MediaMode::Pane,
        ..OpenConfig::default()
    };
    m.media_pane_available = true;
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let mut events = code_window(80);
    events.push(UiEvent::GridCursorGoto {
        grid: CODE_GRID,
        row: 0,
        col: 0,
    });
    events.push(UiEvent::Flush);
    let _ = update(&mut m, Msg::Redraw(events));
    m
}

fn open(m: &mut Model, surface: NativeSurface) -> Vec<Effect> {
    let msg = match surface {
        NativeSurface::Image => Msg::OpenPaths {
            paths: vec![PathBuf::from("a.png")],
        },
        NativeSurface::Media => Msg::OpenPaths {
            paths: vec![PathBuf::from("a.flac")],
        },
        _ => Msg::FeatureInvoke {
            generation: None,
            feature: "browser".to_owned(),
            verb: "open docs.rs".to_owned(),
        },
    };
    update(m, msg)
}

fn tile_open(m: &Model, surface: NativeSurface) -> bool {
    match surface {
        NativeSurface::Image => crate::update::image::viewer(m).is_some(),
        NativeSurface::Media => crate::update::media::media(m).is_some(),
        _ => crate::update::browser::browser(m).is_some(),
    }
}

/// The redraw that places the tile's window beside the code, which nvim
/// narrows to the left half.
fn tile_placed() -> Msg {
    let mut events = code_window(40);
    events.extend([
        UiEvent::GridResize {
            grid: TILE_GRID,
            width: 40,
            height: 24,
        },
        UiEvent::WinPos {
            grid: TILE_GRID,
            win: TILE_WIN,
            startrow: 0,
            startcol: 40,
            width: 40,
            height: 24,
        },
        UiEvent::GridCursorGoto {
            grid: TILE_GRID,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ]);
    Msg::Redraw(events)
}

/// The redraw nvim sends once the tile's window is closed, by any route:
/// the code takes the whole width back.
pub(crate) fn tile_closed() -> Msg {
    let mut events = vec![
        UiEvent::WinClose { grid: TILE_GRID },
        UiEvent::GridDestroy { grid: TILE_GRID },
    ];
    events.extend(code_window(80));
    events.push(UiEvent::GridCursorGoto {
        grid: CODE_GRID,
        row: 0,
        col: 0,
    });
    events.push(UiEvent::Flush);
    Msg::Redraw(events)
}

/// A redraw that settles nothing: a line of code and a flush.
pub(crate) fn unrelated_flush() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridLine {
            grid: CODE_GRID,
            row: 0,
            col_start: 0,
            cells: Vec::new(),
        },
        UiEvent::Flush,
    ])
}

fn window_opened(m: &mut Model, surface: NativeSurface, effects: &[Effect]) {
    window_opened_as(m, surface, TILE_WIN, effects);
}

fn window_opened_as(m: &mut Model, surface: NativeSurface, win: WinHandle, effects: &[Effect]) {
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow { generation, .. }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed tile asks for its window");
    let _ = update(
        m,
        Msg::NativeWindowOpened {
            generation,
            surface,
            win,
        },
    );
}

/// `surface`'s tile in a window of its own beside the code, the cursor in
/// it.
pub(crate) fn windowed(surface: NativeSurface) -> Model {
    let mut m = session();
    m.surfaces.set_layout(
        surface,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 50),
    );
    let effects = open(&mut m, surface);
    window_opened(&mut m, surface, &effects);
    let _ = update(&mut m, tile_placed());
    assert_eq!(m.focus(), Focus::Pane(surface), "{surface:?}");
    assert!(!m.holds_tile_paint(), "{surface:?}");
    m
}

pub(crate) fn press(m: &mut Model, notation: &str) -> Vec<Effect> {
    update(
        m,
        Msg::Key(Key {
            notation: notation.to_owned(),
        }),
    )
}

/// The inner sizes `effects` ask nvim for on the code window's grid.
fn code_requests(effects: &[Effect]) -> Vec<u16> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::TryResizeGrid { grid, width, .. }) if grid.0 == CODE_GRID => {
                Some(*width)
            }
            _ => None,
        })
        .collect()
}

/// Whether `effects` ask nvim to draw the code window's grid across more
/// than the half it had, `0` being the whole of the window's slot.
fn fills_the_width(effects: &[Effect]) -> bool {
    code_requests(effects)
        .iter()
        .any(|width| *width == 0 || *width > 40)
}

fn bound(effects: &[Effect]) -> Option<u64> {
    effects.iter().find_map(|effect| match effect {
        Effect::ScheduleTileSettle { after, generation } => {
            assert_eq!(*after, super::TILE_SETTLE_BOUND);
            Some(*generation)
        }
        _ => None,
    })
}

/// The redraw nvim sends once it has resized the code window's grid to
/// `width`, the answer to the request view made once the tile was gone.
fn code_resized(width: u64) -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: CODE_GRID,
            width,
            height: 24,
        },
        UiEvent::Flush,
    ])
}

/// The width `effects` ask nvim to give the code window's grid, if any.
fn code_request(effects: &[Effect]) -> Option<u16> {
    code_requests(effects).last().copied()
}

/// `q` closes each tile's window through nvim, and nothing is painted
/// until nvim reports the window gone and has drawn the code at the width
/// view asked for: the frame after the close is the code across the whole
/// width, never the tile's window standing bare and never the code at its
/// old width beside an empty half.
#[test]
fn a_tile_closed_from_its_window_paints_nothing_until_the_code_is_widened() {
    for surface in TILES {
        let mut m = windowed(surface);
        let effects = press(&mut m, "q");
        assert!(
            effects.iter().any(|e| matches!(
                e,
                Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == TILE_WIN.0
            )),
            "{surface:?}: {effects:?}"
        );
        assert!(bound(&effects).is_some(), "{surface:?}: {effects:?}");
        assert!(!tile_open(&m, surface), "{surface:?}");
        assert!(m.holds_tile_paint(), "{surface:?}: the bare window paints");
        let _ = update(&mut m, unrelated_flush());
        assert!(
            m.holds_tile_paint(),
            "{surface:?}: a flush before the close"
        );
        let effects = update(&mut m, tile_closed());
        assert!(
            fills_the_width(&effects),
            "{surface:?}: the code was not asked to fill the width: {effects:?}"
        );
        if let Some(width) = code_request(&effects).filter(|width| *width != 0) {
            assert!(
                m.holds_tile_paint(),
                "{surface:?}: the code paints at its old width"
            );
            let _ = update(&mut m, code_resized(u64::from(width)));
        }
        assert!(!m.holds_tile_paint(), "{surface:?}: the reflow is held");
    }
}

/// Under a look that frames each tile, view sizes the code window's grid
/// itself, so nvim's batch that closes the tile still carries the code at
/// its old width and view asks for the new one. Nothing paints until nvim
/// has drawn the code at that width.
#[test]
fn a_framed_close_paints_nothing_until_the_code_has_its_new_width() {
    for surface in TILES {
        let mut m = windowed(surface);
        m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
        let _ = press(&mut m, "q");
        let effects = update(
            &mut m,
            Msg::Redraw(vec![
                UiEvent::WinClose { grid: TILE_GRID },
                UiEvent::GridDestroy { grid: TILE_GRID },
                UiEvent::WinPos {
                    grid: CODE_GRID,
                    win: CODE_WIN,
                    startrow: 0,
                    startcol: 0,
                    width: 80,
                    height: 24,
                },
                UiEvent::Flush,
            ]),
        );
        let width = code_request(&effects)
            .filter(|width| *width > 40)
            .unwrap_or_else(|| panic!("{surface:?}: no widening asked: {effects:?}"));
        assert!(
            m.holds_tile_paint(),
            "{surface:?}: the code paints at its old width"
        );
        let _ = update(&mut m, unrelated_flush());
        assert!(
            m.holds_tile_paint(),
            "{surface:?}: a flush before the resize"
        );
        let _ = update(&mut m, code_resized(u64::from(width)));
        assert!(
            !m.holds_tile_paint(),
            "{surface:?}: the widened code is held"
        );
    }
}

/// A close nvim runs without closing the window (the tile's window is the
/// only one, or holds a buffer that is not the tile's) ends the hold on the
/// flush after nvim says it ran, well inside the bound.
#[test]
fn a_close_nvim_runs_without_closing_ends_the_hold_on_the_next_flush() {
    let mut m = windowed(NativeSurface::Media);
    let _ = press(&mut m, "q");
    assert!(m.holds_tile_paint());
    let _ = update(&mut m, Msg::NativeWindowClosed { win: TILE_WIN });
    assert!(m.holds_tile_paint(), "released before nvim's flush");
    let _ = update(&mut m, unrelated_flush());
    assert!(!m.holds_tile_paint(), "the hold waits for its bound");
}

/// A close of a window nvim does not show, or that view never placed,
/// starts no hold and arms no bound.
#[test]
fn a_close_of_a_window_not_on_screen_holds_nothing() {
    let mut m = session();
    super::note_close(&mut m, WinHandle(9999));
    let effects = update(&mut m, unrelated_flush());
    assert!(bound(&effects).is_none(), "{effects:?}");
    assert!(!m.holds_tile_paint());
}

/// Two closes asked in one message start one hold, which stands until
/// both are settled.
#[test]
fn two_closes_in_one_message_hold_until_both_settle() {
    let mut m = windowed(NativeSurface::Media);
    super::note_close(&mut m, CODE_WIN);
    let effects = press(&mut m, "q");
    let bounds = effects
        .iter()
        .filter(|e| matches!(e, Effect::ScheduleTileSettle { .. }))
        .count();
    assert_eq!(bounds, 1, "{effects:?}");
    let _ = update(&mut m, Msg::NativeWindowClosed { win: TILE_WIN });
    let _ = update(&mut m, unrelated_flush());
    assert!(m.holds_tile_paint(), "released with a close still owed");
    let _ = update(&mut m, Msg::NativeWindowClosed { win: CODE_WIN });
    let _ = update(&mut m, unrelated_flush());
    assert!(!m.holds_tile_paint());
}

/// A hold that starts while another stands arms no bound of its own: the
/// bound is counted from the first hold's start, and ends both.
#[test]
fn a_second_hold_never_moves_the_bound() {
    let mut m = windowed(NativeSurface::Media);
    let generation = bound(&press(&mut m, "q")).unwrap();
    let effects = update(
        &mut m,
        Msg::OpenHandedOver {
            generation: None,
            path: PathBuf::from("b.png"),
        },
    );
    assert!(bound(&effects).is_none(), "the bound moved: {effects:?}");
    assert!(m.holds_tile_paint());
    let _ = update(&mut m, Msg::TileSettleExpired { generation });
    assert!(!m.holds_tile_paint(), "the first bound ended nothing");
}

/// A second edit handed over while the first is held arms no second bound,
/// and the hold ends at the first one's bound.
#[test]
fn a_second_hand_over_while_one_is_held_keeps_the_first_bound() {
    let mut m = session();
    let generation = bound(&update(
        &mut m,
        Msg::OpenHandedOver {
            generation: None,
            path: PathBuf::from("a.png"),
        },
    ))
    .unwrap();
    let effects = update(
        &mut m,
        Msg::OpenHandedOver {
            generation: None,
            path: PathBuf::from("b.png"),
        },
    );
    assert!(bound(&effects).is_none(), "{effects:?}");
    m.dirty = false;
    let _ = update(&mut m, Msg::TileSettleExpired { generation });
    assert!(!m.holds_tile_paint());
    assert!(m.dirty, "the bound owes a frame");
}

/// The engine-wedge banner is never held behind a tile: a wedge seen while
/// a hold stands ends it.
#[test]
fn a_wedge_ends_the_hold() {
    let mut m = windowed(NativeSurface::Media);
    let _ = press(&mut m, "q");
    assert!(m.holds_tile_paint());
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: std::time::Duration::from_secs(3),
        },
    );
    assert!(!m.holds_tile_paint(), "the wedge banner is held");
    assert!(m.dirty);
}

/// An error message that comes in while a hold stands ends it, so the
/// error paints at once.
#[test]
fn an_error_message_ends_the_hold() {
    let mut m = windowed(NativeSurface::Media);
    let _ = press(&mut m, "q");
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::MsgShow {
                kind: "echo".into(),
                content: vec![(0, "said".into())],
                replace_last: false,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(m.holds_tile_paint(), "an ordinary message ended the hold");
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::MsgShow {
                kind: "emsg".into(),
                content: vec![(0, "E21: Cannot make changes".into())],
                replace_last: false,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(!m.holds_tile_paint(), "the error is held");
}

/// A tree in a window of its own closes and paints at once: its close
/// draws no frame the hold exists to skip.
#[test]
fn a_tree_close_paints_at_once() {
    const TREE_GRID: u64 = 9;
    const TREE_WIN: WinHandle = WinHandle(4242);
    let mut m = session();
    m.surfaces.set_layout(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
    );
    let toggle = || Msg::FeatureInvoke {
        generation: None,
        feature: "tree".to_string(),
        verb: "toggle".to_string(),
    };
    let effects = update(&mut m, toggle());
    window_opened_as(&mut m, NativeSurface::Tree, TREE_WIN, &effects);
    let mut events = vec![
        UiEvent::GridResize {
            grid: TREE_GRID,
            width: 30,
            height: 24,
        },
        UiEvent::WinPos {
            grid: TREE_GRID,
            win: TREE_WIN,
            startrow: 0,
            startcol: 0,
            width: 30,
            height: 24,
        },
    ];
    events.push(UiEvent::Flush);
    let _ = update(&mut m, Msg::Redraw(events));
    let effects = update(&mut m, toggle());
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == TREE_WIN.0
        )),
        "{effects:?}"
    );
    assert!(bound(&effects).is_none(), "{effects:?}");
    assert!(!m.holds_tile_paint());
}

/// A tile window nvim closes on its own (`:q` or `<C-w>c` in it, `:bd` of
/// its buffer, a plugin wiping the buffer) closes the tile in the same
/// batch that gives the code its width back, so nothing is held and the
/// code is asked to fill the width.
#[test]
fn a_tile_window_nvim_closes_reflows_the_code_in_the_same_frame() {
    for surface in TILES {
        for route in ["nvim", "<C-w>c"] {
            let mut m = windowed(surface);
            if route == "<C-w>c" {
                let mut effects = press(&mut m, "<C-w>");
                effects.extend(press(&mut m, "c"));
                assert!(
                    effects.iter().any(|e| matches!(
                        e,
                        Effect::Rpc(RpcCall::Input { notation }) if notation == "<C-w>c"
                    )),
                    "{surface:?}: {effects:?}"
                );
            }
            let effects = update(&mut m, tile_closed());
            assert!(!tile_open(&m, surface), "{surface:?} {route}");
            assert!(!m.holds_tile_paint(), "{surface:?} {route}");
            assert!(
                fills_the_width(&effects),
                "{surface:?} {route}: {effects:?}"
            );
        }
    }
}

/// A close nvim never answers paints again at the bound, and an older
/// bound ends nothing.
#[test]
fn a_close_nvim_never_answers_paints_again_at_the_bound() {
    let mut m = windowed(NativeSurface::Media);
    let generation = bound(&press(&mut m, "q")).unwrap();
    let _ = update(
        &mut m,
        Msg::TileSettleExpired {
            generation: generation.wrapping_sub(1),
        },
    );
    assert!(m.holds_tile_paint());
    m.dirty = false;
    let _ = update(&mut m, Msg::TileSettleExpired { generation });
    assert!(!m.holds_tile_paint());
    assert!(m.dirty, "the bound owes a frame");
}

/// An edit of a picture or a video nvim handed over paints nothing until
/// the window it was made in shows its own buffer again and a tile in a
/// window of its own is placed. The redraw nvim sends in between, the
/// window with the edited buffer, is never painted.
#[test]
fn an_edit_handed_over_paints_nothing_until_the_tile_is_up() {
    for (surface, path) in [
        (NativeSurface::Image, "a.png"),
        (NativeSurface::Media, "a.flac"),
    ] {
        for placement in [SurfacePlacement::Windowed, SurfacePlacement::Overlay] {
            let mut m = session();
            m.surfaces
                .set_layout(surface, SurfaceLayout::new(placement, Anchor::Right, 50));
            let what = format!("{surface:?} {placement:?}");
            let effects = update(
                &mut m,
                Msg::OpenHandedOver {
                    generation: None,
                    path: PathBuf::from(path),
                },
            );
            assert!(bound(&effects).is_some(), "{what}: {effects:?}");
            assert!(tile_open(&m, surface), "{what}");
            assert!(m.holds_tile_paint(), "{what}");
            // the edited buffer, drawn before nvim's queued callback runs
            let _ = update(&mut m, unrelated_flush());
            assert!(m.holds_tile_paint(), "{what}: the empty buffer paints");
            let _ = update(&mut m, Msg::OpenSettled { generation: None });
            assert!(m.holds_tile_paint(), "{what}: held past the redraw");
            if placement == SurfacePlacement::Windowed {
                let _ = update(&mut m, unrelated_flush());
                assert!(m.holds_tile_paint(), "{what}: the tile's window is not up");
                window_opened(&mut m, surface, &effects);
                let _ = update(&mut m, tile_placed());
            } else {
                let _ = update(&mut m, unrelated_flush());
            }
            assert!(!m.holds_tile_paint(), "{what}: the tile never painted");
        }
    }
}

/// An edit nvim handed over that opens as text holds nothing.
#[test]
fn a_hand_over_of_text_holds_nothing() {
    let mut m = session();
    let effects = update(
        &mut m,
        Msg::OpenHandedOver {
            generation: None,
            path: PathBuf::from("notes.txt"),
        },
    );
    assert!(bound(&effects).is_none(), "{effects:?}");
    assert!(!m.holds_tile_paint());
}
