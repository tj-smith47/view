//! Folds one [`AiEvent`] into the session state every agent panel reads.

use crate::model::Model;
use crate::msg::Effect;
use std::path::Path;

use crate::native::ai_event::{AgentId, AiCommand, AiEvent, PermissionOutcome};
use crate::native::ai_panel::{DiffReviewState, PermissionPrompt};
use crate::native::diff::Hunk;
use crate::native::keys::{Action, Resolved};

use super::{ai_scroll_for, reaches_past_a_panel_owner, review, scroll_ai_transcript};

/// Applies `event` to [`Model::ai_panel`].
///
/// Matched without a wildcard on purpose, the same reason the caller's own
/// `Msg::Ai` arm has none: a new `AiEvent` variant must recompile every
/// consumer of it, not silently fall through here. Every variant not yet
/// rendered (session lifecycle, diff review) is its own explicit no-op arm
/// rather than absorbed by `_`, so wiring each one later turns exactly one
/// arm from a no-op into real behavior instead of hunting for where a
/// wildcard swallowed it.
///
/// Folds unconditionally: [`Model::ai_panel`] is session state, not overlay
/// state (see that field's own doc), so a chunk streamed while the sidebar
/// is closed still has somewhere to go, and reopening the sidebar finds it
/// already there rather than dropped mid-stream.
///
/// ## The permission-overlap degrade
///
/// [`crate::native::ai_panel::AiPanelState::pending_permission`]'s own doc
/// states the invariant [`AiEvent::PermissionRequested`]'s arm branches on:
/// ACP blocks the issuing agent's own turn on the reply, so a conformant
/// agent never has two outstanding requests on one session at once, and a
/// second arriving while the slot is still held is a protocol violation,
/// not a capacity problem a queue would solve.
///
/// The reply shape for that second request is a view-side policy choice,
/// not one the wire spec dictates: `docs/acp-v1-wire-capture.md`'s
/// "Permission-overlap reply legitimacy" section found the closest
/// analogous case (a whole prompt-turn cancellation) described two
/// different ways across the upstream ACP docs -- one page mandates a
/// `RequestPermissionOutcome` `"cancelled"` result, the other's own worked
/// example shows a raw JSON-RPC error instead -- and found no page that
/// addresses this overlap case at all. A normal `Cancelled` outcome is
/// legal under every reading of the schema (the schema's
/// `RequestPermissionResponse` defines only the success shape, and
/// `"cancelled"` is its own "not granted" spelling), so it is what answers
/// the second request, never a guessed-at raw error. The pending slot and
/// its prompt are left exactly as they were: this is an answer to a
/// different request, not an answer to the one the user is still looking
/// at.
///
/// `agent` names the session `event` came from, whose conversation is the
/// one in [`Model::ai_panel`] for the length of the call. Every command
/// this sends goes back to `agent`.
pub(super) fn on_ai_event(model: &mut Model, agent: AgentId, event: AiEvent) -> Vec<Effect> {
    // Unconditional on what is on screen, matching every fold below it: the
    // panel is session state, not overlay state. This adds no frame a
    // closed panel would not already have been given -- every event that
    // reaches `agent_answered` either sets `dirty` for its own fold or
    // raises a notice that owes a paint of its own, which is what
    // `a_marker_standing_down_behind_a_closed_panel_needs_no_gate_of_its_own`
    // holds still.
    if answers_the_prompt(&event) && model.ai_panel_mut().transcript.agent_answered() {
        model.dirty = true;
    }
    match event {
        AiEvent::PermissionRequested {
            request_id,
            tool_call_id,
            title,
            tool_kind,
            options,
        } => {
            if model.ai_panel().pending_permission.is_some() {
                return vec![Effect::AiTo {
                    agent,
                    command: AiCommand::AnswerPermission {
                        request_id,
                        outcome: PermissionOutcome::Cancelled,
                    },
                }];
            }
            model.ai_panel_mut().pending_permission = Some(PermissionPrompt::new(
                request_id,
                &tool_call_id,
                title,
                tool_kind,
                options,
            ));
            model.dirty = true;
            // A parked agent's question waits on its row in the agent list.
            if agent != model.fleet().focused() {
                return Vec::new();
            }
            // a request arriving while the panel is closed must be visible
            // immediately without stealing focus, since the panel is
            // non-modal and must never redirect the engine's own
            // keystrokes on its own account -- so it opens through the
            // same insertion path the user's own `open`/`toggle` invoke
            // uses; `open_ai_panel` already never takes focus and no-ops
            // when already open, so there is nothing here that needs its
            // own focus-free variant
            return super::surfaces::open_ai_panel(model);
        }
        AiEvent::MessageChunk {
            message_id,
            text,
            from_agent,
        } => {
            let transcript = &mut model.ai_panel_mut().transcript;
            if from_agent {
                transcript.append_or_extend(
                    message_id.as_deref(),
                    &text,
                    crate::native::ai_panel::TranscriptRole::Agent,
                );
            } else {
                // An adapter that replays the user's prompt is restating
                // what the panel already put on screen at submit time, so
                // this is the one fold that can decline a chunk (see
                // `Transcript::append_user_chunk`).
                transcript.append_user_chunk(message_id.as_deref(), &text);
            }
            model.dirty = true;
        }
        AiEvent::ToolCallUpdate {
            tool_call_id,
            title,
            status,
            content,
        } => {
            let transcript = &mut model.ai_panel_mut().transcript;
            transcript.upsert_tool_call(tool_call_id, title, status, content);
            model.dirty = true;
        }
        AiEvent::PlanUpdated { entries } => {
            model.ai_panel_mut().transcript.upsert_plan(entries);
            model.dirty = true;
        }
        AiEvent::UsageUpdated { used, size, cost } => {
            model.ai_panel_mut().usage =
                Some(crate::native::ai_panel::UsageStats { used, size, cost });
            model.dirty = true;
        }
        // a turn ending is the same point past which nothing will ever
        // answer a still-open prompt as the driver's own
        // `cancel_open_permissions` settles on the wire (see that method's
        // doc); the panel side has no wire reply to send, but leaving
        // `pending_permission` set here would show a question the agent is
        // no longer waiting on an answer to
        AiEvent::TurnEnded { .. } => {
            let unread = !conversation_on_screen(model, agent);
            let panel = model.ai_panel_mut();
            panel.unread_turn = unread;
            panel.transcript.end_turn();
            let had_pending = panel.pending_permission.take().is_some();
            let was_in_flight = std::mem::take(&mut panel.turn_in_flight);
            if had_pending || was_in_flight {
                model.dirty = true;
            }
        }
        // The session dying is the same point-of-no-return `TurnEnded`'s
        // own arm settles a pending permission at, plus its own persistent
        // surface: `AiPanelState::local_error`'s own doc states why this is
        // never a transient toast on its own -- a crashed long-running
        // session is easy to miss in four seconds -- so the only thing this
        // arm ever schedules a toast for is a run in which no session has
        // reached `SessionReady` (`panel.ever_ready` still false). That is
        // the one case with no panel content yet for a user to notice the
        // banner sitting in: the agent panel may not even be open, and a
        // silent failure the first time someone tries the feature reads as
        // "nothing happened" rather than "it broke." `panel.ever_ready` is
        // reset when a prompt starts a session after the last one went
        // idle, so a later start failing gets the same notice.
        AiEvent::SessionCrashed { message } => {
            let panel = model.ai_panel_mut();
            panel.transcript.end_turn();
            panel.pending_permission = None;
            panel.turn_in_flight = false;
            let never_became_ready = !panel.ever_ready;
            // The dead session's id goes with it, so the top row and the
            // doctor stop reporting an agent that is gone.
            panel.session_id = None;
            panel.protocol_version = None;
            panel.local_error = Some(message.clone());
            model.dirty = true;
            let mut effects = abandon(model, agent);
            if never_became_ready {
                effects.extend(model.engine.record_native_notice(
                    format!("The AI agent failed to start: {message}."),
                    false,
                ));
            }
            return effects;
        }
        // The session's own recovery from whatever `local_error` recorded:
        // a session id only ever arrives once the handshake and
        // `session/new` both succeeded, which is a stronger signal that
        // the agent is working again than any timeout could be.
        AiEvent::SessionReady {
            session_id,
            agent,
            protocol_version,
        } => {
            let panel = model.ai_panel_mut();
            panel.session_id = Some(session_id);
            panel.protocol_version = Some(protocol_version);
            panel.ever_ready = true;
            let renamed = panel.agent_name != agent;
            panel.agent_name = agent;
            panel.local_error = None;
            model.dirty = true;
            // a windowed panel's tile title reads the agent's name, and
            // nvim redraws nothing on the frame edge it stands on
            let window = model
                .engine
                .grids()
                .native_window(crate::native::geometry::NativeSurface::Agent);
            if let Some(win) = window.filter(|_| renamed) {
                super::bridge::damage_frame_edges(model, win);
            }
        }
        // A proposal opens the panel's own diff review. Its hunks are
        // computed here, synchronously, from the whole-file pair the wire
        // carries (`docs/acp-v1-wire-capture.md`'s `Diff` pin has no hunk
        // list in it): the protocol hands over a before/after pair, so the
        // boundaries a user accepts one at a time are this crate's to
        // decide.
        //
        // The buffer the review writes into is resolved rather than
        // assumed: nvim owns buffer identity the same way it owns buffer
        // text, and the proposal names only a path.
        AiEvent::DiffProposed {
            request_id,
            tool_call_id,
            path,
            resolved,
            hunks,
            outside,
        } => {
            let hunks = match proposal_hunks(model, (&path, outside), hunks) {
                Ok(hunks) => hunks,
                Err(notice) => return notice,
            };
            let proposal = crate::native::fleet::HeldProposal {
                request_id,
                path: path.into_path_buf(),
                resolved,
                hunks,
                outside,
                tool_call_id: tool_call_id.into_string(),
            };
            return propose(model, agent, proposal);
        }
        AiEvent::FsReadRequested {
            request_id,
            path,
            line,
            limit,
        } => return super::ai_fs::on_read_requested(model, agent, request_id, path, line, limit),
        AiEvent::FsWriteRequested {
            request_id,
            path,
            resolved,
            content,
        } => {
            return super::ai_fs::on_write_requested(
                model,
                agent,
                request_id,
                (path, resolved.into_path_buf()),
                &content,
            )
        }
        AiEvent::ThoughtChunk { message_id, text } => {
            model.ai_panel_mut().transcript.append_or_extend(
                message_id.as_deref(),
                &text,
                crate::native::ai_panel::TranscriptRole::Thought,
            );
            model.dirty = true;
        }
        AiEvent::PermissionLocations {
            request_id,
            locations,
        } => {
            // The slot is this agent's own conversation, so a request id
            // another session also issued never reaches it.
            let slot = &mut model.ai_panel_mut().pending_permission;
            if let Some(prompt) = slot.take_if(|prompt| prompt.request_id == request_id) {
                *slot = Some(prompt.with_locations(locations));
            }
        }
    }
    Vec::new()
}

