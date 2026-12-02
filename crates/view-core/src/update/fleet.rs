//! Agent events on their way to the conversation they belong to.

use crate::events::WinHandle;
use crate::model::{Focus, Model};
use crate::msg::{Effect, RpcCall};
use crate::native::ai_event::{AgentId, AiEvent};
use crate::native::ai_panel::AiPanelState;
use crate::native::fleet::{AgentAttention, HeldProposal, Parked};
use crate::native::geometry::NativeSurface;

use super::ai::{dropped_for_full_slots, on_ai_event, proposal_hunks, propose};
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
    let _ = close_list(model);
    if holds_nothing(model.ai_panel()) {
        return enter_ai_panel(model);
    }
    // the panel is still entered, so the keys recorded behind the
    // command go to its composer, whose send a replay withholds
    if model.dvr.draining() {
        let mut effects = super::dvr::refuse_while_draining(model);
        effects.extend(enter_ai_panel(model));
        return effects;
    }
    let Some(id) = model.fleet_mut().add(AiPanelState::new()) else {
        return notice(model, FLEET_FULL);
    };
    let Model {
        fleet, ai_panel, ..
    } = model;
    fleet.focus(id, ai_panel);
    fleet.note_edge(ai_panel);
    // the panel may already be open and entered, which opening it again
    // does not repaint
    model.dirty = true;
    retitle(model);
    enter_ai_panel(model)
}

/// `:View ai agents`: opens the attention list in the agent panel with the
/// keyboard in it, or closes it when it is already in front of the person.
pub(super) fn open_list(model: &mut Model) -> Vec<Effect> {
    if model.fleet().list_selected().is_some() {
        return close_list(model);
    }
    let top = model
        .agent_rows()
        .first()
        .map_or(model.fleet().focused(), |row| row.id);
    model.fleet_mut().list_open(top);
    if let Some(prompt) = model.ai_panel_mut().pending_permission.as_mut() {
        prompt.note_hidden();
    }
    model.dirty = true;
    retitle(model);
    // the agent window holding the keyboard already shows the list
    if model.focus() == Focus::Pane(NativeSurface::Agent) {
        return Vec::new();
    }
    enter_ai_panel(model)
}

/// Closes the attention list, when it is open.
pub(super) fn close_list(model: &mut Model) -> Vec<Effect> {
    if model.fleet().list_selected().is_none() {
        return Vec::new();
    }
    model.fleet_mut().list_close();
    model.dirty = true;
    retitle(model);
    Vec::new()
}

/// Answers `notation` while the attention list is open, or `None` while it
/// is closed. A key the list does not name is swallowed.
pub(super) fn list_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    model.fleet().list_selected()?;
    let delta = match notation {
        "j" | "<Down>" => 1,
        "k" | "<Up>" => -1,
        "q" | "<Esc>" => return Some(close_list(model)),
        // a replayed jump would switch the agent in front, which a replay
        // never changes
        "<CR>" if model.dvr.replaying() => return Some(close_list(model)),
        "<CR>" => {
            let rows = model.agent_rows();
            let agent = model
                .fleet()
                .list_row(&rows)
                .and_then(|at| rows.get(at))
                .map_or(model.fleet().focused(), |row| row.id);
            return Some(jump(model, agent));
        }
        _ => return Some(Vec::new()),
    };
    let revision = model.fleet().revision();
    let rows = model.agent_rows();
    model.fleet_mut().list_move(delta, &rows);
    if model.fleet().revision() != revision {
        model.dirty = true;
    }
    Some(Vec::new())
}

/// Brings `agent` to the front, closes the list, and lands on what the
/// agent is asking about. A proposal it holds that takes the open review
/// slot now opens through [`open_held`] once the message is folded. Else
/// its open review is brought to the person, or the file and line its
/// question names opens with the question left in the panel, which gives
/// up the keyboard. Else its conversation keeps the keyboard the list had.
fn jump(model: &mut Model, agent: AgentId) -> Vec<Effect> {
    let mut effects = close_list(model);
    let Model {
        fleet, ai_panel, ..
    } = model;
    fleet.focus(agent, ai_panel);
    let opens_held = !model.dvr.draining()
        && model.ai_panel().pending_diff.is_none()
        && model.fleet().first_held(agent).is_some();
    if !opens_held {
        effects.extend(land(model, agent));
    }
    effects
}

