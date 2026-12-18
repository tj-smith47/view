#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use super::{browser, BrowserAction, BROWSER_KEYS};
use crate::events::{UiEvent, WinHandle};
use crate::model::{DecodedImage, Focus, LiveFrame, Model};
use crate::msg::{BrowserCall, BrowserScroll, Effect, Key, MouseInput, Msg, RpcCall};
use crate::native::browser_view::{BrowseMode, BrowserConfig, HintTarget, PageRect};
use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
use crate::update::update;

const BROWSER_WIN: WinHandle = WinHandle(7373);
const BROWSER_GRID: u64 = 13;

fn model() -> Model {
    let mut m = Model::new();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    m
}

fn invoke(m: &mut Model, verb: &str) -> Vec<Effect> {
    update(
        m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "browser".to_owned(),
            verb: verb.to_owned(),
        },
    )
}

fn press(m: &mut Model, notation: &str) -> Vec<Effect> {
    update(
        m,
        Msg::Key(Key {
            notation: notation.to_owned(),
        }),
    )
}

fn started(effects: &[Effect]) -> Option<(u64, String)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Browser(BrowserCall::Start {
            generation, url, ..
        }) => Some((*generation, url.clone())),
        _ => None,
    })
}

fn stops(effects: &[Effect], generation: u64) -> bool {
    effects.iter().any(|effect| {
        matches!(effect, Effect::Browser(BrowserCall::Stop { generation: g }) if *g == generation)
    })
}

/// The browser calls among `effects`, in order.
fn calls(effects: &[Effect]) -> Vec<BrowserCall> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Browser(call) => Some(call.clone()),
            _ => None,
        })
        .collect()
}

/// `effects` when they are browser calls and nothing else.
fn only_calls(effects: &[Effect]) -> Vec<BrowserCall> {
    let calls = calls(effects);
    assert_eq!(calls.len(), effects.len(), "{effects:?}");
    calls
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
            grid: BROWSER_GRID,
            width: 40,
            height: 24,
        },
        UiEvent::WinPos {
            grid: BROWSER_GRID,
            win: BROWSER_WIN,
            startrow: 0,
            startcol: 40,
            width: 40,
            height: 24,
        },
        UiEvent::GridCursorGoto {
            grid: BROWSER_GRID,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// A floating tile open on `docs.rs`, holding the keyboard.
fn floating() -> Model {
    let mut m = model();
    let _ = invoke(&mut m, "open docs.rs");
    assert!(matches!(m.focus(), Focus::Native(_)), "{:?}", m.focus());
    m
}

/// A tile in a window of its own, placed, with the cursor inside it.
fn windowed() -> Model {
    let mut m = model();
    m.surfaces.set_layout(
        NativeSurface::Browser,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 50),
    );
    let effects = invoke(&mut m, "open docs.rs");
    let generation = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow {
                generation,
                surface: NativeSurface::Browser,
                ..
            }) => Some(*generation),
            _ => None,
        })
        .expect("a windowed tile asks for its window");
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Browser,
            win: BROWSER_WIN,
        },
    );
    let _ = update(&mut m, window_placed());
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Browser));
    m
}

fn mouse(button: &str, action: &str, row: u16, col: u16) -> Msg {
    Msg::Mouse(MouseInput {
        button: button.to_owned(),
        action: action.to_owned(),
        modifier: String::new(),
        row,
        col,
    })
}

/// Moves nvim's cursor out of the tile's window into the window beside
/// it.
fn cursor_leaves(m: &mut Model) {
    let _ = update(
        m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 2,
                width: 40,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 40,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    assert_ne!(m.focus(), Focus::Pane(NativeSurface::Browser));
}

fn stop_count(effects: &[Effect], generation: u64) -> usize {
    effects
        .iter()
        .filter(|effect| {
            matches!(effect, Effect::Browser(BrowserCall::Stop { generation: g }) if *g == generation)
        })
        .count()
}

fn navigated(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Browser(BrowserCall::Navigate { url, .. }) => Some(url.clone()),
            _ => None,
        })
        .collect()
}

/// A small float over the middle of the screen that takes the keyboard.
fn cover(m: &mut Model) {
    let state = crate::native::palette::MessageHistoryState::snapshot(&m.engine.toast_history);
    let _ = m.push_overlay(
        crate::native::geometry::OverlayBox::new(20, 20),
        crate::model::OverlayKind::MessageHistory(state),
    );
}

fn trust_prompt() -> crate::model::OverlayKind {
    crate::model::OverlayKind::Prompt(crate::native::prompt::PromptState::ai_trust_prompt(
        std::path::PathBuf::from("/p"),
        "open".to_owned(),
        "Trust?".to_owned(),
    ))
}

fn frame(seq: u64) -> LiveFrame {
    LiveFrame::new(
        900,
        seq,
        Arc::new(DecodedImage {
            id: 900,
            width: 1,
            height: 1,
            rgba: Arc::new(vec![0; 4]),
        }),
    )
}

#[test]
fn view_browser_open_with_a_url_opens_the_tile() {
    let mut m = model();
    let effects = invoke(&mut m, "open docs.rs/std");
    let (generation, url) = started(&effects).expect("the tile starts a browser");
    assert_eq!(url, "https://docs.rs/std");
    let state = browser(&m).expect("the tile is open");
    assert_eq!(state.generation(), generation);
    assert_eq!(state.url(), "https://docs.rs/std");
    assert!(matches!(m.focus(), Focus::Native(_)));
    // a second open sends the open browser elsewhere and starts nothing
    let again = invoke(&mut m, "open https://example.org");
    assert!(started(&again).is_none(), "{again:?}");
    assert!(again.iter().any(|effect| matches!(
        effect,
        Effect::Browser(BrowserCall::Navigate { generation: g, url })
            if *g == generation && url == "https://example.org"
    )));
    // the bare form and `focus` open on the home page
    let mut m = model();
    m.browser = BrowserConfig::new(true, "https://example.org/home".to_owned());
    let (_, url) = started(&invoke(&mut m, "")).unwrap();
    assert_eq!(url, "https://example.org/home");
    let mut m = model();
    let (_, url) = started(&invoke(&mut m, "focus")).unwrap();
    assert_eq!(url, "about:blank");
    // in a window of its own the window opens and takes the cursor
    let m = windowed();
    assert_eq!(browser(&m).unwrap().url(), "https://docs.rs");
}

#[test]
fn a_refused_address_opens_nothing_and_says_why() {
    let mut m = model();
    let effects = invoke(&mut m, "open javascript:alert(1)");
    assert!(started(&effects).is_none(), "{effects:?}");
    assert!(browser(&m).is_none());
    let said = notices(&m);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("javascript:"), "{said:?}");
}

