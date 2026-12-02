//! Typed nvim `ext_linegrid` `redraw` sub-events, decoded by `view-engine`
//! and consumed by [`crate::update::update`]. Pure data: no RPC, no wire
//! decoding here.

pub use crate::native::surfaces::FloatAnchor;

/// One decoded `redraw` sub-event.
///
/// nvim batches many of these per `redraw` notification; unrecognized event
/// names decode to [`UiEvent::Unknown`] rather than being dropped, since new
/// event kinds arrive across nvim versions and callers may still want to see
/// the name. Deliberately not `#[non_exhaustive]`: a new *structured*
/// variant (as opposed to an unrecognized wire name, already covered by
/// `Unknown`) must fail every exhaustive match across the workspace at
/// compile time rather than silently falling through a wildcard arm --
/// `view-oracle`'s `RefGrid` applier depends on this to guarantee it never
/// drops a redraw kind unnoticed.
#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    /// A grid was resized to `width` x `height` cells.
    GridResize { grid: u64, width: u64, height: u64 },
    /// A run of cells was written to `grid` starting at `(row, col_start)`.
    GridLine {
        grid: u64,
        row: u64,
        col_start: u64,
        cells: Vec<GridCell>,
    },
    /// The cursor moved to `(row, col)` on `grid`.
    GridCursorGoto { grid: u64, row: u64, col: u64 },
    /// A region of `grid` scrolled by `rows` (positive moves content up
    /// toward row 0, negative moves it down), matching nvim's own
    /// `grid_scroll` contract and [`crate::grid::GridOp::Scroll`]'s.
    GridScroll {
        grid: u64,
        top: u64,
        bot: u64,
        left: u64,
        right: u64,
        rows: i64,
    },
    /// `grid` was cleared to the default background.
    GridClear { grid: u64 },
    /// `grid` is gone. `ext_multigrid` only, and nvim never reissues the id.
    GridDestroy { grid: u64 },
    /// `win`'s ordinary (non-floating) window occupies `grid`, with its
    /// first text cell at screen `(startrow, startcol)`. `ext_multigrid`
    /// only.
    ///
    /// `width` and `height` repeat the size of the grid itself, which the
    /// matching `grid_resize` also carries; the registry sizes a pane from
    /// the grid rather than from here, so a cycle that resizes and moves a
    /// window in either order lands on one answer.
    WinPos {
        grid: u64,
        win: WinHandle,
        startrow: u64,
        startcol: u64,
        width: u64,
        height: u64,
    },
    /// `win`'s floating window occupies `grid` at screen
    /// `(screen_row, screen_col)`, above the window layer at `zindex` and,
    /// within one zindex, in `compindex` order. `ext_multigrid` only.
    ///
    /// `screen_row`/`screen_col` are the resolved top-left corner, so they
    /// alone position the float. `anchor` is the corner the window hangs
    /// from, [`FloatAnchor::NorthWest`] when nvim sends none, and it is
    /// read for what the float is: a completion menu hangs from its left
    /// edge. The wire's `anchor_row`, `anchor_col` and `mouse_enabled` are
    /// not decoded.
    WinFloatPos {
        grid: u64,
        win: WinHandle,
        anchor: FloatAnchor,
        anchor_grid: u64,
        zindex: u64,
        compindex: u64,
        screen_row: u64,
        screen_col: u64,
    },
    /// `win` left the window layout for a UI window of its own, so its
    /// `grid` has no box on this screen. `ext_multigrid` only.
    WinExternalPos { grid: u64, win: WinHandle },
    /// `grid`'s window is off screen but alive, as every window of a tab
    /// page that stops being current is. `ext_multigrid` only, and there is
    /// no paired "show": the window returns through a bare `win_pos`.
    WinHide { grid: u64 },
    /// `grid`'s window closed. `ext_multigrid` only, and always followed by
    /// `grid_destroy` for the same grid in the same cycle.
    WinClose { grid: u64 },
    /// `msg_set_pos`: nvim's own message/cmdline area occupies `grid` at
    /// screen row `row` (column 0, spanning the full width), above the
    /// window layer at `zindex` and, within one zindex, in `compindex`
    /// order -- the same stacking vocabulary [`UiEvent::WinFloatPos`]
    /// carries. Only sent when `ext_messages` is not attached
    /// (`docs/multigrid-wire-capture.md`'s `msg_set_pos` section): with it
    /// attached, message text arrives as `MsgShow` instead and no grid ever
    /// carries it. `grid == 0` is nvim's own "no message grid yet" sentinel,
    /// sent once at startup before any message has claimed a real one.
    ///
    /// `scrolled`/`sep_char` are decoded for wire completeness; no painter
    /// draws the "more" separator they describe yet.
    MsgSetPos {
        grid: u64,
        row: u64,
        scrolled: bool,
        sep_char: String,
        zindex: u64,
        compindex: u64,
    },
    /// A window's visible region: `topline` and `botline` are the first and
    /// last buffer lines `win` is showing (`topline` zero-based, `botline`
    /// exclusive, as nvim sends them), and `curline`/`curcol` are the
    /// cursor's position in that buffer.
    ///
    /// Carries no cell content -- nvim sends the cells themselves as
    /// `grid_line`. Two things read it. [`speculate`](crate::native::speculate)
    /// reads `topline`: a window whose `topline` moved is showing different
    /// buffer lines at the same screen rows, which is the one relocation
    /// nvim announces without ever resending the relocated cells, and so the
    /// one a per-cell reconciliation cannot see. The model reads
    /// `curline`/`curcol` and `line_count` into the window's
    /// [`WindowStatus`](crate::model::WindowStatus), which is what a tile's
    /// ruler and its `row/lines` count show. `botline` is decoded for wire
    /// completeness.
    WinViewport {
        grid: u64,
        win: WinHandle,
        topline: u64,
        botline: u64,
        curline: u64,
        curcol: u64,
        /// The buffer's line count, which nvim sends again whenever it
        /// changes, or `None` from an nvim that appends no count.
        line_count: Option<u64>,
    },
    /// The rows and columns of a window's grid that are not part of the
    /// viewport `win_viewport` reports -- what 'winbar' and a floating
    /// window's borders take out of it.
    ///
    /// The cells inside a margin arrive as `grid_line` like any other. The
    /// palette reads a float's margins to leave its border out of the rows
    /// it lists from that float, and a layout trace reads them to name the
    /// grid each line belongs to.
    WinViewportMargins {
        grid: u64,
        win: WinHandle,
        top: u64,
        bottom: u64,
        left: u64,
        right: u64,
    },
    /// A highlight attribute id was (re)defined.
    HlAttrDefine {
        id: u64,
        fg: Option<u32>,
        bg: Option<u32>,
        bold: bool,
        italic: bool,
        underline: bool,
        reverse: bool,
    },
    /// The default foreground/background/special colors changed. `None`
    /// means the color is unset (nvim's `-1` sentinel on the wire). `fg`
    /// and `bg` drive paint styling; `sp` (the special/underline color) is
    /// decoded for wire completeness but no painter reads it yet.
    DefaultColorsSet {
        fg: Option<u32>,
        bg: Option<u32>,
        sp: Option<u32>,
    },
    /// Associates a builtin UI element's highlight group name (`"StatusLine"`,
    /// `"TabLineSel"`, `"Pmenu"`, and so on -- confirmed via a live
    /// `--clean` capture: nvim sends one batch of these per grid attach and
    /// again whenever the color table is recomputed, e.g. `:colorscheme`)
    /// with the `hl_id` external UIs already resolve grid cells through, so
    /// chrome elements with no cell of their own can still match the active
    /// colorscheme.
    HlGroupSet { name: String, hl_id: u64 },
    /// nvim finished a batch of updates; safe to repaint.
    Flush,
    /// The colours a colorscheme decides that no redraw event carries,
    /// read inside nvim as the scheme finished loading. Not a `redraw`
    /// event: the engine folds it into the redraw stream in wire order,
    /// ahead of the flush that repaints the scheme.
    SchemeRead(crate::hl::SchemeReading),
    /// The set of editor modes and their cursor/highlight properties
    /// changed (fires once at attach and again whenever `guicursor` is set).
    ModeInfoSet {
        cursor_style_enabled: bool,
        modes: Vec<ModeInfo>,
    },
    /// The active editor mode changed. `mode_idx` indexes into the most
    /// recent [`UiEvent::ModeInfoSet`] `modes` list.
    ModeChange { mode: String, mode_idx: u64 },
    /// The command line is showing `content` at cursor position `pos`.
    CmdlineShow {
        content: Vec<(u64, String)>,
        pos: u64,
        firstc: String,
        prompt: String,
        indent: u64,
        level: u64,
    },
    /// The command line cursor moved to `pos` without its content changing.
    CmdlinePos { pos: u64, level: u64 },
    /// The command line at `level` closed. Every level-1 line that ends
    /// sends exactly one, even one nvim never showed.
    CmdlineHide { level: u64 },
    /// A message was shown. `replace_last` means it supersedes the most
    /// recently shown message instead of appending a new one (nvim's
    /// progress-indicator convention, e.g. successive search-match counts).
    MsgShow {
        kind: String,
        content: Vec<(u64, String)>,
        replace_last: bool,
    },
    /// Every shown message was cleared.
    MsgClear,
    /// `'showmode'` and |recording| text, for the statusline's mode/macro
    /// segment. A separate top-level event from `MsgShow`, not one of its
    /// `kind`s (see `docs/statusline-wire-capture.md`): nvim fuses mode text
    /// and macro-recording text into one opaque string with no separator
    /// when both are active, so this is rendered verbatim rather than
    /// treated as two independently addressable pieces. Empty `content`
    /// hides the segment.
    MsgShowmode { content: Vec<(u64, String)> },
    /// `'showcmd'` text (pending count/operator/keys), for the statusline's
    /// pending-keys segment. Empty `content` hides the segment.
    MsgShowcmd { content: Vec<(u64, String)> },
    /// `'ruler'` text, for the statusline's ruler/position segment. Only
    /// fires while nvim has no room for its own ruler in a statusline (i.e.
    /// `laststatus=0`, which the statusline native feature's supersession
    /// sets). Empty `content` hides the segment.
    MsgRuler { content: Vec<(u64, String)> },
    /// The open tabs changed. `current` is the active tab.
    TablineUpdate {
        current: TabHandle,
        tabs: Vec<TabEntry>,
    },
    /// The completion popup menu is showing `items` at `(row, col)` on
    /// `grid`, with `selected` the zero-based highlighted index (`-1` for
    /// none). `grid` is `-1` for a cmdline-sourced completion (the popup is
    /// positioned relative to the command line, not any real grid nvim ever
    /// assigns) and a non-negative real grid handle for a buffer-anchored
    /// (e.g. insert-mode) completion -- captured live in
    /// `docs/palette-popupmenu-source-wire-capture.md`, which is why this
    /// is `i64` rather than `u64`.
    PopupmenuShow {
        items: Vec<PmItem>,
        selected: i64,
        row: u64,
        col: u64,
        grid: i64,
    },
    /// The popup menu's highlighted item changed without reshowing it.
    PopupmenuSelect { selected: i64 },
    /// The popup menu closed.
    PopupmenuHide,
    /// nvim wants terminal mouse reporting enabled (`'mouse'` option covers
    /// the current mode). Carries no fields on the wire (confirmed via
    /// `nvim --api-info`'s `mouse_on()` entry).
    MouseOn,
    /// nvim wants terminal mouse reporting disabled. No fields, matching
    /// `MouseOn`.
    MouseOff,
    /// Bytes nvim wants written verbatim to the host terminal
    /// (`nvim_ui_send`, delivered only to a UI that attached with the
    /// `stdout_tty` option). Carries the wire string unchanged; what may
    /// actually reach the terminal is decided by
    /// [`crate::update`]'s own forwarding policy, not here.
    UiSend { content: String },
    /// nvim asks its UI to stop the process the way a shell's `<C-z>` would
    /// (`:suspend`, `:stop`, the `<C-z>` key). No fields on the wire.
    Suspend,
    /// An event name this decoder does not yet model.
    Unknown { name: String },
}

