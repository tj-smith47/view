//! Where a native overlay sits on the terminal.
//!
//! Placement is stored as a share of the terminal rather than as absolute
//! cells, so an overlay keeps its proportions across a resize with nothing
//! recomputing and re-storing a rect that a missed resize could leave
//! stale. The single conversion from share to cells is [`OverlayBox::rect`];
//! routing a click and painting a frame both resolve through it, so the
//! rect a click is tested against is always the rect on screen.

/// The cells a framed overlay `width` terminal columns wide leaves for its
/// own text, once its border and the one-column pad inside each edge have
/// had theirs. A rect too narrow to hold a frame at all keeps every column
/// for content, matching what the framing itself does at that size -- and
/// the framing takes that same unframed path for a rect under two rows,
/// where it hands content the full width and this function's answer goes
/// unused.
///
/// Lives here rather than in `view-surface`'s framing because two crates
/// need the same answer and a second copy of the arithmetic would disagree
/// at the pad threshold: the framing paints to this column, and the AI
/// panel's composer breaks its lines at it. A wrap a cell out from the
/// paint is exactly how a character goes missing.
///
/// ```
/// use view_core::native::geometry::interior_text_width;
/// assert_eq!(interior_text_width(60), 56);
/// assert_eq!(interior_text_width(5), 3);
/// assert_eq!(interior_text_width(1), 1);
/// ```
#[must_use]
pub const fn interior_text_width(width: u16) -> u16 {
    if width < 2 {
        return width;
    }
    let pad = if width >= 6 { 2 } else { 0 };
    width - 2 - pad
}

/// The columns a framed overlay's item rows spend on their own selection
/// marker before whatever the feature painted into the row.
///
/// Every item row `view-surface` lays out opens with one -- `"> "` on the
/// selected row, a blank of the same width on the rest -- so the cells a
/// feature's own row content actually gets are [`interior_text_width`] less
/// these. A feature that wraps its rows itself (the AI panel's transcript)
/// breaks at that narrower width; header rows carry no marker and break at
/// the full interior.
///
/// Lives here for the same reason [`interior_text_width`] does: the framing
/// paints it and a feature wraps against it, and a second copy of the number
/// is how a row comes to be wrapped two cells wider than the frame will
/// paint -- which loses the last two characters of every wrapped row.
pub const LIST_MARKER_COLS: u16 = 2;

/// Which terminal edge an overlay is pinned to when it is smaller than the
/// terminal. The axis an anchor says nothing about stays centered, so a
/// left-anchored sidebar is flush left and vertically centered.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    /// Centered on both axes: the placement a modal wants.
    #[default]
    Center,
    /// Flush against the left edge, as a sidebar is.
    Left,
    /// Flush against the right edge.
    Right,
    /// Flush against the top edge.
    Top,
    /// Flush against the bottom edge.
    Bottom,
    /// Flush against the top-left corner: a toast stack's own anchor,
    /// growing down from there.
    TopLeft,
    /// Flush against the top-right corner.
    TopRight,
    /// Flush against the bottom-left corner: a toast stack's own anchor,
    /// growing up from there.
    BottomLeft,
    /// Flush against the bottom-right corner.
    BottomRight,
}

impl Anchor {
    /// The word a user writes for this edge in `view.toml`, and the word a
    /// report prints back.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::TopLeft => "top-left",
            Self::TopRight => "top-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomRight => "bottom-right",
        }
    }

    /// Whether this anchor names one of the four corners, where a centered
    /// axis or a single edge answers `false` -- the toast stack's own
    /// vocabulary ([`Self::label`]'s four `*-*` words).
    #[must_use]
    pub const fn is_corner(self) -> bool {
        matches!(
            self,
            Self::TopLeft | Self::TopRight | Self::BottomLeft | Self::BottomRight
        )
    }

    /// Whether this corner sits on the terminal's top edge (`TopLeft`,
    /// `TopRight`). Only meaningful for a corner; a non-corner anchor
    /// answers `true` (nothing reads it in that case).
    #[must_use]
    pub const fn is_top_corner(self) -> bool {
        !matches!(self, Self::BottomLeft | Self::BottomRight)
    }

    /// Whether this corner sits on the terminal's left edge (`TopLeft`,
    /// `BottomLeft`). Only meaningful for a corner; a non-corner anchor
    /// answers `true` (nothing reads it in that case).
    #[must_use]
    pub const fn is_left_corner(self) -> bool {
        !matches!(self, Self::TopRight | Self::BottomRight)
    }
}

/// The share of the terminal a sidebar takes when nothing says otherwise:
/// `[ui.surfaces.agent] size` and `[ui.surfaces.tree] size` resolve to this with
/// no key written, so an absent config is the width view has always drawn.
pub const DEFAULT_PANEL_WIDTH_PCT: u16 = 30;

/// The share of rows the palette takes when nothing says otherwise. Measured
/// in rows, where a sidebar's is in columns, so it keeps a default of its
/// own.
pub const DEFAULT_PALETTE_HEIGHT_PCT: u16 = 40;

