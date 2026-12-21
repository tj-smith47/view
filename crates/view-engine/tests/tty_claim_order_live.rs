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
//!
//! Keys typed while the config is still sourcing reach nvim before view has
//! attached at all, and wait in typeahead until `VimEnter` returns. The
//! startup hook holds `VimEnter` for up to 200 ms, until the claim view
//! sends behind its attach has run, so those keys run with the claim in
//! force too, and a key a startup prompt reads still answers that prompt.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::mpsc;
use std::time::Instant;
use view_core::msg::{EngineRequest, Msg, ReplyToken, ReplyValue};
use view_engine::process::{Engine, EngineConfig};
use view_engine::ui_events::UiEvent;
use view_engine::{DamagePump, SinkCutover};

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

/// The text the answers below carry, and its base64 spelling.
const PASTED: &str = "pasted";
const PASTED_B64: &str = "cGFzdGVk";

/// Spawns the child view launches with a config that installs the provider,
/// keeps sourcing until a gate file exists, with nvim's loop turning the way
/// a config waiting on its plugin manager keeps it, and then runs `prelude`.
/// Types `keys` while the gate is shut, opens it, and answers `VimEnter` the
/// way a session does: the reply, then the attach and the claim behind it.
/// With `attach_early` the attach goes out before the keys instead, which
/// is the attach view makes when startup outlasts its attach deadline, and
/// the only shape in which a startup prompt is shown at all: with no UI a
/// headless child answers `confirm()` with its default. Every read query
/// the provider sends is answered with [`PASTED`]. Returns whether a query
/// reached this UI, and the engine for the caller to read.
fn keys_typed_while_the_config_sources(
    prelude: &str,
    keys: &str,
    attach_early: bool,
) -> (bool, Engine) {
    let dir = view_test_support::ScratchDir::new("tty-claim-startup").unwrap();
    let gate = dir.path().join("open");
    let init = dir.path().join("init.lua");
    std::fs::write(
        &init,
        format!(
            "vim.cmd([[{OSC52_PROVIDER}]])\n\
             vim.wait(60000, function()\n\
             return vim.uv.fs_stat([[{}]]) ~= nil end, 5)\n\
             {prelude}\n",
            gate.display()
        ),
    )
    .unwrap();
    let mut engine = Engine::spawn(
        EngineConfig::isolated()
            .with_arg("-u")
            .with_arg(&init)
            .with_late_attach(80, 24),
    )
    .unwrap();
    let (tx, rx) = mpsc::sync_channel(256);
    let (pump, cutover) = engine.start_pump(tx);
    let attach = || {
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .unwrap();
    };
    if attach_early {
        attach();
    }
    engine.handle.input(keys).unwrap();
    // a request nvim answers from the read that carried the keys, so they
    // are in its typeahead before the gate opens
    engine.handle.request("nvim_get_mode", vec![]).unwrap();
    std::fs::write(&gate, b"").unwrap();

    let token = vim_enter_token(cutover, &rx, &pump);
    engine.handle.reply(token, ReplyValue::Nil).unwrap();
    if !attach_early {
        attach();
    }
    engine.handle.claim_stdout_tty().unwrap();

    let deadline = Instant::now() + common::rpc_deadline_for(2);
    let mut seen = false;
    while !seen && Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok(Msg::RedrawReady) = rx.recv_timeout(remaining) else {
            continue;
        };
        seen = pump.take_damage().iter().any(
            |event| matches!(event, UiEvent::UiSend { content } if content.contains(READ_QUERY)),
        );
    }
    if seen {
        engine
            .handle
            .ui_term_event(&format!("\x1b]52;c;{PASTED_B64}\x1b\\"))
            .unwrap();
    }
    (seen, engine)
}

/// The token of the child's `view_vim_enter` request, whether it was staged
/// before the pump started or arrives on `rx` afterwards.
fn vim_enter_token(
    cutover: SinkCutover,
    rx: &mpsc::Receiver<Msg>,
    pump: &DamagePump,
) -> ReplyToken {
    let deadline = Instant::now() + common::rpc_deadline_for(3);
    let staged = cutover.presink.into_iter().find_map(|msg| match msg {
        Msg::EngineRequest(EngineRequest::VimEnter { token, .. }) => Some(token),
        _ => None,
    });
    let token = staged.or_else(|| loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(Msg::EngineRequest(EngineRequest::VimEnter { token, .. })) => break Some(token),
            Ok(Msg::RedrawReady) => drop(pump.take_damage()),
            Ok(_) => {}
            Err(_) => break None,
        }
    });
    token.expect("the child never asked view_vim_enter")
}