/// Opens the proposals the agent in front holds while a review slot is
/// free, oldest first, and tells the person once about each one left
/// waiting. Nothing opens while a replay drains: its inputs may still be
/// running in the engine.
pub(super) fn open_held(model: &mut Model) -> Vec<Effect> {
    if model.dvr.draining() {
        return Vec::new();
    }
    let agent = model.fleet().focused();
    let mut effects = Vec::new();
    while model.ai_panel().pending_diff_next.is_none() {
        let Some(held) = model.fleet_mut().take_first_held(agent) else {
            return effects;
        };
        effects.extend(propose(
            model,
            agent,
            held.request_id,
            held.path,
            held.hunks,
        ));
    }
    let Model {
        fleet,
        ai_panel,
        engine,
        dirty,
        ..
    } = model;
    fleet.announce_held(agent, |held| {
        let shown = ai_panel.display_path(&held.path);
        *dirty = true;
        effects.extend(engine.record_native_notice(
            format!("AI agent's changes to {shown} wait until a review closes"),
            false,
        ));
    });
    effects
}

/// The open review `agent` proposed, shown with the cursor in it, or the
/// file and line of the question in front, or nothing.
fn land(model: &mut Model, agent: AgentId) -> Vec<Effect> {
    let target = model.ai_review_open_target;
    let panel = model.ai_panel();
    let review = panel
        .pending_diff
        .as_ref()
        .filter(|review| review.agent() == agent)
        .and_then(|review| review.show_effect(true, target));
    let mut effects = Vec::new();
    if let Some(show) = review {
        // the review chunk shows the file in the current window, which
        // from the agent window would be the agent window itself
        if model.focus() == Focus::Pane(NativeSurface::Agent) {
            effects.push(Effect::Rpc(RpcCall::FocusPreviousWindow));
        }
        effects.push(show);
    } else if let Some(at) = panel
        .pending_permission
        .as_ref()
        .and_then(|prompt| prompt.locations().first())
        .cloned()
    {
        let (generation, open) =
            super::open::open_at(model, super::path_to_wire(&at.path), at.line, target);
        if model.ai_panel().focused {
            model.fleet_mut().note_landing(generation);
        }
        effects = open;
    } else {
        return effects;
    }
    // the question in front would keep the keyboard, which the person has
    // just sent elsewhere
    if model.ai_panel().focused {
        model.ai_panel_mut().focused = false;
        model.dirty = true;
    }
    effects
}

/// nvim answered the open carrying `generation`, leaving the cursor in
/// `window`. The open of a question's file that took the keyboard from the
/// question and opened nothing gives the keyboard back to it.
pub(super) fn opened(model: &mut Model, generation: u64, window: Option<WinHandle>) {
    if model.fleet_mut().take_landing(generation) && window.is_none() {
        model.ai_panel_mut().focused = true;
        model.dirty = true;
    }
}

/// The agent window's frame edge carries the agent's number and, while it
/// is open, the list's title, and nvim redraws nothing there.
fn retitle(model: &mut Model) {
    if let Some(win) = model.engine.grids().native_window(NativeSurface::Agent) {
        super::bridge::damage_frame_edges(model, win);
    }
}

/// What the row of the agent in front shows, reduced to values that need
/// no copy: the agent, its attention, and a hash of its detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrontMark {
    agent: AgentId,
    attention: AgentAttention,
    detail: u64,
}

/// The row of the agent in front as it stands.
pub(super) fn front_mark(model: &Model) -> FrontMark {
    let agent = model.fleet().focused();
    let review = model.review_path_of(agent);
    let held = model
        .fleet()
        .first_held(agent)
        .map(|held| held.path.as_path());
    let panel = model.ai_panel();
    let attention = crate::native::fleet::attention(panel, held, review.is_some());
    FrontMark {
        agent,
        attention,
        detail: crate::native::fleet::front_detail_hash(attention, panel, held, review),
    }
}