/// The narrowest a sidebar may be driven, in percent. Below this a
/// transcript line or a file name has no room left to say anything.
pub const MIN_PANEL_WIDTH_PCT: u16 = 15;

/// The widest a sidebar may be driven, in percent. Above this the buffer
/// the sidebar sits beside stops being the thing on screen.
pub const MAX_PANEL_WIDTH_PCT: u16 = 70;

/// How far one resize keypress moves a sidebar's share.
pub const PANEL_WIDTH_STEP_PCT: u16 = 5;

/// `pct` brought inside the sidebar width range.
///
/// Clamped rather than refused, on the same terms [`OverlayBox::new`]
/// clamps a share over 100: a width outside the range is a placement
/// question with an obvious answer, and refusing a `view.toml` over it
/// would keep an editor from starting over a number it could simply honor
/// as far as it goes.
///
/// Takes the widest integer a TOML author can write, not a `u16`, so the
/// promise holds for every one of them: a `-5` or a `1000000` refused by
/// the deserializer before reaching here would be exactly the refusal this
/// clamp exists to avoid.
///
/// ```
/// use view_core::native::geometry::{clamp_panel_width, MAX_PANEL_WIDTH_PCT, MIN_PANEL_WIDTH_PCT};
/// assert_eq!(clamp_panel_width(-5), MIN_PANEL_WIDTH_PCT);
/// assert_eq!(clamp_panel_width(1_000_000), MAX_PANEL_WIDTH_PCT);
/// ```
#[must_use]
pub fn clamp_panel_width(pct: i64) -> u16 {
    let clamped = pct.clamp(
        i64::from(MIN_PANEL_WIDTH_PCT),
        i64::from(MAX_PANEL_WIDTH_PCT),
    );
    // a value already inside 15..=70 always converts, so this fallback is
    // unreachable arithmetic insurance
    u16::try_from(clamped).unwrap_or(DEFAULT_PANEL_WIDTH_PCT)
}

/// `pct` stepped one notch wider or narrower, clamped to the range.
///
/// A step off either end resolves to that end rather than wrapping or
/// refusing, so holding the key down settles at the limit.
///
/// ```
/// use view_core::native::geometry::{step_panel_width, MAX_PANEL_WIDTH_PCT};
/// assert_eq!(step_panel_width(30, true), 35);
/// assert_eq!(step_panel_width(MAX_PANEL_WIDTH_PCT, true), MAX_PANEL_WIDTH_PCT);
/// ```
#[must_use]
pub fn step_panel_width(pct: u16, widen: bool) -> u16 {
    let stepped = if widen {
        pct.saturating_add(PANEL_WIDTH_STEP_PCT)
    } else {
        pct.saturating_sub(PANEL_WIDTH_STEP_PCT)
    };
    clamp_panel_width(i64::from(stepped))
}

/// A native overlay's placement: a share of the terminal, pinned to an
/// [`Anchor`] within it.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayBox {
    /// Share of the terminal's width, in percent.
    pub width_pct: u16,
    /// Share of the terminal's height, in percent.
    pub height_pct: u16,
    /// The edge this overlay is pinned to.
    pub anchor: Anchor,
    /// The widest this overlay is ever drawn, in cells, or `None` to take
    /// its whole share. A cap narrower than the share wins; a cap wider
    /// than it is ignored, so the share stays the ceiling it always was.
    pub max_width: Option<u16>,
    /// The fewest rows this overlay is drawn in, or `None` to take its
    /// share. A floor taller than the share wins, up to the whole terminal.
    pub min_height: Option<u16>,
}

impl OverlayBox {
    /// A centered box covering `width_pct` by `height_pct` of the terminal.
    /// Pair with [`OverlayBox::with_anchor`] for anything pinned to an edge.
    ///
    /// Shares above 100 are clamped to the terminal instead of rejected: an
    /// overlay asking for more room than exists is a placement question with
    /// an obvious answer, not an error a user could act on.
    #[must_use]
    pub fn new(width_pct: u16, height_pct: u16) -> Self {
        Self {
            width_pct: width_pct.min(100),
            height_pct: height_pct.min(100),
            anchor: Anchor::Center,
            max_width: None,
            min_height: None,
        }
    }

    /// The same box drawn no wider than `cells`, whatever its share works
    /// out to: what a modal sized to its own text asks for, so a two-word
    /// question is not stretched across a 263-column terminal while a long
    /// one still stops at the share.
    ///
    /// ```
    /// use view_core::native::geometry::OverlayBox;
    /// let modal = OverlayBox::new(60, 40).with_max_width(24);
    /// assert_eq!(modal.rect(200, 24).width, 24);
    /// assert_eq!(modal.rect(20, 24).width, 12);
    /// ```
    #[must_use]
    pub fn with_max_width(self, cells: u16) -> Self {
        Self {
            max_width: Some(cells),
            ..self
        }
    }

