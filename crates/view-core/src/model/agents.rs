//! The agent sessions' place on the model: the conversation in front, the
//! overlay that shows it, and the sessions parked behind it.

use std::path::Path;

use super::{Model, OverlayKind};
use crate::native::ai_event::AgentId;
use crate::native::ai_panel::{AiPanelState, DiffReviewState};
use crate::native::ai_registry::AiStatus;
use crate::native::fleet::{AgentRow, Fleet};

impl Model {
    /// Every agent session's row, the one waiting longest on the person
    /// first.
    #[must_use]
    pub fn agent_rows(&self) -> Vec<AgentRow> {
        self.fleet.rows(&self.ai_panel, &|agent| {
            self.review_of(agent)
                .map(|review| (review.path.as_path(), review.outside))
        })
    }

    /// The file of the editor's review, open or queued, that `agent`
    /// proposed.
    #[must_use]
    pub fn review_path_of(&self, agent: AgentId) -> Option<&Path> {
        self.review_of(agent).map(|review| review.path.as_path())
    }

    fn review_of(&self, agent: AgentId) -> Option<&DiffReviewState> {
        [
            &self.ai_panel.pending_diff,
            &self.ai_panel.pending_diff_next,
        ]
        .into_iter()
        .flatten()
        .find(|review| review.agent() == agent)
    }

    /// Whether a review of `agent`'s for the file `resolved` names is open,
    /// queued or held. `resolved` is the path as the agent session resolved
    /// it, so two spellings of one file are one file.
    #[must_use]
    pub fn reviews_path(&self, agent: AgentId, resolved: &Path) -> bool {
        [
            &self.ai_panel.pending_diff,
            &self.ai_panel.pending_diff_next,
        ]
        .into_iter()
        .flatten()
        .any(|review| review.agent() == agent && review.resolved == resolved)
            || self.fleet.holds_path(agent, resolved)
    }

    /// Whether a review of a proposal `agent` made on tool call
    /// `tool_call_id` is open, queued or held.
    #[must_use]
    pub fn reviews_tool_call(&self, agent: AgentId, tool_call_id: &str) -> bool {
        [
            &self.ai_panel.pending_diff,
            &self.ai_panel.pending_diff_next,
        ]
        .into_iter()
        .flatten()
        .any(|review| review.agent() == agent && review.tool_call_id == tool_call_id)
            || self.fleet.holds_tool_call(agent, tool_call_id)
    }

    /// The agent session's persistent state: transcript, pending
    /// permission, pending edits, stats. Always present -- session lifetime
    /// is model lifetime, not overlay lifetime (see [`Model::ai_panel`]'s
    /// doc) -- so a streamed `session/update` chunk always has somewhere to
    /// fold, whether or not the sidebar is currently shown.
    ///
    /// No `#[must_use]` of its own: [`AiPanelState`]
    /// already carries one, and a second on the accessor that returns it is
    /// clippy's own `double_must_use`.
    pub fn ai_panel_mut(&mut self) -> &mut AiPanelState {
        &mut self.ai_panel
    }

    /// Read-only counterpart to [`Model::ai_panel_mut`], for reading the
    /// session without asserting mutable access to it. See that method's
    /// doc for why this carries no `#[must_use]` of its own either.
    pub fn ai_panel(&self) -> &AiPanelState {
        &self.ai_panel
    }

    /// Whether the agent sidebar overlay is currently on the stack -- the
    /// overlay's own visibility, distinct from [`Model::ai_panel`], which
    /// answers whether a session exists at all (always, once
    /// [`Model::new`] has run). [`open_ai_panel`](crate::update)'s no-op
    /// check and the interleave tests both need this narrower question:
    /// the session can be live while the sidebar is closed.
    #[must_use]
    pub fn ai_panel_overlay_open(&self) -> bool {
        self.overlays
            .iter()
            .any(|overlay| matches!(overlay.kind, OverlayKind::Ai))
    }

    /// Closes the agent panel overlay, wherever it sits in the stack, and
    /// reports whether one was found to close. See [`Model::close_tree`]'s
    /// doc for why this searches by kind rather than closing only the
    /// topmost overlay. Hides the sidebar only: the session state in
    /// [`Model::ai_panel`] is untouched, so reopening finds it exactly as
    /// it was left.
    pub fn close_ai_panel(&mut self) -> bool {
        let Some(pos) = self
            .overlays
            .iter()
            .position(|overlay| matches!(overlay.kind, OverlayKind::Ai))
        else {
            return false;
        };
        self.take_overlay_at(pos);
        // the single authoritative closing point: every caller that closes
        // the panel clears `AiPanelState::focused` here, and the panel
        // opens again on its conversation
        self.ai_panel.focused = false;
        self.fleet.list_close();
        true
    }

    /// Every agent session's status as the doctor reports it, under the
    /// agent `agent_id` names: the one in front first, then the parked ones.
    #[must_use]
    pub fn agent_statuses(&self, agent_id: &str) -> Vec<(AgentId, AiStatus)> {
        let status = |panel| AiStatus::derive(panel, self.ai_enabled, agent_id, self.ai_trusted);
        std::iter::once((self.fleet.focused(), &self.ai_panel))
            .chain(self.fleet.parked())
            .map(|(id, panel)| (id, status(panel)))
            .collect()
    }

    /// The agent sessions behind the one in front.
    #[must_use]
    pub fn fleet(&self) -> &Fleet {
        &self.fleet
    }

    /// Mutable counterpart to [`Model::fleet`].
    pub fn fleet_mut(&mut self) -> &mut Fleet {
        &mut self.fleet
    }
}