#[test]
fn the_browser_turned_off_answers_every_form_with_a_notice() {
    let mut m = model();
    m.browser = BrowserConfig::new(false, "about:blank".to_owned());
    for verb in ["", "focus", "open docs.rs"] {
        let effects = invoke(&mut m, verb);
        assert!(started(&effects).is_none(), "{verb:?}: {effects:?}");
    }
    assert!(browser(&m).is_none());
    assert!(notices(&m)
        .iter()
        .all(|n| n.contains("[browser] enabled = true")));
}

#[test]
fn view_browser_close_stops_the_browser() {
    let mut m = windowed();
    let generation = browser(&m).unwrap().generation();
    let effects = invoke(&mut m, "close");
    assert!(stops(&effects, generation), "{effects:?}");
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == BROWSER_WIN.0
    )));
    assert!(browser(&m).is_none());
}

#[test]
fn i_enters_insert_and_esc_leaves_it() {
    for mut m in [floating(), windowed()] {
        assert!(press(&mut m, "i").is_empty());
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Insert);
        let effects = press(&mut m, "<Esc>");
        assert!(effects.is_empty(), "{effects:?}");
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
        assert!(browser(&m).is_some(), "<Esc> in insert closed the tile");
    }
}

#[test]
fn insert_mode_forwards_every_key_but_esc() {
    for mut m in [floating(), windowed()] {
        let generation = browser(&m).unwrap().generation();
        let _ = press(&mut m, "i");
        for key in [
            "j", "q", "i", "o", ":", "g", "<C-w>", " ", "<CR>", "<BS>", "<C-a>", "<Left>", "é",
            "<C-z>",
        ] {
            let effects = press(&mut m, key);
            assert!(!reaches_nvim(&effects), "{key} reached nvim: {effects:?}");
            assert_eq!(
                only_calls(&effects),
                vec![BrowserCall::Key {
                    generation,
                    notation: key.to_owned(),
                }],
                "{key}"
            );
            assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Insert, "{key}");
        }
        assert!(press(&mut m, "<Esc>").is_empty());
    }
}

#[test]
fn every_documented_browser_key_answers_a_real_keystroke() {
    for &(key, action, _) in BROWSER_KEYS {
        for windowed_tile in [false, true] {
            let mut m = if windowed_tile {
                windowed()
            } else {
                floating()
            };
            let place = if windowed_tile {
                "windowed"
            } else {
                "floating"
            };
            let generation = browser(&m).unwrap().generation();
            let doubled = key.len() == 2 && key.chars().all(|c| c == key.chars().next().unwrap());
            let effects = if doubled {
                let half = &key[..1];
                let first = press(&mut m, half);
                assert!(first.is_empty(), "{place} {key}: {first:?}");
                press(&mut m, half)
            } else {
                press(&mut m, key)
            };
            let sent = |call: &BrowserCall| calls(&effects).contains(call);
            match action {
                BrowserAction::Scroll(by) => assert!(
                    sent(&BrowserCall::Scroll {
                        generation,
                        by,
                        cell: None
                    }),
                    "{place} {key}: {effects:?}"
                ),
                BrowserAction::History(delta) => assert!(
                    sent(&BrowserCall::History { generation, delta }),
                    "{place} {key}: {effects:?}"
                ),
                BrowserAction::Reload => assert!(
                    sent(&BrowserCall::Reload { generation }),
                    "{place} {key}: {effects:?}"
                ),
                BrowserAction::Insert => {
                    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Insert, "{place}");
                }
                BrowserAction::Open => {
                    assert!(effects.is_empty(), "{place} {key}: {effects:?}");
                    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Address, "{place}");
                }
                BrowserAction::Yank => assert!(
                    effects.iter().any(|effect| matches!(
                        effect,
                        Effect::ClipboardWrite { lines, .. } if lines == &["https://docs.rs"]
                    )) && effects
                        .iter()
                        .any(|effect| matches!(effect, Effect::Osc52Copy { .. })),
                    "{place} {key}: {effects:?}"
                ),
                BrowserAction::Hints => {
                    assert_eq!(
                        only_calls(&effects),
                        vec![BrowserCall::Hints {
                            generation,
                            request: 1
                        }],
                        "{place} {key}"
                    );
                    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Hints, "{place}");
                }
                BrowserAction::Leave if windowed_tile => {
                    assert!(
                        effects
                            .iter()
                            .any(|e| matches!(e, Effect::Rpc(RpcCall::FocusPreviousWindow))),
                        "{place} {key}: {effects:?}"
                    );
                    assert!(browser(&m).is_some(), "{place} {key} closed the tile");
                }
                BrowserAction::Close | BrowserAction::Leave => {
                    assert!(stops(&effects, generation), "{place} {key}: {effects:?}");
                    assert!(browser(&m).is_none(), "{place} {key} left the tile open");
                }
            }
            assert!(!reaches_nvim(&effects), "{place} {key}: {effects:?}");
        }
    }
}

#[test]
fn a_key_after_a_half_typed_double_drops_the_half() {
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    assert!(press(&mut m, "g").is_empty());
    let effects = press(&mut m, "j");
    assert_eq!(
        only_calls(&effects),
        vec![BrowserCall::Scroll {
            generation,
            by: BrowserScroll::Lines(1),
            cell: None,
        }]
    );
    // the `g` was spent, so one more `g` waits again
    assert!(press(&mut m, "g").is_empty());
}

#[test]
fn a_stale_frame_is_dropped() {
    let mut m = model();
    let (first, _) = started(&invoke(&mut m, "open docs.rs")).unwrap();
    let _ = invoke(&mut m, "close");
    let (second, _) = started(&invoke(&mut m, "open docs.rs")).unwrap();
    assert_ne!(first, second);
    let _ = update(
        &mut m,
        Msg::BrowserFrame {
            generation: first,
            frame: frame(1),
        },
    );
    assert!(browser(&m).unwrap().frame().is_none(), "a stale frame drew");
    let _ = update(
        &mut m,
        Msg::BrowserPage {
            generation: first,
            url: "https://old.example".to_owned(),
            title: "Old".to_owned(),
        },
    );
    assert_eq!(browser(&m).unwrap().url(), "https://docs.rs");
    assert_eq!(browser(&m).unwrap().title(), "");
    let _ = update(
        &mut m,
        Msg::BrowserFrame {
            generation: second,
            frame: frame(2),
        },
    );
    assert_eq!(browser(&m).unwrap().frame(), Some(&frame(2)));
    let _ = update(
        &mut m,
        Msg::BrowserPage {
            generation: second,
            url: "https://docs.rs/std".to_owned(),
            title: "std".to_owned(),
        },
    );
    assert_eq!(browser(&m).unwrap().title(), "std");
    // an old browser's end closes nothing; the tile's own closes it once
    let _ = update(
        &mut m,
        Msg::BrowserEnded {
            generation: first,
            reason: "view: old".to_owned(),
        },
    );
    assert!(browser(&m).is_some());
    let ended = |m: &mut Model| {
        update(
            m,
            Msg::BrowserEnded {
                generation: second,
                reason: "view: no Chromium-family browser found".to_owned(),
            },
        )
    };
    let effects = ended(&mut m);
    assert!(!stops(&effects, second), "an ended browser was stopped");
    assert!(browser(&m).is_none());
    let _ = ended(&mut m);
    let said: Vec<String> = notices(&m)
        .into_iter()
        .filter(|n| n.contains("Chromium"))
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
}

