//! The agent sessions behind the one in front: each parked conversation, the
//! proposals no review slot has taken yet, and the attention list's cursor.
//!
//! The conversation in front always lives in `Model::ai_panel`, so every
//! reader of the panel sees the focused agent and nothing here. A parked
//! conversation is swapped in and out with
//! `AiPanelState::exchange_conversation`, which moves fields and copies
//! nothing.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use super::ai_event::{AgentId, AgentLocation};
use super::ai_panel::AiPanelState;
use super::diff::Hunk;
use super::text::{cut_with_mark, keep_end, text_width, TRUNCATION_MARK};
use super::views::{Span, StyleRole};

/// The most agent sessions one editor runs at once, the one in front
/// included.
pub const MAX_AGENTS: usize = 8;

/// The title the agent window carries while the attention list is open.
pub const LIST_TITLE: &str = "Agents";

/// The key that opens the attention list over a question in the agent
/// panel, whose answers are digits.
pub const LIST_KEY: &str = "a";

/// The most proposals one agent holds while no review slot can take them.
const MAX_HELD: usize = 2;

/// What an agent session needs from the person, most urgent first.
/// Declaration order is the sort order of the attention list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentAttention {
    /// A question or a change waits on the person.
    Blocked,
    /// The session ended with an error.
    Crashed,
    /// A turn ended while the conversation was off screen.
    Done,
    /// A turn is running.
    Working,
    /// Nothing is running and nothing waits.
    Idle,
}

impl AgentAttention {
    /// The word the attention list and the pill draw for it.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Blocked => super::pill::AGENT_WAITING,
            Self::Crashed => super::pill::AGENT_CRASHED,
            Self::Done => "done",
            Self::Working => "running",
            Self::Idle => super::pill::AGENT_IDLE,
        }
    }

    /// The style its word is drawn in.
    #[must_use]
    pub fn role(self) -> StyleRole {
        match self {
            Self::Blocked => StyleRole::AiPermissionAsk,
            Self::Crashed => StyleRole::NoticeError,
            Self::Done => StyleRole::AiToolDone,
            Self::Working => StyleRole::AiToolRunning,
            Self::Idle => StyleRole::Plain,
        }
    }
}

/// What separates a row's file from its question.
const DETAIL_GAP: &str = "  ";

/// One line of the attention list: the agent's number, its word, the file
/// it is about, and its question or error. The file fits in `width` cells
/// as [`keep_tail`] keeps it. The question is the one part that can run
/// past `width`, for the panel's edge to cut.
///
/// The file is what `<CR>` opens, so it comes before the question. A
/// question with no room for its first word and a cut mark is left out,
/// since a fragment shorter than one word reads as noise.
#[must_use]
pub fn row_spans(row: &AgentRow, width: u16) -> Vec<Span> {
    let word = row.attention.word();
    let number = format!("{}  ", row.id.shown());
    let mut used = text_width(&number);
    let mut spans = vec![Span::plain(number)];
    if row.place.is_empty() && row.detail.is_empty() {
        spans.push(Span::new(word, row.attention.role()));
        return spans;
    }
    let word = format!("{word:<7}  ");
    used = used.saturating_add(text_width(&word));
    spans.push(Span::new(word, row.attention.role()));
    if row.place.is_empty() {
        spans.push(Span::plain(row.detail.clone()));
        return spans;
    }
    let place = keep_tail(&row.place, width.saturating_sub(used));
    used = used.saturating_add(text_width(&place));
    spans.push(Span::plain(place));
    // a cut after the first word costs the space and the mark beside it
    let first = row.detail.split(' ').next().unwrap_or_default();
    let shortest = if first.len() == row.detail.len() {
        text_width(first)
    } else {
        text_width(first).saturating_add(2)
    };
    if !row.detail.is_empty()
        && width.saturating_sub(used) >= text_width(DETAIL_GAP).saturating_add(shortest)
    {
        spans.push(Span::plain(format!("{DETAIL_GAP}{}", row.detail)));
    }
    spans
}

