//! Telling nvim the terminal window gained or lost focus, and the check
//! for files changed elsewhere that a gain is followed by.

use rmpv::Value;

impl super::EngineHandle {
    /// Fires `FocusGained` or `FocusLost` in nvim (`nvim_exec_autocmds`),
    /// for the current buffer and with no modeline pass, the way nvim fires
    /// them for a focus report in its own terminal UI.
    ///
    /// `nvim_ui_set_focus` is left unused: on a gain it also runs nvim's
    /// own check for files changed outside it, which asks its question in a
    /// prompt that holds every other request and never returns from a path
    /// that became a pipe. [`checktime_shown`](Self::checktime_shown) is the
    /// check a gain gets.
    ///
    /// A gain also sends an empty `nvim_input`, which is what makes this
    /// connection's UI the one `:detach`, `:connect` and `:restart` act on
    /// and fires a `VimResume` still owed after a `:suspend`, both of which
    /// `nvim_ui_set_focus` does on a gain.
    ///
    /// Notifications, with no reply awaited, for
    /// [`claim_stdout_tty`](Self::claim_stdout_tty)'s reason: the runtime
    /// loop issues them, and what nvim does about them arrives as redraw
    /// traffic.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn set_focus(&self, gained: bool) -> Result<(), crate::handle::EngineError> {
        if gained {
            self.notify("nvim_input", vec![Value::from("")])?;
        }
        let event = if gained { "FocusGained" } else { "FocusLost" };
        self.notify(
            "nvim_exec_autocmds",
            vec![
                Value::from(event),
                Value::Map(vec![(Value::from("modeline"), Value::from(false))]),
            ],
        )
    }

    /// Issues `CHECKTIME_CHUNK` over every buffer a window shows, the
    /// probe [`checktime`](Self::checktime) runs with `force: false` for the
    /// paths it is given. The answer is `Msg::CheckTimeReply` numbered
    /// `request_id`, naming each path the chunk looked at.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn checktime_shown(&self, request_id: u64) -> Result<(), crate::handle::EngineError> {
        self.request_checktime(
            "nvim_exec_lua",
            vec![
                Value::from(super::CHECKTIME_CHUNK),
                Value::Array(vec![
                    Value::Array(Vec::new()),
                    Value::from(false),
                    Value::from(true),
                ]),
            ],
            crate::handle::CheckTimeCall {
                request_id,
                paths: Vec::new(),
                forced: false,
            },
        )
    }
}