#[test]
fn a_click_and_a_wheel_on_the_page_reach_the_page_at_their_cell() {
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    let overlay = m
        .overlays()
        .iter()
        .find(|overlay| super::is_tile(&overlay.kind))
        .unwrap();
    let rect = m.overlay_rect(overlay);
    let (row, col) = (rect.row + 1 + 3, rect.col + 1 + 4);
    let pressed = update(&mut m, mouse("left", "press", row, col));
    assert_eq!(
        only_calls(&pressed),
        vec![BrowserCall::Mouse {
            generation,
            cell: (4, 3),
            button: "left".to_owned(),
            action: "press".to_owned(),
        }]
    );
    // the release lands on the page's edge however far the pointer went
    let released = update(&mut m, mouse("left", "release", 0, 0));
    assert_eq!(
        only_calls(&released),
        vec![BrowserCall::Mouse {
            generation,
            cell: (0, 0),
            button: "left".to_owned(),
            action: "release".to_owned(),
        }]
    );
    let wheel = update(&mut m, mouse("wheel", "down", row, col));
    assert_eq!(
        only_calls(&wheel),
        vec![BrowserCall::Scroll {
            generation,
            by: BrowserScroll::Lines(3),
            cell: Some((4, 3)),
        }]
    );
    // the page starts on the first row inside the box, and the address
    // on the bottom edge belongs to the tile
    let first = update(&mut m, mouse("left", "press", rect.row + 1, col));
    assert!(
        calls(&first)
            .iter()
            .any(|call| matches!(call, BrowserCall::Mouse { cell: (4, 0), .. })),
        "{first:?}"
    );
    let _ = update(&mut m, mouse("left", "release", rect.row + 1, col));
    let on_address = update(
        &mut m,
        mouse("left", "press", rect.row + rect.height - 1, col),
    );
    assert!(
        !on_address
            .iter()
            .any(|effect| matches!(effect, Effect::Browser(_))),
        "{on_address:?}"
    );
}

#[test]
fn every_reattach_keeps_a_floating_tile_and_a_branch_closes_it() {
    use crate::msg::Reattached;
    for leave in [Reattached::Restart, Reattached::Connect, Reattached::Detach] {
        let mut m = floating();
        let generation = browser(&m).unwrap().generation();
        let effects = crate::update::prepare_reattach_after(&mut m, leave);
        assert!(!stops(&effects, generation), "{leave:?}: {effects:?}");
        assert_eq!(browser(&m).map(|s| s.generation()), Some(generation));
    }
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    let effects = crate::update::prepare_branch(&mut m);
    assert!(stops(&effects, generation), "{effects:?}");
    assert!(browser(&m).is_none());
}

#[test]
fn o_types_an_address_on_the_edge_and_cr_opens_it_whole() {
    for mut m in [floating(), windowed()] {
        let generation = browser(&m).unwrap().generation();
        let mut effects = press(&mut m, "o");
        for key in [
            "e", "x", ".", "c", "o", "/", "a", "<Bar>", "!", "t", "\"", "q", "<Space>", "z",
        ] {
            effects.extend(press(&mut m, key));
        }
        assert_eq!(browser(&m).unwrap().typed(), "ex.co/a|!t\"q z");
        effects.extend(press(&mut m, "<CR>"));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Rpc(_))),
            "the address went through nvim: {effects:?}"
        );
        assert_eq!(
            calls(&effects),
            vec![BrowserCall::Navigate {
                generation,
                url: "https://ex.co/a|!t\"q%20z".to_owned(),
            }]
        );
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
        assert_eq!(browser(&m).unwrap().url(), "https://ex.co/a|!t\"q%20z");
    }
}

#[test]
fn a_pasted_address_is_taken_whole_and_esc_drops_it() {
    for mut m in [floating(), windowed()] {
        let _ = press(&mut m, "o");
        let pasted = update(
            &mut m,
            Msg::Paste("https://example.com/a|b\"c\n".to_owned()),
        );
        assert!(pasted.is_empty(), "{pasted:?}");
        let effects = press(&mut m, "<CR>");
        assert_eq!(navigated(&effects), ["https://example.com/a|b\"c"]);
        // `<Esc>` drops what was typed and keeps the tile open
        let _ = press(&mut m, "o");
        let _ = press(&mut m, "x");
        let effects = press(&mut m, "<Esc>");
        assert!(effects.is_empty(), "{effects:?}");
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
        assert_eq!(browser(&m).unwrap().url(), "https://example.com/a|b\"c");
        // a refused address opens nothing, says why, and leaves the mode
        let _ = press(&mut m, "o");
        let _ = update(&mut m, Msg::Paste("file:///etc/passwd".to_owned()));
        let effects = press(&mut m, "<CR>");
        assert!(navigated(&effects).is_empty(), "{effects:?}");
        assert!(
            notices(&m).iter().any(|n| n.contains("file:")),
            "{:?} {effects:?}",
            notices(&m)
        );
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    }
}

#[test]
fn a_paste_in_insert_mode_reaches_the_page_as_text() {
    for mut m in [floating(), windowed()] {
        let generation = browser(&m).unwrap().generation();
        let _ = press(&mut m, "i");
        let effects = update(&mut m, Msg::Paste("two words\nand a line".to_owned()));
        assert_eq!(
            only_calls(&effects),
            vec![BrowserCall::Text {
                generation,
                text: "two words\nand a line".to_owned(),
            }]
        );
        assert!(notices(&m).is_empty(), "{:?}", notices(&m));
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Insert);
    }
}

