//! Agent events on their way to the conversation they belong to.

use crate::events::WinHandle;
use crate::model::{Focus, Model};
use crate::msg::{Effect, Msg, RpcCall};
use crate::native::ai_event::{AgentId, AiCommand, AiEvent};
use crate::native::ai_panel::AiPanelState;
use crate::native::fleet::{AgentAttention, HeldProposal, Parked};
use crate::native::geometry::NativeSurface;
use crate::native::submit_hold::Sequence;

use super::ai::{dropped_for_full_slots, on_ai_event, proposal_hunks, propose};
use super::invoke::enter_ai_panel;
use super::list_keys::ListKey;

/// What a fleet verb answers while `[ai] fleet` is off.
const FLEET_OFF: &str = "The agent list is off. Set [ai] fleet = true in view.toml.";

/// What `:View ai new` answers when `MAX_AGENTS` already run.
const FLEET_FULL: &str =
    "Eight agents are running, the most this session runs at once. Type :View ai end to end the one in front.";

/// What `:View ai end` answers with one agent that holds nothing.
pub(crate) const NOTHING_TO_END: &str = "No agent is running.";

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

/// `:View ai end`: ends the agent in front.
pub(super) fn end_front(model: &mut Model) -> Vec<Effect> {
    let agent = model.fleet().focused();
    end_agent(model, agent)
}

/// Ends `agent`: its process stops, its conversation leaves the list and
/// its slot is free. An agent holding something undecided is ended by a
/// second press, the first saying what would be lost. A replayed press
/// does neither, and a press while a replay drains is refused.
fn end_agent(model: &mut Model, agent: AgentId) -> Vec<Effect> {
    if model.dvr.replaying() {
        return Vec::new();
    }
    if model.dvr.draining() {
        return super::dvr::refuse_while_draining(model);
    }
    let Some(panel) = model.fleet().conversation(agent, model.ai_panel()) else {
        return Vec::new();
    };
    if model.fleet().count() == 1 && holds_nothing(panel) {
        return notice(model, NOTHING_TO_END);
    }
    let name = shown_name(model, agent);
    if let Some(lost) = undecided(model, agent) {
        if model.fleet().armed() != Some(agent) {
            model.fleet_mut().arm(agent);
            return notice(model, &format!("{name} {lost}. Press again to end it."));
        }
    }
    let mut effects = close_out(model, agent);
    let next = (agent == model.fleet().focused())
        .then(|| {
            model
                .agent_rows()
                .into_iter()
                .map(|row| row.id)
                .find(|id| *id != agent)
        })
        .flatten();
    let Model {
        fleet, ai_panel, ..
    } = model;
    let _ = fleet.end(agent, next, ai_panel);
    retitle(model);
    effects.extend(notice(model, &format!("{name} ended.")));
    effects
}

/// How a notice names `agent`: by its number while more than one runs.
fn shown_name(model: &Model, agent: AgentId) -> String {
    if model.fleet().count() == 1 {
        "The agent".to_owned()
    } else {
        format!("Agent {}", agent.shown())
    }
}

/// What ending `agent` now would throw away, as the words after its name,
/// or `None` when nothing would be.
fn undecided(model: &Model, agent: AgentId) -> Option<&'static str> {
    let panel = model.fleet().conversation(agent, model.ai_panel())?;
    if panel.pending_permission.is_some() {
        Some("is waiting on your answer")
    } else if model.review_path_of(agent).is_some() || model.fleet().first_held(agent).is_some() {
        Some("has changes you have not reviewed")
    } else if panel.turn_in_flight {
        Some("is still working")
    } else if !panel.input().is_empty() {
        Some("has a prompt you have not sent")
    } else {
        None
    }
}

