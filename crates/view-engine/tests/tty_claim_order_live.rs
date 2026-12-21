//! Live-nvim proof of when a `stdout_tty` claim covers the keys sent behind
//! it on the same connection.
//!
//! nvim takes `nvim_input` into typeahead the moment it reads it and runs
//! `nvim_ui_set_option` later, from its main loop, and its main loop reads
//! typeahead ahead of queued requests. So keys written behind the claim can
//! still run first, and an OSC 52 paste among them sends its read query
//! while no UI holds the option, which nvim drops. The claim's own reply
//! tells the sender the claim has run, and keys written from then on run
//! behind it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::mpsc;
use std::time::Instant;
use view_core::msg::Msg;
use view_engine::process::{Engine, EngineConfig};
use view_engine::ui_events::UiEvent;

/// nvim's own OSC 52 provider, installed the way `:help clipboard-osc52`
/// documents it.
const OSC52_PROVIDER: &str = "lua local o = require('vim.ui.clipboard.osc52') \
    vim.g.clipboard = { name = 'OSC 52', \
    copy = { ['+'] = o.copy('+'), ['*'] = o.copy('*') }, \
    paste = { ['+'] = o.paste('+'), ['*'] = o.paste('*') } }";

/// The read query the provider's paste sends.
const READ_QUERY: &str = "\x1b]52;c;?";

/// Sends a `"+p` behind the claim while nvim is kept from reading its
/// connection until a gate file exists, and reports whether the provider's
/// read query reached this UI. With `await_answer` the gate opens right
/// behind the claim and the paste waits for `Msg::StdoutTtyClaimed`;
/// without it the gate opens once the paste is queued, so nvim reads both
/// in one pass.
fn paste_behind_claim_reaches_the_ui(await_answer: bool) -> bool {
    let gate_dir = view_test_support::ScratchDir::new("tty-claim-gate").unwrap();
    let gate = gate_dir.path().join("open");
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine.handle.command(OSC52_PROVIDER).unwrap();
    let (tx, rx) = mpsc::sync_channel(64);
    let (pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    // the stall stands in for a host that has not scheduled nvim yet, and
    // a gate in place of a timed stall holds however long this thread is
    // parked
    let stall = format!(
        "lua while not vim.uv.fs_stat([[{}]]) do vim.uv.sleep(5) end",
        gate.display()
    );
    engine
        .handle
        .notify("nvim_command", vec![rmpv::Value::from(stall)])
        .unwrap();
    engine.handle.claim_stdout_tty().unwrap();
    let deadline = Instant::now() + common::rpc_deadline_for(2);
    if await_answer {
        std::fs::write(&gate, b"").unwrap();
        let live = engine.generation();
        let answered = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining) {
                Ok(Msg::StdoutTtyClaimed { generation }) => break Some(generation),
                // the pump signals a redraw again only once the last one's
                // damage is taken
                Ok(Msg::RedrawReady) => drop(pump.take_damage()),
                Ok(_) => {}
                Err(_) => break None,
            }
        };
        assert_eq!(answered, Some(live), "the claim's answer never arrived");
    }
    engine.handle.input("\"+p").unwrap();
    if !await_answer {
        std::fs::write(&gate, b"").unwrap();
    }

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok(Msg::RedrawReady) = rx.recv_timeout(remaining) else {
            continue;
        };
        let seen = pump.take_damage().iter().any(
            |event| matches!(event, UiEvent::UiSend { content } if content.contains(READ_QUERY)),
        );
        if seen {
            return true;
        }
    }
    false
}

#[test]
fn keys_written_behind_an_unanswered_claim_run_before_it() {
    assert!(
        !paste_behind_claim_reaches_the_ui(false),
        "nvim ran the claim ahead of keys it read in the same pass; the hold \
         view keeps until the claim is answered may no longer be needed"
    );
}

#[test]
fn keys_written_after_the_claim_is_answered_see_it() {
    assert!(
        paste_behind_claim_reaches_the_ui(true),
        "a paste sent once the claim had answered still lost its read query"
    );
}
