//! Playing audio and video: lending the whole terminal to a player, or
//! running one in the media tile.

use std::path::PathBuf;

/// Who the terminal is lent to.
///
/// Exhaustive, so every site that carries a loan out answers a new
/// borrower at compile time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalLoan {
    /// The shell view was started from, until its `fg` (nvim's `suspend`,
    /// the `<C-z>` key).
    Shell,
    /// The media player, until it exits: every path in one run.
    Media {
        /// `[media] player`.
        player: PathBuf,
        /// The files it plays, in the order they were opened.
        paths: Vec<PathBuf>,
        /// Whether the terminal shows pictures, which picks the player's
        /// video output.
        kitty_graphics: bool,
    },
}

/// How a loan of the terminal ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoanOutcome {
    /// The borrower is done and the session goes on.
    Resumed,
    /// The player was not found, and the terminal was never lent.
    PlayerMissing {
        /// The player as `[media] player` names it.
        player: PathBuf,
    },
    /// The player was found and could not be started.
    PlayerFailed(String),
    /// The player ran and exited, with its exit code when it has one.
    PlayerExited {
        /// `None` when a signal ended it.
        code: Option<i32>,
    },
    /// The media tile's library is on this host and cannot be used, for the
    /// loader's reason, so the tile cannot play anything this session.
    PaneUnavailable(String),
}

/// What the media tile asks of the player that runs in it. Every call names
/// the run it is for by `generation`, the tile's own, so a call for a run
/// that has already ended or been replaced names nothing the player holds.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaCall {
    /// Starts a run playing `paths` in order, drawing at `px` pixels wide
    /// and high. It answers with [`crate::msg::Msg::MediaStatus`] as it
    /// plays, [`crate::msg::Msg::MediaFrame`] for each picture it draws,
    /// and one [`crate::msg::Msg::MediaEnded`] when the run is over, each
    /// carrying `generation`.
    Start {
        /// The run's generation.
        generation: u64,
        /// The files it plays, in the order they were opened.
        paths: Vec<PathBuf>,
        /// The tile's size in pixels, width then height.
        px: (u32, u32),
        /// The most frames a second the run sends: a frame drawn sooner
        /// after the last one sent waits, and a newer one takes its place.
        fps: u32,
    },
    /// Hands the run one of the tile's keys.
    Command {
        /// The run it is for.
        generation: u64,
        /// What the key asks for.
        cmd: MediaCommand,
    },
    /// Tells the run the tile is now `px` pixels wide and high, and its
    /// frames are held to `fps` a second.
    Resize {
        /// The run it is for.
        generation: u64,
        /// The tile's size in pixels, width then height.
        px: (u32, u32),
        /// The most frames a second the run sends, as on
        /// [`MediaCall::Start`].
        fps: u32,
    },
    /// Stops the run. It answers no [`crate::msg::Msg::MediaEnded`], since
    /// the tile that asked has already closed or moved on to another run.
    Stop {
        /// The run it is for.
        generation: u64,
    },
}

/// What one of the media tile's keys asks the player to do.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    /// Pauses a playing file, or plays a paused one.
    TogglePause,
    /// Moves the position by `seconds`, back when negative.
    Seek {
        /// Seconds to move.
        seconds: i32,
    },
    /// Moves the volume by `percent`, down when negative.
    Volume {
        /// Percentage points to move.
        percent: i32,
    },
    /// Mutes, or unmutes.
    ToggleMute,
    /// Moves `delta` files along the run's list, back when negative.
    Step {
        /// Files to move.
        delta: i32,
    },
}