/// Settles everything `agent` left with the editor and stops its session:
/// a running turn and a waiting question are cancelled, its reviews and
/// proposals go the way a crash takes them, and its open review closes as
/// `:View review leave` closes it.
fn close_out(model: &mut Model, agent: AgentId) -> Vec<Effect> {
    let mut effects = Vec::new();
    let busy = model
        .fleet()
        .conversation(agent, model.ai_panel())
        .is_some_and(|panel| panel.turn_in_flight || panel.pending_permission.is_some());
    // the cancel answers the question on the wire; the stop behind it may
    // reach the process first, which ends the question all the same
    if busy {
        effects.push(Effect::AiTo {
            agent,
            command: AiCommand::Cancel,
        });
    }
    effects.extend(super::ai::abandon(model, agent));
    let reviewing = model
        .ai_panel()
        .pending_diff
        .as_ref()
        .is_some_and(|review| review.agent() == agent);
    if reviewing {
        effects.extend(super::review::review_verb(model, super::review::LEAVE));
    }
    effects.push(Effect::AiEnd { agent });
    effects
}

/// Whether `key` ends a command line, running it or leaving it.
fn ends_line(key: &str) -> bool {
    matches!(key, "<CR>" | "<Esc>" | "<C-c>")
}

/// A person's input that reached view while an end was armed, read before
/// it is folded.
pub(super) struct Arming {
    agent: AgentId,
    key: Option<String>,
}

/// The armed end `msg` may disarm, or `None` when nothing is armed or
/// `msg` is no person's action: an agent's or the engine's message, or a
/// replayed one.
pub(super) fn arming(model: &Model, msg: &Msg) -> Option<Arming> {
    let agent = model.fleet().armed()?;
    let key = match msg {
        _ if model.dvr.replaying() => return None,
        Msg::Key(key) => Some(key.notation.clone()),
        Msg::Mouse(_) | Msg::Paste(_) | Msg::FeatureInvoke { .. } => None,
        _ => return None,
    };
    Some(Arming { agent, key })
}

/// Disarms the end `arming` read, unless the message folded since ended it
/// or armed another, or was a key that may still be spelling the second
/// press: one of a sequence that begins a view mapping, or one of a command
/// line opened by a `:` that reached nvim, whose line is judged by what it
/// runs. `effects` is what the message folded to.
pub(super) fn settle_arming(model: &mut Model, arming: Option<Arming>, effects: &[Effect]) {
    let Some(Arming { agent, key }) = arming else {
        return;
    };
    if model.fleet().armed() != Some(agent) {
        return;
    }
    let Model {
        fleet, submit_hold, ..
    } = model;
    let keep = key.is_some_and(|key| {
        fleet
            .armed_keys(key)
            .is_some_and(|keys| match keys.split_first() {
                // read from the keys: the painted command line arrives a
                // round trip after the `:` that opens it
                Some((first, rest)) if first == ":" => {
                    (!rest.is_empty() || reached_nvim(effects, first))
                        && !rest
                            .split_last()
                            .is_some_and(|(_, typed)| typed.iter().any(|key| ends_line(key)))
                }
                _ => submit_hold.sequence(keys, false) != Sequence::Neither,
            })
    });
    if !keep {
        model.fleet_mut().disarm();
    }
}

/// Whether `effects` send `key` to nvim.
fn reached_nvim(effects: &[Effect], key: &str) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Rpc(RpcCall::Input { notation }) if notation == key))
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

/// Every key the open list of agents answers, and what it does.
/// `docs/keymaps.md` and `docs/ai.md` carry the rendered table, and
/// `every_documented_agent_list_key_answers_a_real_keystroke` presses each.
/// `gg` is two `g` presses. Test-only: nothing in a running session reads
/// it.
#[cfg(test)]
pub(crate) const AGENT_LIST_KEYS: &[(&str, &str)] = &[
    ("j", "select the next agent"),
    ("<Down>", "select the next agent"),
    ("k", "select the previous agent"),
    ("<Up>", "select the previous agent"),
    ("<C-d>", "select half a screen further down"),
    ("<C-u>", "select half a screen further up"),
    ("<PageDown>", "select a screen further down"),
    ("<PageUp>", "select a screen further up"),
    ("gg", "select the first agent"),
    ("<Home>", "select the first agent"),
    ("G", "select the last agent"),
    ("<End>", "select the last agent"),
    (
        "<CR>",
        "bring the selected agent to the front and open what it is asking about",
    ),
    ("x", "end the selected agent"),
    ("q", "close the list"),
    ("<Esc>", "close the list"),
];

