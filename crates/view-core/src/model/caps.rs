//! What the terminal answered about itself, and the tier that answer
//! reads as.

/// Detected terminal capabilities.
///
/// `tier` is coarse UX vocabulary; the probed bits are what gates behavior
/// (BSU/ESU gates on `caps.sync`, the border charset on
/// `caps.unicode_boxes`, never on tier alone).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermCaps {
    pub tier: Tier,
    pub sync: bool,
    pub truecolor: bool,
    pub kitty_kbd: bool,
    /// Whether the terminal accounts for a box-drawing glyph as one cell,
    /// which is what the border charset asks about.
    ///
    /// A cell-accounting fact, not a legibility one: the probe behind it
    /// writes one `╭` and reads the cursor column back, so a terminal not
    /// decoding UTF-8 is what a `false` here has actually been shown to
    /// mean. A font that lacks the glyph still advances one column and
    /// renders tofu, and no capture has separated that case from a working
    /// one -- see `docs/terminal-probe-wire-capture.md`, "What D and E
    /// prove, and what they do not".
    pub unicode_boxes: bool,
    /// Whether the terminal itself answered the box-glyph question with a
    /// cursor one cell past `╭`. A `unicode_boxes` resolved from the locale
    /// hint leaves this false.
    pub boxes_measured: bool,
    /// Whether the terminal answered the kitty graphics protocol's query
    /// with `OK`, so it can show pictures as pixels.
    pub kitty_graphics: bool,
    /// Whether the terminal read a picture view wrote to a temporary file
    /// and named by its path, which only a terminal on the same machine can
    /// do. False wherever [`Self::kitty_graphics`] is.
    pub picture_files: bool,
    /// One cell's size in pixels, width then height, as the terminal last
    /// reported it, or `None` where it reports none.
    pub cell_px: Option<(u32, u32)>,
}

/// The pixels one cell is taken to cover where the terminal shows pictures
/// and reports no cell size.
pub const ASSUMED_CELL_PX: (u32, u32) = (10, 20);

/// The pixels a half-block cell shows: two stacked, each its own colour.
pub const HALF_BLOCK_PX: (u32, u32) = (1, 2);

impl Default for TermCaps {
    /// Conservative defaults used before any capability probe runs: no
    /// probe is assumed to have succeeded. Routed through [`Self::from_probe`]
    /// (all-false) rather than hand-coded, so the tier-derivation formula
    /// still lives in exactly one place and a default of all-false booleans
    /// can never disagree with what `from_probe(false, false, false)` would
    /// derive for `tier`.
    fn default() -> Self {
        Self::from_probe(false, false, false)
    }
}

impl TermCaps {
    /// Builds capabilities from the three probed booleans, deriving `tier`
    /// the same way for every caller (auto-detection and the `--tier`
    /// override both funnel through this, so the derivation rule lives in
    /// exactly one place): `sync && truecolor && kitty_kbd` is `Full`,
    /// `truecolor` alone is `Standard`, anything else is `Basic`.
    ///
    /// `#[non_exhaustive]` keeps `TermCaps` from being struct-literal
    /// constructed outside this crate, but the terminal probe that
    /// discovers these booleans can only live in `view-tui` (only that
    /// crate touches the terminal), so this constructor is the sanctioned
    /// crossing point.
    #[must_use]
    pub fn from_probe(sync: bool, truecolor: bool, kitty_kbd: bool) -> Self {
        let tier = if sync && truecolor && kitty_kbd {
            Tier::Full
        } else if truecolor {
            Tier::Standard
        } else {
            Tier::Basic
        };
        Self {
            tier,
            sync,
            truecolor,
            kitty_kbd,
            unicode_boxes: false,
            boxes_measured: false,
            kitty_graphics: false,
            picture_files: false,
            cell_px: None,
        }
    }

    /// The same capabilities with [`Self::unicode_boxes`] set to what the
    /// box-glyph probe answered.
    ///
    /// Set beside [`Self::from_probe`] rather than through it because
    /// `tier` does not derive from it: the border charset is the one thing
    /// this bit gates, and a terminal's cell accounting is independent of
    /// the color depth, synchronization and keyboard-protocol answers a
    /// tier is made of. Left `false` by every caller that never asked the
    /// question, which is the same floor an unanswered probe resolves to.
    #[must_use]
    pub fn with_unicode_boxes(self, unicode_boxes: bool) -> Self {
        Self {
            unicode_boxes,
            ..self
        }
    }

    /// The same capabilities with [`Self::kitty_graphics`] set to what the
    /// graphics query answered.
    ///
    /// Set beside [`Self::from_probe`] because `tier` does not derive from
    /// it: a terminal that draws pictures says nothing about its color
    /// depth, synchronization or keyboard protocol.
    #[must_use]
    pub fn with_kitty_graphics(self, kitty_graphics: bool) -> Self {
        Self {
            kitty_graphics,
            ..self
        }
    }

    /// The same capabilities with [`Self::picture_files`] set to what the
    /// temporary-file query answered.
    #[must_use]
    pub fn with_picture_files(self, picture_files: bool) -> Self {
        Self {
            picture_files,
            ..self
        }
    }

    /// The same capabilities with [`Self::cell_px`] set to what the
    /// terminal reports.
    #[must_use]
    pub fn with_cell_px(self, cell_px: Option<(u32, u32)>) -> Self {
        Self { cell_px, ..self }
    }

    /// The pixels one cell of a picture covers: the terminal's own cell
    /// where it shows pictures, [`ASSUMED_CELL_PX`] where it shows them and
    /// reports no cell size, and [`HALF_BLOCK_PX`] where it draws pictures
    /// in half blocks.
    #[must_use]
    pub fn picture_cell_px(&self) -> (u32, u32) {
        if self.kitty_graphics {
            self.cell_px
                .filter(|&(width, height)| width > 0 && height > 0)
                .unwrap_or(ASSUMED_CELL_PX)
        } else {
            HALF_BLOCK_PX
        }
    }

    /// The same capabilities with [`Self::boxes_measured`] set.
    #[must_use]
    pub fn with_boxes_measured(self, boxes_measured: bool) -> Self {
        Self {
            boxes_measured,
            ..self
        }
    }
}

/// Coarse terminal capability tier.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Full,
    Standard,
    Basic,
}