/// The end of the file `place` that fits in `room` cells: its file name and
/// as much of its directory as fits, led by [`TRUNCATION_MARK`] when the
/// directory is cut. A name too wide for `room` with the mark keeps its
/// start and ends in the mark instead, since the start of a name is the
/// part a person recognises and its end is mostly an extension other files
/// share.
#[must_use]
pub fn keep_tail(place: &str, room: u16) -> String {
    let name = place.rsplit(['/', '\\']).next().unwrap_or(place);
    let name_cells = text_width(name);
    let mark_cells = text_width(&TRUNCATION_MARK.to_string());
    if text_width(place) <= room || name_cells.saturating_add(mark_cells) <= room {
        return keep_end(place, room);
    }
    if name_cells <= room {
        return name.to_owned();
    }
    cut_with_mark(name, room)
}

/// Where `panel`'s session stands. `held` is the file of the oldest
/// proposal it holds, and `reviewing` says whether one of the editor's
/// reviews is its proposal.
#[must_use]
pub fn attention(panel: &AiPanelState, held: Option<&Path>, reviewing: bool) -> AgentAttention {
    if panel.pending_permission.is_some() || held.is_some() || reviewing {
        AgentAttention::Blocked
    } else if panel.local_error.is_some() {
        AgentAttention::Crashed
    } else if panel.unread_turn {
        AgentAttention::Done
    } else if panel.turn_in_flight {
        AgentAttention::Working
    } else {
        AgentAttention::Idle
    }
}

/// A change an agent proposed that no review slot has taken yet.
#[derive(Debug, PartialEq, Eq)]
pub struct HeldProposal {
    pub request_id: u64,
    pub path: PathBuf,
    /// `path` as the agent session resolved it, which a write the agent
    /// makes is compared with.
    pub resolved: Box<std::path::Path>,
    pub hunks: Vec<Hunk>,
    /// Whether `path` resolves outside the session directory.
    pub outside: bool,
    /// The tool call the proposal came on.
    pub tool_call_id: String,
}

/// A proposal as the fleet keeps it.
#[derive(Debug)]
struct Held {
    agent: AgentId,
    proposal: HeldProposal,
    /// Whether the person was told it waits for a review slot.
    announced: bool,
}

/// One agent session waiting behind the one in front. Only
/// [`Fleet::take_parked`] hands one out, so the agent it belongs to is
/// always one the fleet started.
#[derive(Debug)]
#[must_use = "a session taken out goes back through `Fleet::restore_parked`"]
pub struct Parked {
    entry: Entry,
    /// Its row as it stood when taken out, so a put-back that changes
    /// nothing on the list leaves the revision.
    shown: RowStamp,
}

impl Parked {
    /// The agent session this is.
    #[must_use]
    pub fn id(&self) -> AgentId {
        self.entry.id
    }

    /// The parked conversation. Its editor-side fields are unused.
    pub fn panel_mut(&mut self) -> &mut AiPanelState {
        &mut self.entry.panel
    }
}

/// What a row shows, reduced to values a comparison needs no copy of the
/// text for.
#[derive(Debug, PartialEq, Eq)]
struct RowStamp {
    attention: AgentAttention,
    edge: u64,
    detail: u64,
}

/// An end waiting for its second press: the agent it ends, and the keys
/// the person typed since the first, which may be spelling that press.
#[derive(Debug)]
struct Armed {
    agent: AgentId,
    keys: Vec<String>,
}

/// A parked session as the fleet keeps it.
#[derive(Debug)]
struct Entry {
    id: AgentId,
    /// Its editor-side fields are unused.
    panel: AiPanelState,
}

impl Entry {
    /// Its row's stamp. `held` is the file of the oldest proposal it holds,
    /// and `reviewing` says whether one of the editor's reviews is its
    /// proposal. The file that review names is left out: between a take
    /// and a put-back only this session's own events run, and the one of
    /// them that touches its reviews, its crash, closes them all and so
    /// changes `reviewing` too.
    fn stamp(&self, held: Option<&Path>, reviewing: bool) -> RowStamp {
        let attention = attention(&self.panel, held, reviewing);
        RowStamp {
            attention,
            edge: self.panel.attention_edge,
            detail: hashed(&detail(attention, &self.panel, held, None)),
        }
    }
}