    /// The same box drawn at least `rows` tall, whatever its share works
    /// out to: what a modal whose text wraps asks for, so its last rows stay
    /// on screen where a share sized for a shorter question would cut them.
    ///
    /// ```
    /// use view_core::native::geometry::OverlayBox;
    /// let modal = OverlayBox::new(60, 40).with_min_height(12);
    /// assert_eq!(modal.rect(80, 20).height, 12);
    /// assert_eq!(modal.rect(80, 50).height, 20);
    /// assert_eq!(modal.rect(80, 10).height, 10);
    /// ```
    #[must_use]
    pub fn with_min_height(self, rows: u16) -> Self {
        Self {
            min_height: Some(rows),
            ..self
        }
    }

    /// The same box pinned to `anchor` instead of centered.
    ///
    /// ```
    /// use view_core::native::geometry::{Anchor, OverlayBox};
    /// let sidebar = OverlayBox::new(30, 100).with_anchor(Anchor::Left);
    /// assert_eq!(sidebar.rect(80, 24).col, 0);
    /// ```
    #[must_use]
    pub fn with_anchor(self, anchor: Anchor) -> Self {
        Self { anchor, ..self }
    }

    /// The absolute cell rect this box covers on a `term_w` by `term_h`
    /// terminal, rounded down, capped by [`OverlayBox::with_max_width`] and
    /// placed by its [`Anchor`].
    ///
    /// A terminal too small to spare a whole cell yields a zero-sized rect,
    /// which contains no point and therefore claims no input.
    #[must_use]
    pub fn rect(&self, term_w: u16, term_h: u16) -> OverlayRect {
        let width = match self.max_width {
            Some(cap) => share(term_w, self.width_pct).min(cap),
            None => share(term_w, self.width_pct),
        };
        let height = share(term_h, self.height_pct)
            .max(self.min_height.unwrap_or(0))
            .min(term_h);
        let centered_row = term_h.saturating_sub(height) / 2;
        let centered_col = term_w.saturating_sub(width) / 2;
        let (row, col) = match self.anchor {
            Anchor::Center => (centered_row, centered_col),
            Anchor::Left => (centered_row, 0),
            Anchor::Right => (centered_row, term_w.saturating_sub(width)),
            Anchor::Top => (0, centered_col),
            Anchor::Bottom => (term_h.saturating_sub(height), centered_col),
            Anchor::TopLeft => (0, 0),
            Anchor::TopRight => (0, term_w.saturating_sub(width)),
            Anchor::BottomLeft => (term_h.saturating_sub(height), 0),
            Anchor::BottomRight => (term_h.saturating_sub(height), term_w.saturating_sub(width)),
        };
        OverlayRect {
            row,
            col,
            width,
            height,
        }
    }
}

/// The share of `extent` that `pct` percent covers, rounded down.
///
/// The `unwrap_or` fallback is unreachable arithmetic insurance rather than
/// live error handling: with `pct` capped at 100 the quotient is at most
/// `extent`, so the conversion back to `u16` always succeeds.
#[must_use]
pub(crate) fn share(extent: u16, pct: u16) -> u16 {
    // u32 because the product of two u16 extents overflows u16 long before
    // the divide brings it back into range
    let cells = u32::from(extent) * u32::from(pct.min(100)) / 100;
    u16::try_from(cells).unwrap_or(extent)
}

/// An overlay's absolute position on the terminal, in cells.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayRect {
    /// Topmost terminal row the overlay covers.
    pub row: u16,
    /// Leftmost terminal column the overlay covers.
    pub col: u16,
    /// Width in cells.
    pub width: u16,
    /// Height in cells.
    pub height: u16,
}

impl OverlayRect {
    /// Whether the terminal cell at `(row, col)` falls inside this rect.
    #[must_use]
    pub fn contains(&self, row: u16, col: u16) -> bool {
        row >= self.row
            && col >= self.col
            && row < self.row.saturating_add(self.height)
            && col < self.col.saturating_add(self.width)
    }

    /// This rect pulled in one cell on every side, floored at a zero-sized
    /// rect with no underflow -- what a windowed tile with no nvim
    /// window of its own draws under `[ui] gaps`, one cell in from the band
    /// [`OverlayBox::rect`] resolved (`view-surface`'s `palette_rect`).
    #[must_use]
    pub const fn shrink_one(self) -> Self {
        Self {
            row: self.row.saturating_add(1),
            col: self.col.saturating_add(1),
            width: self.width.saturating_sub(2),
            height: self.height.saturating_sub(2),
        }
    }

    /// This rect split into the box a frame is drawn on and the one-column
    /// gutter on its inner side, for a box `anchor` puts against the left or
    /// right edge. The gutter keeps a tile the box covers from running its
    /// border into the box's frame, the same gap the lattice leaves between
    /// two tiles. A box on no side edge, or one column wide, keeps its
    /// whole rect.
    #[must_use]
    pub fn split_gutter(self, anchor: Anchor) -> (Self, Option<Self>) {
        let against_left = matches!(anchor, Anchor::Left | Anchor::TopLeft | Anchor::BottomLeft);
        let against_right = matches!(
            anchor,
            Anchor::Right | Anchor::TopRight | Anchor::BottomRight
        );
        if self.width < 2 || !(against_left || against_right) {
            return (self, None);
        }
        let width = self.width - 1;
        let (frame_col, gutter_col) = if against_left {
            (self.col, self.col.saturating_add(width))
        } else {
            (self.col.saturating_add(1), self.col)
        };
        (
            Self {
                col: frame_col,
                width,
                ..self
            },
            Some(Self {
                col: gutter_col,
                width: 1,
                ..self
            }),
        )
    }
}

