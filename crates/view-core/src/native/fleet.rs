//! The agent sessions behind the one in front: each parked conversation, the
//! proposals it made while parked, and the attention list's cursor.
//!
//! The conversation in front always lives in `Model::ai_panel`, so every
//! reader of the panel sees the focused agent and nothing here. A parked
//! conversation is swapped in and out with
//! `AiPanelState::exchange_conversation`, which moves fields and copies
//! nothing.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use super::ai_event::AgentId;
use super::ai_panel::AiPanelState;
use super::diff::Hunk;

/// The most agent sessions one editor runs at once, the one in front
/// included.
pub const MAX_AGENTS: usize = 8;

/// The most proposals a parked agent holds until it is brought to the
/// front.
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

/// Where `panel`'s session stands. `held` is what it proposed while
/// parked, and `reviewing` says whether one of the editor's reviews is its
/// proposal.
#[must_use]
pub fn attention(panel: &AiPanelState, held: &[HeldProposal], reviewing: bool) -> AgentAttention {
    if panel.pending_permission.is_some() || !held.is_empty() || reviewing {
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

/// A change a parked agent proposed, kept until that agent is in front.
#[derive(Debug, PartialEq, Eq)]
pub struct HeldProposal {
    pub request_id: u64,
    pub path: PathBuf,
    pub hunks: Vec<Hunk>,
}

/// One agent session waiting behind the one in front. Only
/// [`Fleet::take_parked`] hands one out, so the agent it belongs to is
/// always one the fleet started.
///
/// What it proposed while parked stays out of reach until
/// [`Fleet::focus`] hands it over, so no session holds more than two:
///
/// ```compile_fail
/// use view_core::native::{ai_panel::AiPanelState, fleet::Fleet};
///
/// let mut fleet = Fleet::default();
/// let id = fleet.add(AiPanelState::new()).unwrap();
/// let mut parked = fleet.take_parked(id, false).unwrap();
/// parked.held.clear();
/// ```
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

    /// Keeps `proposal` until this session is in front. Refused, with the
    /// proposal handed back, when it already holds two.
    pub fn hold(&mut self, proposal: HeldProposal) -> Result<(), HeldProposal> {
        if self.entry.held.len() >= MAX_HELD {
            return Err(proposal);
        }
        self.entry.held.push(proposal);
        Ok(())
    }

    /// Takes back everything this session proposed while parked, oldest
    /// first.
    pub fn take_held(&mut self) -> Vec<HeldProposal> {
        std::mem::take(&mut self.entry.held)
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

/// A parked session as the fleet keeps it.
#[derive(Debug)]
struct Entry {
    id: AgentId,
    /// Its editor-side fields are unused.
    panel: AiPanelState,
    /// What it proposed while parked, oldest first.
    held: Vec<HeldProposal>,
}

impl Entry {
    /// Its row's stamp. `reviewing` says whether one of the editor's
    /// reviews is its proposal. The file that review names is left out:
    /// between a take and a put-back only this session's own events run,
    /// and the one of them that touches its reviews, its crash, closes them
    /// all and so changes `reviewing` too.
    fn stamp(&self, reviewing: bool) -> RowStamp {
        let attention = attention(&self.panel, &self.held, reviewing);
        let mut hasher = DefaultHasher::new();
        detail(attention, &self.panel, &self.held, None).hash(&mut hasher);
        RowStamp {
            attention,
            edge: self.panel.attention_edge,
            detail: hasher.finish(),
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
    /// Sessions [`Self::take_parked`] handed out and not yet put back.
    taken: usize,
    /// The number of the last agent started after the first.
    issued: u16,
    /// The attention list's selected row while the list is open.
    list: Option<usize>,
    /// The last stamp [`Self::note_edge`] handed out.
    edges: u64,
    revision: u64,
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
    /// when [`MAX_AGENTS`] already run or every id has been used.
    pub fn add(&mut self, fresh: AiPanelState) -> Option<AgentId> {
        if self.count() >= MAX_AGENTS {
            return None;
        }
        let id = AgentId(self.issued.checked_add(1)?);
        self.issued = id.0;
        self.parked.push(Entry {
            id,
            panel: fresh,
            held: Vec::new(),
        });
        self.bump();
        Some(id)
    }

    /// Brings `id` to the front: its conversation goes into `live` and the
    /// one `live` held is parked in its place. Returns what `id` proposed
    /// while parked. Nothing changes when `id` is not parked.
    pub fn focus(&mut self, id: AgentId, live: &mut AiPanelState) -> Vec<HeldProposal> {
        let behind = self.focused;
        let Some(entry) = self.parked.iter_mut().find(|entry| entry.id == id) else {
            return Vec::new();
        };
        live.exchange_conversation(&mut entry.panel);
        entry.id = behind;
        self.focused = id;
        let held = std::mem::take(&mut entry.held);
        self.bump();
        held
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
            shown: entry.stamp(reviewing),
            entry,
        })
    }

    /// Puts back a session [`Self::take_parked`] took out, with `reviewing`
    /// saying whether one of the editor's reviews is its proposal now. The
    /// revision moves only when its row changed while it was out, and a
    /// change in what it waits on stamps its edge.
    pub fn restore_parked(&mut self, parked: Parked, reviewing: bool) {
        let Parked { mut entry, shown } = parked;
        self.taken = self.taken.saturating_sub(1);
        let now = entry.stamp(reviewing);
        if now.attention != shown.attention {
            self.note_edge(&mut entry.panel);
        } else if now != shown {
            self.bump();
        }
        self.parked.push(entry);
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
    /// the file of the editor's review an agent proposed, if any.
    #[must_use]
    pub fn rows<'a>(
        &self,
        live: &AiPanelState,
        reviewing_by: &dyn Fn(AgentId) -> Option<&'a Path>,
    ) -> Vec<AgentRow> {
        let mut rows: Vec<AgentRow> = std::iter::once((self.focused, live, &[][..]))
            .chain(
                self.parked
                    .iter()
                    .map(|entry| (entry.id, &entry.panel, entry.held.as_slice())),
            )
            .map(|(id, panel, held)| {
                row(id, panel, held, reviewing_by(id), &|path| {
                    live.display_path(path)
                })
            })
            .collect();
        rows.sort_by_key(|row| (row.attention, row.edge, row.id));
        rows
    }

    /// Opens the attention list on its top row.
    pub fn list_open(&mut self) {
        self.list = Some(0);
        self.bump();
    }

    /// Closes the attention list.
    pub fn list_close(&mut self) {
        self.list = None;
        self.bump();
    }

    /// The selected row while the list is open.
    #[must_use]
    pub fn list_selected(&self) -> Option<usize> {
        self.list
    }

    /// Moves the selection `delta` rows within a list of `rows` rows,
    /// stopping at either end. Nothing moves while the list is closed.
    pub fn list_move(&mut self, delta: isize, rows: usize) {
        let Some(at) = self.list else {
            return;
        };
        let to = at.saturating_add_signed(delta).min(rows.saturating_sub(1));
        if to != at {
            self.list = Some(to);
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
    held: &[HeldProposal],
    review: Option<&Path>,
    show: &dyn Fn(&Path) -> String,
) -> AgentRow {
    let attention = attention(panel, held, review.is_some());
    let detail = match detail(attention, panel, held, review) {
        Detail::Text(text) => text.to_owned(),
        Detail::Path(path) => show(path),
        Detail::Empty => String::new(),
    };
    AgentRow {
        id,
        attention,
        detail,
        edge: panel.attention_edge,
    }
}

/// Where a row's detail comes from, borrowed from the session it describes.
#[derive(Hash)]
enum Detail<'a> {
    Text(&'a str),
    Path(&'a Path),
    Empty,
}

/// The detail of a row whose session stands at `attention`: for a blocked
/// one the question, else the file of the change it proposed; for a
/// crashed one the error.
fn detail<'a>(
    attention: AgentAttention,
    panel: &'a AiPanelState,
    held: &'a [HeldProposal],
    review: Option<&'a Path>,
) -> Detail<'a> {
    let found = match attention {
        AgentAttention::Blocked => panel
            .pending_permission
            .as_ref()
            .map(|prompt| Detail::Text(&prompt.prompt))
            .or_else(|| {
                held.first()
                    .map(|p| p.path.as_path())
                    .or(review)
                    .map(Detail::Path)
            }),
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
    /// Blocked: the question, else the file of the change it proposed.
    /// Crashed: the error. Empty otherwise.
    pub detail: String,
    /// When the session last changed what it waits on (see
    /// [`Fleet::note_edge`]).
    pub edge: u64,
}

#[cfg(test)]
mod tests;
