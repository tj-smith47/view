//! The agent sessions' place on the model: the conversation in front, the
//! overlay that shows it, and the sessions parked behind it.

use super::{Model, OverlayKind};
use crate::native::ai_panel::AiPanelState;
use crate::native::fleet::Fleet;

impl Model {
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
        // the panel clears `AiPanelState::focused` here
        self.ai_panel.focused = false;
        true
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
