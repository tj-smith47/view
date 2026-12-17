//! The render model: what to draw, independent of any frontend.
//!
//! [`render`] turns a [`Model`] into a [`Surface`]: an ordered list of
//! [`Layer`]s plus the real terminal cursor's position and shape. Pure
//! data, no drawing here; `view-tui` is the only crate that turns a
//! `Surface` into pixels.

pub mod cache;
mod media;
pub mod overlay;
mod picture;

pub use cache::SurfaceCache;
pub use media::{browser_frame, media_frame};
pub use picture::{fit_live, fit_picture, live_layer, picture_frame};
use picture::{hints_layer, picture_layer, tree_hover_layer};

use std::borrow::Cow;

use unicode_width::UnicodeWidthStr;
use view_core::events::{saturate_u16, PmItem};
use view_core::grid::registry::GridId;
#[cfg(test)]
use view_core::grid::registry::GLOBAL_GRID;
use view_core::grid::Grid;
use view_core::model::{
    CmdlineState, Focus, Model, NoticeColumn, Overlay, OverlayKind, PopupmenuState, TermCaps,
};
#[cfg(test)]
use view_core::native::geometry::{Anchor, OverlayBox};
use view_core::native::geometry::{NativeSurface, OverlayRect};
use view_core::native::palette::PaletteState;
use view_core::native::prompt::PromptState;
use view_core::native::speculate::PredictedCell;
use view_core::native::views::{
    AiPanelView, PaletteView, PickerView, PromptView, Span, StatuslineView, TreeView,
};

use crate::overlay::BorderSet;

/// A rectangular region in terminal cells, addressed the same way as
/// [`view_core::grid::Grid`]: `(row, col)` is the top-left corner.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub row: u16,
    pub col: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    /// A rect at `row`/`col` of `width` x `height`, in whatever coordinate
    /// space the caller is working in (this type carries no opinion about
    /// grid space versus terminal space).
    ///
    /// `Rect` is `#[non_exhaustive]`, so this is how any other crate builds
    /// one; the fields stay public because reading them is not a
    /// compatibility hazard the way a struct literal is.
    #[must_use]
    pub fn new(row: u16, col: u16, width: u16, height: u16) -> Self {
        Self {
            row,
            col,
            width,
            height,
        }
    }

    /// Clamps `self` to fit within a `bounds_width` x `bounds_height` grid:
    /// `row`/`col` are capped to the bounds first, then `width`/`height` are
    /// capped to whatever remains. A hostile rect (a huge row/col/width/
    /// height, as from an untrusted wire-derived value) always yields a
    /// rect fully inside the bounds rather than one that overflows past
    /// them or wraps through saturating arithmetic.
    #[must_use]
    pub fn clamp_to(self, bounds_width: u16, bounds_height: u16) -> Self {
        let row = self.row.min(bounds_height);
        let col = self.col.min(bounds_width);
        Self {
            row,
            col,
            width: self.width.min(bounds_width.saturating_sub(col)),
            height: self.height.min(bounds_height.saturating_sub(row)),
        }
    }
}

/// One region of the screen and what to paint into it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub rect: Rect,
    pub kind: LayerKind,
    /// The glyphs this layer's frame is drawn from, or `None` for a layer
    /// that carries no frame of its own.
    ///
    /// Resolved here, at render time, from the terminal capabilities
    /// [`Model::caps`] already holds, rather than at paint time: a `Surface`
    /// is then a complete description of the frame, and every consumer of
    /// one (the terminal painter, the oracle's rasterizer, a golden
    /// snapshot) draws the same border without a second capability lookup
    /// they could each answer differently.
    pub borders: Option<overlay::BorderSet>,
    /// The side of the frame's box this layer leaves out, or `None` for a
    /// frame drawn whole. A float docked beside gapless tiles shares its
    /// tile-side column with them, and the tiles' lines own that column,
    /// so `rect` stops one cell short of it.
    pub open: Option<OpenSide>,
}

/// A vertical side of a [`Layer`]'s frame.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenSide {
    Left,
    Right,
}

/// What a [`Layer`] paints.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum LayerKind {
    /// The embedded engine's grid, full-frame at z0.
    EngineGrid,
    /// The command line, present while nvim's command line is open.
    Cmdline(CmdlineState),
    /// One notice's toast box: its physical lines, already selected by
    /// `Messages::visible_toasts_in` (persistent error/warn boxes kept, the
    /// most recent transient ones filling what room remains) and split on
    /// the entry's own embedded line breaks -- one row per span-vec, in
    /// display order top to bottom.
    ///
    /// One layer per visible notice rather than one for the stack, which is
    /// what lets the top slot's box leave to the right while the ones below
    /// it slide up: two rects moving in different directions cannot be one
    /// rect. `slot` is this box's position in the painted stack counted from
    /// the top, the departing box included for as long as it is still on
    /// screen; `x_offset` is how many cells it has travelled toward the
    /// corner it is exiting through, `0` for every box that is not leaving.
    /// For a right (or unanchored-left) corner that travel moves `rect`'s
    /// own column, which `rect` already carries so a painter never
    /// re-derives a position from it. A left corner's column is already
    /// flush against 0 with nowhere further left a `u16` can express, so
    /// there `x_offset` instead tells the painter how many leading cells of
    /// each line's own text to leave behind -- the same slide read as a
    /// shrinking window into text moving out from under it.
    ///
    /// Each row is a single span in the notice's toast role, which carries
    /// its level (a toast has no per-segment structure to preserve), kept
    /// as a span-vec so the layer carries the same overlay-row shape every
    /// other overlay layer does.
    /// `paused` is set on the box at the top of the settled stack, and only
    /// there, while `Messages::paused` holds: the mark it puts in the border
    /// run is the whole of what tells a user a frozen stack apart from a
    /// stuck editor. The box on its way out never carries it -- its timer is
    /// already spent, and marking it would move the indicator down the stack
    /// for the length of a slide.
    Toast {
        lines: Vec<Vec<Span>>,
        slot: usize,
        x_offset: u16,
        left_corner: bool,
        paused: bool,
    },
    /// The top row: the tabpages or buffers across the middle, the host at
    /// the left edge and the agent's state at the right. A view built from
    /// the model, so the row can be dumped and compared without a session
    /// behind it.
    ///
    /// The one kind either look puts there. A second painter for
    /// `panes = "nvim"` drew the same names left-aligned from column 0,
    /// which the mouse router's centred hit test could not reach, so a
    /// click on that row selected the wrong tabpage or none at all.
    Pill(view_core::native::pill::PillView),
    /// The completion popup menu, present while it is open.
    Popupmenu(PopupmenuState),
    /// The startup shell view paints before the engine's first frame: a
    /// themed statusline placeholder bar plus a static "waiting for nvim"
    /// indicator, painted over the (empty, pre-attach) `EngineGrid` layer.
    /// Present only while `Model::chrome_painted` is `false`; `render()`
    /// drops it for good once the first grid `Flush` arrives. No animation lives here or in
    /// its `view-tui` painter: the runtime loop is timer-free, so this is a
    /// fixed glyph, never a frame that advances on its own clock.
    Shell,
    /// A fuzzy picker's prompt line and candidate rows.
    Picker(PickerView),
    /// A file tree's visible entries.
    Tree(TreeView),
    /// A native statusline's three composed segments.
    Statusline(StatuslineView),
    /// A prompt's question, typed answer, and fixed choices.
    Prompt(PromptView),
    /// A command palette's prompt line, commands, and their bindings.
    Palette(PaletteView),
    /// A titled list that takes no query: the windowed notification stream
    /// or ticker's entries, or the key log. The same rows a
    /// [`LayerKind::Palette`] carries, with no query row and no rule.
    Stream(PaletteView),
    /// The display-only glyphs
    /// [`view_core::native::speculate::SpeculateState::pending`] is holding
    /// ahead of the engine, painted over [`LayerKind::EngineGrid`] at the
    /// cells they are predicted for.
    ///
    /// Absent -- not merely empty -- from a `Surface` whenever nothing is
    /// pending, which is every frame outside a typing burst. A frame with no
    /// prediction to show therefore hands a painter and damage tracking
    /// nothing to do and forces no rebuild; what it does still spend is a
    /// frame builder re-asking an empty pending list and finding no layer to
    /// reconcile.
    ///
    /// Each cell's `row`/`col` stay in the engine grid's own coordinate
    /// space, the space `SpeculateState` produced them in, rather than being
    /// rebased onto the layer's rect: a painter already resolves the chrome
    /// offset for [`LayerKind::EngineGrid`], and one coordinate space for
    /// both grid-content layers is one fewer place the two can disagree
    /// about where a cell is. The rect is the bounding box of these cells in
    /// terminal space -- what the layer covers, for damage tracking and
    /// clipping -- never the whole grid: a full-grid rect would mark every
    /// row dirty on every keystroke of exactly the fast-typing burst
    /// speculation exists to accelerate.
    ///
    /// Every cell here is inside the live grid. A prediction that named a
    /// cell the grid does not have is dropped by [`render`] rather than
    /// clamped into range, per [`PredictedCell`]'s own contract: a clamped
    /// prediction paints a glyph the user never typed at the last real
    /// column and leaves it there until an authoritative redraw touches that
    /// exact cell.
    Speculated(Vec<PredictedCell>),
    /// A decoded picture, scaled to fill its rect two pixels to a cell.
    /// Unframed: the picture viewer's frame is the layer under it.
    Image(std::sync::Arc<view_core::model::DecodedImage>),
    /// A picture whose pixels are replaced in place, scaled like
    /// [`LayerKind::Image`]. Equal across frames of one stream at one seq,
    /// so a new seq repaints its rows and an unchanged one repaints nothing.
    Live(view_core::model::LiveFrame),
    /// The browser tile's link hints: each label at its cell, counted from
    /// the rect's top left, drawn over the page. Unframed: the page's
    /// picture is the layer under it.
    Hints(Vec<view_core::native::browser_view::HintMark>),
    /// The agent panel's composer line and transcript rows.
    Ai(AiPanelView),
    /// Blank cells between an edge-anchored overlay's frame and the tiles
    /// it covers ([`view_core::model::Model::overlay_gutter`]).
    Gutter,
}

/// The terminal cursor's shape, decoded from the active mode's
/// `mode_info_set` cursor style string. An empty or unrecognized style
/// string decodes to [`CursorShape::Block`], matching nvim's own fallback.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    /// Underline cursor; the `u8` is the cell height percentage.
    Horizontal(u8),
    /// Bar cursor; the `u8` is the cell width percentage.
    Vertical(u8),
}

/// The real terminal cursor: position plus shape. IME candidate windows and
/// screen readers key off the terminal's own cursor rather than anything
/// `view` paints into the grid, so this must always name a real cell when
/// the grid has one.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSpec {
    pub row: u16,
    pub col: u16,
    pub shape: CursorShape,
}

impl LayerKind {
    /// Whether this kind is one of the native overlays [`overlay::rows`]
    /// lays out, and therefore the kind of layer that carries a frame.
    ///
    /// Matched exhaustively (`LayerKind` is `#[non_exhaustive]` only to
    /// consumers outside this crate), so a new variant cannot be added
    /// without deciding which side of the line it falls on, here and in
    /// `overlay::body` alike.
    #[must_use]
    pub const fn is_native_overlay(&self) -> bool {
        match self {
            Self::Picker(_)
            | Self::Tree(_)
            | Self::Statusline(_)
            | Self::Prompt(_)
            | Self::Palette(_)
            | Self::Stream(_)
            | Self::Ai(_) => true,
            Self::EngineGrid
            | Self::Cmdline(_)
            | Self::Toast { .. }
            | Self::Pill(_)
            | Self::Popupmenu(_)
            | Self::Speculated(_)
            | Self::Image(_)
            | Self::Live(_)
            | Self::Hints(_)
            | Self::Gutter
            | Self::Shell => false,
        }
    }
}

impl Layer {
    /// The one [`Layer`] constructor: `kind` decides whether the layer
    /// carries a frame, and `caps` decides the charset it is drawn from
    /// when it does (see [`BorderSet::for_caps`]).
    ///
    /// Deriving the frame rather than accepting it is what makes the two
    /// silent-blank mismatches unrepresentable. A native overlay handed no
    /// charset painted nothing at all (`view-tui`'s painter has no frame to
    /// draw and refuses to draw half of one), and an engine grid handed a
    /// charset framed nothing (`overlay::rows` has no body to lay out) --
    /// in both directions a caller got an empty rect with nothing failing
    /// loudly. `kind` is the only fact either outcome ever depended on, so
    /// it is the only fact the caller supplies.
    #[must_use]
    pub fn new(rect: Rect, kind: LayerKind, caps: TermCaps) -> Self {
        let borders = kind.is_native_overlay().then(|| BorderSet::for_caps(caps));
        Self {
            rect,
            kind,
            borders,
            open: None,
        }
    }

    /// The whole box this layer's frame is laid out on: `rect`, and the
    /// column [`Self::open`] leaves out.
    #[must_use]
    pub fn frame_rect(&self) -> Rect {
        let Rect {
            row,
            col,
            width,
            height,
        } = self.rect;
        match self.open {
            Some(OpenSide::Left) => {
                Rect::new(row, col.saturating_sub(1), width.saturating_add(1), height)
            }
            Some(OpenSide::Right) => Rect::new(row, col, width.saturating_add(1), height),
            None => self.rect,
        }
    }
}

/// What to paint: an ordered (z ascending) list of layers plus the real
/// terminal cursor spec.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub layers: Vec<Layer>,
    pub cursor: Option<CursorSpec>,
}

impl Surface {
    /// A surface holding exactly `layers`, with no terminal cursor.
    ///
    /// [`render`] builds a live frame from a [`Model`]; this builds one from
    /// a description, for a consumer that already knows the exact layers it
    /// wants painted -- a golden pinning how a layer is framed, or a
    /// scripted screen handed straight to a rasterizer. `Surface` is
    /// `#[non_exhaustive]`, so without this it cannot be built outside this
    /// crate at all, and every such consumer would have to route through a
    /// `Model` it has no other use for.
    #[must_use]
    pub fn from_layers(layers: Vec<Layer>) -> Self {
        Self {
            layers,
            cursor: None,
        }
    }

    /// Whether this frame carries anything a live prediction put there: the
    /// question a measurement asks of a terminal write it has to attribute.
    ///
    /// Answered from the built frame rather than from
    /// [`SpeculateState::pending`](view_core::native::speculate::SpeculateState::pending)
    /// directly, and the two are not the same question. The pending list is
    /// what the reconciler holds; this layer is what survived
    /// [`render`]'s off-grid filter and reached the painter, so a prediction
    /// naming a cell the grid does not have -- pending, never painted --
    /// answers `false` here, which is what a write-attribution needs.
    ///
    /// # A caret-only frame counts
    ///
    /// The predicted glyphs are written once and then sit unchanged in the
    /// painter's shadow, so a later frame taken while the same prediction is
    /// still pending emits no glyph bytes for it at all -- only the cursor
    /// escape, which `cursor_spec` has standing one past the last predicted
    /// cell. That write is still the prediction's doing (it names a column
    /// the engine's own cursor is not at), it still reaches the terminal, and
    /// it is counted: an attribution that ignored it would report a paint
    /// nothing explains on exactly the frames speculation is holding the
    /// caret out ahead.
    ///
    /// It needs no test of its own here because the caret cannot be advanced
    /// without this layer being present: `speculated_col` advances only for a
    /// pending cell that is on-grid, and every on-grid pending cell is in
    /// this layer (see `a_caret_advance_cannot_happen_without_the_layer`).
    #[must_use]
    pub fn carries_speculation(&self) -> bool {
        self.layers
            .iter()
            .any(|layer| matches!(&layer.kind, LayerKind::Speculated(cells) if !cells.is_empty()))
    }
}

/// The size the grid layer is painted at: the engine's own grid, or an
/// empty rect until nvim has drawn content into it.
///
/// The startup shell owns the screen until then, and the layer carrying a
/// grid nvim has not written to is the one thing that must not reach the
/// terminal over it. Every surface above it -- the cmdline, the messages,
/// the popupmenu, the native overlays -- paints regardless, so nothing a
/// startup needs the screen for waits on this.
///
/// One derivation for the whole crate: the statusline bar's own width
/// follows it, and a cache refreshing that bar at the engine's width while
/// the frame around it was built at zero is a frame that disagrees with
/// itself.
pub(crate) fn painted_grid_size(model: &Model) -> (u16, u16) {
    if model.chrome_painted {
        model.engine.painted_grid().size()
    } else {
        (0, 0)
    }
}

/// The width the statusline bar lays its own view out at: the engine
/// grid's width once there is one, and the terminal's own less the ring on
/// the startup frame, which has no grid to measure.
pub(crate) fn statusline_width(model: &Model) -> u16 {
    if model.chrome_painted {
        painted_grid_size(model).0
    } else {
        model.term_width.saturating_sub(model.look.ring())
    }
}

/// Where the engine grid's cell `(0, 0)` lands on the terminal, as
/// `(row, col)`.
///
/// Two terms, and every position built from a grid coordinate spends both:
/// the chrome rows reserved above the grid, and the cell the tiled look
/// moves the whole grid in by on each axis so the ring has somewhere to
/// draw. A position that added only the first sat one cell up and one cell
/// left of the cell it named, which is where the caret, the predicted
/// glyph and both popup menus were drawn under tiles.
#[must_use]
pub fn grid_origin(model: &Model) -> (u16, u16) {
    let inset = model.look.grid_offset();
    (model.chrome_rows().saturating_add(inset), inset)
}

/// Builds the [`Surface`] for one frame from `model`.
///
/// The top row is the only persistent chrome above the grid: when it is
/// showing, [`Model::chrome_rows`] reserves one row for it and this offsets
/// the `EngineGrid` layer, the cursor, and every grid-space overlay
/// (cmdline, messages, popupmenu) down by that many rows, so the row is
/// never shared with buffer content. Overlays otherwise
/// paint directly over the grid at rest: they are transient (present only
/// while their originating state is `Some`/non-empty) and vanish the frame
/// after nvim clears that state.
///
/// # Z-order
///
/// Ascending: the engine grid (with any speculation directly over it), then
/// the persistent chrome (shell placeholder, the top row, statusline), then the
/// native overlays in stack order, and last nvim's own transient surfaces --
/// cmdline (or the palette standing in for it), messages, popupmenu. Those
/// three are last because they are ephemeral notice: they exist only while
/// nvim is actively showing something and vanish the frame after, so a
/// native overlay that outranked them would silently swallow whatever the
/// editor was trying to say for as long as it stayed open.
///
/// Total: any `Model`, including a hostile or partially-initialized one,
/// yields a valid `Surface`. Never panics.
///
/// "Valid" is bounded by the engine grid's own reported `(grid_w, grid_h)`,
/// not by the terminal frame: the `EngineGrid` layer's rect is always
/// exactly `grid_w`x`grid_h` at [`grid_origin`], by construction,
/// but for one transient frame -- a `TablineUpdate` crossing the 1-tab
/// chrome-reservation boundary before nvim's matching `GridResize` round
/// trips -- that offset rect can extend past `model.term_height`. This
/// function does not clip to the frame; the paint layer's `clip_to_frame`
/// is what keeps that transient from indexing past the terminal buffer.
#[must_use]
pub fn render(model: &Model) -> Surface {
    let engine = &model.engine;
    let (grid_w, grid_h) = painted_grid_size(model);
    let offset = model.chrome_rows();
    let origin = grid_origin(model);

    let mut layers = vec![Layer::new(
        Rect::new(origin.0, origin.1, grid_w, grid_h),
        LayerKind::EngineGrid,
        model.caps,
    )];

    // directly above the grid it predicts and below everything else: a
    // prediction is a guess about buffer content, so it belongs where buffer
    // content is, and an overlay that opened over it (a prompt, a picker,
    // the cmdline) is authoritative chrome that must never be shown through
    // a stale glyph underneath it
    if let Some(layer) = speculated_layer(model, origin) {
        layers.insert(SPECULATED_LAYER_INDEX, layer);
    }

    if !model.chrome_painted {
        // sized from the real terminal, not the (still 0x0 pre-attach)
        // engine grid: the very first shell paint happens before nvim has
        // ever sent a grid_resize, so grid_w/grid_h are not yet meaningful
        // dimensions to paint a placeholder into
        // under the row the pill reserved, which is reserved from the
        // first frame: a shell frame ringing the whole terminal puts its
        // top edge where the names go and then jumps down a row at the
        // first flush
        layers.push(Layer::new(
            Rect::new(
                offset,
                0,
                model.term_width,
                model.term_height.saturating_sub(offset),
            ),
            LayerKind::Shell,
            model.caps,
        ));
    }

    // `pill::shows` is the single source for the row, and `chrome_rows()`
    // is the same answer: this layer's placement must never disagree with
    // the reservation `grid_target()` makes, or a row gets reserved with
    // nothing painted into it or the tab line paints over buffer content.
    // Read off the model, so the host and the agent word stand on row 0
    // from the first frame, before any tabline event arrives
    if view_core::native::pill::shows(model) {
        // the whole terminal width under either look, the ring included:
        // the pill stands above the outer frame, which is what leaves the
        // frame's own top edge unbroken, and it is the width the mouse
        // router hit-tests the row at
        layers.push(Layer::new(
            Rect::new(0, 0, model.term_width, 1),
            LayerKind::Pill(view_core::native::pill::PillView::from_model(model)),
            model.caps,
        ));
    }
    if model.statusline_rows() > 0 {
        let ring = model.look.ring();
        let bar_width = statusline_width(model);
        // `grid_target()` already shrank the engine's own grid by
        // `statusline_rows()` and by the ring, so the two together put the
        // bar on the terminal's own bottom row, and a row recomputed from
        // `term_height` would disagree the moment a resize is still in
        // flight to nvim. The startup frame has no grid yet, and the same
        // arithmetic there put a two-cell bar in the ring's top-left
        // corner, so that one frame takes the terminal's bottom row.
        let bar_row = if model.chrome_painted {
            offset.saturating_add(grid_h).saturating_add(ring)
        } else {
            model.term_height.saturating_sub(model.statusline_rows())
        };
        layers.push(Layer::new(
            Rect::new(
                bar_row,
                0,
                bar_width.saturating_add(ring),
                model.statusline_rows(),
            ),
            LayerKind::Statusline(engine.statusline.view(bar_width)),
            model.caps,
        ));
    }
    // native overlays sit above the grid and the persistent chrome, and
    // within the stack the tail is the one holding focus, so painting in
    // stack order puts the focused overlay on top of the ones it opened
    // over. They stop below nvim's own transient surfaces, which are pushed
    // after this: a toast, a completion menu or a cmdline is ephemeral
    // notice the user is being shown right now, and a right-pinned panel
    // covering the exact top-right corner the messages box pins itself to
    // hid every one of them -- including the panel's own review and
    // permission notices, which travel that same Messages layer.
    //
    // The one exception is the message history: those notices are read in
    // it and `d` is how they are taken down, so a box standing over the
    // list the user opened hides its own remedy. It is painted after the
    // toasts and the completion menu below, and only while it holds the top
    // of the stack.
    //
    // The busy modal is the other: the command line that wedged nvim stays
    // on screen for as long as the wedge does, since the engine that would
    // hide it is the one not answering, so a modal under it is never seen.
    //
    // The picker is the third: a toast over its list hides the rows being
    // chosen from, and the stack holds its notices until it closes. The
    // picture viewer is the fourth, held the same way.
    let overlays = model.overlays();
    let (under_toasts, over_toasts) = match overlays.last() {
        Some(open)
            if matches!(
                open.kind,
                OverlayKind::MessageHistory(_)
                    | OverlayKind::EngineBusy(_)
                    | OverlayKind::Picker(_)
                    | OverlayKind::Image(_)
            ) =>
        {
            overlays.split_at(overlays.len().saturating_sub(1))
        }
        _ => (overlays, &overlays[overlays.len()..]),
    };
    layers.extend(
        under_toasts
            .iter()
            .flat_map(|open| native_layers(model, open)),
    );
    // whether a Prompt overlay currently holds the stack's top: it already
    // renders this exact cmdline state as its own floating input line (see
    // `overlay::prompt_body`), so painting it a second time here, in either
    // shape below, would double-paint the same typed text
    let prompt_open = matches!(
        model.overlays().last().map(|open| &open.kind),
        Some(OverlayKind::Prompt(_))
    );
    let painted = painted_cmdline(model);
    if let Some(cmdline) = painted.as_deref() {
        if prompt_open {
            // nothing to add: the Prompt overlay already covers this
        } else if model.palette_enabled {
            // A windowed palette paints through this same arm, at
            // `palette_rect`'s full-width band (`Model::palette_rect`'s
            // own doc) -- one `PaletteView` and one push, whichever
            // placement is live, so the tile and the float always carry the
            // same picture of the command line; only a cmdline-sourced
            // popupmenu (`is_cmdline_sourced`) renders inside the palette,
            // and a buffer-anchored completion (insert-mode keyword/LSP
            // completion) keeps its own `Popupmenu` layer below, at the
            // cursor
            let completion = engine
                .popupmenu
                .as_ref()
                .filter(|pm| pm.is_cmdline_sourced())
                .cloned();
            let state = PaletteState::new(cmdline.clone(), completion)
                .with_drawn(view_core::native::palette::drawn_rows(model));
            let rect = palette_rect(model);
            layers.push(Layer::new(
                Rect::new(rect.row, rect.col, rect.width, rect.height),
                LayerKind::Palette(state.into_view()),
                model.caps,
            ));
        } else {
            layers.push(overlay_layer(
                Rect::new(grid_h.saturating_sub(1), 0, grid_w, 1),
                (grid_w, grid_h),
                origin,
                LayerKind::Cmdline(cmdline.clone()),
                model.caps,
            ));
        }
    }
    if let Some(column) = live_notice_column(model) {
        layers.extend(toast_layers(model, column, origin));
    }
    if let Some(pm) = &engine.popupmenu {
        // mirrors, term for term, the condition the cmdline block above
        // actually built a `completion` under: only when every one of
        // those held true did this same popupmenu's rows already reach a
        // palette box. Anything less -- palette off, a Prompt on top, or
        // (defensively) no command line being painted at all despite a
        // cmdline-sourced grid sentinel -- means nothing painted it, so it
        // keeps its own layer rather than vanishing with nowhere its rows
        // were shown.
        let consumed_by_palette =
            model.palette_enabled && !prompt_open && painted.is_some() && pm.is_cmdline_sourced();
        if !consumed_by_palette {
            if pm.is_cmdline_sourced() {
                if let Some(layer) =
                    cmdline_popupmenu_layer(model, grid_h, origin, engine.cmdline.as_ref(), pm)
                {
                    layers.push(layer);
                }
            } else {
                let row = saturate_u16(pm.row);
                let col = saturate_u16(pm.col);
                let width = popupmenu_width(&pm.items).min(grid_w).max(1);
                let height = u16::try_from(pm.items.len()).unwrap_or(u16::MAX).max(1);
                layers.push(overlay_layer(
                    Rect::new(row, col, width, height),
                    (grid_w, grid_h),
                    origin,
                    LayerKind::Popupmenu(pm.clone()),
                    model.caps,
                ));
            }
        }
    }
    // after the completion menu as well: a wedge leaves up whatever menu
    // the command that caused it opened, for the same reason it leaves the
    // command line up
    layers.extend(
        over_toasts
            .iter()
            .flat_map(|open| native_layers(model, open)),
    );

    let cursor = cursor_spec(model, origin, &layers);
    Surface { layers, cursor }
}

