//! nvim's mode and command line, as its redraw events last described them.

use crate::events::ModeInfo;

/// nvim mode state: the cursor/highlight property table from the last
/// `mode_info_set`, plus the active mode from the last `mode_change`.
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub struct ModeState {
    /// nvim's own `mode_info_set` contract: when `false`, the UI must not
    /// restyle the cursor per mode at all and should render a plain
    /// (block) cursor regardless of what `modes`/`current_idx` describe.
    pub cursor_style_enabled: bool,
    pub modes: Vec<ModeInfo>,
    /// nvim's *cursor-shape* mode, not `mode()`: a plugin that takes
    /// `guicursor` over can leave it standing at a value `mode()` disagrees
    /// with for the rest of the session (a heavy default launch holds
    /// `replace` at rest). Safe to key cursor styling on -- that is this
    /// channel's contract -- and unsafe to gate behavior on; a consumer that
    /// needs the real mode has no accurate channel here today.
    pub current: String,
    pub current_idx: u64,
}

impl ModeState {
    /// The active mode's cursor/highlight properties, looked up by
    /// `current_idx` into `modes`. `None` before the first `mode_info_set`
    /// arrives, or if `current_idx` is out of range (a desynced index from
    /// a malformed event must not panic on indexing).
    #[must_use]
    pub fn active_cursor(&self) -> Option<&ModeInfo> {
        usize::try_from(self.current_idx)
            .ok()
            .and_then(|idx| self.modes.get(idx))
    }
}

/// The command line's current content and cursor position, present only
/// while nvim's command line is open (`cmdline_show`..`cmdline_hide`).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct CmdlineState {
    pub content: Vec<(u64, String)>,
    pub pos: u64,
    pub firstc: String,
    pub prompt: String,
    pub indent: u64,
    pub level: u64,
}

impl CmdlineState {
    /// The command line a bare `:` opens, before anything is typed into it:
    /// what nvim's own `cmdline_show` carries for that keystroke, built here
    /// so the palette view drawn on a speculated `:`
    /// ([`crate::native::speculate::CmdlineSpeculation`]) and the one drawn
    /// on the real event are the same view rather than two spellings of it.
    #[must_use]
    pub fn bare_colon() -> Self {
        // the pinned engine's own `cmdline_show` for a bare `:` carries
        // `[[0, '', 0]]`, one empty chunk, and the speculated state has to
        // be the state the event replaces it with
        Self {
            content: vec![(0, String::new())],
            pos: 0,
            firstc: ":".to_string(),
            prompt: String::new(),
            indent: 0,
            level: 1,
        }
    }
}