/// One of view's own surfaces: a feature that draws beside the buffer.
///
/// A type of its own beside [`crate::model::OverlayKind`], because a
/// surface exists whether or not it is open, and the placement a user
/// configures for it is read before anything opens.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSurface {
    /// The file tree sidebar.
    Tree,
    /// The AI agent panel.
    Agent,
    /// The command palette.
    Palette,
    /// The notification stream.
    Notifications,
    /// The picture viewer.
    Image,
    /// The audio and video player.
    Media,
    /// The web browser.
    Browser,
}

/// What the buffer of a surface's window is named, ahead of the surface's
/// [`NativeSurface::id`].
pub const SCRATCH_NAME_PREFIX: &str = "view://";

impl NativeSurface {
    /// How many surfaces there are: the length of every array indexed by
    /// [`Self::index`].
    pub const COUNT: usize = 7;

    /// Every surface, in the order a configured array is indexed by.
    pub const ALL: [NativeSurface; Self::COUNT] = [
        Self::Tree,
        Self::Agent,
        Self::Palette,
        Self::Notifications,
        Self::Image,
        Self::Media,
        Self::Browser,
    ];

    /// This surface's position in [`Self::ALL`], which is the index of its
    /// own [`SurfaceLayout`] in an array laid out that way.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Tree => 0,
            Self::Agent => 1,
            Self::Palette => 2,
            Self::Notifications => 3,
            Self::Image => 4,
            Self::Media => 5,
            Self::Browser => 6,
        }
    }

    /// The name this surface is spelled with in `view.toml`'s
    /// `[ui.surfaces.<id>]` table, and on the wire where a call names the
    /// surface it opened a window for.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Tree => "tree",
            Self::Agent => "agent",
            Self::Palette => "palette",
            Self::Notifications => "notifications",
            Self::Image => "image",
            Self::Media => "media",
            Self::Browser => "browser",
        }
    }

    /// The surface [`Self::id`] spells as `id`, or `None` for anything
    /// else. The reverse of `id`, for a wire value coming back.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.id() == id)
    }

    /// The name this surface is shown by: the label of a tabpage holding its
    /// window and the title of its tile frame. [`Self::id`] names it in
    /// config keys.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Tree => "Tree",
            Self::Agent => "Agent",
            Self::Palette => "Palette",
            Self::Notifications => "Notifications",
            Self::Image => "Pictures",
            Self::Media => "Media",
            Self::Browser => "Browser",
        }
    }

    /// The surface whose window's buffer nvim names `name`, the
    /// [`SCRATCH_NAME_PREFIX`] then [`Self::id`], or `None` for any other
    /// buffer.
    #[must_use]
    pub fn from_scratch_name(name: &str) -> Option<Self> {
        Self::from_id(name.strip_prefix(SCRATCH_NAME_PREFIX)?)
    }

    /// The `ui.surfaces.<id>` table name a notice about this surface's own
    /// config names, spelled once here so a notice and the key-population
    /// walk in `view-native`'s `spelled_keys` read the same string.
    #[must_use]
    pub const fn dotted_table(self) -> &'static str {
        match self {
            Self::Tree => "ui.surfaces.tree",
            Self::Agent => "ui.surfaces.agent",
            Self::Palette => "ui.surfaces.palette",
            Self::Notifications => "ui.surfaces.notifications",
            Self::Image => "ui.surfaces.image",
            Self::Media => "ui.surfaces.media",
            Self::Browser => "ui.surfaces.browser",
        }
    }
}

/// Whether a surface floats over the buffer or takes a window in nvim's own
/// layout.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SurfacePlacement {
    /// A float over the buffer, sized as a share of the terminal.
    #[default]
    Overlay,
    /// An nvim window view opened, laid out by nvim beside the buffer.
    Windowed,
}

impl SurfacePlacement {
    /// The word a user writes for this placement, and the word a report
    /// prints back.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Overlay => "overlay",
            Self::Windowed => "windowed",
        }
    }

    /// The placement `word` names, or `None` for a word outside the pair.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word.trim() {
            "overlay" => Some(Self::Overlay),
            "windowed" => Some(Self::Windowed),
            _ => None,
        }
    }
}

/// Where one surface sits and how much room it takes.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceLayout {
    /// Float or window.
    pub placement: SurfacePlacement,
    /// The edge it is pinned to, read as the float anchor under
    /// [`SurfacePlacement::Overlay`] and as the tile edge under
    /// [`SurfacePlacement::Windowed`].
    pub anchor: Anchor,
    /// Its share of the terminal, in percent: of the columns for a left or
    /// right anchor, of the rows for a top or bottom one.
    pub size: u16,
}