/// The widest of the given (already-selected-as-visible) physical lines, in
/// terminal display cells (not characters: a wide character, e.g. a CJK
/// ideograph, occupies two cells, and sizing this layer by char count
/// instead would clip or misalign exactly that content). Widest *line*, not
/// widest total: summing every line's width together (as if they shared one
/// row) would size the box far wider than any row it actually paints needs
/// to be.
fn messages_width(lines: &[Vec<Span>]) -> u16 {
    lines
        .iter()
        .map(|spans| spans.iter().map(|s| s.text.width()).sum::<usize>())
        .max()
        .and_then(|w| u16::try_from(w).ok())
        .unwrap_or(u16::MAX)
}

/// One framed toast box's outer size: the widest line it holds plus the
/// frame, clipped to the notice column.
///
/// The floors match `Messages::visible_toasts_in`' own: a pre-attach frame
/// (a column still 0 wide, e.g. a native toast pushed before the engine's
/// first `GridResize`) still reserves a box rather than vanishing until
/// real grid content arrives, and `paint::toast`'s width/height-under-2
/// guard is what degrades a column too small for the frame to a blank fill
/// instead of a panic.
fn toast_box(lines: &[Vec<Span>], column_w: u16) -> (u16, u16) {
    let width = messages_width(lines)
        .min(column_w.saturating_sub(2))
        .max(1)
        .saturating_add(2);
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .max(1)
        .saturating_add(2);
    (width, height)
}

/// The notice column this frame stacks into, or `None` while no notice is
/// up and none is leaving.
pub(crate) fn live_notice_column(model: &Model) -> Option<NoticeColumn> {
    (!model.engine.messages.entries.is_empty() || model.toast_motion.is_some())
        .then(|| model.notice_column())
}

/// The toast stack: one framed box per visible notice, nearest the
/// column's stacking end first, plus the box a dismissal is still carrying
/// off toward the column's edge. Every box stays inside `column`
/// ([`Model::notice_column`]), the exit slide included.
///
/// The stack is already in its final state here -- the departed notice is
/// out of `Messages::entries` -- so the motion decides only where the boxes
/// are drawn. The departing box keeps the slot it held; the boxes at and
/// beyond the slot it vacated sit `y_shift` rows farther from the corner
/// than the home they are settling into, and the ones nearer the corner do
/// not move at all. `y_shift` runs from the departing box's full height
/// down to nothing over the motion, which is the slide toward the corner,
/// and the same eased fraction drives that box's own `x_offset` -- one
/// motion, on one clock.
///
/// The departing box is pushed last, so it composites over the stack
/// arriving underneath it instead of being cleared by it.
fn toast_layers(model: &Model, column: NoticeColumn, origin: (u16, u16)) -> Vec<Layer> {
    let (top, _, column_w, column_h) = column.rect;
    let grow_down = column.from_top;
    let paused = model.engine.messages.paused();
    let stack = model
        .engine
        .messages
        .visible_toasts_in(usize::from(column_h).max(3), column_w);
    let leaving = model.toast_motion.as_ref().map(|motion| {
        let (lines, slot) = motion.exiting();
        let (width, height) = toast_box(lines, column_w);
        Leaving {
            lines: lines.to_vec(),
            slot: slot.min(stack.len()),
            height,
            x_offset: motion.cells_of(width),
            y_shift: height.saturating_sub(motion.cells_of(height)),
        }
    });
    if stack.is_empty() && leaving.is_none() {
        return Vec::new();
    }
    let vacated = leaving.as_ref().map_or(usize::MAX, |l| l.slot);
    let y_shift = leaving.as_ref().map_or(0, |l| l.y_shift);
    // the box's own top row, `dist` cells from the stacking end: measured
    // down from the column's top for a stack growing down, up from its
    // bottom otherwise, so both directions share one accumulator and only
    // its reading differs
    let bottom = top.saturating_add(column_h);
    let to_row = |dist: u16, height: u16| -> u16 {
        if grow_down {
            top.saturating_add(dist)
        } else {
            bottom.saturating_sub(dist).saturating_sub(height).max(top)
        }
    };
    let mut layers = Vec::with_capacity(stack.len().saturating_add(1));
    let mut dist: u16 = 0;
    let mut vacated_row: u16 = top;
    for (i, lines) in stack.into_iter().enumerate() {
        let (_, height) = toast_box(&lines, column_w);
        let near_row = to_row(dist, height);
        if i == vacated {
            vacated_row = near_row;
        }
        let at = if i >= vacated {
            if grow_down {
                near_row.saturating_add(y_shift)
            } else {
                near_row.saturating_sub(y_shift).max(top)
            }
        } else {
            near_row
        };
        let placement = Placement {
            slot: if i >= vacated { i.saturating_add(1) } else { i },
            x_offset: 0,
            paused: i == 0 && paused,
        };
        layers.push(toast_layer(
            lines, placement, at, column, origin, model.caps,
        ));
        dist = dist.saturating_add(height);
    }
    if let Some(leaving) = leaving {
        let at = if leaving.slot < layers.len() {
            vacated_row
        } else {
            to_row(dist, leaving.height)
        };
        let placement = Placement {
            slot: leaving.slot,
            x_offset: leaving.x_offset,
            paused: false,
        };
        let layer = toast_layer(leaving.lines, placement, at, column, origin, model.caps);
        // a box that has travelled its own width is entirely past the edge
        // it is leaving through; it leaves the stack, so the paint shadow
        // has no empty rect to pair against
        if layer.rect.width > 0 {
            layers.push(layer);
        }
    }
    layers
}

/// The departing box's presentation state for one frame of the motion.
struct Leaving {
    lines: Vec<Vec<Span>>,
    slot: usize,
    height: u16,
    x_offset: u16,
    y_shift: u16,
}

/// Everything about one toast box that is not its content or its row: the
/// three [`LayerKind::Toast`] fields a caller decides, carried together so
/// the builder below stays inside clippy's argument budget.
struct Placement {
    slot: usize,
    x_offset: u16,
    paused: bool,
}

/// One toast box as a [`Layer`]: against the column edge its corner names,
/// shifted `x_offset` cells further toward that edge while it is on its way
/// out. A box at the left edge exits by shrinking its visible width from
/// the right, since the cells past that edge are a frame or another pane;
/// a box at the right edge slides and is clipped by [`overlay_layer`] at
/// the column's own right edge, so both directions stop where the column
/// does.
fn toast_layer(
    lines: Vec<Vec<Span>>,
    placement: Placement,
    row: u16,
    column: NoticeColumn,
    origin: (u16, u16),
    caps: TermCaps,
) -> Layer {
    let (top, col, column_w, column_h) = column.rect;
    let left_corner = column.left_edge;
    let (width, height) = toast_box(&lines, column_w);
    let visible_width = width.saturating_sub(placement.x_offset);
    let at = if left_corner {
        col
    } else {
        col.saturating_add(column_w)
            .saturating_sub(width)
            .saturating_add(placement.x_offset)
    };
    overlay_layer(
        Rect::new(row, at, visible_width, height),
        (col.saturating_add(column_w), top.saturating_add(column_h)),
        origin,
        LayerKind::Toast {
            lines,
            slot: placement.slot,
            x_offset: placement.x_offset,
            left_corner,
            paused: placement.paused,
        },
        caps,
    )
}

/// The widest popup menu item's [`PmItem::display_text`], in terminal
/// display cells (see [`messages_width`] for why cells rather than chars).
fn popupmenu_width(items: &[PmItem]) -> u16 {
    items
        .iter()
        .map(|i| i.display_text().width())
        .max()
        .and_then(|w| u16::try_from(w).ok())
        .unwrap_or(u16::MAX)
}

/// `Model::palette_rect` as a [`Rect`]: that call already answers in
/// terminal-absolute cells (the chrome rows are baked in there, so nothing
/// here adds them a second time). [`render`] (which paints the box),
/// [`palette_cursor`] (which places the caret inside it) and mouse
/// hit-testing (`view-core`'s `position_owner`) all resolve through
/// `Model::palette_rect`, so none of the three can disagree about where the
/// box actually is.
fn palette_rect(model: &Model) -> Rect {
    let rect = model.palette_rect();
    Rect::new(rect.row, rect.col, rect.width, rect.height)
}

/// Where a cmdline-sourced popupmenu (`pm.grid < 0`) paints when the
/// palette is off.
///
/// Per the live wire capture
/// (`docs/palette-popupmenu-source-wire-capture.md`), `pm.row`/`pm.col` are
/// cmdline-relative, not grid coordinates: `row` counts lines below the
/// cmdline's own row, `col` counts cells into the typed content only (not
/// `firstc`/`prompt`). Routing them through [`overlay_layer`]'s grid-space
/// clamp-then-offset would misread them as an absolute grid position, which
/// is exactly the bug this fixes -- so this builds the terminal-absolute
/// rect directly instead. The raw (non-palette) `Cmdline` layer this menu
/// completes always paints on the grid's own last row, leaving no room to
/// grow downward, so a `row` that would run past the bottom of the terminal
/// flips to grow upward from the cmdline instead -- the same flip any popup
/// placement makes when its preferred side does not fit. `None` when the
/// popupmenu claims a cmdline source but no cmdline is actually open:
/// fabricating a position for that combination would show content nothing
/// else claims to be showing.
fn cmdline_popupmenu_layer(
    model: &Model,
    grid_h: u16,
    origin: (u16, u16),
    cmdline: Option<&CmdlineState>,
    pm: &PopupmenuState,
) -> Option<Layer> {
    let cmdline = cmdline?;
    let prefix_cols = cmdline.firstc.chars().count() + cmdline.prompt.chars().count();
    let cmdline_row = grid_h.saturating_sub(1).saturating_add(origin.0);
    let width = popupmenu_width(&pm.items).min(model.term_width).max(1);
    let height = u16::try_from(pm.items.len()).unwrap_or(u16::MAX).max(1);
    let row_offset = saturate_u16(pm.row);
    let below = cmdline_row.saturating_add(1).saturating_add(row_offset);
    let row = if below.saturating_add(height) <= model.term_height {
        below
    } else {
        cmdline_row
            .saturating_sub(height)
            .saturating_sub(row_offset)
    };
    let col = u16::try_from(prefix_cols)
        .unwrap_or(u16::MAX)
        .saturating_add(saturate_u16(pm.col))
        .saturating_add(origin.1);
    let rect = Rect::new(row, col, width, height).clamp_to(model.term_width, model.term_height);
    Some(Layer::new(
        rect,
        LayerKind::Popupmenu(pm.clone()),
        model.caps,
    ))
}

/// Builds one grid-space overlay [`Layer`]: `rect` is first clamped to
/// `bounds` (the grid's own coordinate space, which is what wire-derived
/// positions like a popup menu's `(row, col)` are expressed in), then
/// translated by `origin` ([`grid_origin`]: the reserved chrome rows on the
/// row axis, and the tiled look's inset on both) to land in the terminal's
/// own coordinate space. Clamping before translating means a
/// hostile or stale position/size from wire-derived state can never place a
/// layer outside the current grid, regardless of whether chrome is
/// currently reserved.
fn overlay_layer(
    rect: Rect,
    bounds: (u16, u16),
    origin: (u16, u16),
    kind: LayerKind,
    caps: TermCaps,
) -> Layer {
    let clamped = rect.clamp_to(bounds.0, bounds.1);
    Layer::new(
        Rect {
            row: clamped.row.saturating_add(origin.0),
            col: clamped.col.saturating_add(origin.1),
            ..clamped
        },
        kind,
        caps,
    )
}

/// Where both frame builders place the [`LayerKind::Speculated`] layer:
/// immediately above the [`LayerKind::EngineGrid`] layer that is always this
/// list's first entry.
///
/// A constant rather than a rule each builder re-derives, because
/// [`cache::SurfaceCache`] inserts this layer into an already-built frame and
/// a position that disagreed with [`render`]'s by one would be a z-order the
/// equivalence guard reports as a whole-frame divergence. Both sides insert
/// *at* this index, so neither can drift from the other by growing the
/// layers around it; the engine grid layer every frame opens with is what
/// keeps the index inside the list for `Vec::insert`.
pub(crate) const SPECULATED_LAYER_INDEX: usize = 1;

/// The [`LayerKind::Speculated`] layer for whatever `model` currently has
/// pending, or `None` when nothing is pending, or when every pending
/// prediction names a cell its own pane no longer has.
///
/// Each [`PredictedCell`] arrives grid-local (see [`PredictedCell::row`]),
/// so it is translated to screen space here, once, against the pane that
/// owns it -- the paint side (`paint_speculated`) only ever sees absolute
/// coordinates, matching every other layer this module builds. A pane that
/// has been hidden or destroyed since the prediction was made answers
/// [`pane_origin`](view_core::grid::registry::GridRegistry::pane_origin)
/// with `None`, which drops that cell rather than painting it at a stale or
/// wrong screen position.
///
/// Off-grid predictions are dropped here, one by one, rather than the layer
/// being clamped as a whole: predictions on a wrapped line are a mix of
/// cells the grid has and cells it does not, and clamping the rect around
/// all of them would drag the survivors' glyphs to the grid edge (see
/// [`PredictedCell`]).
fn speculated_layer(model: &Model, origin: (u16, u16)) -> Option<Layer> {
    let registry = model.engine.painted_grids();
    let cells: Vec<PredictedCell> = model
        .speculate
        .pending()
        .iter()
        .filter_map(|cell| {
            let (orow, ocol) = registry.pane_origin(cell.grid)?;
            let (grid_w, grid_h) = registry.grid(cell.grid)?.size();
            // a grid painted cut at a shrunk slot's frame, or short of a
            // docked float, shows no cell past the cut
            let text = registry.pane_text(cell.grid);
            let (grid_w, grid_h) = text.map_or((grid_w, grid_h), |(_, _, w, h)| (w, h));
            if cell.row >= grid_h || cell.col >= grid_w {
                return None;
            }
            Some(PredictedCell {
                row: cell.row.saturating_add(orow),
                col: cell.col.saturating_add(ocol),
                ..*cell
            })
        })
        .collect();
    let top = cells.iter().map(|cell| cell.row).min()?;
    let bottom = cells.iter().map(|cell| cell.row).max()?;
    let left = cells.iter().map(|cell| cell.col).min()?;
    let right = cells.iter().map(|cell| cell.col).max()?;
    Some(Layer::new(
        Rect::new(
            top.saturating_add(origin.0),
            left.saturating_add(origin.1),
            right.saturating_sub(left).saturating_add(1),
            bottom.saturating_sub(top).saturating_add(1),
        ),
        LayerKind::Speculated(cells),
        model.caps,
    ))
}

/// The framed [`Layer`] for one open native overlay, or `None` for an
/// overlay carrying no paintable content.
///
/// The rect comes from [`Model::overlay_rect`], the same resolution
/// `update()`'s mouse hit-test routes a click through, so paint and routing
/// cannot disagree about where an overlay is. The border charset comes from
/// the terminal's own probed capabilities, resolved once here rather than
/// per painter.
fn native_layer(model: &Model, open: &Overlay) -> Option<Layer> {
    // a windowed surface's state rides the overlay stack the way a
    // floating one's does; what draws it is the pane compositor, and a
    // float here would put a second copy over the tile
    if !model.draws_as_overlay(&open.kind) {
        return None;
    }
    let cells = model.overlay_rect(open);
    let kind = layer_kind(model, &open.kind, cells.height, cells.width)?;
    let mut layer = Layer::new(
        Rect::new(cells.row, cells.col, cells.width, cells.height),
        kind,
        model.caps,
    );
    layer.open = model.joined_anchor(open).map(|anchor| match anchor {
        view_core::native::geometry::Anchor::Left => OpenSide::Right,
        _ => OpenSide::Left,
    });
    match layer.open {
        Some(OpenSide::Left) => {
            layer.rect.col = layer.rect.col.saturating_add(1);
            layer.rect.width = layer.rect.width.saturating_sub(1);
        }
        Some(OpenSide::Right) => layer.rect.width = layer.rect.width.saturating_sub(1),
        None => {}
    }
    Some(layer)
}

/// [`native_layer`], with the blank gutter beside it under gapped tiles
/// painted first.
fn native_layers(model: &Model, open: &Overlay) -> impl Iterator<Item = Layer> {
    let framed = native_layer(model, open);
    let picture = match &open.kind {
        OverlayKind::Tree(tree) => tree_hover_layer(model, tree, framed.as_ref()),
        kind => framed
            .as_ref()
            .and_then(|frame| picture_layer(model, kind, frame)),
    };
    let gutter = framed
        .as_ref()
        .and(model.overlay_gutter(open))
        .map(|gutter| {
            Layer::new(
                Rect::new(gutter.row, gutter.col, gutter.width, gutter.height),
                LayerKind::Gutter,
                model.caps,
            )
        });
    let hints = framed
        .as_ref()
        .and_then(|frame| hints_layer(model, &open.kind, frame));
    gutter.into_iter().chain(framed).chain(picture).chain(hints)
}

/// What the agent panel says about reaching the attention list while a
/// second agent runs and the panel holds the keyboard with no question
/// waiting: every key typed in it goes to the composer.
const LIST_HINT: &str = "Esc, then <leader>aa: the agent list";

/// [`LIST_HINT`] where `<leader>aa` is not the default key view
/// registered, or was a mapping of the person's own.
const LIST_HINT_VERB: &str = "Esc, then :View ai agents: the agent list";

/// The hint while a question waits in front, whose answers are digits.
const LIST_HINT_QUESTION: &str = "a: the agent list";

/// The hint the agent panel draws for reaching the attention list.
fn list_hint(model: &Model) -> &'static str {
    if model.ai_panel().pending_permission.is_some() {
        return LIST_HINT_QUESTION;
    }
    let registered = model
        .claimed_keys()
        .iter()
        .any(|claim| claim.feature == "ai" && claim.verb == "agents" && !claim.had_user_mapping);
    if registered {
        LIST_HINT
    } else {
        LIST_HINT_VERB
    }
}

/// The agent panel's view at `height` x `width`: the attention list while
/// it is open, else the conversation in front. While a second agent runs,
/// the conversation's title starts with the number of the agent in front
/// and, with the keyboard in the panel, a row says how to reach the list
/// from there.
#[must_use]
pub fn agent_panel_view(model: &Model, height: u16, width: u16, has_keyboard: bool) -> AiPanelView {
    let fleet = model.fleet();
    if fleet.list_selected().is_some() {
        let rows = model.agent_rows();
        let at = fleet.list_row(&rows);
        return AiPanelView::new(view_core::native::fleet::LIST_TITLE).with_fleet(rows, at);
    }
    let mut view = model
        .ai_panel()
        .view(usize::from(height), usize::from(width), has_keyboard);
    if fleet.count() > 1 {
        view.title = format!("Agent {} · {}", fleet.focused().shown(), view.title);
        if has_keyboard {
            let room = view_core::native::geometry::interior_text_width(width).max(1);
            view = view.with_hint(
                view_core::native::text::wrap_line(list_hint(model), usize::from(room))
                    .into_iter()
                    .map(|row| vec![Span::plain(row)])
                    .collect(),
            );
        }
    }
    view
}

/// The paint-facing layer content for one overlay's feature state, or
/// `None` for an overlay with nothing to paint.
///
/// `OverlayKind` is `#[non_exhaustive]` and defined in another crate, so
/// the wildcard arm is mandatory rather than a choice -- cross-crate
/// exhaustiveness checking is not available here, and a feature variant
/// reaching this build without a mapping paints nothing rather than failing
/// to compile.
///
/// Takes `model` (unused by every other arm) because [`OverlayKind::Ai`] is
/// a unit marker, not a payload: the session state it renders lives in
/// [`Model::ai_panel`] instead, so that arm is the one place this function
/// reaches past the overlay stack for what to paint.
fn layer_kind(model: &Model, kind: &OverlayKind, height: u16, width: u16) -> Option<LayerKind> {
    match kind {
        OverlayKind::Prompt(state) => Some(LayerKind::Prompt(state.view())),
        OverlayKind::Picker(state) => Some(LayerKind::Picker(state.view())),
        OverlayKind::Tree(state) => Some(LayerKind::Tree(
            state.view().with_icons(model.tree_icons_shown()),
        )),
        // a message-history browse is presented the same way the palette
        // itself is: rows in a centered box, no fields of its own the
        // palette's LayerKind doesn't already carry
        OverlayKind::MessageHistory(state) => {
            Some(LayerKind::Palette(state.view(model.utc_offset_secs())))
        }
        // the log takes no query, so it is drawn as the stream is: rows in
        // a titled box with no prompt row and no rule
        OverlayKind::KeyLog(state) => Some(LayerKind::Stream(state.view())),
        OverlayKind::Image(state) => Some(LayerKind::Stream(picture_frame(&state.view()))),
        OverlayKind::Media(state) => Some(LayerKind::Stream(media_frame(state, width))),
        OverlayKind::Browser(state) => Some(LayerKind::Stream(browser_frame(state, width))),
        // a titled box with a message line and a fixed answer list is what
        // the confirm prompt's own layer already draws; the busy modal
        // carries no field that shape does not
        OverlayKind::EngineBusy(state) => Some(LayerKind::Prompt(state.view())),
        // The panel's own resolved size, not the terminal's: the panel
        // derives its transcript window from the height, and a window sized
        // to the whole terminal would page past rows the panel never
        // showed. The width is what its composer wraps at, and one taken
        // from the terminal would break the prompt past the frame's edge.
        OverlayKind::Ai => Some(LayerKind::Ai(agent_panel_view(
            model,
            height,
            width,
            model.ai_panel().focused,
        ))),
        _ => None,
    }
}

/// The active mode's cursor shape, decoded from the last `mode_info_set`.
/// Falls back to [`CursorShape::Block`] before the first `mode_info_set`
/// arrives, for an unrecognized shape string (matching nvim's own
/// fallback), or whenever `cursor_style_enabled` is `false` -- nvim's own
/// signal that per-mode cursor styling must not be applied at all, not
/// merely a "no shape decoded yet" state.
fn shape_from_mode(model: &Model) -> CursorShape {
    if !model.engine.mode.cursor_style_enabled {
        return CursorShape::Block;
    }
    model
        .engine
        .mode
        .active_cursor()
        .map_or(CursorShape::Block, |info| {
            let pct = u8::try_from(info.cell_percentage).unwrap_or(u8::MAX);
            match info.cursor_shape.as_str() {
                "horizontal" => CursorShape::Horizontal(pct),
                "vertical" => CursorShape::Vertical(pct),
                _ => CursorShape::Block,
            }
        })
}

/// The command line's cursor column, in grid space: `firstc` plus `prompt`
/// plus `pos` characters into the typed content (nvim's `pos` counts into
/// the content only, not the `firstc`/`prompt` prefix rendered before it).
/// Live-verified against a real nvim's `cmdline_show` traffic for
/// `:call input("name: ")`, whose `pos` came back counting from the start
/// of the typed answer, not from the start of the `prompt` label.
fn cmdline_cursor_col(cmdline: &CmdlineState) -> u16 {
    let prefix_len = cmdline.firstc.chars().count() + cmdline.prompt.chars().count();
    let pos = usize::try_from(cmdline.pos).unwrap_or(usize::MAX);
    u16::try_from(prefix_len.saturating_add(pos)).unwrap_or(u16::MAX)
}

/// The command line this frame draws: nvim's own while one is open, or the
/// empty `:` a speculated open stands on until `cmdline_show` answers it
/// (`view_core::native::speculate::CmdlineSpeculation`).
///
/// One derivation for the box and for the caret. Read separately, the two
/// disagreed about whether a command line was on screen at all, which put
/// the caret back in the buffer under an open palette for the length of the
/// engine's silence.
fn painted_cmdline(model: &Model) -> Option<Cow<'_, CmdlineState>> {
    match &model.engine.cmdline {
        Some(cmdline) => Some(Cow::Borrowed(cmdline)),
        None => model
            .engine
            .cmdline_speculated
            .map(|_| Cow::Owned(CmdlineState::bare_colon())),
    }
}