/// Every agent session in the editor except the conversation in front,
/// which `Model::ai_panel` holds.
#[derive(Debug, Default)]
pub struct Fleet {
    enabled: bool,
    focused: AgentId,
    parked: Vec<Entry>,
    /// Every agent's proposals no review slot has taken, oldest first,
    /// kept by agent so they stay with it in front and parked alike.
    held: Vec<Held>,
    /// Sessions [`Self::take_parked`] handed out and not yet put back.
    taken: usize,
    /// The number of the last agent started after the first.
    issued: u16,
    /// The agent the next end confirms, after a first press found it
    /// holding something undecided.
    armed: Option<Armed>,
    /// The agent selected in the attention list while the list is open.
    /// Rows re-sort under it, so its row is found again on each read.
    list: Option<AgentId>,
    /// Whether the list's last key was the first `g` of a `gg`.
    pending_g: bool,
    /// The last stamp [`Self::note_edge`] handed out.
    edges: u64,
    revision: u64,
    /// The generation of the open that took the keyboard from a question
    /// to show the file it names, until nvim answers it.
    landing: Option<u64>,
    /// The tool calls, by agent, with a review closed after a hunk of it
    /// was accepted while another review of the same call was still open.
    accepted_calls: Vec<(AgentId, String)>,
}