/// Moves the list when whatever ran since `before` changed the row of the
/// agent in front: a change in what it waits on stamps its edge. A change
/// of the agent in front moved the list where it happened.
pub(super) fn note_front(model: &mut Model, before: FrontMark) {
    let now = front_mark(model);
    if now == before || now.agent != before.agent {
        return;
    }
    let Model {
        fleet, ai_panel, ..
    } = model;
    if now.attention == before.attention {
        fleet.changed();
    } else {
        fleet.note_edge(ai_panel);
    }
    // with one agent and the list closed nothing the row feeds is drawn
    if fleet.count() > 1 || fleet.list_selected().is_some() {
        model.dirty = true;
    }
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
///
/// The row of the agent in front is compared around every message in
/// `update`, so this compares nothing for it.
pub(super) fn on_agent_event(model: &mut Model, agent: AgentId, event: AiEvent) -> Vec<Effect> {
    if agent != model.fleet().focused() {
        return fold_parked(model, agent, event);
    }
    on_ai_event(model, agent, event)
}

/// Whether one of the editor's reviews, open or queued, is `agent`'s
/// proposal.
fn reviewing(model: &Model, agent: AgentId) -> bool {
    model.review_path_of(agent).is_some()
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
/// held for that agent until a review slot takes it while it is in front;
/// anything else is folded with the conversation swapped in front for the
/// length of the call.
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
            match model.fleet_mut().hold(agent, proposal) {
                Ok(()) => Vec::new(),
                Err(refused) => {
                    dropped_for_full_slots(model, agent, refused.request_id, &refused.path)
                }
            }
        }
        event => in_front(model, parked, agent, event),
    })
    .unwrap_or_default()
}

/// Runs `fold` on the parked session `agent` and puts it back, or returns
/// `None` when `agent` is not parked. `fold` borrows the session and
/// cannot keep it, so every way out of it, an early return included,
/// passes the put-back.
///
/// Nothing of a parked conversation is on screen, so the fold repaints
/// only when its row moved or a notice was raised. An agent that crashes
/// or starts waiting on the person raises one notice, unless the fold
/// raised its own.
fn with_parked(
    model: &mut Model,
    agent: AgentId,
    fold: impl FnOnce(&mut Model, &mut Parked) -> Vec<Effect>,
) -> Option<Vec<Effect>> {
    let painting = model.dirty;
    let revision = model.fleet().revision();
    let newest = newest_message(model);
    let before = reviewing(model, agent);
    let mut parked = model.fleet_mut().take_parked(agent, before)?;
    let had_crashed = parked.panel_mut().local_error.is_some();
    let mut effects = fold(model, &mut parked);
    let after = reviewing(model, agent);
    // a crash with its review still open leaves the row waiting, so the
    // crash is told by the error appearing whatever the row shows
    let crashed = parked
        .panel_mut()
        .local_error
        .as_deref()
        .filter(|_| !had_crashed)
        .map(|error| format!("Agent {} crashed: {error}", agent.shown()));
    let reached = model.fleet_mut().restore_parked(parked, after);
    let raised = newest_message(model) != newest;
    let notice = match reached {
        _ if raised => None,
        _ if crashed.is_some() => crashed,
        Some(AgentAttention::Blocked) => Some(format!("Agent {} is waiting on you", agent.shown())),
        _ => None,
    };
    let told = notice.is_some();
    if let Some(text) = notice {
        effects.extend(model.engine.record_native_notice(text, false));
    }
    model.dirty = painting || raised || told || model.fleet().revision() != revision;
    Some(effects)
}

/// Runs `close`, which may end the editor's reviews, and re-stamps the row
/// of each parked agent that stopped being reviewed by it: its row moves
/// though nothing of its own ran.
pub(super) fn closing_reviews(
    model: &mut Model,
    close: impl FnOnce(&mut Model) -> Vec<Effect>,
) -> Vec<Effect> {
    let panel = model.ai_panel();
    let open = panel.pending_diff.as_ref().map(|review| review.agent());
    let queued = panel
        .pending_diff_next
        .as_ref()
        .map(|review| review.agent());
    let effects = close(model);
    for agent in [open, queued.filter(|agent| Some(*agent) != open)]
        .into_iter()
        .flatten()
    {
        if agent == model.fleet().focused() || reviewing(model, agent) {
            continue;
        }
        if let Some(parked) = model.fleet_mut().take_parked(agent, true) {
            let _ = model.fleet_mut().restore_parked(parked, false);
        }
    }
    effects
}

/// The newest entry of the notice stack, which moves whenever a notice is
/// raised.
fn newest_message(model: &Model) -> Option<crate::model::MessageId> {
    model.engine.messages.entries.last().map(|entry| entry.id())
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
