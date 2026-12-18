//! `:View <feature> <verb>` resolution: the default verb, the replay
//! guard, the AI gates and every feature's verbs.

use super::ai::open_ai_trust_prompt;
use super::surfaces::{
    self, notice_ai_disabled, open_ai_panel, open_picker, toggle_ai_panel,
    toggle_notifications_stream, toggle_tree_sidebar,
};
use super::{browser, dvr, fleet, key_log, look, resize, review};
use crate::model::Model;
use crate::msg::{Effect, RpcCall};
use crate::native::mappings::FLEET_VERBS;

/// Answers one `Msg::FeatureInvoke`.
pub(super) fn feature_invoke(model: &mut Model, feature: String, verb: String) -> Vec<Effect> {
    // A bare `:View <feature>` (no verb) means "just open it":
    // resolved to the feature's own first `default_maps()` entry
    // ahead of every gate below, so a trust prompt this triggers
    // (`open_ai_trust_prompt`) carries the resolved verb into its
    // pending re-dispatch instead of the empty one that used to
    // land back here as "needs a feature and a verb".
    let verb = if verb.is_empty() && !feature.is_empty() {
        crate::native::mappings::default_maps()
            .iter()
            .find(|spec| spec.feature == feature)
            .map_or(verb, |spec| spec.verb.to_string())
    } else {
        verb
    };
    model.log_invocation(&feature, &verb);
    if !takes(&feature, &verb) {
        return usage(model, &feature);
    }
    // a replayed key or line may invoke any of them again, and its
    // source cannot be told from a person's
    if model.dvr.draining() && (feature == "review" || feature == "dvr") {
        return dvr::refuse_while_draining(model);
    }
    // `ai_enabled` gates ahead of `ai_trusted`: a feature that is
    // off has nothing to trust it for, so prompting first would ask
    // a question whose every answer is thrown away the moment the
    // disabled check runs anyway.
    if feature == "ai" && !model.ai_enabled {
        return notice_ai_disabled(model);
    }
    // the fleet is checked ahead of trust for the same reason
    if feature == "ai" && FLEET_VERBS.contains(&verb.as_str()) && !model.fleet().is_enabled() {
        return fleet::refuse_fleet_off(model);
    }
    // ahead of the trust gate for the reason `dismiss` is below: ending
    // an agent launches nothing
    if feature == "ai" && verb == "end" {
        return fleet::end_front(model);
    }
    // Ahead of the trust gate below on purpose: dismissing a crash
    // banner launches no agent and asks no permission of its own,
    // so it needs no trust decision to reach -- routing it through
    // `open_ai_trust_prompt` first would show "trust this project
    // to launch an AI agent?" for an action that launches nothing.
    if feature == "ai" && verb == "dismiss" {
        if model.ai_panel_mut().local_error.take().is_some() {
            model.dirty = true;
        }
        return Vec::new();
    }
    // the agent runs on this machine in this machine's folder, so in a
    // remote session it would read, write and run commands beside files
    // the far editor never opens; closing launches nothing
    if feature == "ai" && verb != "close" {
        if let Some(host) = model.remote.clone() {
            model.dirty = true;
            return model.engine.record_native_notice(
                format!(
                    "The agent works on this machine's files, and this session's files \
                     are on {host}, so it is off in a remote session."
                ),
                false,
            );
        }
    }
    // `ai_trusted` is plain data the bin seeded (see `Model`'s own
    // doc on the field): the pure core decides the gate from it and
    // names nothing outside itself to do so. Checked ahead of every
    // other feature below, since an untrusted project must never
    // reach whatever the `ai` feature does next.
    if feature == "ai" && !model.ai_trusted {
        return open_ai_trust_prompt(model, verb);
    }
    if feature == "ai" && verb == "toggle" {
        return toggle_ai_panel(model);
    }
    if feature == "ai" && (verb == "open" || verb == "focus") {
        return enter_ai_panel(model);
    }
    if feature == "ai" && verb == "new" {
        return fleet::new_agent(model);
    }
    if feature == "ai" && verb == "agents" {
        return fleet::open_list(model);
    }
    if feature == "ai" && verb == "close" {
        if model.agent_is_windowed() {
            return surfaces::close_windowed_agent(model);
        }
        // `close_ai_panel` itself clears `AiPanelState::focused`, at
        // the single authoritative closing point
        if model.close_ai_panel() {
            model.dirty = true;
        }
        return Vec::new();
    }
    if feature == "picker" {
        if let Some(source) = super::picker_far::source_for_verb(model, &verb) {
            return open_picker(model, source);
        }
    }
    if feature == "tree" && verb == "toggle" {
        return toggle_tree_sidebar(model);
    }
    if feature == "tree" && verb == "focus" {
        return surfaces::focus_tree(model);
    }
    if feature == "notifications" && verb == "history" {
        return toggle_notifications_stream(model);
    }
    if feature == "palette" && verb == "open" {
        // opens the cmdline exactly as a typed `:` would; nvim's own
        // `CmdlineShow` answer (`UiEvent::CmdlineShow`) is what
        // marks the model dirty and opens the windowed tile, the
        // same path a hand-typed `:` already takes
        return vec![Effect::Rpc(RpcCall::Input {
            notation: ":".to_string(),
        })];
    }
    if feature == "ui" && verb == "gaps" {
        return surfaces::toggle_gaps(model);
    }
    if feature == "ui" && verb == "cycle_surfaces" {
        return surfaces::cycle_placements(model);
    }
    if feature == "notifications" && verb == "pause" {
        // no notice of its own: raising one would push an entry onto
        // the very stack the key is freezing, and the top box's mark
        // is the feedback. The tail's `arm_top_slot` is what re-arms
        // the slot on the way back out.
        model.engine.messages.toggle_pause();
        model.dirty = true;
        return Vec::new();
    }
    if feature == "notifications" && verb == "dismiss" {
        // no notice of its own, on `pause`'s own terms above: the
        // entry leaving the stack is the feedback.
        if model.engine.messages.dismiss_newest() {
            model.dirty = true;
        }
        return Vec::new();
    }
    if feature == "window" {
        match verb.as_str() {
            "new" => return super::window_verbs::window_new(model),
            "zoom" => return super::window_verbs::window_zoom(model),
            "fit" => return super::window_verbs::window_fit(model),
            "flip" => return super::window_verbs::window_flip(model),
            "float" => return surfaces::window_float(model),
            "resize_mode" => return resize::enter(model),
            _ => {
                if let Some(destination) = tabpage_number(&verb) {
                    return surfaces::window_to_tabpage(
                        model,
                        crate::msg::TabpageDestination::Tabpage(destination),
                    );
                }
            }
        }
    }
    // The open review's own vocabulary, arriving from the
    // buffer-local mappings `RpcCall::ReviewShow` installs on the
    // file under review (and from `:View review <verb>` typed by
    // hand, which is the always-available way to answer a review
    // whose maps did not install). No trust gate: a review only
    // exists because a proposal the user has already seen raised
    // one, and deciding it launches nothing.
    if feature == "review" {
        return review::review_verb(model, &verb);
    }
    // the one form whose first token is not a feature id: the look
    // is a session-wide setting with no surface of its own, so it
    // has no registry row for the dispatch above to match
    if feature == "ui" {
        return look::invoke(model, &verb);
    }
    // `keys` names the session's whole key vocabulary and no
    // registry feature: this pure crate only records the flip on
    // the model, since restoring the previous registration and
    // reissuing the new one is engine I/O only `NativeSession`
    // (view/src/native.rs, outside this crate) can perform.
    if feature == "keys" {
        return keys_invoke(model, &verb);
    }
    if feature == "dvr" {
        return dvr::invoke(model, &verb);
    }
    if feature == "session" && verb == "detach" {
        return session_detach(model);
    }
    if feature == "browser" {
        return browser::invoke(model, &verb);
    }
    // the report reads what the launch worked out and what the session
    // has seen, which the binary keeps, so the core only asks for it
    if feature == "doctor" {
        if verb.is_empty() || verb == "open" {
            model.doctor_requested = true;
            return Vec::new();
        }
        if crate::native::mappings::DOCTOR_SECTIONS.contains(&verb.as_str()) {
            model.dirty = true;
            return model.engine.record_native_notice(
                format!(
                    "The command :View doctor shows the whole report. For one section, run \
                     `view doctor {verb}` in a shell."
                ),
                false,
            );
        }
    }
    // a bare `:View` asks for nothing, and nvim's completion for
    // `:View` lists every registered form, so the line reopened
    // with the command name puts that list one `<Tab>` away. Any
    // other unmatched pair gets the notice alone, since reopening
    // the line would replay the typo just submitted.
    if feature.is_empty() && verb.is_empty() {
        model.dirty = true;
        let mut effects = model
            .engine
            .record_native_notice(feature_invoke_notice(&feature, &verb, false), false);
        let text = format!("{} ", crate::native::mappings::COMMAND);
        // tracked as a typed line, so the keys typed on it and
        // behind its `<CR>` are read the same way
        model.submit_hold.open_line(&text);
        effects.push(Effect::Rpc(RpcCall::Input {
            notation: format!(":{text}"),
        }));
        return effects;
    }
    // no native feature has an overlay to open yet, and returning
    // nothing at all here is indistinguishable to a user from a key
    // that never registered: the entry point is answered with a
    // visible line saying it arrived and this build has nothing
    // behind it, through the same message surface every other
    // locally-originated notice uses.
    let known = crate::native::mappings::default_maps()
        .iter()
        .any(|spec| spec.feature == feature && spec.verb == verb);
    let notice = feature_invoke_notice(&feature, &verb, known);
    model.dirty = true;
    model.engine.record_native_notice(notice, false)
}