/// Whether the conversation of `agent` is on screen: it is the one in
/// front and the agent panel is open. A panel in a window is open too.
fn conversation_on_screen(model: &Model, agent: AgentId) -> bool {
    agent == model.fleet().focused() && model.ai_panel_overlay_open()
}

/// The hunks `agent`'s proposal for `path` asks the person to decide, or
/// the notice that says it changes nothing.
///
/// Nothing to decide means the proposal's "after" is what the file already
/// holds, or differs from it only by a trailing newline (see `hunk::diff`'s
/// own doc for why that is the same thing to nvim). Announced rather than
/// dropped in silence: the agent believes it changed the file, and a
/// review that never opened would otherwise look like a lost proposal.
pub(super) fn proposal_hunks(
    model: &mut Model,
    (path, outside): (&Path, bool),
    hunks: Vec<Hunk>,
) -> Result<Vec<Hunk>, Vec<Effect>> {
    if !hunks.is_empty() {
        return Ok(hunks);
    }
    let shown = model.ai_panel().display_proposed(path, outside);
    Err(no_change_notice(model, &shown))
}

/// The notice for a proposal that changes nothing in the file shown as
/// `shown`.
pub(super) fn no_change_notice(model: &mut Model, shown: &str) -> Vec<Effect> {
    model.engine.record_native_notice(
        format!("The AI agent proposed no change to {shown}. The file already matches."),
        false,
    )
}

/// Opens the review of `agent`'s proposal `request_id` to `path`, or queues
/// it behind the open one. With both review slots taken it is held for
/// `agent` until a slot frees, and announced and dropped only when `agent`
/// already holds as many as the fleet keeps.
pub(super) fn propose(
    model: &mut Model,
    agent: AgentId,
    proposal: crate::native::fleet::HeldProposal,
) -> Vec<Effect> {
    let panel = model.ai_panel_mut();
    let shown = panel.display_proposed(&proposal.path, proposal.outside);
    if panel.pending_diff.is_some() && panel.pending_diff_next.is_some() {
        return match model.fleet_mut().hold(agent, proposal) {
            Ok(()) => Vec::new(),
            Err(refused) => dropped_for_full_slots(model, agent, &refused),
        };
    }
    let generation = model.next_hidden_generation();
    let crate::native::fleet::HeldProposal {
        request_id,
        path,
        resolved,
        hunks,
        outside,
        tool_call_id,
    } = proposal;
    let review = DiffReviewState::new(request_id, path, generation, hunks)
        .with_resolved(resolved.into_path_buf())
        .with_agent(agent)
        .with_outside(outside)
        .with_tool_call(tool_call_id)
        .with_keys(model.review_keys.clone());
    model.dirty = true;
    // A review the user is part way through is never replaced out from
    // under them: the arriving proposal waits in the queued slot and opens
    // itself the moment that review ends (see
    // `update::review::promote_queued`). Only the review that is actually
    // opening binds, through the gate every bind passes -- a queued one
    // resolves and attaches when its turn comes, so nothing is subscribed
    // to a buffer whose review is not on screen.
    if model.ai_panel().pending_diff.is_some() {
        model.ai_panel_mut().pending_diff_next = Some(review);
        return model.engine.record_native_notice(
            format!("The AI agent proposed changes to {shown}, queued behind the open review."),
            false,
        );
    }
    model.ai_panel_mut().pending_diff = Some(review.waiting());
    Vec::new()
}

