//! The agent sessions behind the one in front: each parked conversation, the
//! proposals it made while parked, and the attention list's cursor.
//!
//! The conversation in front always lives in `Model::ai_panel`, so every
//! reader of the panel sees the focused agent and nothing here. A parked
//! conversation is swapped in and out with
//! `AiPanelState::exchange_conversation`, which moves fields and copies
//! nothing.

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
/// let mut parked = fleet.take_parked(id).unwrap();
/// parked.held.clear();
/// ```
#[derive(Debug)]
#[must_use = "a session taken out goes back through `Fleet::restore_parked`"]
pub struct Parked {
    entry: Entry,
    /// Its row as it stood when taken out, so a put-back that changes
    /// nothing on the list leaves the revision.
    shown: AgentRow,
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
    /// Its row, with no review of the editor's counted as its own. A review
    /// only adds to what a row shows when nothing here already blocks it,
    /// so any change it would show also changes this row.
    fn bare_row(&self) -> AgentRow {
        row(self.id, &self.panel, &self.held, None, &|path| {
            path.display().to_string()
        })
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
    /// toward [`MAX_AGENTS`] while out.
    pub fn take_parked(&mut self, id: AgentId) -> Option<Parked> {
        let at = self.parked.iter().position(|entry| entry.id == id)?;
        let entry = self.parked.remove(at);
        self.taken += 1;
        Some(Parked {
            shown: entry.bare_row(),
            entry,
        })
    }

    /// Puts back a session [`Self::take_parked`] took out. The revision
    /// moves only when its row changed while it was out.
    pub fn restore_parked(&mut self, parked: Parked) {
        let Parked { entry, shown } = parked;
        self.taken = self.taken.saturating_sub(1);
        let changed = entry.bare_row() != shown;
        self.parked.push(entry);
        if changed {
            self.bump();
        }
    }

    /// Keeps `proposal` on the parked session `id`. Refused, with the
    /// proposal handed back, when `id` is not parked or already holds two.
    pub fn hold(&mut self, id: AgentId, proposal: HeldProposal) -> Result<(), HeldProposal> {
        let Some(entry) = self.parked.iter_mut().find(|entry| entry.id == id) else {
            return Err(proposal);
        };
        if entry.held.len() >= MAX_HELD {
            return Err(proposal);
        }
        entry.held.push(proposal);
        self.bump();
        Ok(())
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
    let detail = match attention {
        AgentAttention::Blocked => panel
            .pending_permission
            .as_ref()
            .map(|prompt| prompt.prompt.clone())
            .or_else(|| {
                let path = held.first().map(|p| p.path.as_path()).or(review)?;
                Some(show(path))
            })
            .unwrap_or_default(),
        AgentAttention::Crashed => panel.local_error.clone().unwrap_or_default(),
        AgentAttention::Done | AgentAttention::Working | AgentAttention::Idle => String::new(),
    };
    AgentRow {
        id,
        attention,
        detail,
        edge: panel.attention_edge,
    }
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
