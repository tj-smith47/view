//! Live-nvim proof that `window zoom`'s second press reads nvim's own
//! report of the zoom it made, and that the second press puts the vsplit
//! back. Drives the actual `update()` dispatch against the layout reports
//! and redraw traffic a real spawned nvim sends, in the order it sends
//! them, the same path the runtime loop uses.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use view_core::model::Model;
use view_core::msg::{Effect, Msg, RpcCall};
use view_core::update::update;
use view_engine::process::{Engine, EngineConfig};

/// Drains every `RedrawReady` token until `settle` passes with none
/// arriving, bounded overall by two round trips of [`common::rpc_deadline_for`]:
/// a `:vsplit` or an `input()` answers with more than one `redraw` batch
/// (resize, win_pos, cursor_goto and flush each their own notify), so
/// stopping at the first non-empty one loses whichever of those a
/// follow-up batch still carries. Same idle-then-stop shape
/// `redraw_live.rs`'s scroll-storm drain uses.
///
/// Each `RedrawReady` comes back as the redraw it stands for, and each
/// layout report as itself, in the order nvim sent them.
fn drain(rx: &mpsc::Receiver<Msg>, pump: &view_engine::damage::DamagePump) -> Vec<Msg> {
    let mut msgs = Vec::new();
    let deadline = Instant::now() + common::rpc_deadline_for(2);
    let settle = view_test_support::host_deadline(Duration::from_millis(150));
    loop {
        if Instant::now() >= deadline {
            return msgs;
        }
        match rx.recv_timeout(settle) {
            Ok(Msg::RedrawReady) => msgs.push(Msg::Redraw(pump.take_damage())),
            Ok(msg @ Msg::LayoutReported(_)) => msgs.push(msg),
            Ok(_) => {}
            Err(_) => return msgs,
        }
    }
}

/// Feeds `model` every message [`drain`] read.
fn apply(model: &mut Model, msgs: Vec<Msg>) -> Vec<Effect> {
    msgs.into_iter()
        .flat_map(|msg| update(model, msg))
        .collect()
}

fn zoom_invoke() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "window".to_string(),
        verb: "zoom".to_string(),
    }
}

/// The second `window zoom` press puts the layout back once nvim has
/// reported the zoom it made, checked against a real `vsplit` with no
/// hand-built `WinPos` pair.
#[test]
fn a_live_vsplit_zooms_then_comes_back_on_the_second_press() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(64);
    let (pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS_MULTIGRID)
        .unwrap();
    let _ = drain(&rx, &pump);

    engine.handle.command(":vsplit").unwrap();
    let mut model = Model::new();
    let _ = update(
        &mut model,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = apply(&mut model, drain(&rx, &pump));

    let first = update(&mut model, zoom_invoke());
    let [Effect::Rpc(RpcCall::ZoomWindow {
        generation,
        restore: false,
        sizes,
    })] = first.as_slice()
    else {
        panic!("a fresh vsplit is not yet zoomed, so the first press must fill it: {first:?}");
    };
    assert!(sizes.is_empty(), "no surface is open: {sizes:?}");
    let before = engine
        .handle
        .eval_str("winwidth(1) .. ',' .. winwidth(2)")
        .unwrap();

    engine.handle.zoom_window(*generation, false, &[]).unwrap();
    let _ = apply(&mut model, drain(&rx, &pump));

    let second = update(&mut model, zoom_invoke());
    let [Effect::Rpc(RpcCall::ZoomWindow {
        generation,
        restore: true,
        sizes,
    })] = second.as_slice()
    else {
        panic!("nvim's report of its own zoom must read back as zoomed: {second:?}");
    };
    assert!(sizes.is_empty(), "no surface is open: {sizes:?}");
    engine.handle.zoom_window(*generation, true, &[]).unwrap();
    let _ = drain(&rx, &pump);
    assert_eq!(
        engine
            .handle
            .eval_str("winwidth(1) .. ',' .. winwidth(2)")
            .unwrap(),
        before,
        "the second press did not put the vsplit back"
    );
}
