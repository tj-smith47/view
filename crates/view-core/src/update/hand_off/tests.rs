#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::model::{Focus, Model};
use crate::msg::{Effect, Msg, RpcCall};
use crate::native::geometry::NativeSurface;
use crate::update::tile_settle::tests::{press, tile_closed, windowed, CODE_WIN, TILE_WIN};
use crate::update::update;

fn inputs(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect()
}

fn hold_bound(effects: &[Effect]) -> Option<u64> {
    effects.iter().find_map(|effect| match effect {
        Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
        _ => None,
    })
}

/// A windowed media tile left with `<Esc>`, and the keys typed behind it.
fn left_tile_typing(keys: &[&str]) -> (Model, Vec<Effect>, Vec<Effect>) {
    let mut m = windowed(NativeSurface::Media);
    let leave = press(&mut m, "<Esc>");
    let typed = keys.iter().flat_map(|key| press(&mut m, key)).collect();
    (m, leave, typed)
}

/// A leave goes to nvim as a call with its confirmation behind it, and the
/// keys typed behind it wait in view until nvim answers the confirmation,
/// then go out in the order they were typed, to the window the leave went
/// to.
#[test]
fn keys_typed_behind_a_leave_wait_for_its_answer_and_keep_their_order() {
    let (mut m, leave, typed) = left_tile_typing(&["O", "x", "<Esc>"]);
    let calls: Vec<&RpcCall> = leave
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(call) => Some(call),
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            calls[..],
            [
                RpcCall::FocusPreviousWindow,
                RpcCall::ConfirmWindowLeave { .. }
            ]
        ),
        "{leave:?}"
    );
    assert!(hold_bound(&leave).is_some(), "{leave:?}");
    assert!(
        inputs(&typed).is_empty(),
        "sent ahead of the leave: {typed:?}"
    );
    let released = super::answer_newest_leave(&mut m, Some(CODE_WIN));
    assert_eq!(inputs(&released), ["O", "x", "<Esc>"], "{released:?}");
    assert_eq!(m.focus(), Focus::Engine);
}

/// A key typed once nvim has answered goes out at once.
#[test]
fn a_key_after_the_answer_is_not_held() {
    let (mut m, _, _) = left_tile_typing(&[]);
    let _ = super::answer_newest_leave(&mut m, Some(CODE_WIN));
    assert_eq!(inputs(&press(&mut m, "j")), ["j"]);
}

/// A leave nvim never answers releases the keys at the hold's bound.
#[test]
fn a_leave_nvim_never_answers_releases_the_keys_at_the_bound() {
    let (mut m, leave, _) = left_tile_typing(&["O"]);
    let generation = hold_bound(&leave).unwrap();
    let released = update(&mut m, Msg::SubmitHoldExpired { generation });
    assert_eq!(inputs(&released), ["O"], "{released:?}");
}

/// A leave that moved nothing gives the keys typed behind it back to the
/// tile, where nvim would have put them in its scratch buffer.
#[test]
fn keys_behind_a_leave_that_moved_nothing_go_back_to_the_tile() {
    let (mut m, _, _) = left_tile_typing(&["p"]);
    let released = super::answer_newest_leave(&mut m, Some(TILE_WIN));
    assert!(inputs(&released).is_empty(), "{released:?}");
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Media));
}

/// The cursor reported in `grid`.
fn cursor_in(grid: u64) -> Msg {
    Msg::Redraw(vec![
        crate::events::UiEvent::GridCursorGoto {
            grid,
            row: 0,
            col: 0,
        },
        crate::events::UiEvent::Flush,
    ])
}