impl SurfaceLayout {
    /// A layout from its three parts.
    #[must_use]
    pub const fn new(placement: SurfacePlacement, anchor: Anchor, size: u16) -> Self {
        Self {
            placement,
            anchor,
            size,
        }
    }

    /// The layout `surface` has with nothing configured: a float at the
    /// edge that surface has always drawn at, at the shipped sidebar width.
    #[must_use]
    pub const fn default_for(surface: NativeSurface) -> Self {
        Self {
            placement: SurfacePlacement::Overlay,
            anchor: match surface {
                NativeSurface::Tree => Anchor::Left,
                NativeSurface::Agent => Anchor::Right,
                NativeSurface::Palette
                | NativeSurface::Image
                | NativeSurface::Media
                | NativeSurface::Browser => Anchor::Center,
                NativeSurface::Notifications => Anchor::TopRight,
            },
            size: match surface {
                NativeSurface::Palette => DEFAULT_PALETTE_HEIGHT_PCT,
                NativeSurface::Image | NativeSurface::Media | NativeSurface::Browser => {
                    MAX_PANEL_WIDTH_PCT
                }
                NativeSurface::Tree | NativeSurface::Agent | NativeSurface::Notifications => {
                    DEFAULT_PANEL_WIDTH_PCT
                }
            },
        }
    }

    /// The anchor `surface` opens at, windowed, with nothing configured.
    ///
    /// Distinct from [`Self::default_for`]'s overlay anchor because a
    /// windowed surface's vocabulary is its own per placement: the palette's
    /// overlay default is a centred float, but a centred window is not a
    /// tile edge, so windowed falls back to the design's own windowed
    /// default (the bottom edge) instead. A sidebar keeps the same edge in
    /// both placements.
    #[must_use]
    pub const fn default_windowed_anchor(surface: NativeSurface) -> Anchor {
        match surface {
            NativeSurface::Tree => Anchor::Left,
            NativeSurface::Agent => Anchor::Right,
            NativeSurface::Palette => Anchor::Bottom,
            NativeSurface::Notifications
            | NativeSurface::Image
            | NativeSurface::Media
            | NativeSurface::Browser => Anchor::Right,
        }
    }

    /// The share `surface` takes, windowed, with no size configured. The
    /// picture viewer's, the media player's and the browser's floats fill
    /// most of the screen, and a window that size beside the tree would
    /// leave the buffer a few columns, so their windows take half. Every other
    /// surface keeps its float's share.
    #[must_use]
    pub const fn default_windowed_size(surface: NativeSurface) -> u16 {
        match surface {
            NativeSurface::Image | NativeSurface::Media | NativeSurface::Browser => 50,
            _ => Self::default_for(surface).size,
        }
    }

    /// The share `surface` takes under `placement` with no size configured.
    #[must_use]
    pub const fn default_size_at(surface: NativeSurface, placement: SurfacePlacement) -> u16 {
        match placement {
            SurfacePlacement::Windowed => Self::default_windowed_size(surface),
            SurfacePlacement::Overlay => Self::default_for(surface).size,
        }
    }

    /// The anchors `surface` accepts under `placement`. A float and a tile
    /// answer a different question -- "where on the buffer" against "which
    /// edge of the tile" -- so the same surface can accept a centred float
    /// and refuse a centred window: the tree or the agent panel takes a
    /// side in both placements, the palette floats anywhere the design
    /// allows but tiles only at the top or bottom edge, and notifications
    /// float at a corner but tile at any one of the four edges the
    /// stream/ticker split opens along.
    ///
    /// The one table `view-native`'s config reader and
    /// [`crate::native::placement::SurfaceState::advance_ring`] both read:
    /// a config value outside it is a startup notice (`view-native`), and a
    /// ring step landing a surface on an anchor outside it re-resolves to
    /// [`Self::default_for`]'s or [`Self::default_windowed_anchor`]'s own
    /// answer instead (`advance_ring`) -- the anchor a placement's own
    /// vocabulary has never has to invent one nvim cannot open.
    #[must_use]
    pub const fn accepted_anchors(
        surface: NativeSurface,
        placement: SurfacePlacement,
    ) -> &'static [Anchor] {
        match (surface, placement) {
            (NativeSurface::Palette, SurfacePlacement::Overlay) => {
                &[Anchor::Center, Anchor::Top, Anchor::Bottom]
            }
            (NativeSurface::Palette, SurfacePlacement::Windowed) => &[Anchor::Top, Anchor::Bottom],
            (NativeSurface::Notifications, SurfacePlacement::Overlay) => &[
                Anchor::TopLeft,
                Anchor::TopRight,
                Anchor::BottomLeft,
                Anchor::BottomRight,
            ],
            (
                NativeSurface::Notifications
                | NativeSurface::Image
                | NativeSurface::Media
                | NativeSurface::Browser,
                SurfacePlacement::Windowed,
            ) => &[Anchor::Left, Anchor::Right, Anchor::Top, Anchor::Bottom],
            (
                NativeSurface::Image | NativeSurface::Media | NativeSurface::Browser,
                SurfacePlacement::Overlay,
            ) => &[Anchor::Center],
            (NativeSurface::Tree | NativeSurface::Agent, _) => &[Anchor::Left, Anchor::Right],
        }
    }

    /// Every surface at [`Self::default_for`], indexed by
    /// [`NativeSurface::index`].
    #[must_use]
    pub const fn defaults() -> [Self; NativeSurface::COUNT] {
        [
            Self::default_for(NativeSurface::Tree),
            Self::default_for(NativeSurface::Agent),
            Self::default_for(NativeSurface::Palette),
            Self::default_for(NativeSurface::Notifications),
            Self::default_for(NativeSurface::Image),
            Self::default_for(NativeSurface::Media),
            Self::default_for(NativeSurface::Browser),
        ]
    }

    /// Whether this surface takes a window in nvim's layout.
    #[must_use]
    pub const fn windowed(self) -> bool {
        matches!(self.placement, SurfacePlacement::Windowed)
    }
}