impl Fleet {
    /// Turns the fleet on or off.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        self.bump();
    }

    /// Whether more than one agent may run.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The agent whose conversation is in front.
    #[must_use]
    pub fn focused(&self) -> AgentId {
        self.focused
    }

    /// How many agent sessions there are, the one in front and any taken
    /// out included.
    #[must_use]
    pub fn count(&self) -> usize {
        self.parked.len() + self.taken + 1
    }

    /// Parks `fresh` as a new agent session and returns its id, or `None`
    /// when [`MAX_AGENTS`] already run.
    pub fn add(&mut self, fresh: AiPanelState) -> Option<AgentId> {
        if self.count() >= MAX_AGENTS {
            return None;
        }
        let id = self.fresh_id();
        self.parked.push(Entry { id, panel: fresh });
        self.bump();
        Some(id)
    }

    /// The first number after the last one handed out that no agent holds,
    /// wrapping past the largest. An ended agent's number comes round again
    /// only after every other one has been handed out, so an event its
    /// stopped session sent late finds no agent to land on.
    fn fresh_id(&mut self) -> AgentId {
        loop {
            self.issued = self.issued.wrapping_add(1);
            let id = AgentId(self.issued);
            if id != self.focused && self.parked.iter().all(|entry| entry.id != id) {
                return id;
            }
        }
    }

    /// Ends the agent session `id`. A parked one is dropped. The one in
    /// front gives its place to `next` when `next` is parked, else to an
    /// empty conversation under a number of its own, the state a fresh
    /// start has. Its proposals, its armed end and, in front, the open of
    /// its question's file go with it. `false` when `id` is no agent here.
    pub(crate) fn end(
        &mut self,
        id: AgentId,
        next: Option<AgentId>,
        live: &mut AiPanelState,
    ) -> bool {
        if id == self.focused {
            self.landing = None;
            match next.filter(|next| self.parked.iter().any(|entry| entry.id == *next)) {
                Some(next) => self.focus(next, live),
                None => {
                    live.exchange_conversation(&mut AiPanelState::new());
                    self.focused = self.fresh_id();
                    self.forget(id);
                    return true;
                }
            }
        }
        let Some(at) = self.parked.iter().position(|entry| entry.id == id) else {
            return false;
        };
        self.parked.remove(at);
        self.forget(id);
        true
    }

    /// Drops what the fleet keeps for `id` beside its conversation.
    fn forget(&mut self, id: AgentId) {
        self.held.retain(|held| held.agent != id);
        self.armed.take_if(|armed| armed.agent == id);
        self.bump();
    }

    /// The conversation of `id`: `live` when `id` is in front, else its
    /// parked one.
    pub(crate) fn conversation<'a>(
        &'a self,
        id: AgentId,
        live: &'a AiPanelState,
    ) -> Option<&'a AiPanelState> {
        if id == self.focused {
            return Some(live);
        }
        self.parked
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| &entry.panel)
    }

    /// Mutable counterpart to [`Self::conversation`].
    pub(crate) fn conversation_mut<'a>(
        &'a mut self,
        id: AgentId,
        live: &'a mut AiPanelState,
    ) -> Option<&'a mut AiPanelState> {
        if id == self.focused {
            return Some(live);
        }
        self.parked
            .iter_mut()
            .find(|entry| entry.id == id)
            .map(|entry| &mut entry.panel)
    }

    /// Every parked session and its id, in the order they were parked.
    pub(crate) fn parked(&self) -> impl Iterator<Item = (AgentId, &AiPanelState)> {
        self.parked.iter().map(|entry| (entry.id, &entry.panel))
    }

    /// Waits for a second press to end `agent`.
    pub(crate) fn arm(&mut self, agent: AgentId) {
        self.armed = Some(Armed {
            agent,
            keys: Vec::new(),
        });
    }

    /// The agent a second press ends, if a first press armed one.
    #[must_use]
    pub fn armed(&self) -> Option<AgentId> {
        self.armed.as_ref().map(|armed| armed.agent)
    }

    /// Forgets the armed end.
    pub(crate) fn disarm(&mut self) {
        self.armed = None;
    }

    /// Notes `key` as typed since the armed end and returns every key typed
    /// since, or `None` when nothing is armed.
    pub(crate) fn armed_keys(&mut self, key: String) -> Option<&[String]> {
        let armed = self.armed.as_mut()?;
        armed.keys.push(key);
        Some(&armed.keys)
    }

    /// Brings `id` to the front: its conversation goes into `live`, its last
    /// turn read, and the one `live` held is parked in its place. Neither
    /// question reads a key until a frame carries it again. The proposals
    /// either one holds stay with it. Nothing changes when `id` is not
    /// parked.
    pub fn focus(&mut self, id: AgentId, live: &mut AiPanelState) {
        let behind = self.focused;
        let Some(entry) = self.parked.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        live.exchange_conversation(&mut entry.panel);
        live.unread_turn = false;
        for prompt in [
            &mut live.pending_permission,
            &mut entry.panel.pending_permission,
        ]
        .into_iter()
        .flatten()
        {
            prompt.note_hidden();
        }
        entry.id = behind;
        self.focused = id;
        self.bump();
    }

    /// Keeps `proposal` for `agent` until a review slot takes it while
    /// `agent` is in front. Refused, with the proposal handed back, when
    /// `agent` already holds two.
    pub(crate) fn hold(
        &mut self,
        agent: AgentId,
        proposal: HeldProposal,
    ) -> Result<(), HeldProposal> {
        if self.held_by(agent).count() >= MAX_HELD {
            return Err(proposal);
        }
        self.held.push(Held {
            agent,
            proposal,
            announced: false,
        });
        self.bump();
        Ok(())
    }

    /// The oldest proposal `agent` holds.
    #[must_use]
    pub(crate) fn first_held(&self, agent: AgentId) -> Option<&HeldProposal> {
        self.held_by(agent).next().map(|held| &held.proposal)
    }

    /// Whether `agent` holds a proposal for `path`.
    #[must_use]
    pub(crate) fn holds_path(&self, agent: AgentId, resolved: &std::path::Path) -> bool {
        self.held_by(agent)
            .any(|held| *held.proposal.resolved == *resolved)
    }

    /// Whether `agent` holds a proposal carried on tool call
    /// `tool_call_id`.
    #[must_use]
    pub(crate) fn holds_tool_call(&self, agent: AgentId, tool_call_id: &str) -> bool {
        self.held_by(agent)
            .any(|held| held.proposal.tool_call_id == tool_call_id)
    }

    /// Remembers that a review of `agent`'s tool call `tool_call_id` closed
    /// with a hunk accepted.
    pub(crate) fn note_call_accepted(&mut self, agent: AgentId, tool_call_id: &str) {
        if !self
            .accepted_calls
            .iter()
            .any(|(of, call)| *of == agent && call == tool_call_id)
        {
            self.accepted_calls.push((agent, tool_call_id.to_owned()));
        }
    }

    /// Whether a review of `agent`'s tool call `tool_call_id` closed with a
    /// hunk accepted, forgetting it.
    pub(crate) fn take_call_accepted(&mut self, agent: AgentId, tool_call_id: &str) -> bool {
        let before = self.accepted_calls.len();
        self.accepted_calls
            .retain(|(of, call)| *of != agent || call != tool_call_id);
        self.accepted_calls.len() != before
    }

    /// Forgets every tool call of `agent`'s remembered as accepted.
    pub(crate) fn forget_calls(&mut self, agent: AgentId) {
        self.accepted_calls.retain(|(of, _)| *of != agent);
    }

    /// Takes the oldest proposal `agent` holds.
    pub(crate) fn take_first_held(&mut self, agent: AgentId) -> Option<HeldProposal> {
        let at = self.held.iter().position(|held| held.agent == agent)?;
        self.bump();
        Some(self.held.remove(at).proposal)
    }

    /// Takes every proposal `agent` holds, oldest first.
    pub(crate) fn take_held(&mut self, agent: AgentId) -> Vec<HeldProposal> {
        let (taken, kept) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|held| held.agent == agent);
        self.held = kept;
        self.bump();
        taken.into_iter().map(|held| held.proposal).collect()
    }

    /// Hands `tell` each proposal `agent` holds that the person has not
    /// been told about, oldest first, and marks it as told.
    pub(crate) fn announce_held(&mut self, agent: AgentId, mut tell: impl FnMut(&HeldProposal)) {
        for held in self
            .held
            .iter_mut()
            .filter(|held| held.agent == agent && !held.announced)
        {
            held.announced = true;
            tell(&held.proposal);
        }
    }

    fn held_by(&self, agent: AgentId) -> impl Iterator<Item = &Held> {
        self.held.iter().filter(move |held| held.agent == agent)
    }

    fn first_held_path(&self, agent: AgentId) -> Option<&Path> {
        self.first_held(agent).map(|held| held.path.as_path())
    }

    /// Takes the parked session `id` out until [`Self::restore_parked`]
    /// puts it back, or `None` when `id` is not parked. It still counts
    /// toward [`MAX_AGENTS`] while out. `reviewing` says whether one of the
    /// editor's reviews is its proposal now.
    pub fn take_parked(&mut self, id: AgentId, reviewing: bool) -> Option<Parked> {
        let at = self.parked.iter().position(|entry| entry.id == id)?;
        let entry = self.parked.remove(at);
        self.taken += 1;
        Some(Parked {
            shown: entry.stamp(self.first_held_path(id), reviewing),
            entry,
        })
    }

    /// Puts back a session [`Self::take_parked`] took out, with `reviewing`
    /// saying whether one of the editor's reviews is its proposal now. The
    /// revision moves only when its row changed while it was out, and a
    /// change in what it waits on stamps its edge and is returned.
    pub fn restore_parked(&mut self, parked: Parked, reviewing: bool) -> Option<AgentAttention> {
        let Parked { mut entry, shown } = parked;
        self.taken = self.taken.saturating_sub(1);
        let now = entry.stamp(self.first_held_path(entry.id), reviewing);
        if now.attention != shown.attention {
            self.note_edge(&mut entry.panel);
        } else if now != shown {
            self.bump();
        }
        self.parked.push(entry);
        (now.attention != shown.attention).then_some(now.attention)
    }

    /// The most urgent attention of any agent session: `live` is the
    /// conversation in front, and `reviewing` says whether one of the
    /// editor's reviews is an agent's proposal.
    #[must_use]
    pub fn most_urgent(
        &self,
        live: &AiPanelState,
        reviewing: &dyn Fn(AgentId) -> bool,
    ) -> AgentAttention {
        self.parked
            .iter()
            .map(|entry| {
                attention(
                    &entry.panel,
                    self.first_held_path(entry.id),
                    reviewing(entry.id),
                )
            })
            .fold(
                attention(
                    live,
                    self.first_held_path(self.focused),
                    reviewing(self.focused),
                ),
                Ord::min,
            )
    }

    /// Records `text` about a review in the transcript of the parked
    /// session `id`. A row shows nothing of the transcript, so the revision
    /// stays. Nothing happens when `id` is not parked.
    pub fn record_review(&mut self, id: AgentId, text: String) {
        if let Some(entry) = self.parked.iter_mut().find(|entry| entry.id == id) {
            entry.panel.transcript.record_review(text);
        }
    }

    /// One row per agent session, the one waiting longest on the person
    /// first. `live` is the conversation in front, and `reviewing_by` names
    /// the file of the editor's review an agent proposed, if any, with
    /// whether it resolves outside the session directory.
    #[must_use]
    pub fn rows<'a>(
        &self,
        live: &AiPanelState,
        reviewing_by: &dyn Fn(AgentId) -> Option<(&'a Path, bool)>,
    ) -> Vec<AgentRow> {
        let mut rows: Vec<AgentRow> = std::iter::once((self.focused, live))
            .chain(self.parked.iter().map(|entry| (entry.id, &entry.panel)))
            .map(|(id, panel)| {
                let held = self.first_held(id);
                let review = reviewing_by(id);
                let outside = |path: &Path| {
                    held.is_some_and(|held| held.outside && held.path == path)
                        || review.is_some_and(|(at, outside)| outside && at == path)
                };
                row(
                    id,
                    panel,
                    self.first_held_path(id),
                    review.map(|(at, _)| at),
                    &|path| live.display_proposed(path, outside(path)),
                )
            })
            .collect();
        rows.sort_by_key(|row| (row.attention, row.edge, row.id));
        rows
    }

    /// Opens the attention list with `at` selected.
    pub fn list_open(&mut self, at: AgentId) {
        self.list = Some(at);
        self.pending_g = false;
        self.bump();
    }

    /// Closes the attention list.
    pub fn list_close(&mut self) {
        self.pending_g = false;
        if self.list.take().is_some() {
            self.bump();
        }
    }

    /// Notes that the open carrying `generation` took the keyboard from
    /// the question in front.
    pub(crate) fn note_landing(&mut self, generation: u64) {
        self.landing = Some(generation);
    }

    /// Whether the open nvim answered, `generation`, is the one
    /// [`Self::note_landing`] noted, which this answer ends.
    pub(crate) fn take_landing(&mut self, generation: u64) -> bool {
        self.landing.take_if(|noted| *noted == generation).is_some()
    }

    /// Records that a row may have changed on its own, outside every
    /// method above.
    pub(crate) fn changed(&mut self) {
        self.bump();
    }

    /// The agent selected while the list is open.
    #[must_use]
    pub fn list_selected(&self) -> Option<AgentId> {
        self.list
    }

    /// The selected row of `rows` while the list is open: the selected
    /// agent's row, or the top one when no row is that agent's.
    #[must_use]
    pub fn list_row(&self, rows: &[AgentRow]) -> Option<usize> {
        let at = self.list?;
        Some(rows.iter().position(|row| row.id == at).unwrap_or(0))
    }

    /// Arms the list's `g` prefix, so the next `g` is a `gg`.
    pub fn arm_g(&mut self) {
        self.pending_g = true;
    }

    /// Whether the list's `g` was pending, clearing it either way.
    pub fn take_g(&mut self) -> bool {
        std::mem::take(&mut self.pending_g)
    }

    /// Selects the agent `delta` rows away from the selected one in
    /// `rows`, stopping at either end. Nothing moves while the list is
    /// closed.
    pub fn list_move(&mut self, delta: isize, rows: &[AgentRow]) {
        let Some(at) = self.list_row(rows) else {
            return;
        };
        let to = at
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        let Some(row) = rows.get(to) else {
            return;
        };
        if self.list != Some(row.id) {
            self.list = Some(row.id);
            self.bump();
        }
    }

    /// Stamps `panel` as having just changed what it waits on.
    pub fn note_edge(&mut self, panel: &mut AiPanelState) {
        self.edges = self.edges.saturating_add(1);
        panel.attention_edge = self.edges;
        self.bump();
    }

    /// A number that moves whenever anything the attention list shows may
    /// have changed.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

