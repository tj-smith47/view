//! What the browser tile asks of the browser that draws it.

/// What the browser tile asks of the browser behind it. Every call names
/// the browser it is for by `generation`, the tile's own, so a call for one
/// that has already ended or been replaced names nothing the runner holds.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserCall {
    /// Starts a browser on `url`, drawing at `px` pixels wide and high. It
    /// answers with [`crate::msg::Msg::BrowserPage`] as the page changes,
    /// [`crate::msg::Msg::BrowserFrame`] for each frame it draws, and one
    /// [`crate::msg::Msg::BrowserEnded`] when it stops on its own, each
    /// carrying `generation`.
    Start {
        /// The browser's generation.
        generation: u64,
        /// The address it opens, already admitted.
        url: String,
        /// The tile's size in pixels, width then height.
        px: (u32, u32),
        /// The cells the page stands in, columns then rows, which a
        /// [`BrowserCall::Mouse`] cell is counted in.
        cells: (u16, u16),
    },
    /// Goes to `url`, already admitted.
    Navigate {
        /// The browser it is for.
        generation: u64,
        /// The address.
        url: String,
    },
    /// Types one key into the page, in nvim's key notation.
    Key {
        /// The browser it is for.
        generation: u64,
        /// The key, as nvim spells it.
        notation: String,
    },
    /// Types `text` into the page's focused field as one edit: a paste
    /// while the tile is in insert mode.
    Text {
        /// The browser it is for.
        generation: u64,
        /// The text, as pasted.
        text: String,
    },
    /// A mouse button or a move over the page, at a cell of the tile's
    /// picture counted from its top left.
    Mouse {
        /// The browser it is for.
        generation: u64,
        /// The cell, column then row.
        cell: (u16, u16),
        /// The button, as nvim's mouse input names it: `left`, `right`,
        /// `middle` or `move`.
        button: String,
        /// What the button did, as nvim's mouse input names it: `press`,
        /// `drag` or `release`.
        action: String,
    },
    /// Scrolls the page.
    Scroll {
        /// The browser it is for.
        generation: u64,
        /// How far.
        by: BrowserScroll,
        /// The cell the wheel turned over, column then row, or `None` for a
        /// key, which scrolls the page's middle.
        cell: Option<(u16, u16)>,
    },
    /// Moves `delta` pages through the history, back when negative.
    History {
        /// The browser it is for.
        generation: u64,
        /// Pages to move.
        delta: i8,
    },
    /// Loads the page again.
    Reload {
        /// The browser it is for.
        generation: u64,
    },
    /// Tells the browser the tile is now `px` pixels wide and high, over
    /// `cells` cells.
    Resize {
        /// The browser it is for.
        generation: u64,
        /// The tile's size in pixels, width then height.
        px: (u32, u32),
        /// The cells the page stands in, columns then rows.
        cells: (u16, u16),
    },
    /// Stops the browser. It answers no [`crate::msg::Msg::BrowserEnded`],
    /// since the tile that asked has already closed or moved on.
    Stop {
        /// The browser it is for.
        generation: u64,
    },
}

/// How far one scroll moves the page.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserScroll {
    /// Lines, down when positive: a key's line or a wheel notch.
    Lines(i32),
    /// Half the tile's height, down when positive.
    HalfPages(i32),
    /// To the top of the page.
    Top,
    /// To the bottom of the page.
    Bottom,
    /// Columns, right when positive: a sideways wheel notch.
    Columns(i32),
}