/// Answers `notation` while the attention list is open, or `None` while it
/// is closed. A key the list does not name is swallowed. A person's key
/// other than `x` disarms an armed end: none of them reaches a command
/// line or a mapping that could spell the second press.
pub(super) fn list_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    model.fleet().list_selected()?;
    if notation != "x" && !model.dvr.replaying() {
        model.fleet_mut().disarm();
    }
    let armed = model.fleet_mut().take_g();
    match super::list_keys::plain(notation, armed) {
        Some(ListKey::Move(to)) => {
            let rows = model.agent_rows();
            let revision = model.fleet().revision();
            // the list draws every agent, at most eight, so its page is
            // all of its rows
            model.fleet_mut().list_move(to.delta(rows.len()), &rows);
            if model.fleet().revision() != revision {
                model.dirty = true;
            }
            return Some(Vec::new());
        }
        Some(ListKey::ArmG) => {
            model.fleet_mut().arm_g();
            return Some(Vec::new());
        }
        None => {}
    }
    match notation {
        "q" | "<Esc>" => Some(close_list(model)),
        "x" => {
            let agent = selected_agent(model);
            Some(end_agent(model, agent))
        }
        // a replayed jump would switch the agent in front, which a replay
        // never changes
        "<CR>" if model.dvr.replaying() => Some(close_list(model)),
        "<CR>" => {
            let agent = selected_agent(model);
            Some(jump(model, agent))
        }
        _ => Some(Vec::new()),
    }
}

/// The agent of the list's selected row.
fn selected_agent(model: &Model) -> AgentId {
    let rows = model.agent_rows();
    model
        .fleet()
        .list_row(&rows)
        .and_then(|at| rows.get(at))
        .map_or(model.fleet().focused(), |row| row.id)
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
        effects.extend(propose(model, agent, held));
    }
    let Model {
        fleet,
        ai_panel,
        engine,
        dirty,
        ..
    } = model;
    fleet.announce_held(agent, |held| {
        let shown = ai_panel.display_proposed(&held.path, held.outside);
        *dirty = true;
        effects.extend(engine.record_native_notice(
            format!("The AI agent's changes to {shown} wait until a review closes."),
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

/// The row of the agent in front as it stands. Its detail is hashed only
/// while a row is drawn, with another agent beside it or the list open:
/// the hash costs a string walk on every message. What it waits on is
/// read regardless, since the edge a change of it stamps orders the list
/// once it is drawn.
pub(super) fn front_mark(model: &Model) -> FrontMark {
    let fleet = model.fleet();
    let agent = fleet.focused();
    let review = model.review_path_of(agent);
    let held = fleet.first_held(agent).map(|held| held.path.as_path());
    let panel = model.ai_panel();
    let attention = crate::native::fleet::attention(panel, held, review.is_some());
    let drawn = fleet.count() > 1 || fleet.list_selected().is_some();
    FrontMark {
        agent,
        attention,
        detail: if drawn {
            crate::native::fleet::front_detail_hash(attention, panel, held, review)
        } else {
            0
        },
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
            let proposal = HeldProposal {
                request_id,
                path: path.into_path_buf(),
                resolved,
                hunks,
                outside,
                tool_call_id: tool_call_id.into_string(),
            };
            match model.fleet_mut().hold(agent, proposal) {
                Ok(()) => Vec::new(),
                Err(refused) => dropped_for_full_slots(model, agent, &refused),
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
        .map(|error| format!("Agent {} crashed: {error}.", agent.shown()));
    let reached = model.fleet_mut().restore_parked(parked, after);
    let raised = newest_message(model) != newest;
    let notice = match reached {
        _ if raised => None,
        _ if crashed.is_some() => crashed,
        Some(AgentAttention::Blocked) => {
            Some(format!("Agent {} is waiting on you.", agent.shown()))
        }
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