/// Lets go of everything the session of `agent` left waiting on the
/// editor: its queued review, the proposals it held in front or parked,
/// and its file reads and writes.
///
/// A queued proposal is unread by construction, and the session that
/// authored it is gone: opening it later would put the person in front of
/// a decision made on behalf of an agent that stopped part way through its
/// own work. Each one is discarded at the driver, so the same diff restated
/// by the agent's next process reaches the person again. The review already on
/// screen is left to the caller, since the person may be mid-decision on
/// it and every accept it can still honour is written to nvim, which needs
/// no agent at all. The queued slot is the editor's, so only a proposal of
/// this agent's own goes.
///
/// Every filesystem request left in flight owes a hold back. No answer
/// goes with them: the session those answers would cross into is gone, and
/// the hidden buffers they pin would otherwise outlive it for the rest of
/// the run.
pub(super) fn abandon(model: &mut Model, agent: AgentId) -> Vec<Effect> {
    let abandoned = model
        .ai_panel_mut()
        .pending_diff_next
        .take_if(|queued| queued.agent() == agent);
    let mut effects = super::ai_fs::on_session_ended(model, agent);
    model.fleet_mut().forget_calls(agent);
    let held = model.fleet_mut().take_held(agent);
    for (request_id, path, outside) in abandoned
        .map(|queued| (queued.request_id, queued.path, queued.outside))
        .into_iter()
        .chain(
            held.into_iter()
                .map(|held| (held.request_id, held.path, held.outside)),
        )
    {
        effects.extend(dropped_with_session(
            model,
            agent,
            request_id,
            (&path, outside),
        ));
    }
    effects
}

/// Announces a proposal of `agent`'s that found no room, and drops it at
/// that agent too, so the agent restating it later reaches the person
/// instead of being deduplicated against a proposal nobody ever saw.
pub(super) fn dropped_for_full_slots(
    model: &mut Model,
    agent: AgentId,
    refused: &crate::native::fleet::HeldProposal,
) -> Vec<Effect> {
    let shown = model
        .ai_panel()
        .display_proposed(&refused.path, refused.outside);
    let mut effects = model.engine.record_native_notice(
        format!("The AI agent proposed changes to {shown} and dropped them. Two reviews are already waiting."),
        false,
    );
    effects.push(discard(agent, refused.request_id));
    effects
}

/// Announces a proposal of `agent`'s that nobody saw before its session
/// ended, and drops it at that agent, so the same diff restated by a
/// recovered session reaches the person again.
pub(super) fn dropped_with_session(
    model: &mut Model,
    agent: AgentId,
    request_id: u64,
    (path, outside): (&Path, bool),
) -> Vec<Effect> {
    let shown = model.ai_panel().display_proposed(path, outside);
    let mut effects = model.engine.record_native_notice(
        format!(
            "The AI agent's queued changes to {shown} were dropped. The agent's session ended \
             before that review opened."
        ),
        false,
    );
    effects.push(discard(agent, request_id));
    effects
}

/// Tells `agent` to forget its proposal `request_id`.
pub(super) fn discard(agent: AgentId, request_id: u64) -> Effect {
    Effect::AiTo {
        agent,
        command: AiCommand::DiscardProposal { request_id },
    }
}

/// Whether `event` is the agent putting its own content in front of the
/// user -- which is what stands the submitted prompt's spinner back down
/// (see [`crate::native::ai_panel::Transcript::agent_answered`]).
///
/// Asked ahead of the fold rather than repeated inside the arms that
/// qualify, so no arm's own early `return` can skip it, and enumerated
/// rather than defaulted to "any event": the agent working invisibly is not
/// the agent answering. A filesystem request it makes of view, a usage
/// update, or a session going ready puts nothing on screen, and stopping the
/// spinner for one of those would take the only sign of life off the panel
/// with nothing replacing it. A `from_agent: false` chunk is the adapter
/// restating the user's own prompt, which is not the agent speaking either.
///
/// `TurnEnded` and `SessionCrashed` are absent because they stop it through
/// [`crate::native::ai_panel::Transcript::end_turn`] instead, which stops
/// every marker rather than only this one.
fn answers_the_prompt(event: &AiEvent) -> bool {
    matches!(
        event,
        AiEvent::MessageChunk {
            from_agent: true,
            ..
        } | AiEvent::ThoughtChunk { .. }
            | AiEvent::ToolCallUpdate { .. }
            | AiEvent::PlanUpdated { .. }
            | AiEvent::PermissionRequested { .. }
            | AiEvent::DiffProposed { .. }
    )
}

/// Opens the per-project AI trust confirm as the topmost overlay, the first
/// time a session's `Msg::FeatureInvoke` names the `ai` feature with
/// `model.ai_trusted` still false. `verb` is that `FeatureInvoke`'s own
/// field, carried into the prompt's `Origin` so an affirmative answer can
/// re-dispatch it (see [`crate::msg::Msg::AiTrustResolved`]'s arm).
///
/// A second `ai` invocation before the first prompt is answered replaces
/// its state in place rather than stacking a second one -- looked up by
/// kind via [`Model::ai_trust_prompt_mut`], wherever it sits in the stack,
/// not only when it is focused: a blocked-engine `Prompt` can have taken
/// focus above it in the meantime (the same "keeps its focus instead"
/// stacking rule `open_picker`'s own doc states, since a stray
/// `FeatureInvoke` racing nvim's own confirm block must not steal the
/// answer nvim is still waiting on), and a lookup keyed to focus alone
/// would miss the trust prompt sitting underneath it and stack a duplicate.
/// Only when no trust prompt exists anywhere in the stack yet does this
/// fall to the focus-based insert-beneath/push-new choice.
pub(super) fn open_ai_trust_prompt(model: &mut Model, verb: String) -> Vec<Effect> {
    use crate::model::OverlayKind;

    let message = format!(
        "Trust {} to launch an AI agent? Agents can read and write files in this project.",
        model.cwd.display()
    );
    let state =
        crate::native::prompt::PromptState::ai_trust_prompt(model.cwd.clone(), verb, message);
    if let Some(p) = model.ai_trust_prompt_mut() {
        *p = state;
        model.resize_prompt_overlays();
        model.dirty = true;
        return Vec::new();
    }
    match model.focused_overlay_mut().map(|ov| &ov.kind) {
        Some(OverlayKind::Prompt(_)) => {
            model.insert_overlay_beneath_top(state.overlay_box(), OverlayKind::Prompt(state));
        }
        _ => {
            model.push_overlay(state.overlay_box(), OverlayKind::Prompt(state));
        }
    }
    model.dirty = true;
    Vec::new()
}