#[test]
fn ctrl_z_in_insert_mode_goes_to_the_page() {
    for mut m in [floating(), windowed()] {
        let generation = browser(&m).unwrap().generation();
        let _ = press(&mut m, "i");
        let effects = press(&mut m, "<C-z>");
        assert_eq!(
            only_calls(&effects),
            vec![BrowserCall::Key {
                generation,
                notation: "<C-z>".to_owned(),
            }]
        );
    }
}

#[test]
fn esc_after_a_half_typed_double_drops_only_the_half() {
    for mut m in [floating(), windowed()] {
        for half in ["g", "y"] {
            assert!(press(&mut m, half).is_empty());
            let effects = press(&mut m, "<Esc>");
            assert!(effects.is_empty(), "{half}: {effects:?}");
            assert!(browser(&m).is_some(), "{half} then <Esc> closed the tile");
            // nothing is held after it
            let effects = press(&mut m, "g");
            assert!(effects.is_empty(), "{effects:?}");
            let _ = press(&mut m, "<Esc>");
        }
    }
}

#[test]
fn y_then_g_drops_the_y_and_waits_on_the_g() {
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    assert!(press(&mut m, "y").is_empty());
    assert!(press(&mut m, "g").is_empty());
    let effects = press(&mut m, "g");
    assert_eq!(
        only_calls(&effects),
        vec![BrowserCall::Scroll {
            generation,
            by: BrowserScroll::Top,
            cell: None,
        }]
    );
}

#[test]
fn a_window_chord_after_a_half_typed_double_is_the_windows() {
    let mut m = windowed();
    let width = m.surfaces.layout(NativeSurface::Browser).size;
    assert!(press(&mut m, "g").is_empty());
    let _ = press(&mut m, "<C-w>");
    let effects = press(&mut m, ">");
    assert_ne!(
        m.surfaces.layout(NativeSurface::Browser).size,
        width,
        "{effects:?}"
    );
    assert!(
        !calls(&effects)
            .iter()
            .any(|call| matches!(call, BrowserCall::Scroll { .. })),
        "{effects:?}"
    );
    assert!(browser(&m).is_some());
    // the `g` was dropped, so `g` alone waits again
    assert!(press(&mut m, "g").is_empty());
}

#[test]
fn a_press_on_a_windowed_page_moves_the_keyboard_to_the_tile() {
    let mut m = windowed();
    let generation = browser(&m).unwrap().generation();
    cursor_leaves(&mut m);
    let area = super::page_area(&m).unwrap();
    let effects = update(&mut m, mouse("left", "press", area.row + 1, area.col + 2));
    assert!(
        calls(&effects).contains(&BrowserCall::Mouse {
            generation,
            cell: (2, 1),
            button: "left".to_owned(),
            action: "press".to_owned(),
        }),
        "{effects:?}"
    );
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow {
                surface: NativeSurface::Browser,
                enter: true,
                ..
            })
        )),
        "{effects:?}"
    );
    // a tile already holding the keyboard is not entered again
    let mut m = windowed();
    let effects = update(&mut m, mouse("left", "press", area.row + 1, area.col + 2));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::OpenNativeWindow { .. }))),
        "{effects:?}"
    );
}

#[test]
fn a_press_on_a_floating_page_under_another_float_raises_the_tile() {
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    cover(&mut m);
    assert!(!matches!(
        m.focused_overlay().map(|o| &o.kind),
        Some(crate::model::OverlayKind::Browser(_))
    ));
    let area = super::page_area(&m).unwrap();
    let effects = update(&mut m, mouse("left", "press", area.row, area.col));
    assert!(
        calls(&effects).contains(&BrowserCall::Mouse {
            generation,
            cell: (0, 0),
            button: "left".to_owned(),
            action: "press".to_owned(),
        }),
        "{effects:?}"
    );
    assert!(matches!(
        m.focused_overlay().map(|o| &o.kind),
        Some(crate::model::OverlayKind::Browser(_))
    ));
    assert!(browser(&m).unwrap().pressed(), "the press was forgotten");
    // under a prompt, the raised tile stays beneath it
    let mut m = floating();
    cover(&mut m);
    let _ = m.push_overlay(
        crate::native::geometry::OverlayBox::new(20, 20),
        trust_prompt(),
    );
    let _ = update(&mut m, mouse("left", "press", area.row, area.col));
    let kinds: Vec<_> = m.overlays().iter().map(|o| &o.kind).collect();
    assert!(
        matches!(
            kinds[..],
            [
                ..,
                crate::model::OverlayKind::Browser(_),
                crate::model::OverlayKind::Prompt(_)
            ]
        ),
        "{kinds:?}"
    );
}

#[test]
fn a_float_over_the_page_takes_the_click() {
    for mut m in [floating(), windowed()] {
        cover(&mut m);
        let covered = m
            .overlays()
            .last()
            .map(|overlay| m.overlay_rect(overlay))
            .unwrap();
        let area = super::page_area(&m).unwrap();
        let (row, col) = (covered.row + 1, covered.col.max(area.col) + 1);
        assert!(area.contains(row, col));
        let effects = update(&mut m, mouse("left", "press", row, col));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Browser(_))),
            "{effects:?}"
        );
    }
}

#[test]
fn a_terminal_resize_tells_the_browser_the_new_size() {
    for mut m in [floating(), windowed()] {
        let generation = browser(&m).unwrap().generation();
        let effects = update(
            &mut m,
            Msg::Resized {
                width: 120,
                height: 40,
            },
        );
        let (page, frame, cells) = super::sizes(&m);
        assert_ne!(page, (0, 0));
        assert_ne!(frame, (0, 0));
        assert_ne!(cells, (0, 0));
        let resized: Vec<_> = calls(&effects)
            .into_iter()
            .filter(|call| matches!(call, BrowserCall::Resize { .. }))
            .collect();
        if m.surfaces.windowed(NativeSurface::Browser) {
            // the window keeps its size until nvim lays it out again
            assert!(resized.is_empty(), "{effects:?}");
        } else {
            assert_eq!(
                resized,
                vec![BrowserCall::Resize {
                    generation,
                    page,
                    frame,
                    cells,
                    fps: None,
                }]
            );
        }
        let again = update(
            &mut m,
            Msg::Resized {
                width: 120,
                height: 40,
            },
        );
        assert!(
            !calls(&again)
                .iter()
                .any(|call| matches!(call, BrowserCall::Resize { .. })),
            "{again:?}"
        );
    }
}

