//! Agent events on their way to the conversation they belong to.

use crate::model::Model;
use crate::msg::Effect;
use crate::native::ai_event::{AgentId, AiEvent};
use crate::native::ai_panel::AiPanelState;
use crate::native::fleet::{attention, AgentAttention, HeldProposal, Parked};

use super::ai::{dropped_for_full_slots, dropped_with_session, on_ai_event, proposal_hunks};
use super::invoke::enter_ai_panel;

/// What a fleet verb answers while `[ai] fleet` is off.
const FLEET_OFF: &str = "Agent list is off: set [ai] fleet = true";

/// What `:View ai new` answers when `MAX_AGENTS` already run.
const FLEET_FULL: &str = "Eight agents are running, the most view runs at once";

/// `:View ai new`: parks the conversation in front, typed prompt and
/// unanswered question included, and opens an empty one for a new agent
/// session with the keyboard in it. The session starts on its first
/// prompt. A conversation in front that holds nothing is the one to use,
/// so it is opened as `:View ai open` opens it and no agent is added.
/// Refused with a notice when `MAX_AGENTS` already run.
pub(super) fn new_agent(model: &mut Model) -> Vec<Effect> {
    if holds_nothing(model.ai_panel()) {
        return enter_ai_panel(model);
    }
    let Some(id) = model.fleet_mut().add(AiPanelState::new()) else {
        return notice(model, FLEET_FULL);
    };
    let Model {
        fleet, ai_panel, ..
    } = model;
    // a session started this instant has proposed nothing
    let _held = fleet.focus(id, ai_panel);
    fleet.note_edge(ai_panel);
    // the panel may already be open and entered, which opening it again
    // does not repaint
    model.dirty = true;
    enter_ai_panel(model)
}

/// Whether `panel` has no session, no transcript, no typed text, no
/// question, no running turn and no crash banner.
fn holds_nothing(panel: &AiPanelState) -> bool {
    panel.session_id.is_none()
        && panel.transcript.is_empty()
        && panel.input().is_empty()
        && panel.pending_permission.is_none()
        && !panel.turn_in_flight
        && panel.local_error.is_none()
}

/// Refuses a fleet verb while `[ai] fleet` is off.
pub(super) fn refuse_fleet_off(model: &mut Model) -> Vec<Effect> {
    notice(model, FLEET_OFF)
}

fn notice(model: &mut Model, text: &str) -> Vec<Effect> {
    model.dirty = true;
    model.engine.record_native_notice(text.to_owned(), false)
}

/// Folds `event` from `agent` into the conversation it belongs to: the one
/// in front when `agent` is focused, else that agent's parked one. An event
/// from an agent the fleet does not have is dropped.
pub(super) fn on_agent_event(model: &mut Model, agent: AgentId, event: AiEvent) -> Vec<Effect> {
    if agent != model.fleet().focused() {
        return fold_parked(model, agent, event);
    }
    let before = front_attention(model);
    let effects = on_ai_event(model, agent, event);
    if front_attention(model) != before {
        let Model {
            fleet, ai_panel, ..
        } = model;
        fleet.note_edge(ai_panel);
    }
    effects
}

/// What the agent in front waits on, its own reviews in the editor
/// counted.
fn front_attention(model: &Model) -> AgentAttention {
    attention(
        model.ai_panel(),
        &[],
        reviewing(model, model.fleet().focused()),
    )
}

/// Whether one of the editor's reviews, open or queued, is `agent`'s
/// proposal.
fn reviewing(model: &Model, agent: AgentId) -> bool {
    let panel = model.ai_panel();
    [&panel.pending_diff, &panel.pending_diff_next]
        .into_iter()
        .flatten()
        .any(|review| review.agent() == agent)
}

/// Records `text` about a review in the conversation of `agent`, the one
/// that proposed it: the one in front when `agent` is focused, else its
/// parked one.
pub(super) fn record_review(model: &mut Model, agent: AgentId, text: String) {
    if agent == model.fleet().focused() {
        model.ai_panel_mut().transcript.record_review(text);
    } else {
        model.fleet_mut().record_review(agent, text);
    }
}

/// Folds `event` into the parked conversation of `agent`. A proposal is
/// held on that agent's entry until it is in front; anything else is
/// folded with the conversation swapped in front for the length of the
/// call.
fn fold_parked(model: &mut Model, agent: AgentId, event: AiEvent) -> Vec<Effect> {
    with_parked(model, agent, |model, parked| match event {
        AiEvent::DiffProposed {
            request_id,
            path,
            old_text,
            new_text,
        } => {
            let hunks = match proposal_hunks(model, &path, old_text.as_deref(), &new_text) {
                Ok(hunks) => hunks,
                Err(notice) => return notice,
            };
            let proposal = HeldProposal {
                request_id,
                path,
                hunks,
            };
            match parked.hold(proposal) {
                Ok(()) => Vec::new(),
                Err(refused) => {
                    dropped_for_full_slots(model, agent, refused.request_id, &refused.path)
                }
            }
        }
        AiEvent::SessionCrashed { .. } => {
            let unseen = parked.take_held();
            let mut effects = in_front(model, parked, agent, event);
            for proposal in unseen {
                effects.extend(dropped_with_session(
                    model,
                    agent,
                    proposal.request_id,
                    &proposal.path,
                ));
            }
            effects
        }
        event => in_front(model, parked, agent, event),
    })
    .unwrap_or_default()
}

/// Runs `fold` on the parked session `agent` and puts it back, or returns
/// `None` when `agent` is not parked. `fold` borrows the session and
/// cannot keep it, so every way out of it, an early return included,
/// passes the put-back.
fn with_parked(
    model: &mut Model,
    agent: AgentId,
    fold: impl FnOnce(&mut Model, &mut Parked) -> Vec<Effect>,
) -> Option<Vec<Effect>> {
    let before = reviewing(model, agent);
    let mut parked = model.fleet_mut().take_parked(agent, before)?;
    let effects = fold(model, &mut parked);
    let after = reviewing(model, agent);
    model.fleet_mut().restore_parked(parked, after);
    Some(effects)
}

/// Folds `event` with `parked`'s conversation in front, then parks it
/// again. Only conversation fields move, so the editor's reviews, its
/// keyboard and its hidden-buffer counter stay where they are.
fn in_front(model: &mut Model, parked: &mut Parked, agent: AgentId, event: AiEvent) -> Vec<Effect> {
    model
        .ai_panel_mut()
        .exchange_conversation(parked.panel_mut());
    let effects = on_ai_event(model, agent, event);
    model
        .ai_panel_mut()
        .exchange_conversation(parked.panel_mut());
    effects
}
