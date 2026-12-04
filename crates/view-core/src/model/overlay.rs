#[cfg(doc)]
use super::Model;
use crate::events::{PmItem, TabEntry, TabHandle};
use crate::model::BorderGrip;
use crate::native::geometry::OverlayBox;

/// The open tabs, present once nvim has sent at least one `tabline_update`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TablineState {
    pub current: TabHandle,
    pub tabs: Vec<TabEntry>,
}

/// The completion popup menu's current items and selection, present only
/// while it is open (`popupmenu_show`..`popupmenu_hide`).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct PopupmenuState {
    pub items: Vec<PmItem>,
    pub selected: i64,
    pub row: u64,
    pub col: u64,
    pub grid: i64,
}

impl PopupmenuState {
    /// Whether this popup is cmdline-sourced (its completion candidates
    /// come from the command line, e.g. `:set nu<Tab>`) rather than
    /// buffer-anchored (e.g. insert-mode keyword completion). `grid` is the
    /// wire's own distinguishing field, captured live in
    /// `docs/palette-popupmenu-source-wire-capture.md`: `-1` is not a grid
    /// handle nvim ever assigns to a window, so a cmdline-sourced popup
    /// sends it as a sentinel; every buffer-anchored popup carries a real,
    /// non-negative grid handle instead. The command palette renders a
    /// cmdline-sourced popup's items inline as its own completion rows and
    /// must never also let it reach the plain `Popupmenu` layer, or the
    /// same candidates would paint twice in two different places.
    #[must_use]
    pub fn is_cmdline_sourced(&self) -> bool {
        self.grid < 0
    }
}

/// Which surface currently owns input focus. Read from
/// [`Model::focus`]; never stored.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The embedded nvim engine's grid: keys, paste, and mouse route to
    /// `RpcCall`s.
    Engine,
    /// The native overlay identified by `OverlayId` owns the keyboard: keys
    /// and paste are consumed by that overlay instead of reaching the
    /// engine. Closing it is overlay-kind-specific rather than a generic
    /// `<Esc>` rule: a `Prompt` overlay forwards a key it accepts (its
    /// choice letters, `<CR>`, `<Esc>`) to the engine instead of closing
    /// itself, since the engine, not view, owns resolving it, and retires
    /// on the `cmdline_hide` that key comes back as -- the event, not a
    /// later keystroke, so a cancelled question leaves the screen the
    /// moment it is cancelled. A prompt nvim's own Lua answered, with no
    /// key of view's forwarded to it, has no such event to be told apart
    /// from a re-arm and still closes lazily on the next key. Mouse input
    /// is the exception, routing by position through [`Model::overlay_at`]
    /// rather than by focus.
    Native(OverlayId),
    /// A windowed surface owns the keyboard: the cursor sits in the window
    /// view opened for it, so keys route to that surface's own view. It is
    /// derived from the cursor's own grid, which nvim moves with every
    /// window command, so a `<C-w>h` into the tree and a click on it reach
    /// the same answer with nothing of view's involved.
    Pane(crate::native::geometry::NativeSurface),
}

/// One open native overlay: which overlay it is, how much of the terminal
/// it covers, and the feature state it paints and routes from.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    /// Identity, stable for as long as the overlay stays open, so an input
    /// routed to an overlay can be checked against the one that was on top
    /// when the frame was painted.
    pub id: OverlayId,
    /// The share of the terminal it covers; resolved to cells by
    /// [`Model::overlay_rect`].
    pub geometry: OverlayBox,
    /// Which feature this overlay belongs to, and its state.
    pub kind: OverlayKind,
}