#[test]
fn a_resize_is_sent_when_only_the_cells_change() {
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    let (page, frame, cells) = super::sizes(&m);
    assert!(super::resize(&mut m).is_none(), "the size it was last told");
    // the browser was last told these pixels over one column more, the
    // way a picture held to the medium's cap keeps its pixels while the
    // tile's cells change
    let _ = super::browser_mut(&mut m)
        .unwrap()
        .note_size(page, frame, (cells.0 + 1, cells.1));
    let Some(Effect::Browser(call)) = super::resize(&mut m) else {
        panic!("no resize when the cells changed");
    };
    assert_eq!(
        call,
        BrowserCall::Resize {
            generation,
            page,
            frame,
            cells,
            fps: None,
        }
    );
    assert!(super::resize(&mut m).is_none());
}

/// A terminal slow to take live pictures holds the page to the rate it
/// takes them at, told on the message that says so, and a fast one lets
/// the page go at any rate again.
#[test]
fn a_slow_terminal_holds_the_page_to_the_rate_it_takes_frames_at() {
    let mut m = floating();
    let rates = |effects: &[Effect]| -> Vec<Option<u32>> {
        calls(effects)
            .into_iter()
            .filter_map(|call| match call {
                BrowserCall::Resize { fps, .. } => Some(fps),
                _ => None,
            })
            .collect()
    };
    let effects = update(&mut m, Msg::LiveRate(Some(3)));
    assert_eq!(rates(&effects), [Some(3)], "{effects:?}");
    let effects = update(&mut m, Msg::LiveRate(Some(3)));
    assert!(rates(&effects).is_empty(), "{effects:?}");
    let effects = update(&mut m, Msg::LiveRate(None));
    assert_eq!(rates(&effects), [None], "{effects:?}");
}

/// The sizes the tile's `Start` carries under `caps` in a 120 by 40
/// terminal, where the floating tile's page stands in 82 by 26 cells.
fn start_sizes(caps: crate::model::TermCaps) -> ((u32, u32), (u32, u32), (u16, u16)) {
    let mut m = Model::new();
    m.caps = caps;
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 120,
            height: 40,
        },
    );
    let effects = invoke(&mut m, "open https://example.com/");
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Browser(BrowserCall::Start {
                page, frame, cells, ..
            }) => Some((*page, *frame, *cells)),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_terminal_without_pictures_lays_the_page_out_at_a_real_size() {
    let (page, frame, cells) = start_sizes(crate::model::TermCaps::default());
    assert_eq!(cells, (82, 26));
    assert_eq!(
        frame,
        (82, 52),
        "half blocks: one pixel a column, two a row"
    );
    assert_eq!(page, (820, 520), "ten by twenty pixels a cell");
    let reported = crate::model::TermCaps::default().with_cell_px(Some((9, 18)));
    let (page, frame, _) = start_sizes(reported);
    assert_eq!(frame, (82, 52));
    assert_eq!(page, (738, 468), "the cell the terminal reports");
}

#[test]
fn a_half_block_page_takes_the_frames_shape_whatever_cell_the_terminal_reports() {
    for cell in [(8, 17), (10, 22)] {
        let caps = crate::model::TermCaps::default().with_cell_px(Some(cell));
        let (page, frame, cells) = start_sizes(caps);
        let (cols, rows) = (u32::from(cells.0), u32::from(cells.1));
        assert_eq!(frame, (cols, rows * 2), "{cell:?}");
        assert_eq!(page.0, cols * cell.0, "{cell:?}");
        let ratio = |(w, h): (u32, u32)| f64::from(w) / f64::from(h);
        assert!(
            (ratio(page) - ratio(frame)).abs() < 0.01,
            "{cell:?} {page:?} {frame:?}"
        );
        // the frame the browser sends is the page fitted into `frame`, and
        // the tile draws it centred: the columns it leaves on each side
        let drawn =
            (u64::from(page.0) * u64::from(frame.1) / u64::from(page.1)).min(u64::from(frame.0));
        let margin = (f64::from(cols) - drawn as f64) / 2.0;
        assert!(margin.abs() < 1.0, "{cell:?}: {margin} columns of margin");
        // a hint at the page's left edge stands in the first column
        let mut state =
            crate::native::browser_view::BrowserState::open("https://example.com/".to_owned());
        let _ = state.note_size(page, frame, cells);
        let _ = state.begin_hints();
        assert_eq!(
            state.take_hints(vec![HintTarget::new(0, PageRect::new(0, 100, 20, 20))]),
            1
        );
        assert_eq!(state.shown_hints()[0].col, 0, "{cell:?}");
        // a click in the last column goes to the middle of that column's
        // share of the page, and the page drawn there is within one cell
        // of the page's right edge
        let per = f64::from(page.0) / f64::from(cols);
        let clicked = (f64::from(cols) - 0.5) * per;
        let shown = (f64::from(cols) - 0.5 - margin) * f64::from(page.0) / drawn as f64;
        assert!(
            (clicked - shown).abs() <= per,
            "{cell:?}: {clicked} against {shown}"
        );
        assert!(f64::from(page.0) - clicked <= per, "{cell:?}");
    }
}

#[test]
fn a_terminal_with_pictures_draws_frames_at_its_capped_size_over_the_full_page() {
    let caps = crate::model::TermCaps::default()
        .with_kitty_graphics(true)
        .with_cell_px(Some((20, 40)));
    let (page, frame, cells) = start_sizes(caps);
    assert_eq!(cells, (82, 26));
    assert_eq!(
        page,
        (82 * 20, 26 * 40),
        "under the page cap: the full page"
    );
    assert!(
        u64::from(frame.0) * u64::from(frame.1) <= crate::model::MAX_LIVE_PIXELS,
        "{frame:?}"
    );
    assert!(frame.0 < page.0 && frame.1 < page.1, "{frame:?} {page:?}");
    let ratio = |(w, h): (u32, u32)| f64::from(w) / f64::from(h);
    assert!((ratio(frame) - ratio(page)).abs() < 0.01, "one shape");
    // the shape holds past both caps: a cell large enough that the page is
    // capped too, and the larger cap of pictures sent as files
    for cell in [None, Some((8, 17)), Some((40, 80))] {
        for files in [false, true] {
            let caps = crate::model::TermCaps::default()
                .with_kitty_graphics(true)
                .with_picture_files(files)
                .with_cell_px(cell);
            let (page, frame, _) = start_sizes(caps);
            assert!(
                (ratio(frame) - ratio(page)).abs() < 0.01,
                "{cell:?} {files}: {page:?} {frame:?}"
            );
        }
    }
}

