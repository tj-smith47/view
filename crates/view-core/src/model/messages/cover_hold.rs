//! The hold a float painted over the toast stack puts on it.

use super::Messages;

impl Messages {
    /// Sets whether an open picker or a floating picture viewer holds the
    /// toast stack, idempotent when the state already matches.
    ///
    /// Both paint over the toasts, so a notice that arrives while one is
    /// open would spend its timeout where nobody can read it. While held,
    /// [`Self::paused`] is on: the notice waits in the stack with no
    /// dismissal timer, and the falling edge gives the top slot a whole
    /// timeout once the float closes. Set every fold from the overlay
    /// stack, beside [`Self::set_pane_held`].
    pub(crate) fn set_cover_held(&mut self, held: bool) {
        if self.cover_held == held {
            return;
        }
        let was_paused = self.paused();
        self.cover_held = held;
        self.after_pause_change(was_paused);
    }
}