/// One mode's cursor and highlight properties, from a `mode_info_set`
/// dict. Fields absent on a given mode (e.g. the mouse-only hover modes
/// carry no cursor fields at all) decode to their zero value rather than
/// failing the whole event. `blinkwait`/`blinkon`/`blinkoff` (cursor blink
/// timing, in milliseconds) are decoded for wire completeness; no painter
/// reads them, since the runtime's paint loop has no timer of its own to
/// drive a blink cycle with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModeInfo {
    pub name: String,
    pub short_name: String,
    pub cursor_shape: String,
    pub cell_percentage: u64,
    pub blinkwait: u64,
    pub blinkon: u64,
    pub blinkoff: u64,
    pub attr_id: u64,
}

/// A `Tabpage` handle, unwrapped from nvim's msgpack-RPC `Ext` encoding
/// into a plain integer so `view-core` never has to model `Ext` itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TabHandle(pub u64);

/// A `Window` handle, unwrapped from the same `Ext` encoding [`TabHandle`]
/// is, and compared rather than dereferenced: it is what tells one window's
/// [`UiEvent::WinViewport`] from another's when a split has several of them
/// reporting viewports of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct WinHandle(pub u64);

/// One entry in [`UiEvent::TablineUpdate`]'s `tabs` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    pub tab: TabHandle,
    pub name: String,
}