#[test]
fn nvim_closing_the_tiles_window_stops_the_browser_once() {
    let mut m = windowed();
    let generation = browser(&m).unwrap().generation();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: BROWSER_GRID },
            UiEvent::GridDestroy { grid: BROWSER_GRID },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(stop_count(&effects, generation), 1, "{effects:?}");
    assert!(browser(&m).is_none());
    let later = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: BROWSER_GRID },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(stop_count(&later, generation), 0, "{later:?}");
}

#[test]
fn a_restart_keeps_a_windowed_tile_and_reopens_its_window() {
    let mut m = windowed();
    let generation = browser(&m).unwrap().generation();
    let closed = crate::update::forget_native_windows(&mut m);
    assert_eq!(stop_count(&closed, generation), 0, "{closed:?}");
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
                surface: NativeSurface::Browser,
                ..
            })
        )),
        "{reopened:?}"
    );
    assert!(started(&reopened).is_none(), "{reopened:?}");
    assert_eq!(browser(&m).map(|s| s.generation()), Some(generation));
}

#[test]
fn a_connect_keeps_the_two_floating_tiles_in_their_order() {
    use crate::model::OverlayKind;
    let order = |m: &Model| -> Vec<&'static str> {
        m.overlays()
            .iter()
            .filter_map(|overlay| match overlay.kind {
                OverlayKind::Media(_) => Some("media"),
                OverlayKind::Browser(_) => Some("browser"),
                _ => None,
            })
            .collect()
    };
    let media = || {
        OverlayKind::Media(
            crate::native::media_view::MediaViewState::open(vec![std::path::PathBuf::from(
                "a.flac",
            )])
            .unwrap(),
        )
    };
    // the browser under the media tile
    let mut m = floating();
    let _ = m.push_overlay(crate::native::geometry::OverlayBox::new(50, 50), media());
    assert_eq!(order(&m), ["browser", "media"]);
    let _ = crate::update::prepare_reattach_after(&mut m, crate::msg::Reattached::Connect);
    assert_eq!(order(&m), ["browser", "media"]);
    // and over it
    let mut m = model();
    let _ = m.push_overlay(crate::native::geometry::OverlayBox::new(50, 50), media());
    let _ = invoke(&mut m, "open docs.rs");
    assert_eq!(order(&m), ["media", "browser"]);
    let _ = crate::update::prepare_reattach_after(&mut m, crate::msg::Reattached::Connect);
    assert_eq!(order(&m), ["media", "browser"]);
}

#[test]
fn ended_on_a_windowed_tile_closes_its_window() {
    let mut m = windowed();
    let generation = browser(&m).unwrap().generation();
    let effects = update(
        &mut m,
        Msg::BrowserEnded {
            generation,
            reason: "view: gone".to_owned(),
        },
    );
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == BROWSER_WIN.0
        )),
        "{effects:?}"
    );
    assert_eq!(stop_count(&effects, generation), 0);
    assert!(browser(&m).is_none());
}

#[test]
fn focus_keeps_the_tile_under_a_topmost_prompt() {
    let mut m = floating();
    let _ = m.push_overlay(
        crate::native::geometry::OverlayBox::new(20, 20),
        trust_prompt(),
    );
    let _ = invoke(&mut m, "focus");
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(crate::model::OverlayKind::Prompt(_))
    ));
    assert!(browser(&m).is_some());
}

/// Targets for `rects`, each named by its place in the list.
fn targets(rects: Vec<PageRect>) -> Vec<HintTarget> {
    rects
        .into_iter()
        .enumerate()
        .map(|(element, rect)| HintTarget::new(element, rect))
        .collect()
}

/// Presses `f` and answers it with `rects`, returning the generation.
fn hinted(m: &mut Model, rects: Vec<PageRect>) -> u64 {
    let effects = press(m, "f");
    let [BrowserCall::Hints {
        generation,
        request,
    }] = only_calls(&effects)[..]
    else {
        panic!("f asked for no hints: {effects:?}");
    };
    let _ = update(
        m,
        Msg::BrowserHints {
            generation,
            request,
            hints: Some(targets(rects)),
        },
    );
    generation
}

/// The labels the tile draws, in the order they stand.
fn labels(m: &Model) -> Vec<String> {
    browser(m)
        .unwrap()
        .shown_hints()
        .into_iter()
        .map(|mark| mark.label)
        .collect()
}

/// The elements `effects` click, by their place in the page's answer.
fn clicks(effects: &[Effect]) -> Vec<usize> {
    calls(effects)
        .into_iter()
        .filter_map(|call| match call {
            BrowserCall::Click { element, .. } => Some(element),
            _ => None,
        })
        .collect()
}

/// Whether `effects` tell the browser hint mode ended.
fn hints_ended(effects: &[Effect]) -> bool {
    calls(effects)
        .iter()
        .any(|call| matches!(call, BrowserCall::HintsEnded { .. }))
}

#[test]
fn f_labels_the_page_in_reading_order_and_a_typed_label_clicks_its_centre() {
    for windowed_tile in [false, true] {
        let mut m = if windowed_tile {
            windowed()
        } else {
            floating()
        };
        // page pixels: ten a column and twenty a row
        let rects = vec![
            PageRect::new(200, 200, 40, 40),
            PageRect::new(20, 200, 20, 20),
            PageRect::new(100, 0, 40, 20),
        ];
        let generation = hinted(&mut m, rects);
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Hints);
        assert_eq!(labels(&m), ["a", "s", "d"], "windowed {windowed_tile}");
        let marks = browser(&m).unwrap().shown_hints();
        assert!(marks[0].row < marks[1].row, "{marks:?}");
        assert!(marks[1].col < marks[2].col, "{marks:?}");
        let request = browser(&m).unwrap().hint_request();
        let effects = press(&mut m, "s");
        assert_eq!(
            only_calls(&effects),
            vec![
                BrowserCall::Click {
                    generation,
                    request,
                    element: 1,
                },
                BrowserCall::HintsEnded { generation },
            ],
            "the second in reading order, and then the end of hint mode"
        );
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
        assert!(labels(&m).is_empty());
        assert!(!reaches_nvim(&effects));
    }
}

#[test]
fn typing_narrows_the_labels_and_bs_takes_a_key_back() {
    let mut m = floating();
    let rects: Vec<PageRect> = (0..10).map(|i| PageRect::new(i * 3, 0, 2, 2)).collect();
    let _ = hinted(&mut m, rects);
    assert_eq!(labels(&m).len(), 10);
    assert!(press(&mut m, "a").is_empty());
    assert_eq!(labels(&m).len(), 9, "every label but sa");
    assert!(labels(&m).iter().all(|label| label.len() == 1));
    assert!(press(&mut m, "<BS>").is_empty());
    assert_eq!(labels(&m).len(), 10);
    assert!(press(&mut m, "S").is_empty(), "upper case reads as lower");
    assert_eq!(labels(&m), ["a"]);
    assert_eq!(clicks(&press(&mut m, "a")), [9]);
}