/// `:View keys log` (or a bare `:View keys`) toggles the key log and
/// `:View keys focus` enters it.
///
/// `:View keys profile [desktop|editor|auto]`: records the flip on the
/// model, with no report and no RPC of its own -- `NativeSession::follow_up`
/// (`view/src/native.rs`) watches this field through `Stage::ProfileFlip`
/// and is where the actual restore-and-reissue happens. A bare
/// `:View keys profile` sets [`Model::key_profile_report_requested`]
/// alone, since it asks what is live and changes nothing, and
/// `NativeSession` is what knows the profile and modifier to report. A word
/// it does not take changes nothing and is answered with [`usage`].
fn keys_invoke(model: &mut Model, verb: &str) -> Vec<Effect> {
    let mut words = verb.split_whitespace();
    match words.next() {
        Some("log") | None => return key_log::toggle(model),
        Some("focus") => return key_log::focus(model),
        Some("profile") => {}
        Some(_) => return usage(model, "keys"),
    }
    let profile = match words.next() {
        Some("desktop") => Some(crate::native::chords::KeyProfile::Desktop),
        Some("editor") => Some(crate::native::chords::KeyProfile::Editor),
        Some("auto") => None,
        None => {
            model.key_profile_report_requested = true;
            return Vec::new();
        }
        _ => return usage(model, "keys"),
    };
    model.key_profile_override = profile;
    Vec::new()
}