/// The row of the session `id`. `review` is the file of the editor's
/// review it proposed, if any, and `show` prints a path the way the row
/// names it.
fn row(
    id: AgentId,
    panel: &AiPanelState,
    held: Option<&Path>,
    review: Option<&Path>,
    show: &dyn Fn(&Path) -> String,
) -> AgentRow {
    let attention = attention(panel, held, review.is_some());
    let shown = |at: &AgentLocation| match at.line {
        Some(line) => format!("{}:{line}", show(&at.path)),
        None => show(&at.path),
    };
    let (place, detail) = match detail(attention, panel, held, review) {
        Detail::Text(text) => (String::new(), text.to_owned()),
        Detail::Question(question, at) => (at.map(shown).unwrap_or_default(), question.to_owned()),
        Detail::Path(path) => (show(path), String::new()),
        Detail::Empty => (String::new(), String::new()),
    };
    AgentRow {
        id,
        attention,
        place,
        detail,
        edge: panel.attention_edge,
    }
}

/// A hash of the detail of the row of the conversation in front, `panel`,
/// standing at `attention` with `held` the file of the oldest proposal it
/// holds and `review` the file of the editor's review it proposed, so a
/// change to it is seen without a copy of the text.
#[must_use]
pub(crate) fn front_detail_hash(
    attention: AgentAttention,
    panel: &AiPanelState,
    held: Option<&Path>,
    review: Option<&Path>,
) -> u64 {
    hashed(&detail(attention, panel, held, review))
}