#[test]
fn a_key_no_label_goes_on_with_and_esc_leave_hint_mode_without_a_click() {
    // a scroll key is among the keys no label goes on with
    for key in ["x", "<CR>", "<Esc>", "<C-a>", "q", "<C-d>", "<C-u>", "G"] {
        let mut m = floating();
        let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
        m.dirty = false;
        let effects = press(&mut m, key);
        assert!(clicks(&effects).is_empty(), "{key}: {effects:?}");
        assert!(hints_ended(&effects), "{key}: {effects:?}");
        assert!(m.dirty, "{key}: the labels are painted away");
        assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal, "{key}");
        assert!(labels(&m).is_empty(), "{key}");
    }
}

#[test]
fn a_stale_or_late_hint_answer_is_dropped() {
    let mut m = floating();
    let effects = press(&mut m, "f");
    let [BrowserCall::Hints {
        generation,
        request: first,
    }] = only_calls(&effects)[..]
    else {
        panic!("{effects:?}");
    };
    let answer = |generation, request| Msg::BrowserHints {
        generation,
        request,
        hints: Some(targets(vec![PageRect::new(0, 0, 9, 9)])),
    };
    let _ = update(&mut m, answer(generation + 1, first));
    assert!(labels(&m).is_empty(), "another browser's answer");
    let _ = press(&mut m, "<Esc>");
    let _ = update(&mut m, answer(generation, first));
    assert!(labels(&m).is_empty(), "an answer after hint mode was left");
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    let _ = press(&mut m, "f");
    let _ = update(&mut m, answer(generation, first));
    assert!(labels(&m).is_empty(), "the answer to a replaced request");
    let _ = update(&mut m, answer(generation, first + 1));
    assert_eq!(labels(&m), ["a"]);
}

#[test]
fn a_page_with_nothing_to_label_leaves_hint_mode_and_says_so() {
    let mut m = floating();
    let _ = hinted(&mut m, Vec::new());
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(
        notices(&m).iter().any(|n| n.contains("no link")),
        "{:?}",
        notices(&m)
    );
}

#[test]
fn a_navigation_or_a_resize_clears_the_hints() {
    let mut m = floating();
    let generation = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let _ = update(
        &mut m,
        Msg::BrowserPage {
            generation,
            url: "https://docs.rs/std".to_owned(),
            title: "std".to_owned(),
        },
    );
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(labels(&m).is_empty());

    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let _ = update(
        &mut m,
        Msg::BrowserPage {
            generation,
            url: "https://docs.rs/std".to_owned(),
            title: "std, retitled".to_owned(),
        },
    );
    assert_eq!(labels(&m), ["a"], "a new title on the same page keeps them");
    let _ = update(
        &mut m,
        Msg::BrowserFrame {
            generation,
            frame: frame(7),
        },
    );
    assert_eq!(labels(&m), ["a"], "a new frame of the same page keeps them");
    let _ = invoke(&mut m, "open rust-lang.org");
    assert!(labels(&m).is_empty(), "an open clears them");

    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 100,
            height: 30,
        },
    );
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(labels(&m).is_empty());
}

#[test]
fn colon_and_window_commands_read_as_in_normal_mode_while_labels_stand() {
    // in nvim's normal mode a `:` opens its command line from the tile
    let mut m = floating();
    m.engine.mode.current = "normal".to_owned();
    assert!(reaches_nvim(&press(&mut m, ":")), "the premise");
    let mut m = floating();
    m.engine.mode.current = "normal".to_owned();
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let effects = press(&mut m, ":");
    assert!(reaches_nvim(&effects), "{effects:?}");
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);

    let mut m = windowed();
    let width = m.surfaces.layout(NativeSurface::Browser).size;
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let _ = press(&mut m, "<C-w>");
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    let effects = press(&mut m, ">");
    assert_ne!(
        m.surfaces.layout(NativeSurface::Browser).size,
        width,
        "{effects:?}"
    );
}

#[test]
fn a_press_on_the_page_leaves_hint_mode() {
    let mut m = floating();
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let area = super::page_area(&m).unwrap();
    m.dirty = false;
    let _ = update(&mut m, mouse("left", "press", area.row + 1, area.col + 1));
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(m.dirty, "the labels are painted away");
}

#[test]
fn a_wheel_turn_over_the_page_leaves_hint_mode() {
    for direction in ["up", "down", "left", "right"] {
        let mut m = floating();
        let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
        let area = super::page_area(&m).unwrap();
        m.dirty = false;
        let effects = update(
            &mut m,
            mouse("wheel", direction, area.row + 1, area.col + 1),
        );
        assert!(
            calls(&effects)
                .iter()
                .any(|call| matches!(call, BrowserCall::Scroll { .. })),
            "{direction}: the page still scrolls: {effects:?}"
        );
        assert!(hints_ended(&effects), "{direction}: {effects:?}");
        assert_eq!(
            browser(&m).unwrap().mode(),
            BrowseMode::Normal,
            "{direction}"
        );
        assert!(labels(&m).is_empty(), "{direction}");
        assert!(m.dirty, "{direction}: the labels are painted away");
    }
}

#[test]
fn a_page_that_could_not_be_looked_at_says_so_apart_from_an_empty_one() {
    let mut m = floating();
    let effects = press(&mut m, "f");
    let [BrowserCall::Hints {
        generation,
        request,
    }] = only_calls(&effects)[..]
    else {
        panic!("{effects:?}");
    };
    let _ = update(
        &mut m,
        Msg::BrowserHints {
            generation,
            request,
            hints: None,
        },
    );
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    let said = notices(&m);
    assert!(
        said.iter().any(|n| n.contains("could not be looked at")),
        "{said:?}"
    );
    assert!(!said.iter().any(|n| n.contains("no link")), "{said:?}");
}