/// The notice text for a `Msg::FeatureInvoke` this build has nothing behind:
/// `known` distinguishes a registered entry point with no handler yet
/// (echoes back exactly what was invoked) from a form `:View` does not take
/// (the forms `feature` does take, from
/// [`crate::native::mappings::feature_usage`]).
pub(super) fn feature_invoke_notice(feature: &str, verb: &str, known: bool) -> String {
    if known {
        format!("No handler for {feature} {verb} in this build.")
    } else {
        crate::native::mappings::feature_usage(feature)
    }
}

/// Whether `:View` runs a form whose first word after `feature` is `verb`'s
/// own: always for a feature it does not offer, which the dispatch answers,
/// for a section word after `doctor`, which has a notice of its own, and
/// for a tabpage past the ninth. Reads the static form tables and
/// allocates nothing, since every key view holds passes through it.
fn takes(feature: &str, verb: &str) -> bool {
    let first = verb.split_whitespace().next().unwrap_or_default();
    let mut verbs = crate::native::mappings::forms()
        .filter(|(owner, _)| *owner == feature)
        .peekable();
    verbs.peek().is_none()
        || first.is_empty()
        || verbs.any(|(_, verb)| verb == first)
        || (feature == "doctor" && crate::native::mappings::DOCTOR_SECTIONS.contains(&first))
        || (feature == "window" && tabpage_number(first).is_some())
}

/// The tabpage a `to_tabpage_<N>` verb moves the window to, for every `N`
/// past the nine a key reaches as well.
fn tabpage_number(verb: &str) -> Option<u32> {
    verb.strip_prefix("to_tabpage_")?.parse().ok()
}

/// Answers a form of `feature` that `:View` cannot run with the forms
/// `feature` takes.
pub(super) fn usage(model: &mut Model, feature: &str) -> Vec<Effect> {
    model.dirty = true;
    model
        .engine
        .record_native_notice(crate::native::mappings::feature_usage(feature), false)
}

/// Opens the agent panel and gives it the keyboard, or enters its window
/// when it sits in one.
pub(super) fn enter_ai_panel(model: &mut Model) -> Vec<Effect> {
    // a windowed panel has no "entered" state of its own to
    // claim (see `Model::takes_focus_now`'s `agent_windowed`
    // arm) -- entering its window is what nvim's own cursor
    // move already does, so "open" and "focus" both reduce to
    // opening or entering the tile
    if model.agent_is_windowed() {
        return surfaces::open_windowed_agent(model);
    }
    // an explicit user invoke, unlike a `PermissionRequested`
    // auto-open (`update::ai::on_ai_event`), is the one action
    // that claims the panel's keyboard focus -- see
    // `AiPanelState::focused`'s own doc. "open" and "focus" do
    // the identical thing (open if closed, then claim focus
    // either way): "focus" exists as the name a discoverability
    // hint can point at that still reads correctly when the
    // panel is already open (an agent's own auto-open leaves it
    // unentered), where "open" would read oddly.
    let effects = open_ai_panel(model);
    // `open_ai_panel` already dirties on a push; this only adds
    // a repaint for the case it does not cover -- an
    // already-open, not-yet-entered panel (auto-opened by a
    // permission request) taking focus for the first time.
    // Re-invoking on an already-entered panel is a true no-op:
    // nothing about the paint frame depends on `focused` beyond
    // whether it is set at all.
    if !model.ai_panel().focused {
        model.dirty = true;
    }
    model.ai_panel_mut().focused = true;
    effects
}

/// `:View session detach`: a detachable session asks nvim to detach, which
/// ends view and leaves the server running; a default one says it cannot.
fn session_detach(model: &mut Model) -> Vec<Effect> {
    if model.supervision.detachable_session().is_some() {
        return vec![Effect::Rpc(RpcCall::Detach)];
    }
    model.dirty = true;
    model.engine.record_native_notice(
        crate::native::supervision::SESSION_NOT_DETACHABLE_NOTICE.to_owned(),
        false,
    )
}

#[cfg(test)]
mod tests;