/// Every key the agent panel answers while it owns the keyboard, with
/// `binding` already resolved against `[keys]` by the caller.
///
/// Lifted out of `route_key`'s own `OverlayKind::Ai` arm rather than
/// inlined there: the panel answers a pending permission request, a review
/// announcement, the transcript's scroll keys and the composer's own
/// editing keys, which is more of one surface's behaviour than a match arm
/// in the routing table should hold. The resolution stays at the call site
/// because it consumes the chord prefix, which must happen exactly once per
/// keystroke whatever the key turns out to mean.
pub(super) fn ai_panel_key(
    model: &mut Model,
    notation: &str,
    binding: Option<Resolved>,
) -> Vec<Effect> {
    if let Some(effects) = super::fleet::list_key(model, notation) {
        return effects;
    }
    // the list answers nothing, so it is reached before the question has
    // been painted as well
    if notation == crate::native::fleet::LIST_KEY
        && binding.is_none()
        && model.ai_panel().pending_permission.is_some()
        && model.fleet().count() > 1
    {
        return super::fleet::open_list(model);
    }
    // a key read before the question was painted was typed at the
    // composer the question replaced, and one a submit hold lets go was
    // typed behind an earlier command, so it answers nothing and types
    // nothing
    let releasing = model.submit_hold.releasing;
    if matches!(&model.ai_panel().pending_permission, Some(p) if releasing || !p.shown()) {
        return Vec::new();
    }
    // a request raised before a branch is the live agent's, and a key
    // replayed from the recording was never an answer to it
    if model.dvr.replaying() && model.ai_panel().pending_permission.is_some() {
        return Vec::new();
    }
    if let Some(prompt) = model.ai_panel().pending_permission.clone() {
        // <Esc> settles the request as `Cancelled` rather than
        // any offered option -- the one answer that exists
        // even when the agent offered only allow-kind options,
        // so declining always has a key that means it
        // regardless of what was offered.
        if notation == "<Esc>" {
            model.ai_panel_mut().pending_permission = None;
            model.dirty = true;
            return vec![Effect::AiTo {
                agent: model.fleet().focused(),
                command: AiCommand::AnswerPermission {
                    request_id: prompt.request_id,
                    outcome: PermissionOutcome::Cancelled,
                },
            }];
        }
        // An unmapped printable is swallowed rather than
        // forwarded, the same way an unmatched key on a
        // confirm-class `PromptState` leaves the prompt open
        // instead of falling through.
        let key = crate::native::keys::notation_char(notation);
        if let Some(option) = key.and_then(|c| prompt.option_for_key(c)).cloned() {
            model.ai_panel_mut().pending_permission = None;
            model.dirty = true;
            // The question is settled, so a review that was
            // waiting behind it gets the keyboard it needs:
            // its keys are on the buffer, not here.
            if model.ai_panel().pending_diff.is_some() {
                review::take_panel_focus_off(model);
            }
            return vec![Effect::AiTo {
                agent: model.fleet().focused(),
                command: AiCommand::AnswerPermission {
                    request_id: prompt.request_id,
                    outcome: PermissionOutcome::Selected {
                        option_id: option.option_id,
                    },
                },
            }];
        }
        // Only the ways out fall through, and they fall
        // through for every state the panel can be in. A turn
        // holding an unanswered permission is a turn in flight,
        // and it is the case the wire's cancellation contract is
        // written for ("the Client MUST respond to all pending
        // session/request_permission requests with Cancelled");
        // swallowing `<C-c>` here would leave that contract with
        // no key that reaches it.
        //
        if !reaches_past_a_panel_owner(model, notation, binding) {
            return Vec::new();
        }
    }
    // Nothing pending: the panel's own composer keys. Every key
    // not named below is swallowed rather than leaked to nvim --
    // the whole point of having deliberately entered the panel
    // is that the engine does not see these keystrokes.
    if let Some(bound) = binding {
        // First in the chain because the resize keys here are
        // the ones every other state also honors (see
        // `reaches_past_a_panel_owner`): a reader who reaches for
        // one with a question up gets the same notch they get
        // with nothing pending. A chord's first key moves
        // nothing and is swallowed, which is what keeps the
        // composer from typing it while its follower is owed.
        match bound {
            Resolved::Act(Action::Resize(direction)) => {
                if model.resize_ai_panel(direction.widens()) {
                    model.dirty = true;
                    return super::surfaces::resize_windowed_agent(model);
                }
            }
            Resolved::Act(Action::ResizeMode) => return super::resize::enter(model),
            // The line break `<CR>` cannot be: that key sends
            // the prompt, so a prompt of more than one line is
            // typed with this one and arrives at the agent as
            // the same `\n` a paste would have carried.
            Resolved::Act(Action::ComposerNewline) => {
                model.ai_panel_mut().push_input("\n");
                model.dirty = true;
            }
            Resolved::Pending => {}
        }
    } else if notation == "<Esc>" {
        // Relinquishes the keyboard (clears `focused`) without
        // closing the panel itself: it stays visible beside the
        // buffer, the same non-modal presence it had before
        // being entered, and the `close` verb remains the only
        // thing that removes it from the stack.
        model.ai_panel_mut().focused = false;
        model.dirty = true;
    } else if notation == "<C-c>" {
        // `<Esc>` is already taken by prompt-cancel/un-enter
        // above, so cancelling an in-flight turn gets the
        // vocabulary's other interrupt notation (see
        // `supervision::INTERRUPT_NOTATION`, the same key for
        // the same reason elsewhere in this codebase). Gated on
        // `turn_in_flight` so cancelling with nothing running
        // has no session to interrupt, rather than reaching
        // `AiWorker::dispatch_to`'s own "no active session" surface
        // for a key the panel itself could have refused instead.
        if model.ai_panel().turn_in_flight {
            return vec![Effect::AiTo {
                agent: model.fleet().focused(),
                command: AiCommand::Cancel,
            }];
        }
    } else if notation == "<C-d>" {
        // The crash banner's reader is by construction inside an
        // entered panel, where the composer consumes every
        // printable -- so dismissal needs a named notation the
        // composer excludes, beside `<C-c>` above. The `:View ai
        // dismiss` verb remains the from-outside route to the
        // same slot.
        //
        // The banner outranks the half-page scroll this key
        // otherwise performs, and says so on screen while it is
        // up (`DISMISS_KEY_HINT`): the one state where `<C-d>`
        // means something else is the one state that names what
        // it means.
        // Short-circuiting is the priority: a taken banner never
        // reaches the scroll behind it.
        let dismissed = model.ai_panel_mut().local_error.take().is_some();
        if dismissed || scroll_ai_transcript(model, notation) {
            model.dirty = true;
        }
    } else if ai_scroll_for(notation).is_some() {
        if scroll_ai_transcript(model, notation) {
            model.dirty = true;
        }
    } else if notation == "<CR>" && model.dvr.replaying() {
        // the prompt was sent when it was recorded; the composer empties
        // where a live `<CR>` would empty it
        let panel = model.ai_panel_mut();
        if !panel.turn_in_flight && !panel.input().trim().is_empty() {
            let _ = panel.take_input();
            model.dirty = true;
        }
    } else if notation == "<CR>" {
        let panel = model.ai_panel_mut();
        // One turn at a time. The wire has no correlation id on
        // `session/prompt`, so a second prompt sent into a live
        // turn gives the agent two questions and the panel one
        // stream to fold both answers into; `<C-c>` above is
        // the key that ends a turn, and this is the key that
        // starts one.
        if !panel.turn_in_flight && !panel.input().trim().is_empty() {
            let text = panel.take_input();
            panel.turn_in_flight = true;
            // The transcript's own copy of what was just asked,
            // written here rather than waited for over the wire:
            // see `Transcript::echo_user_prompt`.
            panel.transcript.echo_user_prompt(&text);
            // A prompt sent from a scrolled-back panel would
            // otherwise stream its answer somewhere off screen.
            panel.follow_transcript_tail();
            // A prompt with no live session starts a new one, whose own
            // start can fail: `session_id` is `None` exactly when the
            // worker is about to spawn, so this run's earlier success no
            // longer answers for the session about to be attempted.
            if panel.session_id.is_none() {
                panel.ever_ready = false;
            }
            model.dirty = true;
            // `view-core` cannot assemble this prompt's context
            // itself: every block `view_ai::context::assemble`
            // could turn into a `ContextBlock` is read over RPC,
            // and this crate does neither I/O nor `view-ai` (see
            // `scripts/audit-deps.sh`'s dependency direction).
            // `Effect::AiSubmitTo` carries only the text; the
            // bin's executor performs the four reads, assembles
            // the context, and only then hands the agent session
            // the completed `AiCommand::Prompt` -- see that
            // effect's own doc.
            return vec![Effect::AiSubmitTo {
                agent: model.fleet().focused(),
                text,
            }];
        }
    } else if notation == "<BS>" {
        if model.ai_panel_mut().pop_input() {
            model.dirty = true;
        }
    } else if let Some(ch) = crate::native::keys::notation_char(notation) {
        model
            .ai_panel_mut()
            .push_input(ch.encode_utf8(&mut [0_u8; 4]));
        model.dirty = true;
    }
    // Any other named key (`<Up>`, `<Tab>`, ...) has no
    // composer meaning yet and is swallowed the same way it
    // always was.
    Vec::new()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::model::OverlayKind;
    use crate::msg::Msg;
    use crate::native::ai_event::ToolCallStatus;
    use crate::native::geometry::OverlayBox;
    use crate::update::update;

    fn model_with_open_panel() -> Model {
        let mut model = Model::new();
        model.push_overlay(OverlayBox::new(30, 100), OverlayKind::Ai);
        model
    }

    #[test]
    fn a_message_chunk_folds_into_the_open_panels_transcript() {
        let mut model = model_with_open_panel();
        on_ai_event(
            &mut model,
            AgentId::FIRST,
            AiEvent::MessageChunk {
                message_id: Some("m1".to_string()),
                text: "hello".to_string(),
                from_agent: true,
            },
        );
        assert_eq!(model.ai_panel_mut().transcript.len(), 1);
        assert!(model.dirty);
    }

    /// Reasoning was dropped on the floor here for the life of the panel,
    /// which showed as dead air on any agent that thinks before it answers
    /// -- and it is the panel's rendered row that has to prove otherwise,
    /// since a fold into the transcript under the wrong voice is exactly
    /// the failure a length check would call a pass.
    #[test]
    fn a_thought_chunk_reaches_the_panel_in_its_own_voice() {
        let mut model = model_with_open_panel();
        on_ai_event(
            &mut model,
            AgentId::FIRST,
            AiEvent::ThoughtChunk {
                message_id: Some("m1".to_string()),
                text: "weighing it".to_string(),
            },
        );
        assert!(model.dirty);
        assert_eq!(
            model.ai_panel().view(64, 60, model.ai_panel().focused).rows,
            vec![vec![
                crate::native::views::Span::new(
                    "\u{25e6} ",
                    crate::native::views::StyleRole::AiThought
                ),
                crate::native::views::Span::new(
                    "weighing it",
                    crate::native::views::StyleRole::AiThought
                ),
            ]]
        );
    }

    #[test]
    fn a_message_chunk_with_no_panel_open_still_folds_into_the_session_state() {
        let mut model = Model::new();
        let effects = on_ai_event(
            &mut model,
            AgentId::FIRST,
            AiEvent::MessageChunk {
                message_id: None,
                text: "hello".to_string(),
                from_agent: true,
            },
        );
        assert!(effects.is_empty());
        assert_eq!(
            model.ai_panel_mut().transcript.len(),
            1,
            "the session survives the sidebar being closed: a chunk streamed \
             with no overlay open still has to land somewhere, so a later \
             reopen finds it rather than a gap in the transcript"
        );
    }

    /// Drives `update()` itself rather than `on_ai_event` directly, so the
    /// `Msg::Ai` dispatch arm in `update/mod.rs` is load-bearing: a mutation
    /// that no-ops that arm (return `Vec::new()` without calling
    /// `on_ai_event`) fails this test, where a test that only calls
    /// `on_ai_event` in isolation would not notice the dispatch was ever
    /// disconnected.
    #[test]
    fn dispatching_msg_ai_through_update_folds_a_message_chunk() {
        let mut model = model_with_open_panel();
        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::MessageChunk {
                message_id: Some("m1".to_string()),
                text: "hello".to_string(),
                from_agent: true,
            }),
        );
        assert!(effects.is_empty());
        assert_eq!(model.ai_panel_mut().transcript.len(), 1);
        assert!(model.dirty);
    }

    #[test]
    fn dispatching_msg_ai_through_update_folds_a_tool_call_update() {
        let mut model = model_with_open_panel();
        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::ToolCallUpdate {
                tool_call_id: "call_1".to_string(),
                title: "Read file".to_string(),
                status: ToolCallStatus::Pending,
                content: None,
            }),
        );
        assert!(effects.is_empty());
        assert_eq!(model.ai_panel_mut().transcript.len(), 1);
        assert!(model.dirty);
    }

    /// An open panel with a prompt just submitted -- the spinner's own
    /// state, armed at submit and looking for whatever stops it.
    fn model_awaiting_the_agent() -> Model {
        let mut model = model_with_open_panel();
        model.ai_panel_mut().turn_in_flight = true;
        model
            .ai_panel_mut()
            .transcript
            .echo_user_prompt("fix the retry policy");
        assert!(model.ai_panel().transcript.is_spinning());
        model.dirty = false;
        model
    }

    /// Every event that puts the agent's own content in front of the user
    /// stands the submitted prompt's marker back down, whichever arm it
    /// takes and whether or not that arm returns early. Enumerated as a
    /// table rather than one test per variant because the property is the
    /// same one for all of them, and a variant the gate forgets is a
    /// spinner that runs behind a panel already full of answers.
    #[test]
    fn the_agents_first_event_stops_the_submitted_prompts_spinner() {
        for event in [
            AiEvent::MessageChunk {
                message_id: Some("m1".to_string()),
                text: "on it".to_string(),
                from_agent: true,
            },
            AiEvent::ThoughtChunk {
                message_id: Some("m1".to_string()),
                text: "weighing it".to_string(),
            },
            AiEvent::ToolCallUpdate {
                tool_call_id: "call_1".to_string(),
                title: "Read file".to_string(),
                status: ToolCallStatus::Pending,
                content: None,
            },
            AiEvent::PlanUpdated {
                entries: Vec::new(),
            },
            AiEvent::PermissionRequested {
                request_id: 1,
                tool_call_id: "call_1".to_string(),
                title: None,
                tool_kind: Some("edit".to_string()),
                options: vec![allow_once("allow-once")],
            },
            AiEvent::DiffProposed {
                request_id: 1,
                path: std::path::PathBuf::from("src/lib.rs").into(),
                resolved: std::path::Path::new("src/lib.rs").into(),
                tool_call_id: "".into(),
                hunks: crate::native::diff::hunk::diff(
                    Option::<String>::as_deref(&Some("before\n".to_string())),
                    "after\n",
                ),
                outside: false,
            },
            // The one qualifying arm that returns before setting `dirty`
            // itself (its proposal is a no-op against the file on disk), so
            // the repaint that shows the marker standing down has to come
            // from the gate.
            AiEvent::DiffProposed {
                request_id: 2,
                path: std::path::PathBuf::from("src/lib.rs").into(),
                resolved: std::path::Path::new("src/lib.rs").into(),
                tool_call_id: "".into(),
                hunks: crate::native::diff::hunk::diff(
                    Option::<String>::as_deref(&Some("unchanged\n".to_string())),
                    "unchanged\n",
                ),
                outside: false,
            },
            AiEvent::TurnEnded {
                stop_reason: crate::native::ai_event::StopReason::EndTurn,
            },
            AiEvent::SessionCrashed {
                message: "agent exited".to_string(),
            },
        ] {
            let mut model = model_awaiting_the_agent();
            let label = format!("{event:?}");
            let _ = update(&mut model, Msg::Ai(event));
            assert!(
                !model.ai_panel().transcript.is_spinning(),
                "{label} left the prompt's marker spinning"
            );
            assert!(
                model.dirty,
                "{label} stopped the marker without asking for the repaint that shows it"
            );
        }
    }

    /// The other half of the matrix. An agent reading a file, spending
    /// tokens, or coming back up has put nothing on screen, and a spinner
    /// stopped there takes the only sign of life off the panel with nothing
    /// replacing it. Nor is an adapter replaying the user's own prompt the
    /// agent speaking.
    #[test]
    fn an_event_that_shows_the_user_nothing_leaves_the_spinner_running() {
        for event in [
            AiEvent::MessageChunk {
                message_id: Some("wire-1".to_string()),
                text: "fix the retry".to_string(),
                from_agent: false,
            },
            AiEvent::UsageUpdated {
                used: 10,
                size: 100,
                cost: None,
            },
            AiEvent::SessionReady {
                session_id: "s1".to_string(),
                agent: None,
                protocol_version: 1,
            },
            AiEvent::FsReadRequested {
                request_id: 1,
                path: std::path::PathBuf::from("src/lib.rs"),
                line: None,
                limit: None,
            },
        ] {
            let mut model = model_awaiting_the_agent();
            let label = format!("{event:?}");
            let _ = update(&mut model, Msg::Ai(event));
            assert!(
                model.ai_panel().transcript.is_spinning(),
                "{label} stopped a spinner nothing had replaced"
            );
        }
    }

    /// The stand-down costs a closed panel no frame of its own, so it needs
    /// no visibility gate: the fold happens behind a closed sidebar (the
    /// panel is session state), and the frame it rides was already owed.
    ///
    /// Held still by the hardest case there is -- the one qualifying event
    /// whose own arm sets no `dirty` at all, a proposal that turns out to
    /// change nothing. Even there the paint is owed, because the arm
    /// answers with a notice, and a notice is a surface of its own. A gate
    /// here would be a branch no input can distinguish.
    #[test]
    fn a_marker_standing_down_behind_a_closed_panel_needs_no_gate_of_its_own() {
        let mut model = model_awaiting_the_agent();
        let _ = update(
            &mut model,
            Msg::FeatureInvoke {
                generation: None,
                feature: "ai".to_string(),
                verb: "close".to_string(),
            },
        );
        model.dirty = false;

        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::DiffProposed {
                request_id: 2,
                path: std::path::PathBuf::from("src/lib.rs").into(),
                resolved: std::path::Path::new("src/lib.rs").into(),
                tool_call_id: "".into(),
                hunks: crate::native::diff::hunk::diff(
                    Option::<String>::as_deref(&Some("unchanged\n".to_string())),
                    "unchanged\n",
                ),
                outside: false,
            }),
        );

        assert!(
            !model.ai_panel().transcript.is_spinning(),
            "the fold still happens behind a closed panel"
        );
        assert!(
            model.dirty,
            "and the frame it would have gated was owed to the notice anyway"
        );
    }

    fn allow_once(id: &str) -> crate::native::ai_event::PermissionOption {
        crate::native::ai_event::PermissionOption {
            option_id: id.to_string(),
            name: "Allow once".to_string(),
            kind: crate::native::ai_event::PermissionOptionKind::AllowOnce,
        }
    }

    fn permission_requested(request_id: u64, tool_call_id: &str, option_id: &str) -> Msg {
        Msg::Ai(AiEvent::PermissionRequested {
            request_id,
            tool_call_id: tool_call_id.to_string(),
            title: None,
            tool_kind: Some("edit".to_string()),
            options: vec![allow_once(option_id)],
        })
    }

    /// Drives through `update()` with `Msg::Ai`, not `on_ai_event` directly,
    /// so the dispatch seam stays load-bearing -- see
    /// `dispatching_msg_ai_through_update_folds_a_message_chunk`'s doc for
    /// what a mutation that disconnects that arm would otherwise slip past.
    #[test]
    fn a_permission_request_becomes_the_pending_prompt_when_none_is_outstanding() {
        let mut model = Model::new();
        let effects = update(&mut model, permission_requested(1, "call_1", "allow-once"));
        assert!(effects.is_empty());
        assert!(model.dirty);
        let prompt = model
            .ai_panel()
            .pending_permission
            .as_ref()
            .expect("pending_permission is Some");
        assert_eq!(prompt.request_id, 1);
        assert_eq!(prompt.options, vec![allow_once("allow-once")]);
    }

    /// The single-slot degrade: a second `PermissionRequested` arriving
    /// while one is already pending is answered immediately with
    /// `Cancelled` -- never queued (the slot has no room), never a raw
    /// error (the wire capture found no basis for one here), and never
    /// touching the first request's still-open slot.
    #[test]
    fn a_second_permission_request_is_answered_cancelled_and_leaves_the_first_untouched() {
        let mut model = Model::new();
        let first_effects = update(&mut model, permission_requested(1, "call_1", "allow-once"));
        assert!(first_effects.is_empty());
        model.dirty = false;

        let second_effects = update(
            &mut model,
            permission_requested(2, "call_2", "allow-once-2"),
        );

        let [Effect::AiTo {
            command:
                AiCommand::AnswerPermission {
                    request_id: answered_id,
                    outcome: PermissionOutcome::Cancelled,
                },
            ..
        }] = second_effects.as_slice()
        else {
            panic!("expected one AnswerPermission{{outcome: Cancelled}}, got {second_effects:?}")
        };
        assert_eq!(
            *answered_id, 2,
            "the second request is answered directly, not folded into the panel"
        );
        assert!(
            !model.dirty,
            "answering the second request changes nothing the panel paints"
        );
        let prompt = model
            .ai_panel()
            .pending_permission
            .as_ref()
            .expect("the first prompt is still pending");
        assert_eq!(
            prompt.request_id, 1,
            "the first request's slot is untouched"
        );
        assert_eq!(prompt.options, vec![allow_once("allow-once")]);
    }

    /// An agent that named no `toolCall.kind` is asked about like any other.
    #[test]
    fn a_request_naming_no_tool_kind_is_asked_about() {
        let mut model = Model::new();

        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::PermissionRequested {
                request_id: 1,
                tool_call_id: "call_1".to_string(),
                title: None,
                tool_kind: None,
                options: vec![allow_once("allow-once")],
            }),
        );

        assert!(
            !effects.iter().any(|e| matches!(
                e,
                Effect::AiTo {
                    command: AiCommand::AnswerPermission { .. },
                    ..
                }
            )),
            "an unscoped request must be asked about: {effects:?}"
        );
        assert!(model.ai_panel().pending_permission.is_some());
    }

    /// The new ruled behavior: a request arriving while the panel is closed
    /// must open it so the prompt is visible, but never as though the user
    /// had asked for it -- `focused` stays false, so a keystroke right
    /// after this still reaches the engine untouched until the user's own
    /// `open`/`toggle` invoke claims the keyboard.
    #[test]
    fn a_permission_request_auto_opens_the_closed_panel_without_taking_focus() {
        let mut model = Model::new();
        assert!(!model.ai_panel_overlay_open());

        let _ = update(&mut model, permission_requested(1, "call_1", "allow-once"));

        assert!(
            model.ai_panel_overlay_open(),
            "the prompt must be visible immediately, not only folded into state"
        );
        assert!(
            !model.ai_panel().focused,
            "auto-open must never claim the keyboard on the user's behalf"
        );
        assert!(model.ai_panel().pending_permission.is_some());
    }

    /// A request arriving while the panel is already open must not disturb
    /// whatever focus it already holds -- `open_ai_panel`'s own no-op check
    /// covers the overlay, this covers that the auto-open call site never
    /// reaches past it to touch `focused` on its own account either.
    #[test]
    fn a_permission_request_with_the_panel_already_open_and_focused_leaves_focus_alone() {
        let mut model = Model::new();
        model.ai_trusted = true;
        let _ = update(&mut model, ai_feature_invoke("open"));
        assert!(model.ai_panel().focused);

        let _ = update(&mut model, permission_requested(1, "call_1", "allow-once"));

        assert!(model.ai_panel().focused);
    }

    /// A turn ending while a permission is still pending must clear it
    /// panel-side -- the driver's own `cancel_open_permissions`
    /// (see `view-ai`'s `driver.rs`) settles the wire reply, but the panel
    /// has its own copy of the question and must stop showing it once
    /// nothing is waiting on an answer to it.
    #[test]
    fn a_turn_ending_clears_a_still_pending_permission() {
        let mut model = Model::new();
        let _ = update(&mut model, permission_requested(1, "call_1", "allow-once"));
        model.dirty = false;

        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::TurnEnded {
                stop_reason: crate::native::ai_event::StopReason::EndTurn,
            }),
        );

        assert!(effects.is_empty());
        assert_eq!(model.ai_panel().pending_permission, None);
        assert!(model.dirty);
    }

    /// `turn_in_flight` -- the flag the `<C-c>` cancel key gates on -- must
    /// clear the same place `pending_permission` does: a turn that ended
    /// leaves nothing for a cancel to interrupt, and a flag left set would
    /// wrongly let `<C-c>` reach a session with no turn running.
    #[test]
    fn a_turn_ending_clears_turn_in_flight() {
        let mut model = Model::new();
        model.ai_panel_mut().turn_in_flight = true;
        model.dirty = false;

        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::TurnEnded {
                stop_reason: crate::native::ai_event::StopReason::EndTurn,
            }),
        );

        assert!(effects.is_empty());
        assert!(!model.ai_panel().turn_in_flight);
        assert!(model.dirty);
    }

    /// The crash-side twin: a session that dies mid-turn reports
    /// `SessionCrashed` rather than `TurnEnded`, and the panel must not be
    /// left thinking a turn is still in flight for a session that no
    /// longer exists to answer a cancel.
    #[test]
    fn a_session_crash_clears_turn_in_flight() {
        let mut model = Model::new();
        model.ai_panel_mut().turn_in_flight = true;

        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "the agent exited".to_string(),
            }),
        );

        assert!(!model.ai_panel().turn_in_flight);
    }

    fn session_ready(session_id: &str) -> Msg {
        Msg::Ai(AiEvent::SessionReady {
            session_id: session_id.to_string(),
            agent: Some("Stub".to_string()),
            protocol_version: 1,
        })
    }

    /// The crash-side twin of `a_turn_ending_clears_a_still_pending_permission`.
    /// Crashed after `SessionReady`, so this is the "was working, then
    /// died" case: panel-local only, never a toast (see the production
    /// arm's own doc for why).
    #[test]
    fn a_session_crash_clears_a_still_pending_permission() {
        let mut model = Model::new();
        let _ = update(&mut model, session_ready("s1"));
        let _ = update(&mut model, permission_requested(1, "call_1", "allow-once"));
        model.dirty = false;

        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "the agent exited".to_string(),
            }),
        );

        assert!(
            effects.is_empty(),
            "an already-active session's own crash is panel-local only: {effects:?}"
        );
        assert_eq!(model.ai_panel().pending_permission, None);
        assert!(model.dirty);
    }

    /// A crash takes the dead session's id with it, and a second crash
    /// report after that (the worker's answer to a command sent to no
    /// session) still reads as a session that once worked.
    #[test]
    fn a_crash_after_a_ready_session_clears_its_id_and_never_reads_as_a_failed_start() {
        let mut model = Model::new();
        let _ = update(&mut model, session_ready("s1"));
        let crash = || {
            Msg::Ai(AiEvent::SessionCrashed {
                message: "no agent is running to take this command".to_string(),
            })
        };
        let _ = update(&mut model, crash());
        assert_eq!(model.ai_panel().session_id, None);

        let effects = update(&mut model, crash());

        assert!(
            effects.is_empty(),
            "a crash after a ready session is panel-local only: {effects:?}"
        );
    }

    /// A prompt that starts a new session after an earlier one crashed
    /// pays for that new session's own start failure with the same notice
    /// a first attempt would have gotten: the reset ties the toast to the
    /// attempt actually being made.
    #[test]
    fn a_prompt_that_restarts_a_crashed_session_also_toasts_if_the_restart_fails() {
        let mut model = Model::new();
        let _ = update(&mut model, session_ready("s1"));
        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "the agent exited".to_string(),
            }),
        );
        assert_eq!(model.ai_panel().session_id, None);

        model.ai_panel_mut().push_input("try again");
        let submitted = ai_panel_key(&mut model, "<CR>", None);
        assert!(
            matches!(
                submitted.as_slice(),
                [Effect::AiSubmitTo { text, .. }] if text == "try again"
            ),
            "the prompt still submits toward the new spawn: {submitted:?}"
        );
        assert!(
            !model.ai_panel().ever_ready,
            "the earlier session's success no longer answers for this attempt"
        );

        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "could not spawn the claude-code agent".to_string(),
            }),
        );

        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ScheduleToastExpiry { .. })),
            "the restart's own failure must schedule a toast, got {effects:?}"
        );
        let entry = model.engine.messages.entries.last().expect("a notice");
        let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
        assert!(
            text.contains("AI agent failed to start"),
            "the message log must name the failure: {text:?}"
        );
    }

    /// The wait a first run pays is announced where a user sees it with the
    /// panel closed -- a notice, not the panel's own banner, which is why
    /// this asserts against the message log rather than `local_error`.
    #[test]
    fn a_first_run_provisioning_wait_is_announced() {
        let mut model = Model::new();
        let before = model.engine.messages.entries.len();
        let _ = crate::update::update(
            &mut model,
            Msg::AiProvisioning {
                detail: "Installing the AI agent claude-code 0.81.2.".to_string(),
            },
        );
        assert!(
            model.engine.messages.entries.len() > before,
            "a multi-minute first-run wait must not be silent"
        );
        assert!(model.dirty);
    }

    /// The falsifiable half of the crash-surfacing contract: `local_error`
    /// must actually hold the agent's own message, not just clear the
    /// permission slot -- a doctor row or a panel render reading `None`
    /// here would show a healthy session for one that just died.
    #[test]
    fn a_session_crash_sets_the_panels_local_error_to_the_agents_own_message() {
        let mut model = Model::new();
        let _ = update(&mut model, session_ready("s1"));

        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "the agent exited (signal: 9)".to_string(),
            }),
        );

        assert_eq!(
            model.ai_panel().local_error,
            Some("the agent exited (signal: 9)".to_string())
        );
    }

    /// The other half of "the runtime loop's next paint stays within
    /// budget" once a crash reaches this fold: `on_ai_event`'s
    /// `SessionCrashed` arm touches no lock, no I/O, and nothing beyond a
    /// handful of `Option`/`Vec` writes on `model`, so the wall clock is
    /// measured here rather than assumed, the same way `view-ai`'s own
    /// `killing_the_agent_mid_turn_reports_the_crash_within_a_tight_bound`
    /// measures the crash reaching the channel in the first place; the two
    /// together cover the whole path from a dead child process to a painted
    /// banner. 1 millisecond is generously wide for pure in-memory work and
    /// tight enough that a fold that started blocking on something would
    /// fail it.
    #[test]
    fn folding_a_session_crash_into_local_error_completes_within_a_tight_bound() {
        let mut model = Model::new();
        let _ = update(&mut model, session_ready("s1"));

        let started = std::time::Instant::now();
        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "the agent exited (signal: 9)".to_string(),
            }),
        );
        let elapsed = started.elapsed();

        assert!(model.ai_panel().local_error.is_some());
        assert!(
            elapsed < view_test_support::host_deadline(std::time::Duration::from_millis(1)),
            "folding a crash into local_error must not stall the paint that \
             follows it: took {elapsed:?}"
        );
    }

    /// The one case `SessionCrashed`'s own arm additionally toasts: a
    /// session that never reached `SessionReady` at all, where the panel
    /// may not even be open for `local_error`'s own banner to be visible
    /// in -- a failed first attempt at the feature must not read as
    /// "nothing happened."
    #[test]
    fn a_session_crash_before_the_session_ever_became_ready_also_toasts() {
        let mut model = Model::new();

        let effects = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "could not provision the claude-code agent".to_string(),
            }),
        );

        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ScheduleToastExpiry { .. })),
            "a spawn failure must schedule a toast, got {effects:?}"
        );
        let entry = model.engine.messages.entries.last().expect("a notice");
        let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
        assert!(
            text.contains("could not provision the claude-code agent"),
            "the toast must name what the agent reported: {text:?}"
        );
        assert_eq!(
            model.ai_panel().local_error,
            Some("could not provision the claude-code agent".to_string()),
            "the persistent banner is still owed alongside the toast"
        );
    }

    /// The recovery half: a fresh `SessionReady` must clear whatever
    /// `local_error` a previous crash left behind, or a doctor row / panel
    /// render would keep reporting a dead session the agent has since
    /// replaced.
    #[test]
    fn a_session_ready_binds_the_session_id_and_clears_any_previous_local_error() {
        let mut model = Model::new();
        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::SessionCrashed {
                message: "the agent exited".to_string(),
            }),
        );
        assert!(model.ai_panel().local_error.is_some());
        model.dirty = false;

        let effects = update(&mut model, session_ready("s2"));

        assert!(effects.is_empty());
        assert_eq!(model.ai_panel().session_id, Some("s2".to_string()));
        assert_eq!(model.ai_panel().local_error, None);
        assert!(model.dirty);
    }

    /// A turn ending with nothing pending must not manufacture a repaint:
    /// the common case (every turn that never needed a permission at all)
    /// would otherwise dirty the frame for no visible change.
    #[test]
    fn a_turn_ending_with_nothing_pending_does_not_dirty_the_model() {
        let mut model = Model::new();
        model.dirty = false;

        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::TurnEnded {
                stop_reason: crate::native::ai_event::StopReason::EndTurn,
            }),
        );

        assert!(!model.dirty);
    }

    fn ai_feature_invoke(verb: &str) -> Msg {
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: verb.to_string(),
        }
    }

    /// The explicit dismiss action `local_error`'s own doc promises exists
    /// independent of the next `SessionReady` clearing it automatically: a
    /// user who has read the crash banner and does not intend to retry can
    /// clear it directly, reachable whether or not the panel is entered.
    #[test]
    fn the_dismiss_verb_clears_a_set_local_error() {
        let mut model = Model::new();
        model.ai_panel_mut().local_error = Some("the agent exited".to_string());
        model.dirty = false;

        let effects = update(&mut model, ai_feature_invoke("dismiss"));

        assert!(effects.is_empty());
        assert_eq!(model.ai_panel().local_error, None);
        assert!(model.dirty);
    }

    /// Dismissing with nothing set is a true no-op: no effect, and no
    /// spurious repaint for a banner that was never on screen.
    #[test]
    fn the_dismiss_verb_with_no_local_error_is_a_noop() {
        let mut model = Model::new();
        model.dirty = false;

        let effects = update(&mut model, ai_feature_invoke("dismiss"));

        assert!(effects.is_empty());
        assert_eq!(model.ai_panel().local_error, None);
        assert!(!model.dirty);
    }

    /// Pins [`Model::ai_panel`]'s headline guarantee end to end, through the
    /// real `open`/`close` verbs rather than `push_overlay`/`model.ai_panel`
    /// reached directly: a chunk folded while the sidebar is open survives a
    /// close, a second chunk folded while it is closed still lands, and
    /// reopening finds both in one entry rather than a session `open_ai_panel`
    /// quietly re-seeded. A regression that re-seeds `model.ai_panel` on open
    /// (the exact defect [`Model::ai_panel`]'s doc promises cannot happen)
    /// would pass every other test in this file, since none of them ever
    /// closes and reopens -- this is the one that must fail for it.
    #[test]
    fn a_session_survives_the_sidebar_closing_and_reopening() {
        let mut model = Model::new();
        model.ai_trusted = true;
        let _ = update(&mut model, ai_feature_invoke("open"));

        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::MessageChunk {
                message_id: Some("m1".to_string()),
                text: "before close".to_string(),
                from_agent: true,
            }),
        );

        let _ = update(&mut model, ai_feature_invoke("close"));
        assert!(
            !model.ai_panel_overlay_open(),
            "the close verb must actually hide the sidebar for this test to \
             prove anything about the closed case"
        );

        let _ = update(
            &mut model,
            Msg::Ai(AiEvent::MessageChunk {
                message_id: Some("m1".to_string()),
                text: ", while closed".to_string(),
                from_agent: true,
            }),
        );

        let _ = update(&mut model, ai_feature_invoke("open"));

        assert_eq!(
            model.ai_panel_mut().transcript.len(),
            1,
            "a session re-seeded on reopen would show a fresh, empty \
             transcript here instead of the one entry both chunks folded into"
        );
        let entry = model
            .ai_panel_mut()
            .transcript
            .iter()
            .next()
            .expect("one entry");
        assert_eq!(entry.text, "before close, while closed");
    }
}