/// Fails unless nvim is free to take the next key: no prompt or pending
/// wait holds its input.
fn assert_not_blocking(engine: &Engine) {
    let mode = engine.handle.request("nvim_get_mode", vec![]).unwrap();
    let blocking = mode
        .as_map()
        .and_then(|map| map.iter().find(|(key, _)| key.as_str() == Some("blocking")))
        .and_then(|(_, value)| value.as_bool());
    assert_eq!(
        blocking,
        Some(false),
        "the paste left nvim waiting at a prompt: {mode}"
    );
}

/// The buffer's lines once they hold [`PASTED`], or as they stand when the
/// deadline passes.
fn lines_once_pasted(engine: &Engine) -> String {
    let deadline = common::rpc_poll_deadline();
    loop {
        let lines = engine
            .handle
            .request(
                "nvim_exec_lua",
                vec![
                    rmpv::Value::from(
                        "return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), '\\n')",
                    ),
                    rmpv::Value::Array(vec![]),
                ],
            )
            .unwrap();
        let lines = lines.as_str().unwrap_or_default().to_owned();
        if lines.contains(PASTED) || Instant::now() >= deadline {
            return lines;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_paste_typed_while_the_config_sources_reaches_the_ui() {
    let (seen, engine) = keys_typed_while_the_config_sources("", "\"+p", false);
    assert!(
        seen,
        "a paste typed before VimEnter sent its read query while no UI held \
         stdout_tty, so nvim dropped it"
    );
    let lines = lines_once_pasted(&engine);
    assert_eq!(lines, PASTED, "the paste never completed");
    assert_not_blocking(&engine);
}

#[test]
fn a_startup_prompt_still_takes_the_key_typed_at_it() {
    let (seen, engine) = keys_typed_while_the_config_sources(
        "_G.answer = vim.fn.confirm('Continue?', '&Yes\\n&No')",
        "n\"+p",
        true,
    );
    let answer = engine
        .handle
        .request(
            "nvim_exec_lua",
            vec![
                rmpv::Value::from("return _G.answer"),
                rmpv::Value::Array(vec![]),
            ],
        )
        .unwrap();
    assert_eq!(
        answer.as_i64(),
        Some(2),
        "the prompt never read the key typed at it"
    );
    assert!(
        seen,
        "the paste typed behind the prompt's answer lost its read query"
    );
    assert_eq!(lines_once_pasted(&engine), PASTED);
    assert_not_blocking(&engine);
}

/// A UI that attaches and never claims `stdout_tty` costs startup the
/// hook's bound and nothing more. The span is read on nvim's own clock,
/// from a request answered inside the hook to the config's own `VimEnter`,
/// which runs once the hook returns.
#[test]
fn vim_enter_returns_within_the_bound_when_the_ui_never_claims() {
    let dir = view_test_support::ScratchDir::new("tty-claim-never").unwrap();
    let init = dir.path().join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('VimEnter', { callback = function()\n\
         vim.g.entered_ns = vim.uv.hrtime()\n\
         vim.g.entered_tty = vim.api.nvim_list_uis()[1].stdout_tty\n\
         end })\n",
    )
    .unwrap();
    let mut engine = Engine::spawn(
        EngineConfig::isolated()
            .with_arg("-u")
            .with_arg(&init)
            .with_late_attach(80, 24),
    )
    .unwrap();
    let (tx, rx) = mpsc::sync_channel(256);
    let (pump, cutover) = engine.start_pump(tx);
    let token = vim_enter_token(cutover, &rx, &pump);
    engine.handle.reply(token, ReplyValue::Nil).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    let lua = |chunk: &str| {
        engine
            .handle
            .request(
                "nvim_exec_lua",
                vec![rmpv::Value::from(chunk), rmpv::Value::Array(vec![])],
            )
            .unwrap()
    };
    let asked_ns = lua("return vim.uv.hrtime()").as_u64().unwrap();

    let deadline = common::rpc_poll_deadline();
    let entered = loop {
        let read = lua("return { vim.g.entered_ns, vim.g.entered_tty }");
        let fields = read.as_array().cloned().unwrap_or_default();
        if let Some(ns) = fields.first().and_then(rmpv::Value::as_u64) {
            break Some((ns, fields.get(1).and_then(rmpv::Value::as_bool)));
        }
        if Instant::now() >= deadline {
            break None;
        }
        while let Ok(msg) = rx.try_recv() {
            if matches!(msg, Msg::RedrawReady) {
                drop(pump.take_damage());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let (entered_ns, tty) = entered.expect("the config's VimEnter never ran");
    assert!(
        asked_ns < entered_ns,
        "nvim answered the clock request only after VimEnter returned"
    );
    assert_eq!(
        tty,
        Some(false),
        "VimEnter ran with no unclaimed UI attached, so the hook's wait for \
         the claim never ran"
    );
    let elapsed = std::time::Duration::from_nanos(entered_ns - asked_ns);
    assert!(
        elapsed < common::rpc_deadline_for(1) / 5,
        "VimEnter returned {elapsed:?} after the attach, so the wait for a \
         claim that never comes is not bounded"
    );
}