/// One completion candidate in [`UiEvent::PopupmenuShow`]'s `items` list.
/// `word` and `menu` drive [`PmItem::display_text`]; `kind` and `info` are
/// decoded for wire completeness but no painter reads them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PmItem {
    pub word: String,
    pub kind: String,
    pub menu: String,
    pub info: String,
}

impl PmItem {
    /// The label painted for one candidate: `word`, with `menu` appended
    /// when present (nvim's convention for e.g. LSP source annotations).
    /// Shared by the popup menu's content-based width calculation and its
    /// row rendering, so the two never drift apart.
    #[must_use]
    pub fn display_text(&self) -> String {
        if self.menu.is_empty() {
            self.word.clone()
        } else {
            format!("{} {}", self.word, self.menu)
        }
    }
}

/// One cell in a [`UiEvent::GridLine`] run.
///
/// `hl_id` carries over from the previous cell in the same line when the
/// wire tuple omits it, so callers never re-implement that carry-over rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridCell {
    pub text: String,
    pub hl_id: u64,
    pub repeat: u64,
}

/// Largest grid dimension accepted from the wire. Far beyond any physical
/// terminal, small enough that a malformed or desynced `grid_resize`
/// cannot make the grid allocate unboundedly.
const MAX_GRID_DIM: u16 = 2048;

/// Saturates a wire dimension into `u16` and clamps it to `MAX_GRID_DIM`.
#[must_use]
pub fn clamp_dim(dim: u64) -> u16 {
    saturate_u16(dim).min(MAX_GRID_DIM)
}

// a plain `as u16` cast would wrap out-of-range wire values back into
// range (65536 becomes 0), turning a malformed coordinate into a write at
// a real cell; saturating keeps it out of range so Grid ignores it
/// Saturates a wire `u64` coordinate into `u16`, clamping to `u16::MAX`
/// instead of truncating.
#[must_use]
pub fn saturate_u16(v: u64) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

/// Saturates a wire `u64` stacking index into `u32`, the same way
/// [`saturate_u16`] treats a coordinate.
#[must_use]
pub fn saturate_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}