/// Which native feature an overlay belongs to, carrying that feature's own
/// state.
///
/// **Feature state lives here, inside the stack element, and never in a
/// parallel `Option` field on [`Model`].** A `Model { picker:
/// Option<PickerState> }` beside the stack is two facts (open-ness and
/// presence) that must agree with nothing making them agree, which is the
/// defect deriving focus from the stack exists to remove. Holding the state
/// in the element makes an overlay that is open with no state, or holds
/// state while closed, unrepresentable.
///
/// `id` and `geometry` are struct fields rather than per-variant payloads
/// for the matching reason: no variant can forget them, and
/// [`Model::focus`] and [`Model::overlay_at`] stay total without a
/// per-feature arm.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayKind {
    /// A modal confirm-class prompt -- nvim blocked in its own input loop,
    /// waiting for an answer. See [`crate::native::prompt::PromptState`].
    Prompt(crate::native::prompt::PromptState),
    /// A fuzzy picker over files, buffers, or a live grep. Unlike a prompt,
    /// a picker never blocks nvim, so it can sit under a prompt on the
    /// stack: opening a confirm dialog while a picker is open pushes the
    /// prompt on top without closing the picker underneath, and
    /// [`Model::focus`] resolves to the prompt until it closes. The same
    /// rule holds from the other direction too: a `FeatureInvoke` opening a
    /// picker while a blocked-engine `Prompt` is already topmost inserts it
    /// beneath the prompt instead of stealing focus (via
    /// [`Model::insert_overlay_beneath_top`]), rather than pushing on top
    /// of it. See [`crate::native::picker::PickerState`].
    Picker(crate::native::picker::PickerState),
    /// The file tree sidebar, anchored flush left and full height rather
    /// than centered like a picker or prompt (see
    /// [`crate::native::geometry::Anchor::Left`]). Pushed on top like a
    /// picker, with the identical beneath-a-blocked-prompt fallback: `view`
    /// has no simultaneous multi-pane focus model, only a single topmost
    /// focus target, so a tree open beside an active engine buffer is one
    /// stack entry the same way a picker is, not a second pane. Opening a
    /// file from the tree issues `RpcCall::OpenPicked` and pops this overlay,
    /// the same "acting on a row closes the picker" shape a picker's own
    /// selection has. See [`crate::native::tree::TreeState`].
    Tree(crate::native::tree::TreeState),
    /// A `:messages`-style browse of `ToastHistory`'s ring, snapshotted at
    /// open time. Centered like a picker; navigable over that snapshot
    /// (`j`/`k`/`<C-d>`/`<C-u>`/`gg`/`G`), with `y` copying the selected
    /// line verbatim and `d` retracting the standing notice of its family
    /// (`crate::update::surfaces::message_history_key`). `<Esc>` is
    /// deliberately not among them: it falls to the `Focus::Native`
    /// match's generic fallback, which closes exactly this one overlay the
    /// same way it closes any other. See
    /// [`crate::native::palette::MessageHistoryState`].
    MessageHistory(crate::native::palette::MessageHistoryState),
    /// The key log, live: every mapping that fired, newest first. Opens
    /// without the keyboard so the keys a person watches fire still reach
    /// the editor; `:View keys focus` enters it. See
    /// [`crate::native::key_log::KeyLogView`].
    KeyLog(crate::native::key_log::KeyLogView),
    /// The interrupt/restart modal a wedged or lost engine escalates into,
    /// carrying which wedge opened it and how long that wedge has lasted.
    /// Pushed on top of whatever is already open, including a blocked-engine
    /// `Prompt`: an engine that has stopped answering cannot resolve that
    /// prompt either, so the recovery offer outranks it. See
    /// [`crate::native::supervision::EngineBusyState`].
    EngineBusy(crate::native::supervision::EngineBusyState),
    /// The agent panel, anchored flush right and full height -- the mirror
    /// of [`OverlayKind::Tree`]'s left-anchored sidebar, sitting beside an
    /// active buffer rather than centered over it. Pushed like a picker or
    /// tree, with the identical beneath-a-blocked-prompt fallback. Unlike
    /// every other overlay here it does not take focus merely by being open
    /// (see `Model::takes_focus`): a running agent session and the engine
    /// the user is editing in are two peers the user works with at once,
    /// not a question blocking one or the other, so an engine keystroke
    /// while the panel is only visible still reaches the engine.
    ///
    /// It does take focus, the same as any other overlay here, once the
    /// user has deliberately entered it (`open`/`focus`/`toggle`, see
    /// [`crate::native::ai_panel::AiPanelState::focused`]) -- consulted by
    /// `Model::takes_focus_now`, not by this static form. A permission
    /// request blocking the issuing agent's own turn answers through that
    /// real focus (`route_key`'s `Focus::Native(OverlayKind::Ai)` arm),
    /// never through a side channel ahead of the ordinary routing that
    /// every other focus-taking overlay already goes through.
    ///
    /// A unit marker, not a payload: the session state it renders lives in
    /// [`Model::ai_panel`] instead, so that closing this overlay (and
    /// dropping this variant) never drops the transcript, pending
    /// permission, or pending edits underneath it. See
    /// [`crate::native::ai_panel::AiPanelState`].
    Ai,
    /// The picture viewer over the pictures one open named. Rides the stack
    /// in both placements, like [`OverlayKind::MessageHistory`]: while the
    /// image surface is windowed, the pane nvim lays out draws it. See
    /// [`crate::native::image_view::ImageViewState`].
    Image(crate::native::image_view::ImageViewState),
    /// The media tile over the files one open named. Rides the stack in
    /// both placements, like [`OverlayKind::Image`]. See
    /// [`crate::native::media_view::MediaViewState`].
    Media(crate::native::media_view::MediaViewState),
    /// The browser tile over the page it shows. Rides the stack in both
    /// placements, like [`OverlayKind::Media`]. See
    /// [`crate::native::browser_view::BrowserState`].
    Browser(crate::native::browser_view::BrowserState),
}

/// Opaque identifier for an open native overlay, handed out by
/// [`Model::push_overlay`]. Unique among open overlays by construction, and
/// never reused, so a token outliving its overlay names nothing rather than
/// aliasing a later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayId(pub u64);

/// Who owns the mouse gesture in flight; see [`Model::mouse_capture`].
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseCapture {
    /// The named grid's pane received the press, so the rest of the gesture
    /// is forwarded to that grid wherever the pointer travels -- including
    /// off the pane entirely, which is why the grid is recorded here rather
    /// than resolved again per event.
    Engine(crate::grid::registry::GridId),
    /// The named overlay received the press.
    Overlay(OverlayId),
    /// The command palette received the press: it carries no [`OverlayId`]
    /// of its own (it paints straight off `engine.cmdline` in either
    /// placement, never through the overlay stack), so its capture is its
    /// own variant, which needs no overlay id.
    Palette,
    /// A border between two windows, or a sidebar's edge, received the
    /// press, so the drags that follow move it.
    Border(BorderGrip),
}