/// The fewest rows a windowed command-palette band needs before there is
/// anywhere left to paint the typed command inside it: the frame's top and
/// bottom rows, the input row nvim's own command line paints, and the
/// separator between it and any completion rows under it.
pub const PALETTE_BAND_MIN_ROWS: u16 = 4;

/// The command palette's rect on a `term_w` by `bounds_h` terminal
/// (`bounds_h` already shrunk by the reserved chrome rows): the full-width
/// band `layout` names while `windowed` holds, the centred float
/// otherwise.
///
/// `gaps` comes out of the rows around the band, never out of the band's
/// own content: the band's height floors at [`PALETTE_BAND_MIN_ROWS`]
/// first, and the gap is added on top of that floor, which is what keeps a
/// small `size` from painting an emptied frame with the typed text nowhere
/// to land. A terminal too short to hold the floor plus its own gap has
/// nowhere left to shrink, so this open falls back to the centred float.
///
/// `gaps` holds for gapped tiles alone, the look whose
/// [`Look::inset`](crate::model::Look::inset) is non-zero; the `"nvim"`
/// look passes `false` whatever its `gaps` setting. Under it the band sits
/// one ring in from the terminal edge, the ring view's own window layout
/// leaves around the tiles, so the band's border lands on the rows and
/// columns a buffer tile's frame
/// ([`Look::frame_box`](crate::model::Look::frame_box)) is drawn on.
#[must_use]
pub fn palette_rect(
    layout: SurfaceLayout,
    windowed: bool,
    gaps: bool,
    term_w: u16,
    bounds_h: u16,
) -> OverlayRect {
    let centred = || {
        OverlayBox::new(70, layout.size)
            .with_anchor(layout.anchor)
            .rect(term_w, bounds_h)
    };
    if !windowed {
        return centred();
    }
    let band = OverlayBox::new(100, layout.size)
        .with_anchor(layout.anchor)
        .rect(term_w, bounds_h);
    let content_height = band.height.max(PALETTE_BAND_MIN_ROWS);
    let rings: u16 = u16::from(gaps);
    let reserved_height = content_height.saturating_add(rings.saturating_mul(2));
    if reserved_height > bounds_h {
        return centred();
    }
    let row = match layout.anchor {
        Anchor::Bottom => bounds_h.saturating_sub(reserved_height),
        _ => 0,
    };
    let rect = OverlayRect {
        row,
        col: band.col,
        width: band.width,
        height: reserved_height,
    };
    (0..rings).fold(rect, |rect, _| rect.shrink_one())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Every `size` a config can carry (`clamp_panel_width`'s own range,
    /// the same one `[ui.surfaces.palette] size` is clamped through) on
    /// every terminal height from unusably short to generous: a windowed
    /// band always holds at least its own floor, and never claims a row
    /// the terminal does not have.
    #[test]
    fn a_windowed_palette_band_never_shrinks_below_its_own_floor() {
        for size in MIN_PANEL_WIDTH_PCT..=MAX_PANEL_WIDTH_PCT {
            for bounds_h in 8..=50u16 {
                let layout = SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Bottom, size);
                for gaps in [false, true] {
                    let rect = palette_rect(layout, true, gaps, 100, bounds_h);
                    assert!(
                        rect.height >= PALETTE_BAND_MIN_ROWS.min(bounds_h),
                        "size={size} bounds_h={bounds_h} gaps={gaps}: rect height \
                         {rect_height} held no room for the input row",
                        rect_height = rect.height,
                    );
                    assert!(
                        rect.row.saturating_add(rect.height) <= bounds_h,
                        "size={size} bounds_h={bounds_h} gaps={gaps}: rect \
                         {rect:?} reaches past the terminal it was resolved against"
                    );
                }
            }
        }
    }

    /// The windowed band's border stands on the rows and columns the cell
    /// table puts a buffer tile's frame on, at every terminal size, with
    /// and without the pill, in coordinates under the pill. Gapped: rows 1
    /// and `bounds_h - 2`, columns 1 and `term_w - 2`. Gapless: rows 0 and
    /// `bounds_h - 1`, columns 0 and `term_w - 1`. A band anchored to the
    /// bottom meets the bottom frame row, any other anchor the top one.
    #[test]
    fn the_palette_band_frames_on_the_tile_frame_rows() {
        let anchors = [
            Anchor::Center,
            Anchor::Left,
            Anchor::Right,
            Anchor::Top,
            Anchor::Bottom,
            Anchor::TopLeft,
            Anchor::TopRight,
            Anchor::BottomLeft,
            Anchor::BottomRight,
        ];
        for gaps in [false, true] {
            let ring = u16::from(gaps);
            for term_w in 20..=120u16 {
                for term_h in 8..=50u16 {
                    for pill in [0u16, 1] {
                        let bounds_h = term_h - pill;
                        for anchor in anchors {
                            let layout = SurfaceLayout::new(SurfacePlacement::Windowed, anchor, 30);
                            let rect = palette_rect(layout, true, gaps, term_w, bounds_h);
                            let case =
                                format!("{term_w}x{term_h} pill={pill} gaps={gaps} {anchor:?}");
                            assert_eq!(rect.col, ring, "{case}: left column");
                            assert_eq!(
                                rect.col + rect.width,
                                term_w - ring,
                                "{case}: right column"
                            );
                            if anchor == Anchor::Bottom {
                                assert_eq!(
                                    rect.row + rect.height,
                                    bounds_h - ring,
                                    "{case}: bottom row"
                                );
                            } else {
                                assert_eq!(rect.row, ring, "{case}: top row");
                            }
                        }
                    }
                }
            }
        }
    }

    /// A terminal too short to hold the floor plus its own gap has nowhere
    /// left to shrink the band into, so this open falls back to the
    /// centred float (`70` percent wide), which still has room for the
    /// typed text.
    #[test]
    fn a_terminal_too_short_for_the_floor_falls_back_to_the_centred_float() {
        let layout = SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Bottom, 10);
        let rect = palette_rect(layout, true, true, 100, 5);
        assert_eq!(
            rect.width, 70,
            "a band with no room for its floor plus its gap must fall back \
             to the centred float's own width: {rect:?}"
        );
    }

    #[test]
    fn a_full_share_covers_the_whole_terminal_from_the_origin() {
        let r = OverlayBox::new(100, 100).rect(80, 24);
        assert_eq!((r.row, r.col, r.width, r.height), (0, 0, 80, 24));
        assert!(r.contains(0, 0));
        assert!(r.contains(23, 79));
        assert!(!r.contains(24, 0));
        assert!(!r.contains(0, 80));
    }

    #[test]
    fn a_half_share_is_centered_with_the_remainder_split_evenly() {
        let r = OverlayBox::new(50, 50).rect(80, 24);
        assert_eq!((r.width, r.height), (40, 12));
        assert_eq!((r.row, r.col), (6, 20));
        assert!(r.contains(6, 20), "top-left corner is inside");
        assert!(r.contains(17, 59), "bottom-right corner is inside");
        assert!(!r.contains(5, 20), "the row above is outside");
        assert!(!r.contains(6, 19), "the column to the left is outside");
        assert!(!r.contains(18, 20), "the row below is outside");
        assert!(!r.contains(6, 60), "the column to the right is outside");
    }

    #[test]
    fn each_corner_anchor_flushes_the_box_against_its_own_two_edges() {
        let sized = OverlayBox::new(30, 20);
        assert_eq!(
            sized.with_anchor(Anchor::TopLeft).rect(100, 40),
            OverlayRect {
                row: 0,
                col: 0,
                width: 30,
                height: 8
            }
        );
        assert_eq!(
            sized.with_anchor(Anchor::TopRight).rect(100, 40),
            OverlayRect {
                row: 0,
                col: 70,
                width: 30,
                height: 8
            }
        );
        assert_eq!(
            sized.with_anchor(Anchor::BottomLeft).rect(100, 40),
            OverlayRect {
                row: 32,
                col: 0,
                width: 30,
                height: 8
            }
        );
        assert_eq!(
            sized.with_anchor(Anchor::BottomRight).rect(100, 40),
            OverlayRect {
                row: 32,
                col: 70,
                width: 30,
                height: 8
            }
        );
    }

    #[test]
    fn a_share_over_a_hundred_percent_is_clamped_to_the_terminal() {
        let clamped = OverlayBox::new(400, 900);
        assert_eq!((clamped.width_pct, clamped.height_pct), (100, 100));
        let r = clamped.rect(30, 10);
        assert_eq!((r.row, r.col, r.width, r.height), (0, 0, 30, 10));
    }

    #[test]
    fn a_terminal_too_small_for_a_whole_cell_claims_no_input() {
        let r = OverlayBox::new(10, 10).rect(5, 5);
        assert_eq!((r.width, r.height), (0, 0));
        assert!(!r.contains(0, 0), "a zero-sized rect contains nothing");
        assert!(!r.contains(r.row, r.col));
    }

    #[test]
    fn a_zero_sized_terminal_yields_a_rect_that_contains_nothing() {
        let r = OverlayBox::new(100, 100).rect(0, 0);
        assert_eq!((r.row, r.col, r.width, r.height), (0, 0, 0, 0));
        assert!(!r.contains(0, 0));
    }

    #[test]
    fn an_anchor_pins_one_edge_and_leaves_the_other_axis_centered() {
        let half = OverlayBox::new(50, 50);
        assert_eq!(half.anchor, Anchor::Center, "new() centers by default");

        let left = half.with_anchor(Anchor::Left).rect(80, 24);
        assert_eq!((left.row, left.col), (6, 0));
        let right = half.with_anchor(Anchor::Right).rect(80, 24);
        assert_eq!((right.row, right.col), (6, 40));
        let top = half.with_anchor(Anchor::Top).rect(80, 24);
        assert_eq!((top.row, top.col), (0, 20));
        let bottom = half.with_anchor(Anchor::Bottom).rect(80, 24);
        assert_eq!((bottom.row, bottom.col), (12, 20));

        for r in [left, right, top, bottom] {
            assert_eq!((r.width, r.height), (40, 12), "anchoring never resizes");
        }
    }

    #[test]
    fn an_edge_anchored_overlay_stays_inside_the_terminal() {
        let sidebar = OverlayBox::new(30, 100).with_anchor(Anchor::Left);
        let r = sidebar.rect(80, 24);
        assert_eq!((r.row, r.col, r.width, r.height), (0, 0, 24, 24));
        assert!(r.contains(0, 0), "a left sidebar owns the first column");
        assert!(!r.contains(0, 24), "and nothing past its own width");

        // the far edges land exactly on the boundary, never one cell past it
        let right = OverlayBox::new(100, 100)
            .with_anchor(Anchor::Right)
            .rect(80, 24);
        assert_eq!((right.col, right.width), (0, 80));
        let bottom = OverlayBox::new(10, 10)
            .with_anchor(Anchor::Bottom)
            .rect(80, 24);
        assert_eq!(bottom.row + bottom.height, 24);
    }

    #[test]
    fn a_content_cap_narrower_than_the_share_wins_and_stays_centered() {
        let capped = OverlayBox::new(60, 40).with_max_width(30);
        let r = capped.rect(263, 88);
        assert_eq!(r.width, 30, "the content cap, not 60% of 263");
        assert_eq!(r.col, (263 - 30) / 2, "a narrower box re-centers");
        assert_eq!(r.height, 35, "the cap is width-only");
        assert!(r.contains(r.row, r.col));
        assert!(!r.contains(r.row, r.col + 30));
    }

    #[test]
    fn a_content_cap_wider_than_the_share_leaves_the_share_as_the_ceiling() {
        let capped = OverlayBox::new(60, 40).with_max_width(400);
        let uncapped = OverlayBox::new(60, 40);
        assert_eq!(capped.rect(263, 88), uncapped.rect(263, 88));
    }

    #[test]
    fn a_configured_width_outside_the_range_lands_on_the_nearest_end() {
        assert_eq!(clamp_panel_width(0), MIN_PANEL_WIDTH_PCT);
        assert_eq!(clamp_panel_width(9), MIN_PANEL_WIDTH_PCT);
        assert_eq!(clamp_panel_width(95), MAX_PANEL_WIDTH_PCT);
        assert_eq!(clamp_panel_width(i64::from(DEFAULT_PANEL_WIDTH_PCT)), 30);
        // the values a `u16` field would have refused outright
        assert_eq!(clamp_panel_width(-5), MIN_PANEL_WIDTH_PCT);
        assert_eq!(clamp_panel_width(i64::MIN), MIN_PANEL_WIDTH_PCT);
        assert_eq!(clamp_panel_width(1_000_000), MAX_PANEL_WIDTH_PCT);
        assert_eq!(clamp_panel_width(i64::MAX), MAX_PANEL_WIDTH_PCT);
    }

    #[test]
    fn stepping_settles_at_each_end_instead_of_running_past_it() {
        assert_eq!(step_panel_width(DEFAULT_PANEL_WIDTH_PCT, false), 25);
        let mut pct = DEFAULT_PANEL_WIDTH_PCT;
        for _ in 0..20 {
            pct = step_panel_width(pct, false);
        }
        assert_eq!(pct, MIN_PANEL_WIDTH_PCT);
        for _ in 0..20 {
            pct = step_panel_width(pct, true);
        }
        assert_eq!(pct, MAX_PANEL_WIDTH_PCT);
    }

    #[test]
    fn the_widest_terminal_does_not_overflow_the_share_arithmetic() {
        let r = OverlayBox::new(100, 100).rect(u16::MAX, u16::MAX);
        assert_eq!((r.width, r.height), (u16::MAX, u16::MAX));
        assert!(r.contains(u16::MAX - 1, u16::MAX - 1));
    }
}
