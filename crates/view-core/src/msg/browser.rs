//! What the browser tile asks of the browser that draws it.

/// What the browser tile asks of the browser behind it. Every call names
/// the browser it is for by `generation`, the tile's own, so a call for one
/// that has already ended or been replaced names nothing the runner holds.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserCall {
    /// Starts a browser on `url`, laying its page out at `page` pixels and
    /// sending frames no larger than `frame`. It answers with
    /// [`crate::msg::Msg::BrowserPage`] as the page changes,
    /// [`crate::msg::Msg::BrowserFrame`] for each frame it draws, and one
    /// [`crate::msg::Msg::BrowserEnded`] when it stops on its own, each
    /// carrying `generation`.
    Start {
        /// The browser's generation.
        generation: u64,
        /// The address it opens, already admitted.
        url: String,
        /// The CSS pixels the page is laid out at, width then height, which
        /// a [`BrowserCall::Mouse`] cell and a hint's rectangle are mapped
        /// into.
        page: (u32, u32),
        /// The largest frame the tile can show, width then height in the
        /// pixels it draws: the browser scales each frame down to fit.
        frame: (u32, u32),
        /// The cells the page stands in, columns then rows, which a
        /// [`BrowserCall::Mouse`] cell is counted in.
        cells: (u16, u16),
        /// Whether view's theme is dark, which pages that offer a dark and
        /// a light look are asked to follow, or `None` while the theme's
        /// background is not known, when pages are asked nothing.
        dark: Option<bool>,
        /// The most frames a second the tile shows, or `None` for as many
        /// as the browser draws.
        fps: Option<u32>,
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
    /// Asks the page for the links, buttons and fields on screen. It
    /// answers with one [`crate::msg::Msg::BrowserHints`] carrying
    /// `generation` and `request`.
    Hints {
        /// The browser it is for.
        generation: u64,
        /// The number the answer carries back, so an answer to a request a
        /// later one replaced is told apart.
        request: u64,
    },
    /// Clicks the left button on an element hint request `request`
    /// labelled: a hint chosen by its label. The element is looked up again
    /// first, and clicked at the centre of where it stands now. One that is
    /// gone, has left the screen or is covered gets no click, and the
    /// browser answers with [`crate::msg::Msg::BrowserHintGone`].
    Click {
        /// The browser it is for.
        generation: u64,
        /// The hint request that labelled the element.
        request: u64,
        /// The element's place in that request's answer.
        element: usize,
    },
    /// Tells the browser hint mode has ended, so it lets go of what it kept
    /// for the hint request.
    HintsEnded {
        /// The browser it is for.
        generation: u64,
    },
    /// Tells pages view's theme changed to dark or light.
    Scheme {
        /// The browser it is for.
        generation: u64,
        /// Whether the theme is dark.
        dark: bool,
    },
    /// Loads the page again.
    Reload {
        /// The browser it is for.
        generation: u64,
    },
    /// Tells the browser the tile now lays its page out at `page` pixels,
    /// shows frames no larger than `frame`, over `cells` cells, and at most
    /// `fps` of them a second.
    Resize {
        /// The browser it is for.
        generation: u64,
        /// The CSS pixels the page is laid out at, width then height.
        page: (u32, u32),
        /// The largest frame the tile can show, width then height.
        frame: (u32, u32),
        /// The cells the page stands in, columns then rows.
        cells: (u16, u16),
        /// The most frames a second the tile shows, as on
        /// [`BrowserCall::Start`].
        fps: Option<u32>,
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