fn hashed(detail: &Detail<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    detail.hash(&mut hasher);
    hasher.finish()
}

/// Where a row's detail comes from, borrowed from the session it describes.
#[derive(Hash)]
enum Detail<'a> {
    Text(&'a str),
    /// A question and the first file and line it names.
    Question(&'a str, Option<&'a AgentLocation>),
    Path(&'a Path),
    Empty,
}

/// The detail of a row whose session stands at `attention`: for a blocked
/// one the question and the file and line it names, else the file of the
/// change it proposed; for a crashed one the error.
fn detail<'a>(
    attention: AgentAttention,
    panel: &'a AiPanelState,
    held: Option<&'a Path>,
    review: Option<&'a Path>,
) -> Detail<'a> {
    let found = match attention {
        AgentAttention::Blocked => panel
            .pending_permission
            .as_ref()
            .map(|prompt| Detail::Question(&prompt.prompt, prompt.locations().first()))
            .or_else(|| held.or(review).map(Detail::Path)),
        AgentAttention::Crashed => panel.local_error.as_deref().map(Detail::Text),
        AgentAttention::Done | AgentAttention::Working | AgentAttention::Idle => None,
    };
    found.unwrap_or(Detail::Empty)
}

/// One line of the attention list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub id: AgentId,
    pub attention: AgentAttention,
    /// Blocked: the file and line the question names, else the file of the
    /// change it proposed. Empty otherwise.
    pub place: String,
    /// Blocked: the question. Crashed: the error. Empty otherwise.
    pub detail: String,
    /// When the session last changed what it waits on (see
    /// [`Fleet::note_edge`]).
    pub edge: u64,
}

#[cfg(test)]
mod tests;
