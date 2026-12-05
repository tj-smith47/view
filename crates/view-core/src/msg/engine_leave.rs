//! Why the engine's channel closed.

/// Why the engine's channel closed, as the engine announced it before EOF.
///
/// More than one can arrive before EOF, and the highest [`rank`](Self::rank)
/// wins: `Restarting` and `Connecting` (an address to go to), then `Quit`
/// (`VimLeavePre`, so the server is ending), then `Detached` (`error_exit`
/// with code 0 and nothing else), then `Unannounced`. Of two equal ranks the
/// first recorded is kept. `:restart` sends its event and then fires
/// `VimLeavePre`; `:connect` sends its event and then `error_exit 0`.
/// `:connect!` fires `VimLeavePre` as well, but only once the channel has
/// closed, so its quit does not reach view.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineLeave {
    /// The channel closed with no announcement: a crash or a kill.
    Unannounced,
    /// `VimLeavePre` announced a quit.
    Quit,
    /// The engine sent `error_exit` with code 0 and no quit: a `:detach`.
    Detached,
    /// The engine sent `restart`; the new server listens at `listen`.
    Restarting { listen: String },
    /// The engine sent `connect` (`:connect {addr}`), with the address as
    /// typed. `quit_announced` is set when a `VimLeavePre` also arrived,
    /// before the `connect` or after it.
    Connecting { addr: String, quit_announced: bool },
}

impl EngineLeave {
    /// Where this leave stands in the precedence the type states: a higher
    /// rank replaces a lower one.
    #[must_use]
    pub fn rank(&self) -> u8 {
        match self {
            Self::Restarting { .. } | Self::Connecting { .. } => 3,
            Self::Quit => 2,
            Self::Detached => 1,
            Self::Unannounced => 0,
        }
    }

    /// Whether this leave carries an announced quit: the server ends on its
    /// own, so nothing is left for view to stop.
    #[must_use]
    pub fn announces_quit(&self) -> bool {
        match self {
            Self::Quit | Self::Restarting { .. } => true,
            Self::Connecting { quit_announced, .. } => *quit_announced,
            Self::Detached | Self::Unannounced => false,
        }
    }
}

/// What the session reattached to after the engine it was on left: the
/// same session, restarted, or another server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reattached {
    /// `:restart`: the same session on a server it started, which runs its
    /// startup and sends `VimEnter` once view attaches.
    Restart,
    /// Another server: a `:connect`, or a guest going back to its
    /// session's own server.
    Connect,
    /// The server the session was on, after a `:detach` that leaves view
    /// attached, or a `:connect` that was refused or went unanswered.
    Detach,
}