#[test]
fn only_labels_the_tile_can_draw_click_and_none_drawn_says_so() {
    // a crowded row: two labels fit on the first row of the page
    let mut m = floating();
    let width = super::page_area(&m).unwrap().width;
    let row: Vec<PageRect> = (0..u32::from(width) * 2)
        .map(|i| PageRect::new(i, 0, 1, 1))
        .collect();
    let _ = hinted(&mut m, row);
    let shown = labels(&m);
    assert!(
        !shown.is_empty() && shown.len() < usize::from(width) * 2,
        "{shown:?}"
    );
    let marks = browser(&m).unwrap().shown_hints();
    assert!(marks.iter().all(|mark| mark.row == 0), "{marks:?}");
    // every label that clicks is drawn: the next label after the last
    // one shown names nothing
    let count = shown.len();
    let next = crate::native::browser_view::hint_labels(count + 1)
        .pop()
        .unwrap();
    if next.len() == shown[0].len() {
        let mut typed = Vec::new();
        for c in next.chars() {
            typed.extend(clicks(&press(&mut m, &c.to_string())));
        }
        assert!(typed.is_empty(), "{next} clicked {typed:?}");
    }

    // a tile too narrow for one label
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 3,
            height: 24,
        },
    );
    let effects = press(&mut m, "f");
    let [BrowserCall::Hints { request, .. }] = calls(&effects)[..] else {
        panic!("{effects:?}");
    };
    let many: Vec<PageRect> = (0..10).map(|i| PageRect::new(0, i, 1, 1)).collect();
    let _ = update(
        &mut m,
        Msg::BrowserHints {
            generation,
            request,
            hints: Some(targets(many)),
        },
    );
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(
        notices(&m).iter().any(|n| n.contains("no link")),
        "{:?}",
        notices(&m)
    );
}

#[test]
fn hint_mode_ends_when_the_tile_gives_up_the_keyboard() {
    // the cursor moves to another window
    let mut m = windowed();
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    m.dirty = false;
    cursor_leaves(&mut m);
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(m.dirty);

    // a press outside a windowed tile, on the window beside it
    let mut m = windowed();
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let effects = update(&mut m, mouse("left", "press", 2, 2));
    assert!(
        !calls(&effects)
            .iter()
            .any(|call| matches!(call, BrowserCall::Mouse { .. })),
        "{effects:?}"
    );
    cursor_leaves(&mut m);
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);

    // another float raised over a floating tile
    let mut m = floating();
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    cover(&mut m);
    let effects = update(&mut m, Msg::AnimTick);
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(hints_ended(&effects), "{effects:?}");
    assert!(labels(&m).is_empty());
}

#[test]
fn hint_mode_ends_across_a_connect_a_restart_and_a_rewind() {
    let mut m = floating();
    let generation = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let _ = crate::update::prepare_reattach_after(&mut m, crate::msg::Reattached::Connect);
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal);
    assert!(labels(&m).is_empty());
    let effects = update(&mut m, Msg::AnimTick);
    assert!(
        calls(&effects).contains(&BrowserCall::HintsEnded { generation }),
        "the browser is told once: {effects:?}"
    );
    assert!(!hints_ended(&update(&mut m, Msg::AnimTick)));

    let mut m = windowed();
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let _ = crate::update::forget_native_windows(&mut m);
    m.engine.forget_overlays();
    m.forget_engine_windows();
    let _ = update(
        &mut m,
        Msg::EngineRequest(crate::msg::EngineRequest::VimEnter {
            token: crate::msg::ReplyToken { msgid: 99 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    );
    assert_eq!(browser(&m).unwrap().mode(), BrowseMode::Normal, "a restart");

    let mut m = floating();
    let generation = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    let effects = crate::update::prepare_branch(&mut m);
    assert!(stops(&effects, generation), "a rewind closes the tile");
    assert!(browser(&m).is_none());
}

#[test]
fn windowed_hints_asked_before_the_first_frame_label_the_page() {
    let mut m = windowed();
    assert!(browser(&m).unwrap().frame().is_none(), "the premise");
    let _ = hinted(&mut m, vec![PageRect::new(0, 0, 9, 9)]);
    assert_eq!(labels(&m), ["a"]);
    assert_eq!(clicks(&press(&mut m, "a")), [0]);
}

#[test]
fn a_gone_element_says_so() {
    let mut m = floating();
    let generation = browser(&m).unwrap().generation();
    let _ = update(
        &mut m,
        Msg::BrowserHintGone {
            generation: generation + 1,
        },
    );
    assert!(!notices(&m)
        .iter()
        .any(|n| n.contains("nothing was clicked")));
    let _ = update(&mut m, Msg::BrowserHintGone { generation });
    assert!(
        notices(&m)
            .iter()
            .any(|n| n.contains("nothing was clicked")),
        "{:?}",
        notices(&m)
    );
}

fn colors(bg: u32) -> Msg {
    Msg::Redraw(vec![UiEvent::DefaultColorsSet {
        fg: Some(0x808080),
        bg: Some(bg),
        sp: None,
    }])
}

fn schemes(effects: &[Effect]) -> Vec<bool> {
    calls(effects)
        .into_iter()
        .filter_map(|call| match call {
            BrowserCall::Scheme { dark, .. } => Some(dark),
            _ => None,
        })
        .collect()
}

#[test]
fn the_start_carries_the_theme_and_a_change_reaches_the_open_tile_once() {
    for (bg, dark) in [(0x1e1e2e, true), (0xfafafa, false)] {
        let mut m = model();
        let _ = update(&mut m, colors(bg));
        let effects = invoke(&mut m, "open docs.rs");
        assert!(
            calls(&effects).iter().any(|call| matches!(
                call,
                BrowserCall::Start { dark: d, .. } if *d == Some(dark)
            )),
            "{bg:06x}: {effects:?}"
        );
        assert!(schemes(&effects).is_empty(), "{effects:?}");
        let flipped = if dark { 0xfafafa } else { 0x1e1e2e };
        assert_eq!(schemes(&update(&mut m, colors(flipped))), [!dark]);
        assert!(schemes(&update(&mut m, colors(flipped))).is_empty());
    }
}

#[test]
fn an_unknown_background_tells_the_page_nothing() {
    let mut m = model();
    let effects = invoke(&mut m, "open docs.rs");
    assert!(
        calls(&effects)
            .iter()
            .any(|call| matches!(call, BrowserCall::Start { dark: None, .. })),
        "{effects:?}"
    );
    assert!(schemes(&press(&mut m, "j")).is_empty());
    assert_eq!(schemes(&update(&mut m, colors(0x101010))), [true]);
}

/// The tile's `<Esc>` leaves its window at once where the user maps a
/// sequence that begins with it, and the key typed next goes to nvim once
/// nvim has answered the leave.
#[test]
fn esc_leaves_the_tile_at_once_where_a_mapping_begins_with_it() {
    let mut m = windowed();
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
    assert!(!reaches_nvim(&press(&mut m, "O")), "ahead of the leave");
    let answered =
        crate::update::hand_off::answer_newest_leave(&mut m, Some(crate::events::WinHandle(1)));
    assert!(reaches_nvim(&answered), "{answered:?}");
}
