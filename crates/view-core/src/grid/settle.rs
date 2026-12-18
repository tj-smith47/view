//! What a surface of view's own waits on nvim for before its next frame:
//! the windows view asked nvim to close, the grids that close leads view to
//! resize, and the window an edit nvim handed over was made in.
//! `update::tile_settle` reads and writes it.

use super::registry::GridId;
use crate::events::WinHandle;

/// The windows nvim has yet to settle for a surface of view's own.
#[derive(Debug, Clone, Default)]
pub(crate) struct TileSettle {
    /// The windows of tiles that draw pictures or frames that view asked
    /// nvim to close in the message being applied.
    pub(crate) asked: Vec<WinHandle>,
    /// The closes nvim has not settled: each window, and whether nvim has
    /// said it ran the close.
    pub(crate) closing: Vec<(WinHandle, bool)>,
    /// The grids view asked nvim to resize while a close stood, until nvim
    /// announces their new size.
    pub(crate) resizing: Vec<GridId>,
    /// An edit of a picture or a video nvim handed over: `Some(false)`
    /// until nvim says the window shows its buffer again, `Some(true)` from
    /// then until the redraw that shows it.
    pub(crate) handed_over: Option<bool>,
    /// Whether nvim flushed in the message being applied.
    pub(crate) flushed: bool,
    /// The number of the first message that came in under the hold.
    pub(crate) messages_from: u64,
    /// The hold's bound, counted up each time a hold starts.
    pub(crate) generation: u64,
}