/// The real terminal cursor: position plus shape, offset by `origin`
/// ([`grid_origin`], which moves both axes) to land in the terminal's own
/// coordinate space.
/// While the command line is open, the cursor tracks its `pos` on the
/// bottom grid row instead of the grid's own cursor (matching the
/// cmdheight=0 floating UX external UIs give: the engine grid's cursor
/// position is stale while the command line owns input). `None` when the
/// grid has no cells to place it in (a freshly started `Model` before the
/// first resize).
///
/// Takes the frame's own `layers` so the agent panel's caret lands on the
/// row this frame painted its composer on, rather than on a second resolve
/// of the panel's rect and a second render of its view.
///
/// Runs once per paint, never per keystroke on the round trip to the
/// engine: every branch below reads state this frame already carries
/// (`layers`, the grid registry, `model`'s own fields), issuing no RPC of
/// its own, and the panel/palette rect lookups below scan the frame's own
/// small, fixed-size layer list.
fn cursor_spec(model: &Model, origin: (u16, u16), layers: &[Layer]) -> Option<CursorSpec> {
    let (width, height) = model.engine.painted_grid().size();
    if width == 0 || height == 0 {
        return None;
    }
    // ahead of every branch below, because it is the only one that answers
    // where the keys are actually going: with an overlay holding them, the
    // engine's own grid cursor -- and a cmdline left open behind that
    // overlay -- is stale state about an editor nobody is typing into.
    if let Some(spec) = overlay_cursor(model, layers) {
        return Some(spec);
    }
    // a picture or a playing file has no insertion point, and the engine's
    // own cursor stands in the window the tile covers, where it would show
    // over it
    if viewing_a_picture(model) {
        return None;
    }
    if let Some(spec) = pane_cursor(model, origin) {
        return Some(spec);
    }
    let shape = shape_from_mode(model);
    // each branch below already resolves in, and adds in, exactly the
    // coordinate space its own source rect came from -- a shared tail add
    // here double-counts for the palette branch, whose rect (via
    // `palette_rect`) is chrome-offset-inclusive already and sits in the
    // terminal's own space.
    let painted = painted_cmdline(model);
    let (row, col) = if let Some(cmdline) = painted.as_deref() {
        if model.palette_enabled {
            // `palette_cursor` resolves through `palette_rect`, which
            // already answers the windowed tile's own full-width band (see
            // `Model::palette_rect`'s doc) -- the palette never becomes nvim's
            // curwin (`pending_open`'s doc), so there is no separate pane
            // rect to read a second caret out of here.
            palette_cursor(model, cmdline)
        } else {
            raw_cmdline_row(cmdline, width, height, origin)
        }
    } else if !model.chrome_painted {
        // the buffer caret belongs to the grid this frame is not painting
        // (see `painted_grid_size`), so it waits with it -- a caret parked
        // mid-screen over the startup shell points at a buffer that is not
        // on screen. The branches above are not held: an overlay or a
        // cmdline that is painting owes the user the caret that says where
        // the typing goes.
        return None;
    } else {
        // the global grid's own cursor field only under single-grid: under
        // multigrid `grid_cursor_goto` names window grids, never grid 1, so
        // reading it here would place the caret at whatever it was last set
        // to (nothing, on a session that never touches grid 1's cursor at
        // all) instead of tracking the window actually being typed into
        let registry = model.engine.painted_grids();
        let (grid, row, col) = registry.cursor_local();
        // predictions are grid-local (see `PredictedCell::row`), so the
        // overtake search below must run in the cursor's own grid and
        // against its own size, never the terminal's -- a pane narrower
        // than the terminal would otherwise let a prediction past its own
        // right edge still claim the caret
        let size = registry.grid(grid).map_or((width, height), Grid::size);
        // a grid nvim has yet to resize to a shrunk slot, or to the part a
        // docked float leaves, is painted cut there, and the caret stays
        // on what is painted
        let (size, row, col) = match registry.pane_text(grid) {
            Some((_, _, w, h)) => (
                (w, h),
                row.min(h.saturating_sub(1)),
                col.min(w.saturating_sub(1)),
            ),
            None => (size, row, col),
        };
        let local_col = speculated_col(model, grid, size, row, col);
        let (orow, ocol) = registry.pane_origin(grid).unwrap_or((0, 0));
        (
            row.saturating_add(orow).saturating_add(origin.0),
            local_col.saturating_add(ocol).saturating_add(origin.1),
        )
    };
    Some(CursorSpec { row, col, shape })
}

/// The column the cursor is shown at while predictions are painted on its
/// own row: one past the rightmost of them, or the engine's own column when
/// there are none.
///
/// Display-only and stateless, exactly as the predicted glyphs are, and
/// derived from the same pending list on every frame -- so the engine's
/// cursor is authoritative again the instant that list empties, whether it
/// emptied by reconciliation, by invalidation or by the age bound.
///
/// Without it the feature would hide half the latency it was built to hide:
/// the eye tracks the caret, and a caret parked on the first glyph of a
/// burst -- inverted under it, with a block cursor -- advertises the round
/// trip the glyphs to its right have already skipped, then jumps by the
/// whole burst when the redraw lands.
///
/// Predictions the [`LayerKind::Speculated`] layer would drop as off-grid
/// are skipped here too, so the caret never advances past a glyph nothing
/// painted; a caret that would land past the last column stays on it, since
/// a cursor outside the grid is not a wrong guess a redraw corrects but a
/// position no terminal has.
///
/// `row`/`col` and every pending [`PredictedCell`] are grid-local, so a
/// prediction only overtakes the caret when it names the same `grid` the
/// cursor is actually in -- a burst typed in one window must never move the
/// caret shown in another.
fn speculated_col(model: &Model, grid: GridId, size: (u16, u16), row: u16, col: u16) -> u16 {
    let (grid_w, grid_h) = size;
    model
        .speculate
        .pending()
        .iter()
        .filter(|cell| {
            cell.grid == grid && cell.row == row && cell.row < grid_h && cell.col < grid_w
        })
        .map(|cell| cell.col)
        .filter(|predicted| *predicted >= col)
        .max()
        .map_or(col, |last| {
            last.saturating_add(1).min(grid_w.saturating_sub(1))
        })
}

/// The palette's own cursor position: past its box's frame and pad (see
/// [`overlay::interior_origin`], the same arithmetic [`overlay::rows`]
/// frames every layer's content with, or [`overlay::windowed_interior_origin`]
/// for the windowed band, which the painter frames through
/// [`overlay::unframed_rows`] and grants no pad), past the fixed `"> "`
/// prefix the palette's header row always draws before the query, then
/// [`cmdline_cursor_col`] cells further in -- the same column the raw
/// bottom-line cmdline placed its cursor at, measured from the palette
/// box's own origin instead of the grid's. Resolves through [`palette_rect`],
/// the same call [`render`] paints the box through, so the caret can never
/// land somewhere the box itself was not drawn.
fn palette_cursor(model: &Model, cmdline: &CmdlineState) -> (u16, u16) {
    let rect = palette_rect(model);
    let (row_off, col_off) = if model.palette_windowed_active() {
        overlay::windowed_interior_origin(rect.width, rect.height)
    } else {
        overlay::interior_origin(rect.width, rect.height)
    };
    let prefix_cols =
        u16::try_from(format!("{} ", overlay::PROMPT_MARK).chars().count()).unwrap_or(2);
    let row = rect.row.saturating_add(row_off);
    let col = rect
        .col
        .saturating_add(col_off)
        .saturating_add(prefix_cols)
        .saturating_add(cmdline_cursor_col(cmdline))
        .min(rect.col.saturating_add(rect.width).saturating_sub(1));
    (row, col)
}

/// The caret for a surface that holds the keyboard through its own window
/// tile (`Focus::Pane`).
///
/// [`overlay_cursor`] answers for a float; this is its windowed sibling and
/// reads the same [`Model::focus`] `route_key` dispatches keys by, so the
/// caret cannot land somewhere a keystroke does not. Only the palette and
/// the agent panel take typed text as a windowed pane -- the tree and the
/// notification stream are selection surfaces with no insertion point, the
/// same reason [`overlay_cursor`] answers `None` for their overlay forms.
///
/// Reads the pane's own painted rect off the grid registry
/// (`GridRegistry::native_pane_text`): a windowed pane is placed by nvim's
/// own window layout, so the frame's `layers` hold no rect to reuse the way
/// [`ai_cursor`] does for the floating panel.
fn pane_cursor(model: &Model, origin: (u16, u16)) -> Option<CursorSpec> {
    if model.focus() != Focus::Pane(NativeSurface::Agent) {
        return None;
    }
    let (row, col, width, height) = model
        .engine
        .painted_grids()
        .native_pane_text(NativeSurface::Agent)?;
    // the painter cuts the panel to the engine layer and to the terminal,
    // and a terminal shrunk under a slot nvim has yet to move leaves the
    // composer on the last row that survives the cut
    let (grid_width, grid_height) = painted_grid_size(model);
    let bound = |grid: u16, term: u16, start: u16, at: u16| {
        grid.min(term.saturating_sub(start)).saturating_sub(at)
    };
    let width = width.min(bound(grid_width, model.term_width, origin.1, col));
    let height = height.min(bound(grid_height, model.term_height, origin.0, row));
    if width == 0 || height == 0 {
        return None;
    }
    let view = agent_panel_view(model, height, width, true);
    let (local_row, local_col) = overlay::ai_caret_unframed(&view, width, height)?;
    Some(CursorSpec {
        row: row.saturating_add(local_row).saturating_add(origin.0),
        col: col.saturating_add(local_col).saturating_add(origin.1),
        shape: if view.fleet.is_empty() {
            text_field_shape(model)
        } else {
            CursorShape::Block
        },
    })
}

/// Whether the picture viewer, the media tile or the browser tile holds
/// the keyboard, as a float or in its pane.
fn viewing_a_picture(model: &Model) -> bool {
    matches!(
        model.focus(),
        Focus::Pane(NativeSurface::Image | NativeSurface::Media | NativeSurface::Browser)
    ) || model.focused_overlay().is_some_and(|overlay| {
        matches!(
            overlay.kind,
            OverlayKind::Image(_) | OverlayKind::Media(_) | OverlayKind::Browser(_)
        )
    })
}

/// The raw cmdline caret: the typed position on the grid's own bottom row,
/// with no palette box (or tile) of any kind to place it against -- what a
/// user who turned the palette off entirely gets, and what a windowed
/// palette falls back to for the one frame between its `CmdlineShow` and
/// the tile's own `win_pos` landing.
fn raw_cmdline_row(
    cmdline: &CmdlineState,
    width: u16,
    height: u16,
    origin: (u16, u16),
) -> (u16, u16) {
    let col = cmdline_cursor_col(cmdline)
        .min(width.saturating_sub(1))
        .saturating_add(origin.1);
    (height.saturating_sub(1).saturating_add(origin.0), col)
}

/// The shape a caret in a view-owned text field takes: a bar, the one nvim
/// itself asks for in insert mode, at the same quarter-cell width its own
/// `ver25` default uses.
///
/// Not read from the engine's active mode, unlike [`shape_from_mode`]: these
/// fields are typed into whatever mode the buffer beneath them happens to be
/// left in, and inheriting that mode's shape paints a normal-mode block over
/// an insertion point.
///
/// It does honour `cursor_style_enabled` -- nvim's own signal that per-mode
/// cursor styling must not be applied at all, which is what a user gets from
/// `set guicursor=`. A shape that flipped to a bar on entering the panel and
/// back on leaving it is precisely the per-mode styling that user turned
/// off, so with the signal clear this falls back to the same plain block
/// [`shape_from_mode`] gives them everywhere else.
fn text_field_shape(model: &Model) -> CursorShape {
    if model.engine.mode.cursor_style_enabled {
        CursorShape::Vertical(25)
    } else {
        CursorShape::Block
    }
}

/// The caret of whichever native overlay owns the keyboard, or `None` while
/// the engine owns it.
///
/// One ownership question for every arm: [`Model::focused_overlay`] is what
/// `update::route_key` routes by (`Model::focus` names the same overlay), so
/// the caret cannot land in a surface the keys do not. Asking it once here
/// is also why a busy modal -- which takes no keys of its own -- cannot pull
/// the caret off the prompt underneath it, the way a separate "is the top
/// overlay a prompt" test did.
///
/// `None` for a focused overlay with no typed field of its own: the tree's
/// rows and the message-history browse are selection surfaces whose keys
/// move a selection each paints itself, and there is no insertion point in
/// either for a caret to name.
fn overlay_cursor(model: &Model, layers: &[Layer]) -> Option<CursorSpec> {
    let overlay = model.focused_overlay()?;
    match &overlay.kind {
        OverlayKind::Ai => ai_cursor(model, layers),
        OverlayKind::Prompt(state) => {
            let (row, col) = prompt_cursor(model, overlay, state);
            Some(CursorSpec {
                row,
                col,
                shape: shape_from_mode(model),
            })
        }
        OverlayKind::Picker(state) => {
            let view = layers.iter().find_map(|layer| match &layer.kind {
                LayerKind::Picker(view) => Some(view),
                _ => None,
            });
            let (row, col) = query_cursor(model.overlay_rect(overlay), state.query(), view);
            Some(CursorSpec {
                row,
                col,
                shape: text_field_shape(model),
            })
        }
        _ => None,
    }
}

/// Where the caret stands in a `{PROMPT_MARK} {query}` header row -- the
/// picker's typed query -- given the overlay's own rect: past the mark and
/// past what has been typed, on the first interior row, which is where
/// `overlay::picker_body` puts that header.
///
/// The picker is not a selection-only surface: its query is a text field
/// that grows and backspaces on every key, and a caret left on the buffer
/// while it does is the same defect the panel's composer had.
///
/// A query too long for the row shows its end, and the caret stays on the
/// row's last cell: the list's own, beside a preview.
fn query_cursor(rect: OverlayRect, query: &str, view: Option<&PickerView>) -> (u16, u16) {
    let (row_off, col_off) = overlay::interior_origin(rect.width, rect.height);
    let (text_width, _) = overlay::interior_size(rect.width, rect.height);
    let room = view.map_or(text_width, |view| {
        overlay::picker_list_width(view, text_width)
    });
    let prefix_cols =
        u16::try_from(format!("{} ", overlay::PROMPT_MARK).chars().count()).unwrap_or(2);
    let typed = u16::try_from(overlay::shown_query(query, room).width()).unwrap_or(u16::MAX);
    let first = rect.col.saturating_add(col_off);
    let col = first
        .saturating_add(prefix_cols)
        .saturating_add(typed)
        .min(first.saturating_add(room.saturating_sub(1)));
    (rect.row.saturating_add(row_off), col)
}

/// The agent panel's own caret, in terminal space, on every frame the panel
/// is the thing keys reach.
///
/// Where inside the panel it lands -- the composer's insertion point, or the
/// digit answering a pending question -- is [`overlay::ai_caret`]'s call,
/// made against the painted view. The shape is decided here from that same
/// view: a bar only where something is actually inserted, so the panel never
/// advertises a text field while a question is standing in front of it.
///
/// Reads the panel's rows off the frame's own `layers` rather than
/// re-rendering the view, which is sound because a frame with any overlay
/// open is never served from `SurfaceCache`'s reuse path (it requires
/// `overlays().is_empty()`), so these layers are always this frame's.
///
/// Adds no `offset` of its own: the layer's rect came from
/// [`Model::overlay_rect`], which has already put the chrome rows into it.
///
/// `find_map` over `layers` costs one bounded scan per paint of this
/// frame's own overlay stack (at most a handful of entries). The plain
/// field read it replaced left the caret wherever the engine's grid cursor
/// last happened to sit; the layer's rect puts it inside the panel's own
/// tile.
fn ai_cursor(model: &Model, layers: &[Layer]) -> Option<CursorSpec> {
    let (rect, view) = layers.iter().find_map(|layer| match &layer.kind {
        LayerKind::Ai(view) => Some((layer.frame_rect(), view)),
        _ => None,
    })?;
    let (row, col) = overlay::ai_caret(view, rect.width, rect.height)?;
    let shape = if view.pending_permission.is_empty() && view.fleet.is_empty() {
        text_field_shape(model)
    } else {
        CursorShape::Block
    };
    Some(CursorSpec {
        row: rect.row.saturating_add(row),
        col: rect.col.saturating_add(col),
        shape,
    })
}