/// An answer lost to a full channel leaves nothing owed past the bound
/// its own hold ends at: the next leave's keys go out on the answer to
/// that leave.
#[test]
fn a_lost_answer_strands_no_later_leave() {
    let (mut m, leave, _) = left_tile_typing(&[]);
    let generation = hold_bound(&leave).unwrap();
    let _ = update(&mut m, Msg::SubmitHoldExpired { generation });
    let _ = update(
        &mut m,
        cursor_in(crate::update::tile_settle::tests::CODE_GRID),
    );
    let _ = update(
        &mut m,
        cursor_in(crate::update::tile_settle::tests::TILE_GRID),
    );
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Media));
    let again = press(&mut m, "<Esc>");
    assert!(hold_bound(&again).is_some(), "{again:?}");
    assert!(inputs(&press(&mut m, "O")).is_empty());
    let released = super::answer_newest_leave(&mut m, Some(CODE_WIN));
    assert_eq!(inputs(&released), ["O"], "{released:?}");
    assert!(!m.submit_hold.is_holding());
}

/// A replaced engine answers nothing the old one owed, so its attach
/// releases the keys and the next leave waits for its own answer alone.
#[test]
fn an_engine_replaced_releases_the_keys_and_forgets_what_was_owed() {
    let (mut m, _, _) = left_tile_typing(&["O"]);
    let released = update(&mut m, Msg::EngineAttached);
    assert_eq!(inputs(&released), ["O"], "{released:?}");
    assert!(!m.submit_hold.is_holding());
}

/// `q` closes the tile's window through nvim, and the keys typed behind it
/// wait for nvim's answer, so none reaches the window being closed.
#[test]
fn keys_typed_behind_a_close_wait_for_its_answer() {
    let mut m = windowed(NativeSurface::Media);
    let close = press(&mut m, "q");
    let at = |what: fn(&Effect) -> bool| close.iter().position(what);
    let closed = at(|e| matches!(e, Effect::Rpc(RpcCall::CloseNativeWindow { .. })));
    let confirmed = at(|e| matches!(e, Effect::Rpc(RpcCall::ConfirmWindowLeave { .. })));
    assert!(closed.is_some() && closed < confirmed, "{close:?}");
    assert!(inputs(&press(&mut m, "i")).is_empty());
    let _ = update(&mut m, tile_closed());
    let released = super::answer_newest_leave(&mut m, Some(CODE_WIN));
    assert_eq!(inputs(&released), ["i"], "{released:?}");
}

/// A key a leave held is drawn by nvim's own redraw: the cursor view holds
/// still stands in the window left until nvim's flush, so no glyph is
/// guessed there. A key typed after that flush is guessed as usual.
#[test]
fn a_key_a_leave_held_is_not_guessed_before_the_flush() {
    use crate::native::speculate::{fold_engine_call, SpecStamp};
    let (mut m, _, _) = left_tile_typing(&["a"]);
    m.engine.mode.current = "insert".to_string();
    let stamp = SpecStamp::new(std::time::Duration::from_millis(10));
    let released = super::answer_newest_leave(&mut m, Some(CODE_WIN));
    for effect in &released {
        if let Effect::Rpc(call) = effect {
            fold_engine_call(&mut m, call, stamp);
        }
    }
    assert_eq!(inputs(&released), ["a"]);
    assert!(m.speculate.pending().is_empty(), "a glyph in the tile");
    let _ = update(&mut m, crate::update::tile_settle::tests::unrelated_flush());
    for effect in press(&mut m, "b") {
        if let Effect::Rpc(call) = &effect {
            fold_engine_call(&mut m, call, stamp);
        }
    }
    assert!(
        !m.speculate.pending().is_empty(),
        "nothing is guessed at all"
    );
}

/// An answer to a confirmation sent before the leave that handed the
/// keyboard off read the cursor before that leave ran, so it gives the
/// window left no keys back. The leave's own answer does.
#[test]
fn an_answer_older_than_the_hand_off_settles_nothing() {
    let mut m = windowed(NativeSurface::Media);
    let earlier = m.submit_hold.next_leave();
    let _ = press(&mut m, "<Esc>");
    let _ = update(
        &mut m,
        Msg::WindowLeft {
            win: Some(TILE_WIN),
            seq: earlier,
            generation: None,
        },
    );
    assert_ne!(m.focus(), Focus::Pane(NativeSurface::Media));
    let _ = super::answer_newest_leave(&mut m, Some(TILE_WIN));
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Media));
}
