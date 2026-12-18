//! The buffer-side values the review and the agent file calls carry: a
//! buffer handle, a text edit, a hunk's decoration and how a buffer's
//! rows are written to its file.

/// A `Buffer` handle, unwrapped from nvim's msgpack-RPC `Ext` encoding into a
/// plain integer, following [`TabHandle`](crate::events::TabHandle)'s own
/// precedent so `view-core` never has to model `Ext` itself. Compared rather
/// than dereferenced: it is what tells [`RpcCall::BufSetText`] which buffer
/// an edit targets, and what a stale-handle error (the buffer closed between
/// an agent's proposal and the user's accept) reports back against.
///
/// [`RpcCall::BufSetText`]: super::RpcCall::BufSetText
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferHandle(pub u64);

/// One line/column-range replacement within a [`RpcCall::BufSetText`] batch,
/// the same shape `nvim_buf_set_text` itself takes: `start_row`/`end_row`
/// are 0-indexed buffer lines and `start_col`/`end_col` are 0-indexed BYTE
/// columns on those lines, not character columns -- verified against a live
/// capture (see `docs/buf-set-text-wire-capture.md`), since a character-
/// column caller would silently corrupt any line containing a multi-byte
/// UTF-8 character. `lines` replaces the `[start_row, start_col)` ..
/// `[end_row, end_col)` span verbatim, following `nvim_buf_set_text`'s own
/// convention that an empty `lines` deletes the span and a `lines` with more
/// than one entry inserts a line break.
///
/// A batch's edits must be non-overlapping -- applying two edits whose spans
/// intersect is unsupported and its result unspecified, since one of them
/// would be replacing text the other already rewrote. Callers do not have
/// to pre-sort a batch: the `view-engine` executor that carries out
/// [`RpcCall::BufSetText`] applies every batch in descending
/// `(start_row, start_col)` order (bottom of the buffer first) specifically
/// so that non-overlapping edits never shift each other's still-pending
/// positions, regardless of the order the caller listed them in.
///
/// [`RpcCall::BufSetText`]: super::RpcCall::BufSetText
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub start_row: u32,
    pub start_col: u32,
    pub end_row: u32,
    pub end_col: u32,
    pub lines: Vec<String>,
}

/// One open hunk's whole presentation inside the reviewed buffer, as
/// [`RpcCall::ReviewShow`] carries it: which rows the proposal would
/// replace, what it would put there, and whether this is the hunk the
/// review's own cursor is on.
///
/// Rows, not styled spans: the decoration is drawn by nvim's extmark API
/// against nvim's own diff highlight groups, so a theme the user already
/// has works on it without view mapping a palette onto someone else's
/// colors. `stale` and `current` are the two facts that decide those
/// groups, resolved engine-side rather than named here, so the group names
/// live in exactly one place.
///
/// [`RpcCall::ReviewShow`]: super::RpcCall::ReviewShow
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkMark {
    /// First 0-indexed buffer row the proposal replaces.
    pub row: u32,
    /// One past the last row it replaces; equal to `row` for a pure
    /// insertion, which highlights nothing and only adds virtual lines.
    pub end_row: u32,
    /// The row the added lines hang off: the last replaced row, or `row`
    /// itself for a pure insertion (where they are drawn above it).
    pub anchor: u32,
    /// The lines the proposal would put there, verbatim and unprefixed --
    /// the `+` gutter is the renderer's, not part of the text.
    pub added: Vec<String>,
    /// Whether the buffer moved under this hunk since it was computed, so
    /// it can no longer be applied as it stands.
    pub stale: bool,
    /// Whether the review's cursor is on this hunk.
    pub current: bool,
    /// The lines drawn above the current hunk's added lines: which hunk
    /// of how many this is with the keys that decide it (or the reason the
    /// review can no longer be acted on), then the keys that move between
    /// hunks and leave. Empty on every other hunk -- one copy on screen,
    /// at the decision the user is making.
    ///
    /// Every way the header can be drawn, widest first: the engine draws
    /// the first one whose [`LegendFit::width`] fits the text area of the
    /// narrowest window showing the buffer, or the last one where none
    /// does, and draws it again when a window's width changes. Only nvim
    /// knows that width at the moment it draws, since the sign and number
    /// columns it subtracts are the user's own options.
    pub header: Vec<LegendFit>,
}

/// One way a key legend can be drawn: its rows, and the cells the widest
/// of them takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegendFit {
    /// The widest row's width in terminal cells.
    pub width: u16,
    /// The rows, top first.
    pub rows: Vec<String>,
}

/// How nvim writes a buffer's rows to its file (`'fileformat'` and
/// `'bomb'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufFormat {
    pub fileformat: FileFormat,
    /// Whether the file starts with a byte order mark.
    pub bomb: bool,
}

/// A buffer's `'fileformat'`: what ends each row in its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileFormat {
    /// `\n`.
    #[default]
    Unix,
    /// `\r\n`.
    Dos,
    /// `\r`.
    Mac,
}