/// The confirm-prompt's own cursor position. It stands on the input row
/// `overlay::prompt_body` draws before its choice list: the question rows
/// [`PromptView::fit`] kept come first, then `"> "` plus the answer typed
/// so far. The caret sits past the end of what has been typed.
/// [`PromptState::accepts`] permits only append, backspace, submit and
/// cancel, so the caret is always at the end of `input`.
///
/// Resolves through [`Model::overlay_rect`], the rect [`native_layer`]
/// paints the Prompt overlay's box at.
///
/// Takes the overlay its caller already resolved rather than looking one up
/// itself: the stack's top and the overlay holding the keyboard are not the
/// same overlay once a busy modal is standing over the prompt.
fn prompt_cursor(model: &Model, overlay: &Overlay, state: &PromptState) -> (u16, u16) {
    let view = state.view();
    let rect = model.overlay_rect(overlay);
    let (row_off, col_off) = overlay::interior_origin(rect.width, rect.height);
    let prefix_cols =
        u16::try_from(format!("{} ", overlay::PROMPT_MARK).chars().count()).unwrap_or(2);
    let input_len = u16::try_from(view.input.chars().count()).unwrap_or(u16::MAX);
    let (text_width, interior) = overlay::interior_size(rect.width, rect.height);
    let fit = view.fit(text_width, interior);
    let row = rect
        .row
        .saturating_add(row_off)
        .saturating_add(u16::try_from(fit.message.len()).unwrap_or(u16::MAX));
    let col = rect
        .col
        .saturating_add(col_off)
        .saturating_add(prefix_cols)
        .saturating_add(input_len)
        .min(rect.col.saturating_add(rect.width).saturating_sub(1));
    (row, col)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use view_core::events::{ModeInfo, UiEvent};
    use view_core::grid::GridOp;
    use view_core::msg::Msg;
    use view_core::update::update;

    fn model_with_grid(width: u16, height: u16) -> Model {
        let mut model = Model::new();
        // the tab line is the one surface the shipped set leaves with nvim,
        // and `Model::owns` is what answers whether a row is reserved for
        // it, so a fixture about that row has to record owning it
        let mut surfaces = view_core::native::ext::shipped_multigrid();
        surfaces.push(view_core::native::ext::Ext::Tabline);
        model.attach_surfaces(surfaces);
        model.engine.apply_grid(GridOp::Resize { width, height });
        // a stack keeps clear of the cursor's row, and shrinks where both
        // ends would cover it; the last row is under no stack grown from
        // the top that leaves a row free, so the tests here read the
        // anchored placement unless they move the cursor themselves
        model.engine.apply_grid(GridOp::CursorGoto {
            row: height.saturating_sub(1),
            col: 0,
        });
        // past the startup window: a foreign message is parked rather than
        // stacked until it closes (`view_core::native::toast::StartupHold`),
        // and every test here is about where a toast paints rather than
        // about when one is shown
        let _ = model
            .engine
            .messages
            .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
        model
    }

    /// Every toast layer in the frame, in paint order, as
    /// `(slot, x_offset, row, texts)` -- the whole of what one frame of the
    /// stack says about where its boxes are.
    fn toasts(surface: &Surface) -> Vec<(usize, u16, u16, Vec<String>)> {
        surface
            .layers
            .iter()
            .filter_map(|layer| match &layer.kind {
                LayerKind::Toast {
                    lines,
                    slot,
                    x_offset,
                    ..
                } => Some((
                    *slot,
                    *x_offset,
                    layer.rect.row,
                    lines
                        .iter()
                        .map(|spans| spans.iter().map(|s| s.text.as_str()).collect())
                        .collect(),
                )),
                _ => None,
            })
            .collect()
    }

    /// What each toast box in the frame reads, top to bottom.
    fn toast_texts(surface: &Surface) -> Vec<Vec<String>> {
        toasts(surface)
            .into_iter()
            .map(|(_, _, _, texts)| texts)
            .collect()
    }

    /// A model on a terminal that interpolates, holding three notices: the
    /// stack the motion tests dismiss the top of.
    fn model_with_three_toasts(tier: view_core::model::Tier) -> Model {
        let mut model = model_with_grid(20, 12);
        model.caps.tier = tier;
        for text in ["first", "second", "third"] {
            apply(
                &mut model,
                UiEvent::MsgShow {
                    kind: "echomsg".into(),
                    content: vec![(0, text.into())],
                    replace_last: false,
                },
            );
        }
        model
    }

    /// Points the notifications surface at `anchor`, keeping its placement
    /// and size at whatever they already were -- the corner is the only
    /// thing the toast-stack geometry tests below vary. The cursor goes to
    /// the row farthest from that corner, clear of the stack.
    fn with_notifications_anchor(model: &mut Model, anchor: Anchor) {
        let layout = model.surfaces.layout(NativeSurface::Notifications);
        model.surfaces.set_layout(
            NativeSurface::Notifications,
            view_core::native::geometry::SurfaceLayout::new(layout.placement, anchor, layout.size),
        );
        let (_, height) = model.engine.grid().size();
        model.engine.apply_grid(GridOp::CursorGoto {
            row: if anchor.is_top_corner() {
                height.saturating_sub(1)
            } else {
                0
            },
            col: 0,
        });
    }

    /// Every toast layer's `(slot, rect)` in paint order -- the column as
    /// well as the row, for the corner-exit tests below.
    fn toast_rects(surface: &Surface) -> Vec<(usize, Rect)> {
        surface
            .layers
            .iter()
            .filter_map(|layer| match &layer.kind {
                LayerKind::Toast { slot, .. } => Some((*slot, layer.rect)),
                _ => None,
            })
            .collect()
    }

    /// Non-exhaustive `view-core` state structs (`CmdlineState`,
    /// `TablineState`, `PopupmenuState`) cannot be built with struct-literal
    /// syntax from outside their defining crate, so tests drive them through
    /// the same `update()` path production code uses instead of
    /// constructing them directly.
    fn apply(model: &mut Model, ev: UiEvent) {
        let _ = update(model, Msg::Redraw(vec![ev]));
    }

    /// A live confirm-class prompt paints as its own layer, over the grid,
    /// carrying the question and the choices parsed off the paired
    /// cmdline_show -- the same event pair captured live in
    /// docs/prompt-overlay-wire-capture.md.
    #[test]
    fn a_confirm_prompt_overlay_paints_a_prompt_layer_with_its_choices() {
        let mut model = model_with_grid(40, 12);
        model.term_width = 40;
        model.term_height = 12;

        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, "Save changes?".into())],
                replace_last: false,
            },
        );
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![],
                pos: 0,
                firstc: String::new(),
                prompt: "[Y]es, (N)o: ".into(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);
        let prompt_layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Prompt(_)))
            .expect("a prompt overlay is open, so render() must contribute its layer");
        let LayerKind::Prompt(view) = &prompt_layer.kind else {
            unreachable!()
        };
        assert_eq!(view.message, "Save changes?");
        assert_eq!(view.choices, vec!["Yes".to_string(), "No".to_string()]);
    }

    /// An open tree sidebar paints its own layer, carrying the rows
    /// `TreeState::view` built -- the `layer_kind` mapping this test
    /// exists to prove, since a tree overlay with no entry here would
    /// compile clean (`OverlayKind` is `#[non_exhaustive]`, so the mapping
    /// match's wildcard arm swallows an unmapped variant silently) and
    /// simply never paint.
    #[test]
    fn an_open_tree_overlay_paints_a_tree_layer_with_its_title() {
        use view_core::native::geometry::{Anchor, OverlayBox};
        use view_core::native::tree::TreeState;

        let mut model = model_with_grid(40, 12);
        model.term_width = 40;
        model.term_height = 12;
        let tree = TreeState::open(std::path::PathBuf::from("/tmp/example"));
        model.push_overlay(
            OverlayBox::new(30, 100).with_anchor(Anchor::Left),
            OverlayKind::Tree(tree),
        );

        let surface = render(&model);
        let tree_layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Tree(_)))
            .expect("a tree overlay is open, so render() must contribute its layer");
        let LayerKind::Tree(view) = &tree_layer.kind else {
            unreachable!()
        };
        assert!(!view.title.is_empty(), "a tree layer must carry a title");
    }

    /// The tree layer carries the glyph set the session draws, so a forced
    /// `[ui] tree_icons` reaches the floating tree's rows.
    #[test]
    fn an_open_tree_overlay_carries_the_glyph_set_the_session_draws() {
        use view_core::native::devicons::TreeIcons;
        use view_core::native::geometry::{Anchor, OverlayBox};
        use view_core::native::tree::TreeState;

        for forced in [TreeIcons::Nerd, TreeIcons::None] {
            let mut model = model_with_grid(40, 12).with_tree_icons(Some(forced));
            model.term_width = 40;
            model.term_height = 12;
            let tree = TreeState::open(std::path::PathBuf::from("/tmp/example"));
            model.push_overlay(
                OverlayBox::new(30, 100).with_anchor(Anchor::Left),
                OverlayKind::Tree(tree),
            );
            let surface = render(&model);
            let icons = surface.layers.iter().find_map(|l| match &l.kind {
                LayerKind::Tree(view) => Some(view.icons),
                _ => None,
            });
            assert_eq!(icons, Some(forced), "forced {forced:?}");
        }
    }

    /// The tree's picture preview stands beside the tree on the side with
    /// room, inside the screen, and never over the tree.
    #[test]
    fn a_tree_hover_stands_beside_the_tree_and_never_over_it() {
        use std::sync::Arc;
        use view_core::model::DecodedImage;
        use view_core::native::geometry::{Anchor, OverlayBox};
        use view_core::native::tree::{TreeEntry, TreeState};

        for anchor in [Anchor::Left, Anchor::Right] {
            let mut model = model_with_grid(100, 30);
            model.term_width = 100;
            model.term_height = 30;
            let mut tree = TreeState::open(std::path::PathBuf::from("/p"));
            tree.apply_scan(
                tree.generation(),
                vec![
                    TreeEntry::new("notes.md".into(), false, 0),
                    TreeEntry::new("a.png".into(), false, 0),
                ],
            );
            tree.move_selection(1);
            let image = Arc::new(DecodedImage {
                id: 3,
                width: 64,
                height: 64,
                rgba: Arc::new(vec![0; 64 * 64 * 4]),
            });
            assert!(tree.show_hover(tree.hover_generation(), Arc::clone(&image)));
            model.push_overlay(
                OverlayBox::new(30, 100).with_anchor(anchor),
                OverlayKind::Tree(tree),
            );
            let surface = render(&model);
            let frame = surface
                .layers
                .iter()
                .find(|l| matches!(l.kind, LayerKind::Tree(_)))
                .unwrap()
                .rect;
            let hover = surface
                .layers
                .iter()
                .find(|l| matches!(&l.kind, LayerKind::Image(i) if Arc::ptr_eq(i, &image)))
                .expect("a hover beside the tree")
                .rect;
            let beside = match anchor {
                Anchor::Left => hover.col > frame.col + frame.width,
                _ => hover.col + hover.width < frame.col,
            };
            assert!(beside, "{anchor:?}: hover {hover:?} against tree {frame:?}");
            assert!(hover.col + hover.width <= 100 && hover.row + hover.height <= 30);
            assert!(hover.width > 0 && hover.height > 0);
        }
    }

    /// The busy modal paints, and paints its choices -- the same silent-
    /// wildcard hazard the tree test above exists for, applied to the
    /// overlay a user only ever sees when something has already gone wrong.
    #[test]
    fn an_open_engine_busy_overlay_paints_a_prompt_layer_carrying_its_choices() {
        use view_core::native::geometry::OverlayBox;
        use view_core::native::supervision::{EngineBusyState, SinceStamp, WedgeKind};

        let mut model = model_with_grid(60, 20);
        model.term_width = 60;
        model.term_height = 20;
        model.push_overlay(
            OverlayBox::new(60, 30),
            OverlayKind::EngineBusy(EngineBusyState::new(
                WedgeKind::Dead,
                SinceStamp::new(std::time::Duration::from_secs(4)),
            )),
        );

        let surface = render(&model);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Prompt(_)))
            .expect("an open busy modal must contribute a layer");
        let LayerKind::Prompt(view) = &layer.kind else {
            unreachable!()
        };
        assert_eq!(view.title, WedgeKind::Dead.title());
        assert!(
            view.message.contains(WedgeKind::Dead.notice()),
            "the modal must say what is wrong: {}",
            view.message
        );
        assert_eq!(
            view.choices,
            vec![
                "[<F5>] Restart".to_string(),
                "[<C-q>] Quit view".to_string()
            ],
            "the painted rows must be the ones the wedge actually offers"
        );
    }

    /// The rows a user reads are the keys they can press, and for the
    /// interrupt that key is the one they would already have reached for.
    #[test]
    fn a_busy_modal_paints_the_interrupt_under_the_key_that_sends_it() {
        use view_core::native::geometry::OverlayBox;
        use view_core::native::supervision::{EngineBusyState, SinceStamp, WedgeKind};

        let mut model = model_with_grid(60, 20);
        model.term_width = 60;
        model.term_height = 20;
        model.push_overlay(
            OverlayBox::new(60, 30),
            OverlayKind::EngineBusy(EngineBusyState::new(
                WedgeKind::ReadSide,
                SinceStamp::new(std::time::Duration::from_secs(31)),
            )),
        );

        let surface = render(&model);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Prompt(_)))
            .expect("an open busy modal must contribute a layer");
        let LayerKind::Prompt(view) = &layer.kind else {
            unreachable!()
        };
        assert_eq!(
            view.choices,
            vec![
                "[<C-c>] Interrupt".to_string(),
                "[<F5>] Restart".to_string(),
                "[<Esc>] Dismiss".to_string()
            ]
        );
    }

    #[test]
    fn engine_only_model_renders_one_grid_layer_with_block_cursor_at_grid_cursor() {
        let mut model = model_with_grid(10, 5);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 2, col: 4 });

        let surface = render(&model);

        assert_eq!(surface.layers.len(), 1);
        assert_eq!(surface.layers[0].kind, LayerKind::EngineGrid);
        assert_eq!(
            surface.layers[0].rect,
            Rect {
                row: 0,
                col: 0,
                width: 10,
                height: 5
            }
        );
        assert_eq!(
            surface.cursor,
            Some(CursorSpec {
                row: 2,
                col: 4,
                shape: CursorShape::Block,
            })
        );
    }

    /// The same model the startup grid hold is on: the shipped `[native]`
    /// surfaces, and no flush allowed to paint yet.
    fn held_model(width: u16, height: u16) -> Model {
        let mut model = model_with_grid(width, height);
        model.attach_surfaces(vec![
            view_core::native::ext::Ext::LineGrid,
            view_core::native::ext::Ext::Cmdline,
            view_core::native::ext::Ext::Messages,
        ]);
        model.chrome_painted = false;
        model
    }

    /// The release condition a hold must never break: a `vim.fn.input()`
    /// during startup reaches the user, because the surface it arrives on
    /// paints above the layer the hold withholds. A hold that hid a prompt
    /// would be a hang.
    #[test]
    fn a_startup_prompt_paints_while_the_grid_is_held() {
        let mut model = held_model(20, 8);
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "Ada".to_string())],
                pos: 3,
                firstc: String::new(),
                prompt: "Your name: ".to_string(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        let cmdline = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Cmdline(_)))
            .expect("the prompt paints through the hold");
        let LayerKind::Cmdline(state) = &cmdline.kind else {
            unreachable!()
        };
        assert_eq!(state.prompt, "Your name: ");
        assert!(
            surface
                .layers
                .iter()
                .all(|l| l.kind != LayerKind::EngineGrid || l.rect.width == 0),
            "and the half-sourced grid behind it still does not"
        );
    }

    /// The other release condition: an `init.lua` that fails before
    /// `VimEnter` says so, over the message surface view took, above the
    /// held layer.
    #[test]
    fn a_startup_error_paints_while_the_grid_is_held() {
        let mut model = held_model(40, 8);
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "emsg".to_string(),
                content: vec![(0, "E5113: init.lua: boom".to_string())],
                replace_last: false,
            },
        );

        let surface = render(&model);

        let texts: Vec<String> = surface
            .layers
            .iter()
            .filter_map(|layer| match &layer.kind {
                LayerKind::Toast { lines, .. } => Some(
                    lines
                        .iter()
                        .map(|spans| spans.iter().map(|s| s.text.as_str()).collect::<String>())
                        .collect::<Vec<_>>()
                        .join(""),
                ),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("E5113")),
            "the error must reach the user through the hold, got {texts:?}"
        );
    }

    /// What the hold actually withholds, and the one thing it does: the
    /// grid layer is an empty rect and the caret that belongs to it does
    /// not park itself over the blank start.
    #[test]
    fn a_held_frame_carries_no_grid_and_no_buffer_caret() {
        let model = held_model(20, 8);

        let surface = render(&model);

        let grid = surface
            .layers
            .iter()
            .find(|l| l.kind == LayerKind::EngineGrid)
            .expect("the layer is always present");
        assert_eq!((grid.rect.width, grid.rect.height), (0, 0));
        assert!(surface.cursor.is_none());
    }

    #[test]
    fn cmdline_state_renders_a_layer_above_the_grid() {
        let mut model = model_with_grid(20, 8);
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "hello".to_string())],
                pos: 5,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        assert_eq!(surface.layers.len(), 2);
        assert_eq!(surface.layers[0].kind, LayerKind::EngineGrid);
        let LayerKind::Cmdline(state) = &surface.layers[1].kind else {
            unreachable!("expected Cmdline layer, got {:?}", surface.layers[1].kind);
        };
        assert_eq!(state.firstc, ":");
    }

    #[test]
    fn cmdline_cursor_col_clamps_to_the_last_grid_column_when_pos_overruns_grid_width() {
        let mut model = model_with_grid(10, 8);
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "a very long typed command line".to_string())],
                pos: 30,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        assert_eq!(
            surface.cursor,
            Some(CursorSpec {
                row: 7,
                col: 9,
                shape: CursorShape::Block,
            }),
            "pos=30 into a 10-wide grid must clamp to the last column (9), not overrun it"
        );
    }

    #[test]
    fn insert_mode_mode_info_yields_vertical_cursor_shape() {
        let mut model = model_with_grid(10, 5);
        model.engine.mode.cursor_style_enabled = true;
        model.engine.mode.modes = vec![ModeInfo {
            name: "insert".to_string(),
            short_name: "i".to_string(),
            cursor_shape: "vertical".to_string(),
            cell_percentage: 25,
            ..Default::default()
        }];
        model.engine.mode.current_idx = 0;

        let surface = render(&model);

        assert_eq!(
            surface.cursor.map(|c| c.shape),
            Some(CursorShape::Vertical(25))
        );
    }

    #[test]
    fn horizontal_mode_info_yields_horizontal_cursor_shape() {
        let mut model = model_with_grid(10, 5);
        model.engine.mode.cursor_style_enabled = true;
        model.engine.mode.modes = vec![ModeInfo {
            name: "replace".to_string(),
            short_name: "r".to_string(),
            cursor_shape: "horizontal".to_string(),
            cell_percentage: 20,
            ..Default::default()
        }];
        model.engine.mode.current_idx = 0;

        let surface = render(&model);

        assert_eq!(
            surface.cursor.map(|c| c.shape),
            Some(CursorShape::Horizontal(20))
        );
    }

    #[test]
    fn unrecognized_cursor_shape_string_falls_back_to_block() {
        let mut model = model_with_grid(10, 5);
        model.engine.mode.cursor_style_enabled = true;
        model.engine.mode.modes = vec![ModeInfo {
            cursor_shape: "unknown-shape".to_string(),
            ..Default::default()
        }];
        model.engine.mode.current_idx = 0;

        let surface = render(&model);

        assert_eq!(surface.cursor.map(|c| c.shape), Some(CursorShape::Block));
    }

    #[test]
    fn cursor_style_disabled_forces_block_regardless_of_mode_info() {
        let mut model = model_with_grid(10, 5);
        // cursor_style_enabled left false (the struct default): nvim's own
        // contract for that flag is "do not restyle the cursor per mode at
        // all", so a non-block mode_info must still be ignored
        model.engine.mode.modes = vec![ModeInfo {
            name: "insert".to_string(),
            short_name: "i".to_string(),
            cursor_shape: "vertical".to_string(),
            cell_percentage: 25,
            ..Default::default()
        }];
        model.engine.mode.current_idx = 0;

        let surface = render(&model);

        assert_eq!(
            surface.cursor.map(|c| c.shape),
            Some(CursorShape::Block),
            "cursor_style_enabled=false must force Block even with a vertical mode_info present"
        );
    }

    #[test]
    fn zero_sized_grid_yields_no_cursor() {
        let model = Model::new();
        let surface = render(&model);
        assert_eq!(surface.cursor, None);
        // still exactly one EngineGrid layer: render is total, never skips it
        assert_eq!(surface.layers.len(), 1);
        assert_eq!(surface.layers[0].kind, LayerKind::EngineGrid);
    }

    #[test]
    fn hostile_popupmenu_position_clamps_within_grid_bounds() {
        let mut model = model_with_grid(5, 3);
        apply(
            &mut model,
            UiEvent::PopupmenuShow {
                items: vec![
                    view_core::events::PmItem::default(),
                    view_core::events::PmItem::default(),
                ],
                selected: -1,
                row: u64::MAX,
                col: u64::MAX,
                grid: 0,
            },
        );

        // must not panic, and the resulting rect must fit inside the grid
        let surface = render(&model);

        let popup = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Popupmenu(_)))
            .expect("popupmenu layer present");
        assert!(popup.rect.row <= 3);
        assert!(popup.rect.col <= 5);
        assert!(popup.rect.row + popup.rect.height <= 3);
        assert!(popup.rect.col + popup.rect.width <= 5);
    }

    #[test]
    fn the_top_row_spans_the_terminal_whatever_the_grid_holds() {
        // the row stands above the engine's grid, so a grid narrower than
        // the terminal leaves the names centred on the terminal, which is
        // the width the mouse router hit-tests at
        let mut model = model_with_grid(3, 4);
        // seated wider than the grid: a terminal left at zero would let a
        // row laid out on the grid pass a pin about the terminal, and a
        // zero-width layer is one the compositor skips entirely
        model.term_width = 20;
        model.term_height = 6;
        apply(
            &mut model,
            UiEvent::TablineUpdate {
                current: view_core::events::TabHandle(1),
                tabs: vec![
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(1),
                        name: "a".into(),
                    },
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(2),
                        name: "b".into(),
                    },
                ],
            },
        );

        let surface = render(&model);

        let row = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Pill(_)))
            .expect("the top row's layer present");
        assert_eq!(
            (row.rect.row, row.rect.col, row.rect.width, row.rect.height),
            (0, 0, 20, 1)
        );
    }

    #[test]
    fn single_tab_renders_no_top_row_layer_and_reserves_no_row() {
        let mut model = model_with_grid(10, 5);
        apply(
            &mut model,
            UiEvent::TablineUpdate {
                current: view_core::events::TabHandle(1),
                tabs: vec![view_core::events::TabEntry {
                    tab: view_core::events::TabHandle(1),
                    name: "a".into(),
                }],
            },
        );

        let surface = render(&model);

        assert!(!surface
            .layers
            .iter()
            .any(|l| matches!(l.kind, LayerKind::Pill(_))));
        assert_eq!(surface.layers[0].rect.row, 0, "no chrome, no offset");
    }

    #[test]
    fn more_than_one_tab_offsets_the_grid_and_cursor_below_the_reserved_row() {
        let mut model = model_with_grid(10, 5);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 2, col: 4 });
        apply(
            &mut model,
            UiEvent::TablineUpdate {
                current: view_core::events::TabHandle(1),
                tabs: vec![
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(1),
                        name: "a".into(),
                    },
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(2),
                        name: "b".into(),
                    },
                ],
            },
        );

        let surface = render(&model);

        let grid_layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::EngineGrid))
            .expect("grid layer present");
        assert_eq!(grid_layer.rect.row, 1, "grid offset below the top row");
        let row_layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Pill(_)))
            .expect("the top row's layer present");
        assert_eq!(row_layer.rect.row, 0);
        assert_eq!(
            surface.cursor.map(|c| (c.row, c.col)),
            Some((3, 4)),
            "cursor offset by the same reserved row as the grid"
        );
    }

    /// Under tiles the ring moves the whole grid one cell in on each axis,
    /// and every position built from a grid coordinate moves with it. Two
    /// scenes, three looks each: the engine layer, the predicted glyph's
    /// layer, an editor-anchored popupmenu, a cmdline-sourced one, a toast
    /// box, the cmdline's own layer and the caret in both of the branches
    /// that place it each sit exactly `grid_offset()` in from where nvim
    /// mode puts them.
    ///
    /// Every grid-space layer the scene opens is read off the surface, so a
    /// layer kind added later is walked by this test without being added to
    /// it.
    ///
    /// Disconfirm: add only `chrome_rows()` to any of them and that one
    /// stops moving between the looks, which is the cell above and left of
    /// the cell it names.
    #[test]
    fn every_grid_space_position_carries_the_rings_inset_under_tiles() {
        /// The buffer's own caret, a prediction over it, and a popupmenu
        /// nvim anchored to the editor grid.
        fn editor_scene() -> Model {
            let mut model = model_with_grid(40, 12);
            model.term_width = 44;
            model.term_height = 16;
            model
                .engine
                .apply_grid(GridOp::CursorGoto { row: 4, col: 6 });
            predict(&mut model, 'a', (4, 6), 10);
            apply(
                &mut model,
                UiEvent::PopupmenuShow {
                    items: vec![
                        view_core::events::PmItem::default(),
                        view_core::events::PmItem::default(),
                    ],
                    selected: -1,
                    row: 5,
                    col: 7,
                    grid: 0,
                },
            );
            model
        }

        /// An open command line with its own completion menu (`grid < 0`,
        /// the cmdline source) and a notice standing in the toast stack.
        /// The caret is the plain-cmdline branch's here.
        fn cmdline_scene() -> Model {
            let mut model = model_with_grid(40, 12);
            model.term_width = 44;
            model.term_height = 16;
            apply(
                &mut model,
                UiEvent::CmdlineShow {
                    content: vec![(0, "ech".to_string())],
                    pos: 3,
                    firstc: ":".to_string(),
                    prompt: String::new(),
                    indent: 0,
                    level: 1,
                },
            );
            apply(
                &mut model,
                UiEvent::PopupmenuShow {
                    items: vec![
                        view_core::events::PmItem::default(),
                        view_core::events::PmItem::default(),
                    ],
                    selected: -1,
                    row: 0,
                    col: 1,
                    grid: -1,
                },
            );
            let _ = model
                .engine
                .record_native_notice("a notice is standing".to_string(), false);
            model
        }

        /// Every grid-space layer on the surface, in the order the surface
        /// carries them, plus the caret.
        fn places(model: &Model) -> Vec<(&'static str, u16, u16)> {
            let surface = render(model);
            let mut found: Vec<(&'static str, u16, u16)> = surface
                .layers
                .iter()
                .filter_map(|layer| {
                    let name = match layer.kind {
                        LayerKind::EngineGrid => "grid",
                        LayerKind::Speculated(_) => "speculated",
                        LayerKind::Popupmenu(_) => "popupmenu",
                        LayerKind::Toast { .. } => "toast",
                        LayerKind::Cmdline(_) => "cmdline",
                        _ => return None,
                    };
                    Some((name, layer.rect.row, layer.rect.col))
                })
                .collect();
            let cursor = surface.cursor.expect("a sized grid places a cursor");
            found.push(("caret", cursor.row, cursor.col));
            found
        }

        for (scene, opened) in [(editor_scene as fn() -> Model, 4), (cmdline_scene, 5)] {
            let mut model = scene();
            let bare = places(&model);
            assert_eq!(
                bare.len(),
                opened,
                "the scene opened {:?} rather than {opened} places",
                bare.iter().map(|place| place.0).collect::<Vec<_>>()
            );
            for gaps in [true, false] {
                let look = view_core::model::Look::new(view_core::model::Panes::Tiles, gaps);
                model.look = look;
                let inset = look.grid_offset();
                assert_eq!(inset, 1, "a tiled look always insets the grid by one cell");
                // tiles turn the pill on, and it takes a row off the top
                // before the ring is inset: rows move by both, columns by
                // the ring alone
                let down = inset + model.chrome_rows();
                for (tiled, plain) in places(&model).iter().zip(&bare) {
                    // the notice column keeps a gapped frame's width clear
                    // on every side, so a top-right box sits one row lower
                    // and one column further left again
                    let (clear_rows, clear_cols) = if tiled.0 == "toast" {
                        look.inset()
                    } else {
                        (0, 0)
                    };
                    assert_eq!(
                        (tiled.0, tiled.1, tiled.2),
                        (
                            plain.0,
                            plain.1 + down + clear_rows,
                            plain.2 + inset - clear_cols
                        ),
                        "{} is not the ring's inset in from where nvim mode puts it (gaps {gaps})",
                        tiled.0
                    );
                }
            }
        }
    }

    #[test]
    fn cmdline_cursor_tracks_pos_past_firstc_on_the_grids_bottom_row() {
        let mut model = model_with_grid(20, 8);
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "e".to_string()), (0, "cho".to_string())],
                pos: 4,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        assert_eq!(
            surface.cursor,
            Some(CursorSpec {
                row: 7,
                col: 5, // ":" (1) + pos (4)
                shape: CursorShape::Block,
            })
        );
    }

    #[test]
    fn messages_layer_is_sized_to_content_width_and_anchored_top_right() {
        let mut model = model_with_grid(20, 8);
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "echomsg".into(),
                content: vec![(0, "hi".into())],
                replace_last: false,
            },
        );

        let surface = render(&model);

        let messages = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Toast { .. }))
            .expect("messages layer present");
        assert_eq!(messages.rect.row, 0);
        assert_eq!(
            messages.rect.width, 4,
            "sized to \"hi\" (2) plus the 2-cell border frame, not a fixed width"
        );
        assert_eq!(
            messages.rect.col, 16,
            "right-anchored: grid width (20) minus framed width (2 content + 2 border)"
        );
    }

    #[test]
    fn messages_layer_keeps_a_persistent_error_line_when_transient_lines_overflow_the_box() {
        // each notice is its own framed box costing its line plus two frame
        // rows, so a grid with room for two of the three boxes puts the
        // eviction priority this test targets in play; the seventh row is
        // the cursor's, clear of the stack
        let mut model = model_with_grid(20, 7);
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "echoerr".into(),
                content: vec![(0, "an error".into())],
                replace_last: false,
            },
        );
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "echomsg".into(),
                content: vec![(0, "old info".into())],
                replace_last: false,
            },
        );
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "echomsg".into(),
                content: vec![(0, "new info".into())],
                replace_last: false,
            },
        );

        let surface = render(&model);

        assert_eq!(
            toast_texts(&surface),
            vec![vec!["an error".to_string()], vec!["new info".to_string()]],
            "the persistent error must survive the overflow; the oldest \
             transient box is evicted instead"
        );
    }

    /// The stack's whole motion, frame by frame: the notice that left is
    /// still on screen and travelling right, the ones under it are still
    /// below the rows they are settling into and rise into them, and
    /// nothing above the vacated slot moves. One clock drives both halves,
    /// which is what a frame-by-frame read is here to hold -- two motions
    /// that merely shared a duration would be free to disagree on any one
    /// frame.
    #[test]
    fn the_top_toast_exits_right_while_the_rest_slide_up_in_one_motion() {
        let mut model = model_with_three_toasts(view_core::model::Tier::Full);
        let first = model.engine.messages.entries[0].id();
        let _ = update(&mut model, Msg::ToastExpired { id: first });
        let mut frames = Vec::new();
        loop {
            frames.push(toasts(&render(&model)));
            if model.toast_motion.is_none() {
                break;
            }
            let _ = update(&mut model, Msg::AnimTick);
        }

        // the rows the survivors settle into, read off the frame the motion
        // arrived at rather than the one it left: what they rise toward is
        // where the stack now is, not where they stood behind the notice
        let settled: Vec<u16> = frames
            .last()
            .expect("a settled frame")
            .iter()
            .map(|(_, _, row, _)| *row)
            .collect();
        let moving: Vec<_> = frames
            .iter()
            .take_while(|f| f.len() == 3)
            .cloned()
            .collect();
        assert!(
            !moving.is_empty() && moving.len() < frames.len(),
            "the departing box travels for some frames and then leaves: \
             {frames:?}"
        );
        for (i, frame) in moving.iter().enumerate() {
            let (slot, _, _, texts) = frame[2].clone();
            assert_eq!(
                (slot, texts),
                (0, vec!["first".to_string()]),
                "the departing box holds the slot it is vacating, painted \
                 last so it composites over the stack arriving beneath it"
            );
            for (n, (slot, x_offset, row, _)) in frame[..2].iter().enumerate() {
                assert_eq!(
                    (*slot, *x_offset),
                    (n + 1, 0),
                    "only the departing box travels sideways"
                );
                assert!(
                    *row >= settled[n],
                    "frame {i} box {n} must never rise past its home row \
                     {}: {frame:?}",
                    settled[n]
                );
            }
        }
        let rights: Vec<u16> = moving.iter().map(|f| f[2].1).collect();
        let ups: Vec<u16> = moving.iter().map(|f| f[0].2).collect();
        assert!(
            rights.windows(2).all(|w| w[0] <= w[1]) && rights[0] < rights[rights.len() - 1],
            "the exit accelerates rightward and never reverses: {rights:?}"
        );
        assert!(
            ups.windows(2).all(|w| w[0] >= w[1]) && ups[0] > ups[ups.len() - 1],
            "the stack rises over the same frames and never sinks: {ups:?}"
        );
        assert_eq!(
            ups[0].saturating_sub(settled[0]),
            3,
            "the stack starts a full box below the home it settles into"
        );

        let last = frames.last().expect("a settled frame");
        assert_eq!(
            last.clone(),
            vec![
                (0, 0, settled[0], vec!["second".to_string()]),
                (1, 0, settled[1], vec!["third".to_string()]),
            ],
            "the motion settles on exactly the frame the stack was already in"
        );
    }

    /// Below the full tier the state-first frame is the only frame: the
    /// stack paints its final state the instant the notice leaves, with no
    /// departing box and nothing offset.
    /// The motion's first frame is the stack the user was already looking
    /// at (the spec's state-first rule): what it interpolates from must be
    /// what was on screen, never a notice the row budget was not showing.
    /// The oldest transient is both what the budget evicts first and what
    /// the slot queue arms first, so the two collide on any stack too tall
    /// for its terminal.
    #[test]
    fn a_notice_the_row_budget_never_showed_leaves_without_a_motion() {
        // three boxes and the cursor's row under them
        let mut model = model_with_grid(20, 10);
        model.caps.tier = view_core::model::Tier::Full;
        for text in ["first", "second", "third", "fourth"] {
            apply(
                &mut model,
                UiEvent::MsgShow {
                    kind: "echomsg".into(),
                    content: vec![(0, text.into())],
                    replace_last: false,
                },
            );
        }
        let before = toasts(&render(&model));
        assert_eq!(
            toast_texts(&render(&model)),
            vec![
                vec!["second".to_string()],
                vec!["third".to_string()],
                vec!["fourth".to_string()],
            ],
            "the budget shows three of the four boxes"
        );

        let first = model.engine.messages.entries[0].id();
        let _ = update(&mut model, Msg::ToastExpired { id: first });
        assert_eq!(
            model.toast_motion, None,
            "a notice that was never painted has nothing to slide out of"
        );
        assert_eq!(
            toasts(&render(&model)),
            before,
            "the stack the budget was already showing does not move"
        );
    }

    #[test]
    fn below_full_tier_the_stack_jumps_to_its_final_state() {
        let full = {
            let mut model = model_with_three_toasts(view_core::model::Tier::Full);
            let first = model.engine.messages.entries[0].id();
            let _ = update(&mut model, Msg::ToastExpired { id: first });
            while model.toast_motion.is_some() {
                let _ = update(&mut model, Msg::AnimTick);
            }
            toasts(&render(&model))
        };
        for tier in [
            view_core::model::Tier::Standard,
            view_core::model::Tier::Basic,
        ] {
            let mut model = model_with_three_toasts(tier);
            let first = model.engine.messages.entries[0].id();
            let _ = update(&mut model, Msg::ToastExpired { id: first });
            assert_eq!(model.toast_motion, None, "{tier:?} interpolates nothing");
            assert_eq!(
                toasts(&render(&model)),
                full,
                "{tier:?} paints on its first frame exactly what the full \
                 tier arrives at on its last"
            );
        }
    }

    /// The mark reports the mode, not one notice's own timer, so it rides
    /// the box at the top of the settled stack whatever that box is -- a
    /// sticky error included, which takes no slot in the timer queue at all.
    /// It never rides the box on its way out: that timer is already spent,
    /// and marking it would walk the indicator down the stack for the
    /// length of a slide.
    #[test]
    fn only_the_top_settled_toast_carries_the_pause_mark() {
        let mut model = model_with_grid(20, 12);
        for (kind, text) in [("emsg", "boom"), ("echomsg", "after"), ("echomsg", "later")] {
            apply(
                &mut model,
                UiEvent::MsgShow {
                    kind: kind.into(),
                    content: vec![(0, text.into())],
                    replace_last: false,
                },
            );
        }
        model.caps.tier = view_core::model::Tier::Full;
        let pause = |model: &mut Model| {
            let _ = update(
                model,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "notifications".to_string(),
                    verb: "pause".to_string(),
                },
            );
        };

        pause(&mut model);
        assert_eq!(
            pause_marks(&render(&model)),
            vec![(0, true), (1, false), (2, false)],
            "one mark, on the box at the top of the stack"
        );

        pause(&mut model);
        let after = model.engine.messages.entries[1].id();
        let _ = update(&mut model, Msg::ToastExpired { id: after });
        assert!(
            model.toast_motion.is_some(),
            "the dismissal must be mid-slide for the leaving box to be asked about"
        );
        pause(&mut model);
        assert_eq!(
            pause_marks(&render(&model)),
            vec![(0, true), (2, false), (1, false)],
            "the leaving box (slot 1, painted last) carries no mark, and the \
             settled top keeps it"
        );
    }

    /// The leaving box paints the rows its motion was wrapped to, in the
    /// roles they carry, whatever width the column has now. The motion is
    /// wrapped for a column 40 cells wide and the terminal is 20, which is
    /// a resize in the middle of the slide, so a frame that re-wrapped
    /// would split the one held row in two.
    #[test]
    fn the_leaving_toast_paints_the_rows_its_motion_holds() {
        use view_core::native::toast::ToastMotion;
        use view_core::native::views::StyleRole;
        let mut model = model_with_grid(20, 12);
        model.caps.tier = view_core::model::Tier::Full;
        let motion = ToastMotion::exit_right(
            vec![vec![Span::new("one two three", StyleRole::Warning)]],
            0,
            40,
        );
        let held = motion.exiting().0.to_vec();
        assert_eq!(held.len(), 1, "the fixture holds one row");
        model.toast_motion = Some(motion);
        let surface = render(&model);
        let leaving = surface
            .layers
            .iter()
            .rev()
            .find_map(|layer| match &layer.kind {
                LayerKind::Toast { lines, .. } => Some(lines.clone()),
                _ => None,
            })
            .expect("the leaving box is on screen on its first frame");
        assert_eq!(leaving, held);
    }

    /// Each toast layer's `(slot, paused)` in paint order.
    fn pause_marks(surface: &Surface) -> Vec<(usize, bool)> {
        surface
            .layers
            .iter()
            .filter_map(|layer| match &layer.kind {
                LayerKind::Toast { slot, paused, .. } => Some((*slot, *paused)),
                _ => None,
            })
            .collect()
    }

    /// The stack's own vertical growth: each later box sits farther from
    /// the top corner than the one before it, flush against that corner at
    /// the near end.
    #[test]
    fn a_toast_stack_grows_down_from_a_top_corner() {
        let mut model = model_with_three_toasts(view_core::model::Tier::Full);
        with_notifications_anchor(&mut model, Anchor::TopLeft);
        let rows: Vec<u16> = toasts(&render(&model))
            .into_iter()
            .map(|(_, _, row, _)| row)
            .collect();
        assert_eq!(rows.first(), Some(&0), "the near box sits at the corner");
        assert!(
            rows.windows(2).all(|w| w[0] < w[1]),
            "each later box sits a strictly lower row, growing away from \
             the top corner: {rows:?}"
        );
    }

    /// Mirrors the top corner's own growth: each later box sits farther
    /// from the bottom corner, flush against it at the near end.
    #[test]
    fn a_toast_stack_grows_up_from_a_bottom_corner() {
        let mut model = model_with_three_toasts(view_core::model::Tier::Full);
        with_notifications_anchor(&mut model, Anchor::BottomRight);
        let rows: Vec<u16> = toasts(&render(&model))
            .into_iter()
            .map(|(_, _, row, _)| row)
            .collect();
        // one line of text plus a one-cell border on every edge: a 12-row
        // grid's near box's top row sits three rows above the bottom edge
        assert_eq!(rows.first(), Some(&9), "the near box sits at the corner");
        assert!(
            rows.windows(2).all(|w| w[0] > w[1]),
            "each later box sits a strictly higher row, growing away from \
             the bottom corner: {rows:?}"
        );
    }

    /// A dismissed notice slides toward its own corner: a right corner's
    /// box moves rightward until it is clipped by the grid edge, and a left
    /// corner's box -- already flush against column 0, with nowhere further
    /// left a `u16` column can express -- shrinks from the right instead.
    /// Either way the box is gone once it has travelled its own width.
    #[test]
    fn a_toast_stack_leaves_toward_its_own_corner() {
        for anchor in [
            Anchor::TopLeft,
            Anchor::TopRight,
            Anchor::BottomLeft,
            Anchor::BottomRight,
        ] {
            let mut model = model_with_three_toasts(view_core::model::Tier::Full);
            with_notifications_anchor(&mut model, anchor);
            let first = model.engine.messages.entries[0].id();
            let _ = update(&mut model, Msg::ToastExpired { id: first });
            let mut frames = Vec::new();
            loop {
                frames.push(toast_rects(&render(&model)));
                if model.toast_motion.is_none() {
                    break;
                }
                let _ = update(&mut model, Msg::AnimTick);
            }
            let moving: Vec<_> = frames.iter().take_while(|f| f.len() == 3).collect();
            assert!(!moving.is_empty(), "{anchor:?} produced no moving frames");
            let departing: Vec<Rect> = moving
                .iter()
                .map(|f| {
                    f.iter()
                        .find(|(slot, _)| *slot == 0)
                        .expect("the departing box holds slot 0")
                        .1
                })
                .collect();
            let widths: Vec<u16> = departing.iter().map(|r| r.width).collect();
            let cols: Vec<u16> = departing.iter().map(|r| r.col).collect();
            assert!(
                widths.windows(2).all(|w| w[0] >= w[1])
                    && widths[0] > *widths.last().expect("a first frame"),
                "{anchor:?}: the departing box shrinks every frame as it \
                 leaves: {widths:?}"
            );
            if anchor.is_left_corner() {
                assert!(
                    cols.iter().all(|&c| c == 0),
                    "{anchor:?}: a left corner's box is already flush \
                     against column 0, so it exits by shrinking rather \
                     than sliding: {cols:?}"
                );
            } else {
                assert!(
                    cols.windows(2).all(|w| w[0] <= w[1])
                        && cols[0] < *cols.last().expect("a first frame"),
                    "{anchor:?}: a right corner's box slides rightward as \
                     it leaves: {cols:?}"
                );
            }
        }
    }

    #[test]
    fn popupmenu_is_sized_to_the_widest_items_display_text() {
        let mut model = model_with_grid(40, 10);
        apply(
            &mut model,
            UiEvent::PopupmenuShow {
                items: vec![
                    view_core::events::PmItem {
                        word: "foo".into(),
                        ..Default::default()
                    },
                    view_core::events::PmItem {
                        word: "foobarbaz".into(),
                        ..Default::default()
                    },
                ],
                selected: 0,
                row: 1,
                col: 2,
                grid: 0,
            },
        );

        let surface = render(&model);

        let popup = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Popupmenu(_)))
            .expect("popupmenu layer present");
        assert_eq!(
            popup.rect.width, 9,
            "sized to \"foobarbaz\", not a fixed 30"
        );
        assert_eq!(popup.rect.height, 2);
        assert_eq!(popup.rect.row, 1);
        assert_eq!(popup.rect.col, 2);
    }

    #[test]
    fn fresh_model_before_first_flush_renders_a_shell_layer_sized_to_the_terminal() {
        let mut model = Model::with_term_size(80, 24);
        // the opt-in only startup itself performs in production; every
        // other consumer's Model::new()/with_term_size defaults to
        // chrome_painted: true (ordinary steady state)
        model.chrome_painted = false;
        let surface = render(&model);

        let shell = surface
            .layers
            .iter()
            .find(|l| l.kind == LayerKind::Shell)
            .expect("Shell layer present before the first grid Flush");
        assert_eq!(
            shell.rect,
            Rect {
                row: 0,
                col: 0,
                width: 80,
                height: 24,
            },
            "Shell is sized to the real terminal, not the still-empty engine grid"
        );
    }

    #[test]
    fn shell_layer_is_dropped_for_good_once_chrome_painted_flips_true() {
        // chrome_painted: true is the default already; this test pins that
        // an ordinary model never renders Shell, symmetric with the
        // opted-in false case above
        let model = Model::with_term_size(80, 24);
        let surface = render(&model);

        assert!(
            !surface.layers.iter().any(|l| l.kind == LayerKind::Shell),
            "Shell must not render once real grid content has arrived"
        );
    }

    #[test]
    fn shell_layer_paints_underneath_a_native_toast_message() {
        // z-order: EngineGrid, then Shell, then Messages -- a pre-attach
        // overflow toast (recorded as a "native"-kind entry, see
        // EngineModel::record_native_notice) must land on top of the shell
        // placeholder, never be hidden underneath it. Built through
        // record_native_notice, the same choke point production code uses,
        // rather than a raw Messages::push -- there is no bypass entry
        // point left for a fixture to reach past classification through.
        let mut model = Model::with_term_size(80, 24);
        model.chrome_painted = false;
        let _ = model
            .engine
            .record_native_notice("dropped a key".to_string(), false);
        let surface = render(&model);

        let shell_idx = surface
            .layers
            .iter()
            .position(|l| l.kind == LayerKind::Shell)
            .expect("Shell layer present");
        let messages_idx = surface
            .layers
            .iter()
            .position(|l| matches!(l.kind, LayerKind::Toast { .. }))
            .expect("Messages layer present");
        assert!(
            shell_idx < messages_idx,
            "Shell must paint before (underneath) Messages in z-order"
        );
    }

    /// The agent panel is a right-pinned, full-height box covering the exact
    /// top-right corner the messages box pins itself to, so an order that put
    /// it on top hid every toast, completion menu and cmdline nvim raised
    /// while it was open -- the panel's own review and permission notices
    /// included, since those travel that same Messages layer. Both halves are
    /// pinned here: the transient surfaces above the panel, and the panel
    /// still above the grid and the statusline it is meant to cover, so an
    /// ordering that simply hoisted everything would fail too.
    #[test]
    fn nvims_transient_surfaces_paint_above_an_open_native_panel() {
        use view_core::native::geometry::{Anchor, OverlayBox};

        let mut model = model_with_grid(80, 23);
        model.term_width = 80;
        model.term_height = 24;
        model.statusline_enabled = true;
        model.push_overlay(
            OverlayBox::new(30, 100).with_anchor(Anchor::Right),
            OverlayKind::Ai,
        );
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "emsg".into(),
                content: vec![(0, "E492: Not an editor command: bogus".into())],
                replace_last: false,
            },
        );
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "set nu".into())],
                pos: 6,
                firstc: ":".into(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );
        apply(
            &mut model,
            UiEvent::PopupmenuShow {
                items: vec![view_core::events::PmItem::default()],
                selected: -1,
                row: 2,
                col: 3,
                grid: 1,
            },
        );

        let surface = render(&model);
        let position =
            |matches: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| matches(&l.kind));
        let statusline = position(|k| matches!(k, LayerKind::Statusline(_)))
            .expect("the statusline feature is on, so its layer must be present");
        let panel = position(|k| matches!(k, LayerKind::Ai(_))).expect("the panel overlay is open");
        let cmdline = position(|k| matches!(k, LayerKind::Cmdline(_)))
            .expect("a cmdline is open and the palette is off");
        let messages = position(|k| matches!(k, LayerKind::Toast { .. }))
            .expect("an error message is showing");
        let popupmenu = position(|k| matches!(k, LayerKind::Popupmenu(_)))
            .expect("a buffer-anchored completion menu is showing");

        assert_eq!(surface.layers[0].kind, LayerKind::EngineGrid);
        assert!(
            statusline < panel,
            "the panel must still cover the persistent chrome it overlaps"
        );
        assert!(panel < cmdline, "an open cmdline must outrank the panel");
        assert!(panel < messages, "a toast must outrank the panel");
        assert!(
            panel < popupmenu,
            "a completion menu must outrank the panel"
        );
    }

    /// The message history is the one overlay a standing notice must not
    /// cover: the notices are listed in it and `d` is how they are taken
    /// down, so a box over the list hides its own remedy. A config
    /// claiming several surfaces stacks several boxes down the screen,
    /// which is how the centered list ends up underneath them.
    #[test]
    fn the_message_history_paints_above_a_standing_notice() {
        use view_core::native::geometry::OverlayBox;
        use view_core::native::palette::MessageHistoryState;

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model
            .engine
            .record_native_notice("statusline was drawing the status line".to_string(), false);
        let state = MessageHistoryState::snapshot(&model.engine.toast_history);
        model.push_overlay(OverlayBox::new(70, 60), OverlayKind::MessageHistory(state));

        let surface = render(&model);
        let position =
            |matches: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| matches(&l.kind));
        let history = position(|k| matches!(k, LayerKind::Palette(_)))
            .expect("the message history overlay is open");
        let toast =
            position(|k| matches!(k, LayerKind::Toast { .. })).expect("a notice is standing");
        assert!(
            toast < history,
            "a notice standing over the history hides the list opened to read it"
        );
    }

    /// The viewer's picture is its own layer above the frame, inside the
    /// border, centred, at two pixels to a cell.
    #[test]
    fn image_layer_fits_inside_its_rect_at_a_one_to_two_cell_aspect() {
        use std::sync::Arc;
        use view_core::model::DecodedImage;
        use view_core::native::geometry::OverlayBox;
        use view_core::native::image_view::ImageViewState;

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.caps = model.caps.with_kitty_graphics(false);
        let mut state = ImageViewState::open(vec!["square.png".into()]).unwrap();
        let generation = state.generation();
        let image = DecodedImage {
            id: 9,
            width: 64,
            height: 64,
            rgba: Arc::new(vec![0; 64 * 64 * 4]),
        };
        assert!(state.decoded(generation, Ok(Arc::new(image))));
        model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Image(state));

        let surface = render(&model);
        let at = |matches: fn(&LayerKind) -> bool| {
            surface
                .layers
                .iter()
                .position(|l| matches(&l.kind))
                .expect("the layer is drawn")
        };
        let frame =
            &surface.layers[at(|k| matches!(k, LayerKind::Stream(v) if v.title == "square.png"))];
        let picture = &surface.layers[at(|k| matches!(k, LayerKind::Image(_)))];
        assert!(
            at(|k| matches!(k, LayerKind::Image(_))) > at(|k| matches!(k, LayerKind::Stream(_)))
        );
        assert!(picture.borders.is_none(), "the picture carries a frame");
        let (inner_row, inner_col) = (frame.rect.row + 1, frame.rect.col + 1);
        let (inner_w, inner_h) = (frame.rect.width - 2, frame.rect.height - 2);
        assert!(picture.rect.row >= inner_row && picture.rect.col >= inner_col);
        assert!(picture.rect.row + picture.rect.height <= inner_row + inner_h);
        assert!(picture.rect.col + picture.rect.width <= inner_col + inner_w);
        // a square picture is twice as many columns as rows, filling the
        // interior's height
        assert_eq!(picture.rect.height, inner_h);
        assert_eq!(picture.rect.width, 2 * inner_h);
        let left = picture.rect.col - inner_col;
        let right = inner_col + inner_w - picture.rect.col - picture.rect.width;
        assert!(left.abs_diff(right) <= 1, "{left} {right}");
    }

    /// One decoded picture shown by the viewer and by the picker's preview
    /// over it is two image layers sharing that one decode, so the terminal
    /// is sent it once and places it twice. The preview's stands inside
    /// the picker's preview column.
    #[test]
    fn a_picture_in_the_viewer_and_the_picker_preview_is_two_layers_of_one_decode() {
        use std::sync::Arc;
        use view_core::model::DecodedImage;
        use view_core::native::geometry::OverlayBox;
        use view_core::native::image_view::ImageViewState;
        use view_core::native::picker::{PickerItem, PickerState, Source};

        let mut model = model_with_grid(100, 30);
        model.term_width = 100;
        model.term_height = 30;
        let image = DecodedImage {
            id: 9,
            width: 64,
            height: 64,
            rgba: Arc::new(vec![0; 64 * 64 * 4]),
        };
        let mut viewer = ImageViewState::open(vec!["square.png".into()]).unwrap();
        assert!(viewer.decoded(viewer.generation(), Ok(Arc::new(image))));
        let shared = Arc::clone(viewer.image().unwrap());
        model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Image(viewer));
        let mut picker = PickerState::open(Source::Files { root: "".into() });
        picker.apply_results(picker.generation(), vec![PickerItem::new("square.png")]);
        let (generation, _) = picker.refresh_preview().unwrap();
        assert!(picker.apply_preview_image(generation, Arc::clone(&shared)));
        model.push_overlay(OverlayBox::new(70, 60), OverlayKind::Picker(picker));

        let surface = render(&model);
        let pictures: Vec<&Layer> = surface
            .layers
            .iter()
            .filter(|l| matches!(&l.kind, LayerKind::Image(i) if Arc::ptr_eq(i, &shared)))
            .collect();
        assert_eq!(pictures.len(), 2, "{:?}", surface.layers);
        assert_ne!(pictures[0].rect, pictures[1].rect);
        let frame = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Picker(_)))
            .unwrap();
        let preview = pictures[1].rect;
        let text = view_core::native::geometry::interior_text_width(frame.rect.width);
        let (offset, width) = overlay::picker_preview_columns(text).unwrap();
        let first = frame.rect.col + 2 + offset;
        assert!(preview.col >= first && preview.col + preview.width <= first + width);
        assert!(preview.row > frame.rect.row);
        assert!(preview.row + preview.height < frame.rect.row + frame.rect.height);
        let borders = frame.borders.unwrap();
        let rows = overlay::rows(frame.rect.width, frame.rect.height, &frame.kind, borders);
        let inner: String = rows.lines[1]
            .iter()
            .map(|span| span.text.as_str())
            .collect();
        assert!(
            inner
                .trim_matches(borders.vertical)
                .contains(borders.vertical),
            "the picker did not split for its picture: {:?}",
            rows.lines[1]
        );
    }

    /// A picker frame open on its left side is measured from the box its
    /// frame is laid out on, as its rows are, so its picture stands where
    /// the closed frame's would.
    #[test]
    fn a_picker_picture_open_on_the_left_measures_from_its_frame_box() {
        use std::sync::Arc;
        use view_core::model::DecodedImage;
        use view_core::native::geometry::OverlayBox;
        use view_core::native::picker::{PickerItem, PickerState, Source};

        let mut model = model_with_grid(100, 30);
        model.term_width = 100;
        model.term_height = 30;
        let mut picker = PickerState::open(Source::Files { root: "".into() });
        picker.apply_results(picker.generation(), vec![PickerItem::new("square.png")]);
        let (generation, _) = picker.refresh_preview().unwrap();
        let image = Arc::new(DecodedImage {
            id: 9,
            width: 64,
            height: 64,
            rgba: Arc::new(vec![0; 64 * 64 * 4]),
        });
        assert!(picker.apply_preview_image(generation, image));
        model.push_overlay(OverlayBox::new(70, 60), OverlayKind::Picker(picker));
        let surface = render(&model);
        let closed = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Picker(_)))
            .unwrap()
            .clone();
        let kind = &model.overlays().last().unwrap().kind;
        let at = |frame: &Layer| picture::picture_layer(&model, kind, frame).unwrap().rect;
        let mut open = closed.clone();
        open.rect.col += 1;
        open.rect.width -= 1;
        open.open = Some(OpenSide::Left);
        assert_eq!(open.frame_rect(), closed.rect);
        assert_eq!(at(&open), at(&closed));
    }

    /// A windowed tree's picture preview stands one column clear of the
    /// box its frame is drawn on, as a floating tree's does of its frame.
    #[test]
    fn a_windowed_tree_hover_stands_clear_of_the_tree_frame() {
        use std::sync::Arc;
        use view_core::events::WinHandle;
        use view_core::model::DecodedImage;
        use view_core::native::geometry::{Anchor, SurfaceLayout, SurfacePlacement};
        use view_core::native::tree::TreeEntry;

        let mut model = model_with_grid(100, 30);
        model.term_width = 100;
        model.term_height = 30;
        model = model.with_look(view_core::model::Look::new(
            view_core::model::Panes::Tiles,
            true,
        ));
        model.surfaces.set_layout(
            NativeSurface::Tree,
            SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
        );
        let effects = update(
            &mut model,
            Msg::FeatureInvoke {
                generation: None,
                feature: "tree".to_string(),
                verb: "toggle".to_string(),
            },
        );
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                view_core::msg::Effect::Rpc(view_core::msg::RpcCall::OpenNativeWindow {
                    generation,
                    ..
                }) => Some(*generation),
                _ => None,
            })
            .expect("the tree asks for a window");
        let win = WinHandle(1001);
        let _ = update(
            &mut model,
            Msg::NativeWindowOpened {
                generation,
                surface: NativeSurface::Tree,
                win,
            },
        );
        apply(
            &mut model,
            UiEvent::GridResize {
                grid: 4,
                width: 28,
                height: 26,
            },
        );
        apply(
            &mut model,
            UiEvent::WinPos {
                grid: 4,
                win,
                startrow: 0,
                startcol: 0,
                width: 28,
                height: 26,
            },
        );
        let tree = model.tree_mut().expect("the tree is open");
        tree.apply_scan(
            tree.generation(),
            vec![
                TreeEntry::new("notes.md".into(), false, 0),
                TreeEntry::new("a.png".into(), false, 0),
            ],
        );
        assert!(tree.move_selection(1));
        let image = Arc::new(DecodedImage {
            id: 3,
            width: 64,
            height: 64,
            rgba: Arc::new(vec![0; 64 * 64 * 4]),
        });
        assert!(tree.show_hover(tree.hover_generation(), Arc::clone(&image)));
        let (_, left, width, _) = model
            .engine
            .painted_grids()
            .window_filled(win)
            .expect("the tree's window is placed");
        let text = model
            .engine
            .painted_grids()
            .pane_text(GridId(4))
            .expect("the tree's window is placed");
        assert!(text.1 > left, "the fixture draws no frame around the tree");
        let surface = render(&model);
        let hover = surface
            .layers
            .iter()
            .find(|l| matches!(&l.kind, LayerKind::Image(i) if Arc::ptr_eq(i, &image)))
            .expect("a hover beside the windowed tree")
            .rect;
        let (_, origin) = grid_origin(&model);
        assert_eq!(
            hover.col,
            origin + left + width + 1,
            "the hover does not stand one column clear of the tree's frame"
        );
    }

    /// The floating viewer places no caret over its picture.
    #[test]
    fn the_floating_picture_viewer_shows_no_caret() {
        use view_core::native::geometry::OverlayBox;
        use view_core::native::image_view::ImageViewState;

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        assert!(render(&model).cursor.is_some());
        let state = ImageViewState::open(vec!["a.png".into()]).unwrap();
        model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Image(state));
        assert_eq!(render(&model).cursor, None);
    }

    /// A notice standing when the viewer opens is painted under it, where
    /// it would otherwise cover the picture.
    #[test]
    fn the_picture_viewer_paints_above_a_standing_notice() {
        use view_core::native::geometry::OverlayBox;
        use view_core::native::image_view::ImageViewState;

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.caps = model.caps.with_kitty_graphics(false);
        model
            .engine
            .record_native_notice("a notice".to_string(), false);
        let state = ImageViewState::open(vec!["a.png".into()]).unwrap();
        model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Image(state));

        let surface = render(&model);
        let position =
            |matches: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| matches(&l.kind));
        let viewer = position(|k| matches!(k, LayerKind::Stream(v) if v.title == "a.png")).unwrap();
        let toast = position(|k| matches!(k, LayerKind::Toast { .. })).unwrap();
        assert!(toast < viewer, "a notice covers the picture");
    }

    /// A command that wedges nvim leaves the palette drawn for as long as
    /// the wedge lasts, so the busy modal raised over it stands above it.
    #[test]
    fn the_busy_modal_stands_over_the_command_line_that_wedged_the_engine() {
        use std::time::Duration;
        use view_core::native::geometry::OverlayBox;
        use view_core::native::supervision::{EngineBusyState, SinceStamp, WedgeKind};

        let mut model = model_with_grid(120, 40);
        model.term_width = 120;
        model.term_height = 40;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "lua while true do end".to_string())],
                pos: 21,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );
        model.push_overlay(
            OverlayBox::new(60, 30),
            OverlayKind::EngineBusy(EngineBusyState::new(
                WedgeKind::ReadSide,
                SinceStamp::new(Duration::from_secs(31)),
            )),
        );

        let surface = render(&model);
        let position =
            |matches: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| matches(&l.kind));
        let palette = position(|k| matches!(k, LayerKind::Palette(_)))
            .expect("the wedged command line is still drawn");
        let modal =
            position(|k| matches!(k, LayerKind::Prompt(_))).expect("the busy modal is open");
        assert!(
            palette < modal,
            "the palette painted after the modal covers the modal it wedged"
        );

        // a completion menu the wedging command left up, in a buffer
        apply(
            &mut model,
            UiEvent::PopupmenuShow {
                items: vec![view_core::events::PmItem::default()],
                selected: -1,
                row: 20,
                col: 50,
                grid: 1,
            },
        );
        let surface = render(&model);
        let position =
            |matches: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| matches(&l.kind));
        let menu = position(|k| matches!(k, LayerKind::Popupmenu(_)))
            .expect("the menu left up is still drawn");
        let modal =
            position(|k| matches!(k, LayerKind::Prompt(_))).expect("the busy modal is open");
        assert!(
            menu < modal,
            "the menu painted after the modal covers the modal it wedged"
        );
    }

    /// A toast over the picker hides the rows being chosen from, so the
    /// picker's frame paints above a notice standing when it opened.
    #[test]
    fn the_picker_paints_above_a_standing_notice() {
        use view_core::native::geometry::OverlayBox;
        use view_core::native::picker::{PickerState, Source};

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model
            .engine
            .record_native_notice("statusline was drawing the status line".to_string(), false);
        model.push_overlay(
            OverlayBox::new(60, 40),
            OverlayKind::Picker(PickerState::open(Source::Buffers)),
        );

        let surface = render(&model);
        let position =
            |matches: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| matches(&l.kind));
        let picker =
            position(|k| matches!(k, LayerKind::Picker(_))).expect("the picker overlay is open");
        let toast =
            position(|k| matches!(k, LayerKind::Toast { .. })).expect("a notice is standing");
        assert!(toast < picker, "a notice paints over the picker's rows");
    }

    /// The exception is the history's, the busy modal's and the picker's,
    /// and only while one of them holds the top of the stack: every other
    /// overlay stays under the transient surfaces, which is what the panel
    /// case above pins.
    #[test]
    fn another_overlay_over_the_history_leaves_the_notice_on_top() {
        use view_core::native::geometry::OverlayBox;
        use view_core::native::palette::MessageHistoryState;

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model
            .engine
            .record_native_notice("statusline was drawing the status line".to_string(), false);
        let state = MessageHistoryState::snapshot(&model.engine.toast_history);
        model.push_overlay(OverlayBox::new(70, 60), OverlayKind::MessageHistory(state));
        model.push_overlay(OverlayBox::new(30, 100), OverlayKind::Ai);

        let surface = render(&model);
        let position =
            |matches: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| matches(&l.kind));
        let history = position(|k| matches!(k, LayerKind::Palette(_)))
            .expect("the message history overlay is open");
        let toast =
            position(|k| matches!(k, LayerKind::Toast { .. })).expect("a notice is standing");
        assert!(
            history < toast,
            "an overlay opened over the history puts the stack back under the notices"
        );
    }

    /// A model whose grid fills the terminal, with the agent panel open as
    /// the runtime opens it (right-pinned, full height) and `typed` already
    /// on its composer. The grid cursor is put somewhere no panel row can be
    /// mistaken for, so a caret that stayed with the engine is visible as
    /// exactly that.
    fn model_with_panel(typed: &str) -> Model {
        use view_core::native::geometry::{Anchor, OverlayBox};

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 3, col: 7 });
        model.push_overlay(
            OverlayBox::new(30, 100).with_anchor(Anchor::Right),
            OverlayKind::Ai,
        );
        model.ai_panel_mut().push_input(typed);
        // A real session has this set: `mode_info_set` reports it true for
        // any non-empty `guicursor`, which is nvim's default. The struct's
        // own `Default` is false, so leaving it would test the one
        // configuration (`set guicursor=`) where a bar is forbidden.
        model.engine.mode.cursor_style_enabled = true;
        model
    }

    /// The title names the agent in front only while a second agent runs.
    #[test]
    fn the_panel_title_numbers_its_agent_once_a_second_one_runs() {
        let mut model = model_with_panel("");
        let alone = model.ai_panel().view(24, 30, false).title;
        assert_eq!(agent_panel_view(&model, 24, 30, false).title, alone);

        let second = model
            .fleet_mut()
            .add(view_core::native::ai_panel::AiPanelState::new())
            .expect("a second agent fits");

        assert_eq!(
            agent_panel_view(&model, 24, 30, false).title,
            format!("Agent 1 · {alone}")
        );
        let mut front = std::mem::replace(
            &mut model.ai_panel,
            view_core::native::ai_panel::AiPanelState::new(),
        );
        model.fleet_mut().focus(second, &mut front);
        model.ai_panel = front;
        assert_eq!(
            agent_panel_view(&model, 24, 30, false).title,
            format!("Agent 2 · {alone}")
        );
        let surface = render(&model);
        let painted = surface
            .layers
            .iter()
            .find_map(|l| match &l.kind {
                LayerKind::Ai(view) => Some(view.title.clone()),
                _ => None,
            })
            .expect("the panel overlay is open");
        assert!(painted.starts_with("Agent 2 · "), "{painted}");
    }

    /// The panel with a second, parked agent behind the one in front.
    /// `asking` gives the parked one an unanswered question.
    fn panel_with_two_agents(asking: bool) -> Model {
        let mut model = model_with_panel("");
        model.fleet_mut().set_enabled(true);
        let mut parked = view_core::native::ai_panel::AiPanelState::new();
        if asking {
            parked.pending_permission = Some(view_core::native::ai_panel::PermissionPrompt::new(
                1,
                "wire",
                Some("Edit src/wire.rs".to_string()),
                None,
                Vec::new(),
            ));
        }
        let _ = model.fleet_mut().add(parked).expect("a second agent fits");
        model
    }

    /// The rendered agent layer's rows as text.
    fn agent_layer_text(surface: &Surface) -> Vec<String> {
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        overlay::layer_rows(layer)
            .lines
            .iter()
            .map(|line| overlay::line_text(line))
            .collect()
    }

    #[test]
    fn the_list_shows_the_waiting_agent_first_with_its_question() {
        let mut model = panel_with_two_agents(true);
        let top = model.agent_rows()[0].id;
        model.fleet_mut().list_open(top);

        let text = agent_layer_text(&render(&model));

        assert!(text[0].contains("Agents"), "{text:?}");
        assert!(text[1].contains("> 2  waiting  Permi\u{2026}"), "{text:?}");
        let first = &agent_panel_view(&model, 24, 60, true).fleet[0];
        assert_eq!(
            overlay::line_text(&view_core::native::fleet::row_spans(first, 60)),
            "2  waiting  Permission requested for Edit src/wire.rs"
        );
        assert!(text[2].contains("  1  idle"), "{text:?}");
        assert!(text[3].contains("   <CR> open  q back"), "{text:?}");
    }

    /// The row naming the way to the agent list wraps between words on a
    /// narrow panel, so the whole hint shows.
    #[test]
    fn the_list_hint_wraps_between_words_on_a_narrow_panel() {
        let model = panel_with_two_agents(false);
        for width in [30_u16, 36, 50] {
            let view = agent_panel_view(&model, 24, width, true);
            let rows: Vec<String> = view
                .hint
                .iter()
                .map(|row| overlay::line_text(row))
                .collect();
            let room = view_core::native::geometry::interior_text_width(width);
            assert!(
                rows.iter()
                    .all(|row| view_core::native::text::text_width(row) <= room),
                "at {width}: {rows:?}"
            );
            assert_eq!(rows.join(" "), list_hint(&model), "at {width}");
        }
    }

    /// The keys under the agent list drop whole entries on a narrow panel
    /// and always keep the way out.
    #[test]
    fn the_list_keys_keep_the_way_out_on_a_narrow_panel() {
        let mut model = panel_with_two_agents(true);
        let top = model.agent_rows()[0].id;
        model.fleet_mut().list_open(top);
        for width in [24_u16, 30, 36, 50, 80] {
            let rows = overlay::rows(
                width,
                12,
                &LayerKind::Ai(agent_panel_view(&model, 12, width, true)),
                overlay::BorderSet::ROUNDED,
            );
            let text: Vec<String> = rows.lines.iter().map(|l| overlay::line_text(l)).collect();
            let keys = text
                .iter()
                .find(|row| row.contains("<CR> open") || row.contains("q back"))
                .expect("the list draws its keys row");
            assert!(keys.contains("q back"), "at {width}: {keys:?}");
            assert!(!keys.contains('\u{2026}'), "at {width}: {keys:?}");
        }
    }

    /// The row `<CR>` opens from shows the file's name and as much of its
    /// directory as fits, whatever the agent's title, in the floating panel
    /// and in the windowed tile.
    #[test]
    fn the_list_row_keeps_the_file_it_opens_whatever_the_title() {
        let path = "/w/crates/view-engine/src/nvim_api/deeply/nested/open_at.rs";
        let mut model = model_with_panel("");
        model.term_width = 132;
        model.term_height = 30;
        model.fleet_mut().set_enabled(true);
        let mut parked = view_core::native::ai_panel::AiPanelState::new();
        parked.pending_permission = Some(
            view_core::native::ai_panel::PermissionPrompt::new(
                1,
                "wire",
                Some(format!("Edit {}", "a very long agent title ".repeat(6))),
                None,
                Vec::new(),
            )
            .with_locations(vec![view_core::native::ai_event::AgentLocation {
                path: std::path::PathBuf::from(path),
                line: Some(12),
            }]),
        );
        let _ = model.fleet_mut().add(parked).expect("a second agent fits");
        let top = model.agent_rows()[0].id;
        model.fleet_mut().list_open(top);

        let surface = render(&model);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        let borders = layer.borders.expect("a native overlay carries a charset");
        let floating = agent_layer_text(&surface)[1].clone();
        // the windowed tile's default share of a 132-column terminal
        let tile_width = 39;
        let tile = overlay::unframed_rows(
            tile_width,
            10,
            &LayerKind::Ai(agent_panel_view(&model, 10, tile_width, false)),
            borders,
        );
        let tile = overlay::line_text(&tile.lines[0]);

        for (placement, row) in [("floating", &floating), ("tile", &tile)] {
            assert!(row.contains("open_at.rs:12"), "{placement}: {row:?}");
            assert!(row.contains("nested/"), "{placement}: {row:?}");
        }
    }

    /// The selected agent's file and line on a line of their own between
    /// the rows and the keys, so a narrow panel shows the directory its row
    /// had no room for.
    #[test]
    fn the_selected_rows_file_shows_whole_under_the_rows_on_a_narrow_panel() {
        let mut model = panel_with_location("/w/crates/deeply/nested/open_at.rs", Some(12));
        model.term_width = 80;
        model.term_height = 24;
        let top = model.agent_rows()[0].id;
        model.fleet_mut().list_open(top);

        let surface = render(&model);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        assert_eq!(
            layer.rect.width, 24,
            "the floating panel of an 80-column terminal"
        );
        let borders = layer.borders.expect("a native overlay carries a charset");
        let floating = agent_layer_text(&surface);
        // the windowed tile's default share of an 80-column terminal
        let tile = overlay::unframed_rows(
            24,
            10,
            &LayerKind::Ai(agent_panel_view(&model, 10, 24, false)),
            borders,
        );
        let tile: Vec<String> = tile.lines.iter().map(|l| overlay::line_text(l)).collect();

        for (placement, text, row) in [("floating", &floating, 1), ("tile", &tile, 0)] {
            assert!(
                text[row].contains("> 2  waiting  open_"),
                "{placement}: {text:?}"
            );
            assert!(text[row + 1].contains("  1  idle"), "{placement}: {text:?}");
            let place = text[row + 2].trim_matches(|c: char| c == ' ' || c == '|');
            assert!(place.starts_with('…'), "{placement}: {text:?}");
            assert!(place.ends_with("ed/open_at.rs:12"), "{placement}: {text:?}");
            assert!(text[row + 3].contains("<CR> open"), "{placement}: {text:?}");
        }
    }

    /// One agent asking about `path` at `line`, parked behind the one in
    /// front.
    fn panel_with_location(path: &str, line: Option<u32>) -> Model {
        let mut model = model_with_panel("");
        model.fleet_mut().set_enabled(true);
        let mut parked = view_core::native::ai_panel::AiPanelState::new();
        parked.pending_permission = Some(
            view_core::native::ai_panel::PermissionPrompt::new(
                1,
                "wire",
                Some("Edit it".to_string()),
                None,
                Vec::new(),
            )
            .with_locations(vec![view_core::native::ai_event::AgentLocation {
                path: std::path::PathBuf::from(path),
                line,
            }]),
        );
        let _ = model.fleet_mut().add(parked).expect("a second agent fits");
        model
    }

    /// The panel as the base tree drew it: the conversation's own view.
    fn as_before(model: &Model) -> AiPanelView {
        let open = model
            .overlays()
            .iter()
            .find(|o| matches!(o.kind, OverlayKind::Ai))
            .expect("the panel overlay is open");
        let cells = model.overlay_rect(open);
        let view = model.ai_panel().view(
            cells.height.into(),
            cells.width.into(),
            model.ai_panel().focused,
        );
        assert_eq!(
            agent_panel_view(model, cells.height, cells.width, model.ai_panel().focused),
            view
        );
        let surface = render(model);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        let mut base = layer.clone();
        base.kind = LayerKind::Ai(view.clone());
        let rows = |layer: &Layer| -> Vec<String> {
            overlay::layer_rows(layer)
                .lines
                .iter()
                .map(|line| overlay::line_text(line))
                .collect()
        };
        assert_eq!(rows(layer), rows(&base));
        view
    }

    #[test]
    fn one_agent_draws_the_panel_exactly_as_before() {
        for enabled in [false, true] {
            for focused in [false, true] {
                let mut model = model_with_panel("typed");
                model.fleet_mut().set_enabled(enabled);
                model.ai_panel_mut().focused = focused;
                let view = as_before(&model);
                assert!(view.hint.is_empty() && view.fleet.is_empty());
            }
        }
    }

    /// The agent panel's hint row as text, when it has one.
    fn hint_text(model: &Model, keyboard: bool) -> Option<String> {
        agent_panel_view(model, 30, 100, keyboard)
            .hint
            .first()
            .map(|row| overlay::line_text(row))
    }

    /// `model` with the agent list's default key registered, over a
    /// mapping of the person's own when `over_theirs` is set.
    fn list_key_claimed(model: &mut Model, over_theirs: bool) {
        let claim = view_core::native::mappings::MappingClaim::new("ai", "<leader>aa", over_theirs)
            .with_verb("agents");
        model.record_claimed_keys(vec![claim]);
    }

    #[test]
    fn the_hint_shows_only_with_a_second_agent_and_the_keyboard() {
        let mut alone = model_with_panel("");
        list_key_claimed(&mut alone, false);
        assert_eq!(hint_text(&alone, true), None);
        let mut two = panel_with_two_agents(false);
        list_key_claimed(&mut two, false);
        assert!(hint_text(&two, true).is_some());
        assert_eq!(hint_text(&two, false), None);

        let mut entered = panel_with_two_agents(false);
        list_key_claimed(&mut entered, false);
        entered.ai_panel_mut().focused = true;
        entered.ai_panel_mut().push_input("hello");
        let surface = render(&entered);
        let (_, caret_row) = caret_row_text(&surface);
        assert!(caret_row.contains("hello"), "{caret_row:?}");
        let text = agent_layer_text(&surface);
        assert!(text[1].contains("Esc, then"), "{text:?}");
        assert!(text[2].contains("<leader>aa"), "{text:?}");
    }

    #[test]
    fn the_hint_names_the_way_to_the_list_that_works_from_the_panel() {
        let mut model = panel_with_two_agents(false);
        let other = view_core::native::mappings::MappingClaim::new("ai", "<leader>aa", false)
            .with_verb("open");
        model.record_claimed_keys(vec![other]);
        assert_eq!(
            hint_text(&model, true).as_deref(),
            Some("Esc, then :View ai agents: the agent list"),
            "no key registered"
        );
        list_key_claimed(&mut model, true);
        assert_eq!(
            hint_text(&model, true).as_deref(),
            Some("Esc, then :View ai agents: the agent list"),
            "the key was the person's own"
        );
        list_key_claimed(&mut model, false);
        assert_eq!(
            hint_text(&model, true).as_deref(),
            Some("Esc, then <leader>aa: the agent list")
        );
        model.ai_panel_mut().pending_permission = Some(
            view_core::native::ai_panel::PermissionPrompt::new(2, "edit", None, None, Vec::new()),
        );
        assert_eq!(
            hint_text(&model, true).as_deref(),
            Some("a: the agent list"),
            "Esc declines the question in front"
        );
        assert!(LIST_HINT_QUESTION.starts_with(view_core::native::fleet::LIST_KEY));
    }

    #[test]
    fn the_caret_stands_on_the_selected_row_of_the_list() {
        let mut model = panel_with_two_agents(false);
        model.ai_panel_mut().focused = true;
        let rows = model.agent_rows();
        model.fleet_mut().list_open(rows[0].id);
        model.fleet_mut().list_move(1, &rows);

        let (cursor, row) = caret_row_text(&render(&model));

        assert!(row.contains("> 2  idle"), "{row:?}");
        assert_eq!(cursor.shape, CursorShape::Block);
    }

    /// The line naming the selected agent's file sits under the rows, so
    /// the caret stays on the selected row, first or last, and `j` past the
    /// last agent never reaches it.
    #[test]
    fn the_caret_stays_on_the_selected_row_while_its_file_shows_under_the_rows() {
        let mut model = panel_with_location("/w/src/wire.rs", Some(3));
        model.ai_panel_mut().focused = true;
        let rows = model.agent_rows();
        model.fleet_mut().list_open(rows[0].id);

        let (_, first) = caret_row_text(&render(&model));
        assert!(first.contains("> 2  waiting"), "{first:?}");
        let text = agent_layer_text(&render(&model));
        assert!(text[3].contains("  /w/src/wire.rs:3"), "{text:?}");

        model.fleet_mut().list_move(1, &rows);
        model.fleet_mut().list_move(1, &rows);
        let (_, last) = caret_row_text(&render(&model));
        assert!(last.contains("> 1  idle"), "{last:?}");
        let text = agent_layer_text(&render(&model));
        assert!(
            !text.iter().any(|r| r.contains("wire.rs:3")),
            "an agent with no file draws no file line: {text:?}"
        );
        assert!(text[3].contains("<CR> open"), "{text:?}");
    }

    /// The cell the caret is on, and the text of the row it is on, read off
    /// the panel layer the same frame painted -- so an assertion about the
    /// caret is an assertion about painted cells rather than about the
    /// arithmetic that produced them.
    fn caret_row_text(surface: &Surface) -> (CursorSpec, String) {
        let cursor = surface.cursor.expect("the frame must place a caret");
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        let rows = overlay::rows(
            layer.rect.width,
            layer.rect.height,
            &layer.kind,
            layer.borders.expect("a native overlay carries a charset"),
        );
        let row = usize::from(cursor.row - layer.rect.row);
        (cursor, overlay::line_text(&rows.lines[row]))
    }

    /// The composer is where the panel's keys land, so it is where the real
    /// terminal caret has to be: on the row the prompt was painted on, one
    /// cell past its last character, wearing the bar shape an insertion
    /// point wears rather than the buffer's own leftover mode shape.
    #[test]
    fn the_caret_stands_at_the_composers_insertion_point_while_the_panel_owns_input() {
        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;

        let surface = render(&model);
        let (cursor, row) = caret_row_text(&surface);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        let col = usize::from(cursor.col - layer.rect.col);

        assert!(
            row.contains("> hello"),
            "the caret's row must be the composer's own: {row:?}"
        );
        assert!(
            row.chars()
                .take(col)
                .collect::<String>()
                .ends_with("> hello"),
            "the caret must stand one cell past the last character typed: {row:?}"
        );
        assert_eq!(
            cursor.shape,
            CursorShape::Vertical(25),
            "an insertion point wears the bar nvim's own insert mode asks for, \
             never the block the buffer beneath was left in"
        );
    }

    /// The panel is non-modal: open is not entered, and every key reaches
    /// nvim while it is not. A caret on the composer there points at a field
    /// that takes nothing.
    #[test]
    fn an_open_but_unentered_panel_leaves_the_caret_on_the_engine_grid() {
        let model = model_with_panel("hello");

        assert_eq!(
            render(&model).cursor,
            Some(CursorSpec {
                row: 3,
                col: 7,
                shape: CursorShape::Block,
            }),
            "an un-entered panel must leave the caret where nvim's own cursor is"
        );
    }

    /// A pending question holds the panel's keys, and the composer refuses
    /// every printable while it stands, so the caret goes where the keyboard
    /// is actually being read: the digit that answers. A bar left on a
    /// composer that eats what is typed into it is worse than no caret.
    #[test]
    fn a_pending_permission_moves_the_caret_onto_the_digit_that_answers_it() {
        use view_core::native::ai_event::{PermissionOption, PermissionOptionKind};
        use view_core::native::ai_panel::PermissionPrompt;

        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;
        model.ai_panel_mut().pending_permission = Some(PermissionPrompt::new(
            1,
            "call-1",
            Some("Write file".to_string()),
            Some("edit".to_string()),
            vec![PermissionOption {
                option_id: "allow".to_string(),
                name: "Allow".to_string(),
                kind: PermissionOptionKind::AllowOnce,
            }],
        ));

        let surface = render(&model);
        let (cursor, row) = caret_row_text(&surface);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        let col = usize::from(cursor.col - layer.rect.col);

        assert!(
            row.contains("1 Allow"),
            "the caret's row must be the first option's: {row:?}"
        );
        assert_eq!(
            row.chars().nth(col),
            Some('1'),
            "the caret stands on the digit that answers, not past it: {row:?}"
        );
        assert_eq!(
            cursor.shape,
            CursorShape::Block,
            "nothing is being inserted, so nothing may advertise an insertion point"
        );
    }

    /// A question the agent raised with no options of its own still has to
    /// read a key, so the caret still belongs in the panel -- on the
    /// question, since there is no option row to stand on.
    #[test]
    fn a_pending_permission_with_no_options_keeps_the_caret_on_its_question() {
        use view_core::native::ai_panel::PermissionPrompt;

        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;
        model.ai_panel_mut().pending_permission = Some(PermissionPrompt::new(
            1,
            "call-1",
            Some("Write file".to_string()),
            Some("edit".to_string()),
            Vec::new(),
        ));

        let surface = render(&model);
        let (cursor, row) = caret_row_text(&surface);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");

        assert!(
            row.contains("Permission requested"),
            "the caret's row must be the question's own: {row:?}"
        );
        assert_eq!(
            cursor.col - layer.rect.col,
            overlay::interior_origin(layer.rect.width, layer.rect.height).1,
            "the question starts at the frame's first interior column"
        );
        assert_eq!(cursor.shape, CursorShape::Block);
    }

    /// A user who ran `set guicursor=` told nvim never to restyle their
    /// cursor per mode, and a bar that appeared on entering the panel is
    /// exactly that restyling. The caret still moves to the composer; only
    /// its shape defers.
    #[test]
    fn a_composer_caret_keeps_the_plain_block_when_cursor_styling_is_off() {
        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;
        model.engine.mode.cursor_style_enabled = false;

        let (cursor, row) = caret_row_text(&render(&model));

        assert!(
            row.contains("> hello"),
            "the caret still belongs on the composer: {row:?}"
        );
        assert_eq!(
            cursor.shape,
            CursorShape::Block,
            "a user who turned per-mode cursor styling off must not be given a bar"
        );
    }

    /// The picker's query is a text field like the panel's composer -- every
    /// key appends to or backspaces it -- so the same caret rule holds: the
    /// insertion point is in the picker's own box, not on the buffer behind
    /// it.
    #[test]
    fn the_caret_stands_at_the_pickers_query_while_the_picker_owns_input() {
        use view_core::native::picker::{PickerState, Source};

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 3, col: 7 });
        model.engine.mode.cursor_style_enabled = true;
        let mut picker = PickerState::open(Source::Buffers);
        picker.edit_query("s");
        picker.edit_query("r");
        picker.edit_query("c");
        model.push_overlay(OverlayBox::new(60, 40), OverlayKind::Picker(picker));

        let surface = render(&model);
        let cursor = surface.cursor.expect("the picker must place a caret");
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Picker(_)))
            .expect("the picker overlay is open");
        let rows = overlay::rows(
            layer.rect.width,
            layer.rect.height,
            &layer.kind,
            layer.borders.expect("a native overlay carries a charset"),
        );
        let row = overlay::line_text(&rows.lines[usize::from(cursor.row - layer.rect.row)]);
        let col = usize::from(cursor.col - layer.rect.col);

        assert!(
            row.contains("> src"),
            "the caret's row must be the query's own: {row:?}"
        );
        assert!(
            row.chars().take(col).collect::<String>().ends_with("> src"),
            "the caret must stand one cell past the last character typed: {row:?}"
        );
        assert_eq!(
            cursor.shape,
            CursorShape::Vertical(25),
            "a typed query is an insertion point, so it wears the bar"
        );
    }

    /// A query longer than its row shows its end, the newest characters
    /// typed, and the caret stays on the row's last interior cell.
    #[test]
    fn a_long_query_keeps_its_end_and_the_caret_inside_the_box() {
        use view_core::native::picker::{PickerState, Source};

        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.engine.mode.cursor_style_enabled = true;
        let mut picker = PickerState::open(Source::Buffers);
        for ch in "crates/view-surface/src/overlay/fleet/a/very/long/query/end".chars() {
            picker.edit_query(&ch.to_string());
        }
        model.push_overlay(OverlayBox::new(30, 40), OverlayKind::Picker(picker));

        let surface = render(&model);
        let cursor = surface.cursor.expect("the picker must place a caret");
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Picker(_)))
            .expect("the picker overlay is open");
        let rows = overlay::rows(
            layer.rect.width,
            layer.rect.height,
            &layer.kind,
            layer.borders.expect("a native overlay carries a charset"),
        );
        let row = overlay::line_text(&rows.lines[usize::from(cursor.row - layer.rect.row)]);
        let col = usize::from(cursor.col - layer.rect.col);
        let (origin_row, origin_col) =
            overlay::interior_origin(layer.rect.width, layer.rect.height);
        let (text_width, _) = overlay::interior_size(layer.rect.width, layer.rect.height);
        assert_eq!(cursor.row - layer.rect.row, origin_row);
        assert_eq!(
            col,
            usize::from(origin_col + text_width - 1),
            "the caret stands on the last interior cell: {row:?}"
        );
        let before: String = row.chars().take(col).collect();
        assert!(before.ends_with("query/end"), "{row:?}");
        assert!(before.contains("> \u{2026}"), "{row:?}");
    }

    /// A review's keys are buffer-local nvim mappings on the file under
    /// review, so the caret belongs in that buffer -- the panel beside it is
    /// open and un-entered like any other.
    #[test]
    fn a_review_pending_in_the_buffer_leaves_the_caret_on_the_engine_grid() {
        use view_core::native::ai_panel::DiffReviewState;

        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = false;
        model.ai_panel_mut().pending_diff = Some(DiffReviewState::new(
            1,
            std::path::PathBuf::from("src/main.rs"),
            1,
            Vec::new(),
        ));

        assert_eq!(
            render(&model).cursor.map(|c| (c.row, c.col)),
            Some((3, 7)),
            "review keys are the buffer's, so the caret stays on the buffer"
        );
    }

    /// The trust prompt the first `:View ai` raises, and every other
    /// focus-taking overlay above the panel: the keys are theirs while they
    /// are open, so the caret is theirs too.
    #[test]
    fn a_prompt_over_the_entered_panel_takes_the_caret_back_from_the_composer() {
        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, "Trust this project?".into())],
                replace_last: false,
            },
        );
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![],
                pos: 0,
                firstc: String::new(),
                prompt: "[Y]es, (N)o: ".into(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);
        let cursor = surface.cursor.expect("the prompt must place a caret");
        let panel = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel is still open beneath the prompt");
        let inside = cursor.row >= panel.rect.row
            && cursor.col >= panel.rect.col
            && cursor.col < panel.rect.col + panel.rect.width;

        assert!(
            !inside,
            "a prompt over the panel owns the keys, so the caret must not be in the panel"
        );
        assert_eq!(
            cursor.shape,
            shape_from_mode(&model),
            "the prompt answers in the editor's own mode shape, not the panel's bar"
        );
    }

    /// A cmdline left open behind the panel is state about an editor nobody
    /// is typing into: the panel took the keyboard after it opened, and a
    /// caret that tracked its `pos` would sit on the bottom grid row while
    /// the characters landed in the composer.
    #[test]
    fn a_cmdline_open_behind_the_entered_panel_does_not_take_the_caret() {
        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "set nu".into())],
                pos: 6,
                firstc: ":".into(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let (_, row) = caret_row_text(&render(&model));

        assert!(
            row.contains("> hello"),
            "the panel holds the keys, so the caret stays on its composer: {row:?}"
        );
    }

    /// The busy modal answers its own two keys and lets every other one
    /// through (see `Model::takes_focus`), so an entered panel underneath it
    /// is still what typing reaches.
    #[test]
    fn a_busy_modal_over_the_entered_panel_leaves_the_caret_in_the_composer() {
        use std::time::Duration;
        use view_core::native::supervision::{EngineBusyState, SinceStamp, WedgeKind};

        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;
        model.push_overlay(
            view_core::native::geometry::OverlayBox::new(50, 30),
            OverlayKind::EngineBusy(EngineBusyState::new(
                WedgeKind::ReadSide,
                SinceStamp::new(Duration::from_secs(31)),
            )),
        );

        let (_, row) = caret_row_text(&render(&model));

        assert!(
            row.contains("> hello"),
            "the busy modal takes no keys, so the caret stays in the composer: {row:?}"
        );
    }

    /// A dead engine's modal is the one that offers to restart rather than
    /// wait, and it takes no keys either. The caret must not follow the
    /// modal's kind -- an entered panel underneath it is still what typing
    /// reaches, whichever wedge raised it.
    #[test]
    fn a_dead_engine_modal_over_the_entered_panel_also_leaves_the_caret_in_the_composer() {
        use std::time::Duration;
        use view_core::native::supervision::{EngineBusyState, SinceStamp, WedgeKind};

        let mut model = model_with_panel("hello");
        model.ai_panel_mut().focused = true;
        model.push_overlay(
            view_core::native::geometry::OverlayBox::new(50, 30),
            OverlayKind::EngineBusy(EngineBusyState::new(
                WedgeKind::Dead,
                SinceStamp::new(Duration::from_secs(31)),
            )),
        );

        let (_, row) = caret_row_text(&render(&model));

        assert!(
            row.contains("> hello"),
            "a dead-engine modal takes no keys either: {row:?}"
        );
    }

    /// The panel can be squeezed until it has no interior rows at all -- a
    /// short pane, a tabline above it and a statusline below leave the
    /// frame's two border rows and nothing between them. The caret then
    /// has no composer row to stand on, and it stays on the frame's own cell
    /// rather than falling back to the buffer nobody is typing into.
    #[test]
    fn a_panel_squeezed_to_no_interior_rows_still_keeps_its_caret_inside_the_frame() {
        use view_core::native::geometry::{Anchor, OverlayBox};

        let mut model = model_with_grid(80, 4);
        model.term_width = 80;
        model.term_height = 4;
        model.engine.mode.cursor_style_enabled = true;
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 1, col: 7 });
        model.statusline_enabled = true;
        apply(
            &mut model,
            UiEvent::TablineUpdate {
                tabs: vec![
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(1),
                        name: "one".into(),
                    },
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(2),
                        name: "two".into(),
                    },
                ],
                current: view_core::events::TabHandle(1),
            },
        );
        model.push_overlay(
            OverlayBox::new(30, 100).with_anchor(Anchor::Right),
            OverlayKind::Ai,
        );
        model.ai_panel_mut().push_input("hello");
        model.ai_panel_mut().focused = true;

        let surface = render(&model);
        let cursor = surface.cursor.expect("the panel must still place a caret");
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");

        assert_eq!(
            layer.rect.height, 2,
            "this geometry is the one that leaves the frame no interior rows"
        );
        assert!(
            cursor.row >= layer.rect.row
                && cursor.row < layer.rect.row + layer.rect.height
                && cursor.col >= layer.rect.col
                && cursor.col < layer.rect.col + layer.rect.width,
            "the caret must stay inside the surface that holds the keys"
        );
    }

    /// The agent panel painted between the open and the agent's first
    /// event is the panel that event leaves: the same rect, and the caret
    /// on the composer row, the last one inside the bottom border.
    #[test]
    fn the_agent_panel_opens_at_the_rect_and_caret_its_ready_session_keeps() {
        use view_core::model::{Look, Panes};
        use view_core::native::ai_event::AiEvent;

        let placed = |model: &Model| {
            let open = model
                .overlays()
                .iter()
                .find(|open| matches!(open.kind, OverlayKind::Ai))
                .expect("the panel is open");
            let rect = model.overlay_rect(open);
            let cursor = render(model).cursor.expect("the panel places a caret");
            (rect, (cursor.col, cursor.row))
        };
        for (panes, gaps) in [
            (Panes::Tiles, true),
            (Panes::Tiles, false),
            (Panes::Nvim, true),
        ] {
            let mut model = model_with_grid(220, 50);
            model.term_width = 220;
            model.term_height = 50;
            model.look = Look::new(panes, gaps);
            model.ai_trusted = true;
            let _ = update(
                &mut model,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "ai".to_string(),
                    verb: "open".to_string(),
                },
            );
            let opening = placed(&model);
            let _ = update(
                &mut model,
                Msg::Ai(AiEvent::SessionReady {
                    session_id: "s".to_string(),
                    agent: Some("view-ai-stub-agent".to_string()),
                    protocol_version: 1,
                }),
            );
            let ready = placed(&model);
            let label = format!("{panes:?} gaps={gaps}");
            assert_eq!(opening.0, ready.0, "{label}: the rect moved once ready");
            for (state, (rect, (_, row))) in [("opening", opening), ("ready", ready)] {
                assert_eq!(
                    row,
                    rect.row + rect.height - 2,
                    "{label} {state}: the caret sits on the composer row"
                );
            }
            assert_eq!(opening.1, ready.1, "{label}: the caret moved once ready");
        }
    }

    /// A busy modal over a confirm prompt takes no keys either, so the
    /// prompt underneath it is still what the answer reaches -- and the
    /// caret must not follow the stack's top away from it.
    #[test]
    fn a_busy_modal_over_a_prompt_leaves_the_caret_on_the_prompt() {
        use std::time::Duration;
        use view_core::native::supervision::{EngineBusyState, SinceStamp, WedgeKind};

        let mut model = model_with_panel("hello");
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, "Trust this project?".into())],
                replace_last: false,
            },
        );
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![],
                pos: 0,
                firstc: String::new(),
                prompt: "[Y]es, (N)o: ".into(),
                indent: 0,
                level: 1,
            },
        );
        let prompt_only = render(&model).cursor.expect("the prompt places a caret");
        model.push_overlay(
            view_core::native::geometry::OverlayBox::new(50, 30),
            OverlayKind::EngineBusy(EngineBusyState::new(
                WedgeKind::ReadSide,
                SinceStamp::new(Duration::from_secs(31)),
            )),
        );

        assert_eq!(
            render(&model).cursor,
            Some(prompt_only),
            "the modal takes no keys, so the prompt keeps the caret it had"
        );
    }

    /// A confirm question wider than its box wraps, and the caret stands on
    /// the input line under the last row of it.
    #[test]
    fn a_wrapped_confirm_keeps_the_caret_on_its_input_line() {
        let mut model = model_with_grid(120, 40);
        model.term_width = 120;
        model.term_height = 40;
        let question = format!("{} to go on?", "a long confirm question".repeat(6));
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, question)],
                replace_last: false,
            },
        );
        let surface = render(&model);
        let cursor = surface.cursor.expect("the prompt places a caret");
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Prompt(_)))
            .expect("the prompt is open");
        let rows = overlay::rows(
            layer.rect.width,
            layer.rect.height,
            &layer.kind,
            layer.borders.expect("a native overlay carries a charset"),
        );
        let texts: Vec<String> = rows.lines.iter().map(|l| overlay::line_text(l)).collect();
        let row = usize::from(cursor.row - layer.rect.row);
        assert!(
            texts[row - 1].contains("to go on?"),
            "the caret row sits under the question's last row: {texts:#?}"
        );
        assert!(
            texts[row]
                .trim_start_matches(['│', '|', ' '])
                .starts_with(overlay::PROMPT_MARK),
            "the caret row is the input line: {texts:#?}"
        );
    }

    /// The real trust prompt on a 60-column terminal `height` rows tall,
    /// with a tabline and a statusline row when `chrome` is set: its box's
    /// rows as text, borders trimmed, and the index of the row the caret
    /// stands on.
    fn clamped_trust_prompt(height: u16, chrome: bool) -> (Vec<String>, usize) {
        let mut model = model_with_grid(60, height);
        model.term_width = 60;
        model.term_height = height;
        if chrome {
            model.showtabline = 2;
            model.statusline_enabled = true;
            assert_eq!(model.chrome_rows() + model.statusline_rows(), 2);
        }
        model.cwd = std::path::PathBuf::from(
            "/home/someone/work/clients/a-project-with-a-long-name/services/the-api",
        );
        let _ = update(
            &mut model,
            Msg::FeatureInvoke {
                generation: None,
                feature: "ai".to_string(),
                verb: "open".to_string(),
            },
        );
        let surface = render(&model);
        let cursor = surface.cursor.expect("the prompt places a caret");
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Prompt(_)))
            .expect("the trust prompt is open");
        let rect = layer.rect;
        assert!(rect.row + rect.height <= height, "{rect:?} is on screen");
        let (top, left) = overlay::interior_origin(rect.width, rect.height);
        let (_, interior) = overlay::interior_size(rect.width, rect.height);
        assert!(
            cursor.row >= rect.row + top && cursor.row < rect.row + top + interior,
            "caret row {} must be an interior row of the box {rect:?}",
            cursor.row
        );
        assert!(
            cursor.col >= rect.col + left && cursor.col < rect.col + rect.width,
            "caret col {} must be inside the box {rect:?}",
            cursor.col
        );
        let rows = overlay::rows(
            rect.width,
            rect.height,
            &layer.kind,
            layer.borders.expect("a native overlay carries a charset"),
        );
        let texts = rows
            .lines
            .iter()
            .map(|l| {
                overlay::line_text(l)
                    .trim_matches(['│', '|', ' '])
                    .to_string()
            })
            .collect();
        (texts, usize::from(cursor.row - rect.row))
    }

    /// On a terminal too short for the whole wrapped trust question the
    /// input line and both choices, on one row under the rule, stay in the
    /// box, the question is cut from its end with `…` on its last shown
    /// row, and the caret stands on the input line.
    #[test]
    fn a_clamped_trust_prompt_keeps_its_input_line_and_choices() {
        let (texts, caret) = clamped_trust_prompt(9, false);
        assert!(
            texts[caret].starts_with(overlay::PROMPT_MARK),
            "the caret row is the input line: {texts:#?}"
        );
        assert!(
            texts[caret - 1].ends_with('…'),
            "the question's last shown row says it was cut: {texts:#?}"
        );
        assert_eq!(
            texts[caret - 1].chars().count(),
            texts[caret - 2].chars().count(),
            "the cut row is filled to the width of the row above it: {texts:#?}"
        );
        assert!(
            is_rule(&texts[caret + 1]),
            "the rule sits under the input line: {texts:#?}"
        );
        assert!(
            texts[caret + 2].contains("Yes") && texts[caret + 2].ends_with("No"),
            "both choices share the row under the rule: {texts:#?}"
        );
    }

    fn is_rule(row: &str) -> bool {
        !row.is_empty() && row.chars().all(|c| matches!(c, '─' | '-'))
    }

    /// The rows a clamped confirm keeps, in the order it gives them out:
    /// the input line, the choices on one row, one question row, the rule,
    /// then the rest of the question. Interior heights 2, 3, 4 and 5 on a
    /// terminal with no chrome.
    #[test]
    fn a_clamped_confirm_gives_a_question_row_before_the_rule() {
        let both = |row: &str| row.contains("Yes") && row.ends_with("No");
        let (texts, caret) = clamped_trust_prompt(4, false);
        assert_eq!(caret, 1, "no question row: {texts:#?}");
        assert!(both(&texts[2]), "input and choices, no rule: {texts:#?}");
        let (texts, caret) = clamped_trust_prompt(5, false);
        assert_eq!(caret, 2, "one question row: {texts:#?}");
        assert!(texts[1].ends_with('…'), "the question is cut: {texts:#?}");
        assert!(both(&texts[3]), "the choices under the input: {texts:#?}");
        let (texts, caret) = clamped_trust_prompt(6, false);
        assert_eq!(caret, 2, "one question row: {texts:#?}");
        assert!(is_rule(&texts[3]), "the rule under the input: {texts:#?}");
        assert!(both(&texts[4]), "the choices under the rule: {texts:#?}");
        let (texts, caret) = clamped_trust_prompt(7, false);
        assert_eq!(caret, 3, "two question rows: {texts:#?}");
        assert_eq!(texts[1], "Trust", "{texts:#?}");
        assert!(texts[2].ends_with('…'), "the question is cut: {texts:#?}");
        assert!(is_rule(&texts[4]), "the rule under the input: {texts:#?}");
        assert!(both(&texts[5]), "the choices under the rule: {texts:#?}");
    }

    /// A box one column wide and three rows tall is laid unframed, and the
    /// caret stands on the row paint gives the input line.
    #[test]
    fn a_one_column_prompt_puts_its_caret_on_the_painted_input_line() {
        let mut model = model_with_grid(2, 3);
        model.term_width = 2;
        model.term_height = 3;
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, "Go on?".to_string())],
                replace_last: false,
            },
        );
        let surface = render(&model);
        let cursor = surface.cursor.expect("the prompt places a caret");
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Prompt(_)))
            .expect("the prompt is open");
        let rect = layer.rect;
        assert_eq!((rect.width, rect.height), (1, 3), "{rect:?}");
        let rows = overlay::rows(
            rect.width,
            rect.height,
            &layer.kind,
            layer.borders.expect("a native overlay carries a charset"),
        );
        let texts: Vec<String> = rows.lines.iter().map(|l| overlay::line_text(l)).collect();
        let input = texts
            .iter()
            .position(|t| t.starts_with(overlay::PROMPT_MARK))
            .expect("an input line is painted");
        assert_eq!(input, 2, "two question rows above the input: {texts:#?}");
        assert_eq!(
            usize::from(cursor.row - rect.row),
            input,
            "the caret row is the painted input line: {texts:#?}"
        );
    }

    /// A question cut to one row shows it filled past its first word, where
    /// the wrap alone would leave `Trust` by itself.
    #[test]
    fn a_question_cut_to_one_row_fills_that_row() {
        let (texts, caret) = clamped_trust_prompt(5, false);
        assert_eq!(caret, 2, "one question row above the input: {texts:#?}");
        assert!(
            texts[1].starts_with("Trust /home/") && texts[1].ends_with('…'),
            "the cut row is filled past its first word: {texts:#?}"
        );
    }

    /// A terminal whose tabline and statusline leave the prompt too few
    /// rows: the modal covers them, keeps its frame, and holds the input
    /// line with both choices on the row under it.
    #[test]
    fn a_trust_prompt_covers_the_chrome_to_keep_its_choices() {
        let (texts, caret) = clamped_trust_prompt(4, true);
        assert_eq!(
            texts.len(),
            4,
            "the box takes the whole terminal: {texts:#?}"
        );
        assert_eq!(
            caret, 1,
            "the caret row is the first interior row: {texts:#?}"
        );
        assert!(
            texts[caret].starts_with(overlay::PROMPT_MARK),
            "the caret row is the input line: {texts:#?}"
        );
        assert!(
            texts[caret + 1].contains("Yes") && texts[caret + 1].contains("No"),
            "both choices sit on the row under the input line: {texts:#?}"
        );
    }

    /// Below three rows the prompt is its input line alone, unframed, with
    /// the caret on it.
    #[test]
    fn a_trust_prompt_on_two_rows_is_its_input_line() {
        let (texts, caret) = clamped_trust_prompt(2, true);
        assert_eq!(texts, [overlay::PROMPT_MARK.to_string()], "{texts:#?}");
        assert_eq!(caret, 0);
    }

    /// `:View ai open`, its Enter and an `n` typed inside one round trip,
    /// from the editor and from the floating tree, reach nvim as a command
    /// line and leave the trust question open. The `n` answers nothing
    /// until a frame has shown the question, and after that it declines.
    #[test]
    fn a_trust_prompt_reads_no_key_typed_before_it_was_painted() {
        use view_core::msg::{Effect, Key, RpcCall};
        use view_core::native::tree::TreeState;

        let line = [
            ":", "V", "i", "e", "w", " ", "a", "i", " ", "o", "p", "e", "n", "<CR>",
        ];
        let press = |model: &mut Model, notation: &str| {
            update(
                model,
                Msg::Key(Key {
                    notation: notation.to_string(),
                }),
            )
        };
        let prompt_layers = |model: &Model| {
            render(model)
                .layers
                .iter()
                .filter(|l| matches!(l.kind, LayerKind::Prompt(_)))
                .count()
        };
        for tree in [false, true] {
            let mut model = model_with_grid(80, 24);
            model.term_width = 80;
            model.term_height = 24;
            model.engine.mode.current = "normal".to_string();
            if tree {
                model.push_overlay(
                    OverlayBox::new(30, 100).with_anchor(Anchor::Left),
                    OverlayKind::Tree(TreeState::open(std::path::PathBuf::from("/p"))),
                );
            }
            let mut effects = Vec::new();
            for notation in line.iter().chain(&["n"]) {
                effects.extend(press(&mut model, notation));
            }
            let sent: Vec<&str> = effects
                .iter()
                .filter_map(|effect| match effect {
                    Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(sent, line, "tree={tree}: {effects:?}");

            let mut effects = update(
                &mut model,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "ai".to_string(),
                    verb: "open".to_string(),
                },
            );
            effects.extend(update(
                &mut model,
                Msg::CommandLineRan {
                    line: "View ai open".to_string(),
                },
            ));
            assert!(
                !effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::AiTrustSet { .. })),
                "tree={tree}: a key typed before the question answered it: {effects:?}"
            );
            assert_eq!(prompt_layers(&model), 1, "tree={tree}: question open");

            model.note_frame_painted();
            let effects = press(&mut model, "n");
            assert!(
                matches!(
                    effects.as_slice(),
                    [Effect::AiTrustSet { trusted: false, .. }]
                ),
                "tree={tree}: an `n` after the question was shown declines it: {effects:?}"
            );
            assert_eq!(prompt_layers(&model), 0, "tree={tree}: answered");
        }
    }

    /// The composer wraps, and the caret follows the wrap: a prompt past the
    /// panel's width puts it on the last row painted, one cell past the tail
    /// the wrap kept.
    #[test]
    fn a_wrapped_prompt_puts_the_caret_on_its_last_row() {
        let typed = "wordword ".repeat(12);
        let mut model = model_with_panel(&typed);
        model.ai_panel_mut().focused = true;

        let surface = render(&model);
        let (cursor, row) = caret_row_text(&surface);
        let layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Ai(_)))
            .expect("the panel overlay is open");
        let LayerKind::Ai(view) = &layer.kind else {
            unreachable!()
        };
        let tail = view
            .input
            .last()
            .expect("the composer painted rows")
            .clone();

        assert!(
            view.input.len() > 1,
            "the prompt must be long enough to have wrapped"
        );
        assert!(
            row.contains(tail.trim_end()),
            "the caret must be on the composer's last row: {row:?}"
        );
        assert_eq!(
            cursor.row,
            layer.rect.row + layer.rect.height - 2,
            "the composer's last row is the frame's last interior row"
        );
    }

    #[test]
    fn a_palette_enabled_model_renders_a_palette_layer_and_no_raw_cmdline_layer() {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "set nu".to_string())],
                pos: 6,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        assert!(
            !surface
                .layers
                .iter()
                .any(|l| matches!(l.kind, LayerKind::Cmdline(_))),
            "the raw bottom-line Cmdline layer must not paint once the palette is on"
        );
        let palette = surface
            .layers
            .iter()
            .find_map(|l| match &l.kind {
                LayerKind::Palette(view) => Some(view),
                _ => None,
            })
            .expect("palette_enabled must produce a Palette layer while the cmdline is open");
        assert_eq!(palette.query, ":set nu");
    }

    /// A `:` view has sent but the engine has not answered yet draws the
    /// palette the answering `cmdline_show` will draw: the same layer, in
    /// the same rect, so the frame that installs the real command line moves
    /// nothing a reader is looking at.
    #[test]
    fn a_speculated_colon_draws_the_layer_the_real_bare_colon_draws() {
        let speculated = {
            let mut model = model_with_grid(80, 24);
            model.term_width = 80;
            model.term_height = 24;
            model.palette_enabled = true;
            model.engine.cmdline_speculated =
                Some(view_core::native::speculate::CmdlineSpeculation {
                    since: view_core::native::speculate::SpecStamp::new(std::time::Duration::ZERO),
                    grid: view_core::grid::registry::GLOBAL_GRID,
                });
            render(&model)
        };
        let real = {
            let mut model = model_with_grid(80, 24);
            model.term_width = 80;
            model.term_height = 24;
            model.palette_enabled = true;
            apply(
                &mut model,
                UiEvent::CmdlineShow {
                    content: vec![(0, String::new())],
                    pos: 0,
                    firstc: ":".to_string(),
                    prompt: String::new(),
                    indent: 0,
                    level: 1,
                },
            );
            render(&model)
        };

        let palette = |surface: &Surface| {
            surface
                .layers
                .iter()
                .find(|l| matches!(l.kind, LayerKind::Palette(_)))
                .map(|l| (l.rect, l.kind.clone()))
                .expect("a speculated `:` draws the palette just as the shown one does")
        };
        assert_eq!(palette(&speculated), palette(&real));
        assert_eq!(
            speculated.cursor, real.cursor,
            "the caret sits where the real empty command line puts it"
        );
    }

    /// `PaletteState::query` must show `cmdline.prompt` (e.g. `:call
    /// input("New file: ")`'s label), not just `firstc` plus the typed
    /// text -- and the cursor, already prompt-aware via
    /// `cmdline_cursor_col`, must land past that same label rather than the
    /// two disagreeing about how wide the prefix is.
    #[test]
    fn a_prompt_labeled_cmdline_shows_its_label_in_the_palette_and_the_cursor_lands_past_it() {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "foo".to_string())],
                pos: 3,
                firstc: String::new(),
                prompt: "New file: ".to_string(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        let palette = surface
            .layers
            .iter()
            .find_map(|l| match &l.kind {
                LayerKind::Palette(view) => Some(view),
                _ => None,
            })
            .expect("palette layer must be present");
        assert_eq!(
            palette.query, "New file: foo",
            "the prompt label must show in the palette, not just factor into the cursor math"
        );

        // Model::palette_rect() on an 80x24 terminal with no chrome offset
        // centers to row 7, col 12 (see
        // the_palette_cursor_lands_inside_its_own_box_not_on_the_grids_bottom_row).
        // interior_origin adds (1, 2). The "> " prefix is 2 cells, then
        // cmdline_cursor_col counts the full 10-char "New file: " prompt
        // plus pos=3.
        let cursor = surface.cursor.expect("cmdline open, cursor must be Some");
        assert_eq!(cursor.row, 7 + 1);
        assert_eq!(cursor.col, 12 + 2 + 2 + 10 + 3);
    }

    #[test]
    fn a_prompt_overlay_suppresses_both_the_raw_cmdline_and_the_palette_layer() {
        // drives the same MsgShow(confirm) + CmdlineShow pair
        // a_confirm_prompt_overlay_paints_a_prompt_layer_with_its_choices
        // uses to open a real Prompt overlay: this is the one live path
        // that leaves `engine.cmdline` Some() with a Prompt on top of the
        // overlay stack, which is exactly the ordering this test exists to
        // pin.
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, "Save changes?".into())],
                replace_last: false,
            },
        );
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![],
                pos: 0,
                firstc: String::new(),
                prompt: "[Y]es, (N)o: ".into(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);
        assert!(
            surface
                .layers
                .iter()
                .any(|l| matches!(l.kind, LayerKind::Prompt(_))),
            "the Prompt overlay itself must still paint"
        );

        assert!(
            !surface
                .layers
                .iter()
                .any(|l| matches!(l.kind, LayerKind::Cmdline(_))),
            "a Prompt on top must suppress the raw Cmdline layer, not just the palette"
        );
        assert!(
            !surface
                .layers
                .iter()
                .any(|l| matches!(l.kind, LayerKind::Palette(_))),
            "a Prompt on top must suppress the palette layer -- the Prompt already shows the input line itself"
        );

        // The prompt's box is sized to its own content and capped at its
        // 60% share, centered, on an 80x24 terminal with no chrome offset:
        // "Save changes?" (13) plus frame and padding (4) is 17, under the
        // 48-cell share, so width = 17, height = 24*40/100 = 9,
        // row = (24 - 9) / 2 = 7, col = (80 - 17) / 2 = 31.
        // interior_origin for a 17x9 rect is (1, 2). The input line is the
        // *second* header row (message first, then "> " + input), so one
        // more row past interior_origin; the confirm prompt's typed answer
        // is empty, so the "> " prefix (2 cells) is the whole offset.
        let cursor = surface
            .cursor
            .expect("a cmdline is open behind the prompt, cursor must be Some");
        assert_eq!(
            cursor.row,
            7 + 1 + 1,
            "the cursor must target the prompt's own input row, not the grid's stale bottom row"
        );
        assert_eq!(cursor.col, 31 + 2 + 2);
    }

    /// A cmdline-sourced popupmenu's candidates show in exactly one place,
    /// whatever `palette_enabled` and the palette's placement are: inline in
    /// the `Palette` layer (windowed or centred both route through
    /// the one push), or, with the palette off, its own standalone
    /// `Popupmenu` layer. `consumed_by_palette` reading `palette_enabled`
    /// alone would let a windowed-and-disabled palette (case
    /// (windowed, false) below) suppress the standalone layer for a tile
    /// that is itself gated off, leaving the
    /// candidates painted nowhere. A buffer-anchored popupmenu never
    /// touches the palette at all, so its own `Popupmenu` layer shows
    /// unconditionally across every combination.
    #[test]
    fn a_cmdline_sourced_popupmenus_candidates_show_in_exactly_one_place() {
        for palette_enabled in [false, true] {
            for windowed in [false, true] {
                for cmdline_sourced in [false, true] {
                    let mut model = model_with_grid(80, 24);
                    model.term_width = 80;
                    model.term_height = 24;
                    model.palette_enabled = palette_enabled;
                    if windowed {
                        model.surfaces.set_layout(
                            NativeSurface::Palette,
                            view_core::native::geometry::SurfaceLayout::new(
                                view_core::native::geometry::SurfacePlacement::Windowed,
                                Anchor::Bottom,
                                30,
                            ),
                        );
                    }
                    apply(
                        &mut model,
                        UiEvent::CmdlineShow {
                            content: vec![(0, "set nu".to_string())],
                            pos: 6,
                            firstc: ":".to_string(),
                            prompt: String::new(),
                            indent: 0,
                            level: 1,
                        },
                    );
                    apply(
                        &mut model,
                        UiEvent::PopupmenuShow {
                            items: vec![view_core::events::PmItem {
                                word: "number".into(),
                                ..Default::default()
                            }],
                            selected: -1,
                            row: 0,
                            col: 0,
                            grid: if cmdline_sourced { -1 } else { 1 },
                        },
                    );

                    let surface = render(&model);
                    let has_palette = surface
                        .layers
                        .iter()
                        .any(|l| matches!(l.kind, LayerKind::Palette(_)));
                    let has_popupmenu = surface
                        .layers
                        .iter()
                        .any(|l| matches!(l.kind, LayerKind::Popupmenu(_)));

                    if cmdline_sourced {
                        let shown_count = usize::from(has_palette) + usize::from(has_popupmenu);
                        assert_eq!(
                            shown_count, 1,
                            "palette_enabled={palette_enabled}, windowed={windowed}: \
                             a cmdline-sourced popupmenu must show in exactly one place \
                             (palette={has_palette}, popupmenu={has_popupmenu})"
                        );
                    } else {
                        assert!(
                            has_popupmenu,
                            "palette_enabled={palette_enabled}, windowed={windowed}: \
                             a buffer-anchored popupmenu always shows its own layer"
                        );
                    }
                }
            }
        }
    }

    /// An enabled windowed palette's cmdline state paints through the same
    /// `Palette` layer the centred placement pushes, at `palette_rect`'s
    /// full-width band, so `render()` adds that layer alone: the bare
    /// bottom-row `Cmdline` echo beside it would be a second copy of the
    /// same typed text.
    ///
    /// `[native] palette = false` leaves no tile painting at all
    /// (`palette_windowed_active`), so the placement being `windowed` must
    /// not also suppress `render()`'s own fallback: a disabled palette
    /// shows the plain bottom-row `Cmdline` echo, the same as a session
    /// that never configured windowed placement in the first place.
    #[test]
    fn a_windowed_palette_paints_its_tile_through_the_shared_layer() {
        for palette_enabled in [false, true] {
            let mut model = model_with_grid(80, 24);
            model.term_width = 80;
            model.term_height = 24;
            model.palette_enabled = palette_enabled;
            model.surfaces.set_layout(
                NativeSurface::Palette,
                view_core::native::geometry::SurfaceLayout::new(
                    view_core::native::geometry::SurfacePlacement::Windowed,
                    Anchor::Bottom,
                    30,
                ),
            );
            apply(
                &mut model,
                UiEvent::CmdlineShow {
                    content: vec![(0, "e file.txt".to_string())],
                    pos: 11,
                    firstc: ":".to_string(),
                    prompt: String::new(),
                    indent: 0,
                    level: 1,
                },
            );

            let surface = render(&model);
            assert_eq!(
                surface
                    .layers
                    .iter()
                    .any(|l| matches!(l.kind, LayerKind::Palette(_))),
                palette_enabled,
                "a windowed palette (palette_enabled={palette_enabled}) paints \
                 its tile through the same Palette layer the centred \
                 placement uses: {:?}",
                surface.layers.iter().map(|l| &l.kind).collect::<Vec<_>>()
            );
            assert_eq!(
                surface
                    .layers
                    .iter()
                    .any(|l| matches!(l.kind, LayerKind::Cmdline(_))),
                !palette_enabled,
                "a disabled windowed palette must fall back to the plain cmdline \
                 echo, since nothing else paints it; an enabled one paints \
                 through its tile alone: {:?}",
                surface.layers.iter().map(|l| &l.kind).collect::<Vec<_>>()
            );
        }
    }

    /// Per the wire capture, a cmdline-sourced popupmenu's `row`/`col` are
    /// relative to the cmdline, not the grid -- and with the palette off,
    /// the raw Cmdline layer always paints on the grid's own last row, so
    /// the popup must anchor near that row (flipping to grow upward, since
    /// nothing fits below the terminal's last row) rather than the wire
    /// values being read as grid-absolute coordinates.
    #[test]
    fn a_cmdline_sourced_popupmenu_positions_relative_to_the_bottom_cmdline_row_when_the_palette_is_off(
    ) {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = false;
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "set nu".to_string())],
                pos: 6,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );
        apply(
            &mut model,
            UiEvent::PopupmenuShow {
                items: vec![view_core::events::PmItem {
                    word: "number".into(),
                    ..Default::default()
                }],
                selected: 0,
                row: 0,
                col: 4,
                grid: -1,
            },
        );

        let surface = render(&model);

        assert!(
            surface
                .layers
                .iter()
                .any(|l| matches!(l.kind, LayerKind::Cmdline(_))),
            "the palette is off, so the raw bottom-line Cmdline layer must still paint"
        );
        let popup = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Popupmenu(_)))
            .expect(
                "a cmdline-sourced popupmenu must still paint its own layer while the palette \
                 is off",
            );

        // the cmdline sits on the grid's last row (23 on a 24-row grid with
        // no chrome offset); nothing fits below it, so the popup flips to
        // grow upward from there. `col`, per the wire-capture doc, is
        // measured from the start of the typed content -- firstc (1 cell,
        // ":") plus pm.col (4).
        assert_eq!(popup.rect.row, 22);
        assert_eq!(popup.rect.col, 5);
        assert!(
            popup.rect.row + popup.rect.height <= 24,
            "the popup must stay on screen, not paint past the bottom of the terminal"
        );
    }

    #[test]
    fn a_cmdline_sourced_popupmenu_renders_inside_the_palette_and_not_as_its_own_layer() {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "set nu".to_string())],
                pos: 6,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );
        apply(
            &mut model,
            UiEvent::PopupmenuShow {
                items: vec![view_core::events::PmItem {
                    word: "number".into(),
                    ..Default::default()
                }],
                selected: 0,
                row: 0,
                col: 0,
                grid: -1,
            },
        );

        let surface = render(&model);

        assert!(
            !surface
                .layers
                .iter()
                .any(|l| matches!(l.kind, LayerKind::Popupmenu(_))),
            "a cmdline-sourced popupmenu must not also paint its own Popupmenu layer"
        );
        let palette = surface
            .layers
            .iter()
            .find_map(|l| match &l.kind {
                LayerKind::Palette(view) => Some(view),
                _ => None,
            })
            .expect("palette layer must be present");
        assert_eq!(
            palette
                .rows
                .iter()
                .map(|r| r.label.clone())
                .collect::<Vec<_>>(),
            vec!["number".to_string()],
            "the cmdline-sourced popupmenu's candidates must show up as palette rows"
        );
    }

    /// The command palette's popupmenu-routing contract, falsifiable: an
    /// insert-mode buffer completion (a non-negative `grid`) must show in
    /// its own popupmenu at the cursor, never inside the palette box --
    /// this is the assertion a routing bug that pointed every popupmenu
    /// into the palette would fail, by name, without touching any other
    /// test in this file.
    #[test]
    fn a_buffer_sourced_popupmenu_never_renders_inside_the_palette_and_keeps_its_own_layer() {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::PopupmenuShow {
                items: vec![view_core::events::PmItem {
                    word: "helper".into(),
                    ..Default::default()
                }],
                selected: 0,
                row: 3,
                col: 5,
                grid: 1,
            },
        );

        let surface = render(&model);

        let popup = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Popupmenu(_)))
            .expect(
                "a buffer-sourced (non-negative grid) popupmenu must keep its own Popupmenu \
                 layer even while the palette is enabled",
            );
        let LayerKind::Popupmenu(state) = &popup.kind else {
            unreachable!()
        };
        assert_eq!(state.items[0].word, "helper");
        assert!(
            !surface
                .layers
                .iter()
                .any(|l| matches!(l.kind, LayerKind::Palette(_))),
            "no cmdline is open, so no palette should render at all"
        );
    }

    #[test]
    fn the_palette_cursor_lands_inside_its_own_box_not_on_the_grids_bottom_row() {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "hello".to_string())],
                pos: 5,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        // Model::palette_rect() centres a 70-percent-wide box, layout.size
        // defaulting to 40 (design's own default, `[ui.surfaces.palette]
        // size`), centered, on an 80x24 terminal with no chrome offset:
        // width = 80*70/100 = 56, height = 24*40/100 = 9,
        // row = (24 - 9) / 2 = 7, col = (80 - 56) / 2 = 12. interior_origin
        // for a 56x9 rect is (1, 2) (border row, border + one pad column).
        // The header line is "> hello" -- prefix "> " is 2 cells, then
        // cmdline_cursor_col(":", "", pos=5) = 6.
        let cursor = surface.cursor.expect("cmdline open, cursor must be Some");
        assert_eq!(
            cursor.row,
            7 + 1,
            "cursor must sit on the palette's header row, not the grid's bottom row"
        );
        assert_eq!(cursor.col, 12 + 2 + 2 + 6);
    }

    /// Both the box paint call and the cursor resolve through the same
    /// [`palette_rect`], so a tabline's reserved chrome row cannot make them
    /// disagree the way they used to when the cursor added `offset` a
    /// second time on top of an already offset-shifted box.
    #[test]
    fn a_reserved_chrome_row_shifts_the_palette_box_and_its_cursor_by_the_same_amount() {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        apply(
            &mut model,
            UiEvent::TablineUpdate {
                current: view_core::events::TabHandle(1),
                tabs: vec![
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(1),
                        name: "a".into(),
                    },
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(2),
                        name: "b".into(),
                    },
                ],
            },
        );
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "hello".to_string())],
                pos: 5,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);

        let palette_layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Palette(_)))
            .expect("palette layer present");
        // one row reserved for the tabline: the box's terminal-relative
        // height budget shrinks to 23 rows before centering (height =
        // 23*40/100 = 9, the design's own default `[ui.surfaces.palette]
        // size`), then the whole box shifts down by that one reserved row
        // -- row = (23 - 9) / 2 + 1 = 8.
        assert_eq!(palette_layer.rect.row, 8);

        let cursor = surface.cursor.expect("cmdline open, cursor must be Some");
        assert_eq!(
            cursor.row,
            palette_layer.rect.row + 1,
            "cursor must land on the palette's header row, in the same \
             chrome-shifted coordinate space as the box it sits inside"
        );
    }

    /// `[ui.surfaces.palette] anchor` and `size` used to reach only a
    /// windowed open: the centred box under `overlay` was fixed at 70x50
    /// regardless of what the table said. Both now move the overlay box
    /// itself.
    #[test]
    fn palette_overlay_anchor_and_size_move_the_boxs_own_rect() {
        let mut model = model_with_grid(80, 24);
        model.term_width = 80;
        model.term_height = 24;
        model.palette_enabled = true;
        model.surfaces.set_layout(
            NativeSurface::Palette,
            view_core::native::geometry::SurfaceLayout::new(
                view_core::native::geometry::SurfacePlacement::Overlay,
                Anchor::Top,
                20,
            ),
        );
        apply(
            &mut model,
            UiEvent::CmdlineShow {
                content: vec![(0, "hello".to_string())],
                pos: 5,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        );

        let surface = render(&model);
        let palette_layer = surface
            .layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Palette(_)))
            .expect("palette layer present");

        // anchor = "top", size = 20: height = 24*20/100 = 4, row = 0
        // (flush against the top edge).
        assert_eq!(
            palette_layer.rect.row, 0,
            "anchor = \"top\" must move the overlay palette's own box, not \
             just a windowed open's"
        );
        assert_eq!(
            palette_layer.rect.height, 4,
            "size must resize the overlay palette's own box, not just a \
             windowed open's"
        );
    }

    /// The statusline's layer emission, at this crate's own seam rather
    /// than only through a pty: the bar is a full-width row placed
    /// immediately below the grid `grid_target()` already shrank for it,
    /// and it exists exactly while the feature does.
    #[test]
    fn the_statusline_feature_emits_one_full_width_bar_below_the_grid() {
        let mut model = model_with_grid(40, 11);
        model.term_width = 40;
        model.term_height = 12;
        model.statusline_enabled = true;

        let surface = render(&model);
        let bars: Vec<&Layer> = surface
            .layers
            .iter()
            .filter(|l| matches!(l.kind, LayerKind::Statusline(_)))
            .collect();
        assert_eq!(bars.len(), 1, "exactly one statusline layer: {bars:?}");
        assert_eq!(
            bars[0].rect,
            Rect::new(model.chrome_rows() + 11, 0, 40, 1),
            "the bar takes the row immediately under the engine grid, full width"
        );
        assert!(
            bars[0].borders.is_some(),
            "a statusline is a native overlay kind and carries the tier's charset, \
             even at the height where the layout pass draws no edge cells"
        );

        model.statusline_enabled = false;
        assert!(
            render(&model)
                .layers
                .iter()
                .all(|l| !matches!(l.kind, LayerKind::Statusline(_))),
            "the feature off means no layer at all, not an empty one"
        );
    }

    /// Queues one prediction, shared with `cache`'s tests so both sides of
    /// the frame-builder pair drive speculation through the same fixture.
    pub(crate) fn predict(model: &mut Model, key: char, cursor: (u16, u16), millis: u64) {
        let stamp =
            view_core::native::speculate::SpecStamp::new(std::time::Duration::from_millis(millis));
        assert!(
            model
                .speculate
                .predict("insert", GLOBAL_GRID, key, cursor, stamp)
                .is_some(),
            "{key:?} at {cursor:?} is a plain insert-mode character"
        );
    }

    /// The caret leads the burst it belongs to: with three glyphs painted
    /// ahead of the engine's own cursor, the cursor is shown one past the
    /// last of them, which is where the next character will land.
    #[test]
    fn a_pending_burst_carries_the_cursor_past_its_last_predicted_cell() {
        let mut model = model_with_grid(40, 12);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 4, col: 6 });
        for (i, key) in ['a', 'b', 'c'].into_iter().enumerate() {
            predict(&mut model, key, (4, 6), 10 + i as u64);
        }

        let cursor = render(&model).cursor.expect("a sized grid places a cursor");

        assert_eq!(cursor.row, 4);
        assert_eq!(
            cursor.col, 9,
            "the caret sat on the burst instead of leading it"
        );
    }

    /// And gives it straight back: once the redraw the burst was waiting for
    /// retires the last prediction, the engine's own cursor is authoritative
    /// again on the very next frame.
    #[test]
    fn the_engine_cursor_is_authoritative_again_the_frame_after_the_burst_settles() {
        let mut model = model_with_grid(40, 12);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 4, col: 6 });
        predict(&mut model, 'a', (4, 6), 10);
        predict(&mut model, 'b', (4, 6), 11);

        model.speculate.reconcile(&[UiEvent::GridLine {
            grid: 1,
            row: 4,
            col_start: 6,
            cells: vec![
                view_core::events::GridCell {
                    text: "a".to_string(),
                    hl_id: 0,
                    repeat: 1,
                },
                view_core::events::GridCell {
                    text: "b".to_string(),
                    hl_id: 0,
                    repeat: 1,
                },
            ],
        }]);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 4, col: 8 });

        let cursor = render(&model).cursor.expect("a sized grid places a cursor");
        assert!(model.speculate.pending().is_empty());
        assert_eq!((cursor.row, cursor.col), (4, 8));
    }

    /// A prediction on some other row says nothing about where this row's
    /// caret belongs: a burst that wrapped, or one left over from a cursor
    /// the engine has since moved, must not drag the caret across the
    /// screen.
    #[test]
    fn a_prediction_on_another_row_leaves_the_cursor_where_the_engine_put_it() {
        let mut model = model_with_grid(40, 12);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 4, col: 6 });
        predict(&mut model, 'a', (7, 20), 10);

        let cursor = render(&model).cursor.expect("a sized grid places a cursor");

        assert_eq!((cursor.row, cursor.col), (4, 6));
    }

    /// Nor does a prediction the engine's cursor has already moved past --
    /// the caret only ever leads, never rewinds.
    #[test]
    fn a_prediction_behind_the_engine_cursor_never_pulls_the_caret_back() {
        let mut model = model_with_grid(40, 12);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 4, col: 20 });
        predict(&mut model, 'a', (4, 6), 10);

        let cursor = render(&model).cursor.expect("a sized grid places a cursor");

        assert_eq!((cursor.row, cursor.col), (4, 20));
    }

    /// The caret is a position on the terminal, not a guess about content,
    /// so the off-grid prediction a painter drops cannot push it past the
    /// last column either.
    #[test]
    fn the_caret_never_leaves_the_grid_for_a_prediction_at_its_edge() {
        let mut model = model_with_grid(40, 12);
        model
            .engine
            .apply_grid(GridOp::CursorGoto { row: 4, col: 38 });
        predict(&mut model, 'a', (4, 38), 10);
        predict(&mut model, 'b', (4, 38), 11);

        let cursor = render(&model).cursor.expect("a sized grid places a cursor");

        assert_eq!(
            (cursor.row, cursor.col),
            (4, 39),
            "the caret must stay on the grid the terminal actually has"
        );
    }

    fn speculated_cells(surface: &Surface) -> Option<(Rect, Vec<PredictedCell>)> {
        surface.layers.iter().find_map(|l| match &l.kind {
            LayerKind::Speculated(cells) => Some((l.rect, cells.clone())),
            _ => None,
        })
    }

    /// The resting frame, which is every frame outside a typing burst: no
    /// prediction pending means no layer at all, not an empty one, so a
    /// painter and damage tracking have nothing to do with the feature.
    #[test]
    fn nothing_pending_emits_no_speculated_layer() {
        let model = model_with_grid(40, 12);

        assert!(
            speculated_cells(&render(&model)).is_none(),
            "an empty pending list must not reach the surface as an empty layer"
        );
    }

    /// The predicted glyphs reach the surface at the cells they were
    /// predicted for, and the layer's rect is the terminal-space box around
    /// them -- chrome offset included, and never the whole grid, since the
    /// rect is what a painter treats as dirty.
    #[test]
    fn pending_predictions_emit_one_speculated_layer_over_their_own_cells() {
        let mut model = model_with_grid(40, 11);
        model.term_width = 40;
        model.term_height = 12;
        apply(
            &mut model,
            UiEvent::TablineUpdate {
                current: view_core::events::TabHandle(1),
                tabs: vec![
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(1),
                        name: "a".into(),
                    },
                    view_core::events::TabEntry {
                        tab: view_core::events::TabHandle(2),
                        name: "b".into(),
                    },
                ],
            },
        );
        assert_eq!(model.chrome_rows(), 1, "two tabs reserve the tabline row");
        for key in ['h', 'i'] {
            predict(&mut model, key, (4, 7), 0);
        }

        let (rect, cells) = speculated_cells(&render(&model)).expect("two predictions are pending");
        assert_eq!(
            cells
                .iter()
                .map(|c| (c.row, c.col, c.glyph))
                .collect::<Vec<_>>(),
            vec![(4, 7, 'h'), (4, 8, 'i')],
            "cells stay in grid coordinates, the space they were predicted in"
        );
        assert_eq!(
            rect,
            Rect::new(5, 7, 2, 1),
            "the rect is the cells' own box, shifted down by the reserved chrome row"
        );
    }

    /// Under `ext_multigrid` a prediction is local to the window grid it was
    /// typed into, and paint only ever sees screen coordinates -- so a pane
    /// sitting away from the terminal's own origin must have its predicted
    /// cell, and the caret riding it, translated by the pane's own origin
    /// rather than left in the local space `predict` was called with.
    #[test]
    fn a_windowed_predictions_cell_and_caret_translate_by_the_panes_origin() {
        use view_core::events::WinHandle;
        use view_core::grid::registry::GridId;
        use view_core::native::speculate::SpecStamp;

        let mut model = model_with_grid(80, 24);
        apply(
            &mut model,
            UiEvent::GridResize {
                grid: 4,
                width: 39,
                height: 23,
            },
        );
        apply(
            &mut model,
            UiEvent::WinPos {
                grid: 4,
                win: WinHandle(1),
                startrow: 0,
                startcol: 41,
                width: 39,
                height: 23,
            },
        );
        apply(
            &mut model,
            UiEvent::GridCursorGoto {
                grid: 4,
                row: 2,
                col: 5,
            },
        );
        assert!(model
            .speculate
            .predict(
                "insert",
                GridId(4),
                'x',
                (2, 5),
                SpecStamp::new(std::time::Duration::from_millis(0)),
            )
            .is_some());

        let surface = render(&model);
        let (_, cells) = speculated_cells(&surface).expect("one prediction is pending");
        assert_eq!(
            cells
                .iter()
                .map(|c| (c.row, c.col, c.glyph))
                .collect::<Vec<_>>(),
            vec![(2, 46, 'x')],
            "the pane's own column (41) plus the local prediction column (5)"
        );
        let cursor = surface.cursor.expect("a sized grid always has a cursor");
        assert_eq!(
            (cursor.row, cursor.col),
            (2, 47),
            "the caret sits one past the prediction, translated by the same origin"
        );
    }

    /// The drop-never-clamp contract `PredictedCell` states: a prediction
    /// that ran off the grid (a wrapped line, a `textwidth` break, a resize
    /// under a pending burst) must vanish, because clamping it into the last
    /// real column paints a glyph the user typed somewhere else and leaves
    /// it there for up to `SPECULATION_MAX_AGE`.
    #[test]
    fn a_prediction_past_the_grid_edge_is_dropped_rather_than_clamped() {
        let mut model = model_with_grid(10, 4);
        predict(&mut model, 'a', (1, 9), 0);
        predict(&mut model, 'b', (1, 9), 0);
        predict(&mut model, 'c', (3, 2), 0);
        predict(&mut model, 'd', (9, 0), 0);

        let (rect, cells) = speculated_cells(&render(&model)).expect("two predictions are on-grid");
        assert_eq!(
            cells
                .iter()
                .map(|c| (c.row, c.col, c.glyph))
                .collect::<Vec<_>>(),
            vec![(1, 9, 'a'), (3, 2, 'c')],
            "the column past the last one and the row past the last one are both gone; \
             neither is clamped onto a cell the grid does have"
        );
        assert_eq!(
            rect,
            Rect::new(1, 2, 8, 3),
            "the rect boxes the surviving cells, not the dropped ones"
        );
    }

    /// Every pending prediction being off-grid is the same case as nothing
    /// pending: a layer with no cells has nothing to paint, and its rect
    /// would dirty rows for no reason.
    #[test]
    fn predictions_entirely_off_the_grid_emit_no_layer_at_all() {
        let mut model = model_with_grid(10, 4);
        predict(&mut model, 'a', (7, 0), 0);

        assert!(speculated_cells(&render(&model)).is_none());
    }

    /// The resting frame carries nothing to attribute, and the burst frame
    /// does: the two answers a write-attribution is built on.
    #[test]
    fn only_a_frame_that_paints_a_prediction_carries_speculation() {
        let mut model = model_with_grid(40, 12);
        assert!(
            !render(&model).carries_speculation(),
            "a frame with nothing pending must not be attributable to speculation"
        );

        predict(&mut model, 'a', (2, 3), 0);
        assert!(
            render(&model).carries_speculation(),
            "a painted predicted glyph is exactly what the counter attributes a write to"
        );
    }

    /// [`Surface::from_layers`] lets a consumer outside this crate describe
    /// a frame directly, so a layer holding no cells is a state the type
    /// admits even though [`render`] never builds one. It paints nothing,
    /// so it attributes nothing.
    #[test]
    fn a_speculated_layer_with_no_cells_attributes_no_write() {
        let surface = Surface::from_layers(vec![Layer::new(
            Rect::new(0, 0, 1, 1),
            LayerKind::Speculated(Vec::new()),
            TermCaps::default(),
        )]);

        assert!(!surface.carries_speculation());
    }

    /// The narrow half of the contract: pending is not painted. A prediction
    /// the grid cannot hold is dropped before the painter sees it, so the
    /// write that frame carries owes nothing to speculation and must fall
    /// back to the counter that catches paints nothing explains.
    #[test]
    fn a_prediction_the_painter_dropped_is_not_a_speculated_paint() {
        let mut model = model_with_grid(10, 4);
        predict(&mut model, 'a', (7, 0), 0);

        assert!(
            !model.speculate.pending().is_empty(),
            "the fixture needs a prediction that is pending but off-grid"
        );
        assert!(
            !render(&model).carries_speculation(),
            "reading the pending list instead of the built frame would attribute a write to a \
             glyph no painter ever wrote"
        );
    }

    /// What makes the caret-only frame need no separate attribution: the
    /// caret cannot stand at a predicted column on a frame this layer is
    /// absent from, so counting the layer counts every write the prediction
    /// positioned.
    #[test]
    fn a_caret_advance_cannot_happen_without_the_layer() {
        let mut checked = 0;
        for cursor_col in [0_u16, 5, 9] {
            for predicted in [(1_u16, cursor_col), (1, 9), (1, 12), (7, 0)] {
                let mut model = model_with_grid(10, 4);
                model.engine.apply_grid(GridOp::CursorGoto {
                    row: 1,
                    col: cursor_col,
                });
                predict(&mut model, 'a', predicted, 0);
                let surface = render(&model);
                let caret = surface.cursor.expect("a sized grid places a cursor");
                if caret.col != cursor_col {
                    checked += 1;
                    assert!(
                        surface.carries_speculation(),
                        "the caret moved to {} for a prediction at {predicted:?} on a frame the \
                         attribution calls unspeculated",
                        caret.col
                    );
                }
            }
        }
        assert!(
            checked > 0,
            "no case in the sweep advanced the caret; the implication was proven over nothing"
        );
    }

    /// Z-order, both halves: above the grid it predicts, and below chrome
    /// that opened over it. A prediction painted over an open picker would
    /// show a glyph from the buffer underneath, inside a box the user is
    /// typing a query into.
    #[test]
    fn the_speculated_layer_sits_above_the_grid_and_below_every_overlay() {
        use view_core::native::geometry::{Anchor, OverlayBox};
        use view_core::native::tree::TreeState;

        let mut model = model_with_grid(40, 12);
        model.term_width = 40;
        model.term_height = 12;
        model.chrome_painted = true;
        predict(&mut model, 'a', (2, 3), 0);
        model.push_overlay(
            OverlayBox::new(30, 100).with_anchor(Anchor::Left),
            OverlayKind::Tree(TreeState::open(std::path::PathBuf::from("/tmp/example"))),
        );

        let surface = render(&model);
        let kinds: Vec<&LayerKind> = surface.layers.iter().map(|l| &l.kind).collect();
        assert_eq!(kinds.len(), 3, "grid, prediction, overlay -- nothing else");
        assert!(
            matches!(kinds[0], LayerKind::EngineGrid),
            "the engine grid is the bottom layer, got {:?}",
            kinds[0]
        );
        assert!(
            matches!(kinds[1], LayerKind::Speculated(_)),
            "the prediction paints over the grid, not under it, got {:?}",
            kinds[1]
        );
        assert!(
            matches!(kinds[2], LayerKind::Tree(_)),
            "the overlay stays above both, got {:?}",
            kinds[2]
        );
    }
}
