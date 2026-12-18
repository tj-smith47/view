//! The browser tile: the page it shows, the mode its keys are read in, the
//! frame it drew last, and which addresses it may be asked to open.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{fit_pixels, LiveFrame, ASSUMED_CELL_PX};
use crate::native::text::{cluster_width, clusters, cut_with_mark, text_width, TRUNCATION_MARK};
use crate::native::views::{Span, StyleRole};

mod hints;

pub use hints::{hint_labels, HintMark, HintTarget, PageRect, HINT_KEYS, MAX_HINTS};

/// Process-wide, so an answer for a browser a closed tile started never
/// matches the generation of the tile opened after it.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The one address outside `http` and `https` the tile opens: the empty
/// page.
pub const BLANK: &str = "about:blank";

/// The most characters of a refused address a notice repeats.
const QUOTED_CHARS: usize = 80;

/// The shortest side a page is laid out at, in CSS pixels. A smaller tile's
/// page is scaled up to it with its shape kept: a browser draws nothing for
/// a page too small to see.
pub const PAGE_MIN_SIDE: u32 = 200;

/// The most CSS pixels a page is laid out over, a 1920 by 1200 window's
/// worth. A larger tile's page is scaled down to it with its shape kept,
/// which bounds the work of drawing it; the frames sent stay capped by what
/// the tile can show.
pub const PAGE_MAX_PIXELS: u64 = 1920 * 1200;

/// The pixels a page standing in `cells` is laid out at: as wide as the
/// cells, each covering the width of `cell_px`, the terminal's own cell
/// where it reports one and [`ASSUMED_CELL_PX`] where it does not, and as
/// high as the shape of the pixels the tile draws, `drawn` a cell, gives
/// it. The page is then scaled up to [`PAGE_MIN_SIDE`] and down to
/// [`PAGE_MAX_PIXELS`] with that shape kept, and a shape too long for both
/// keeps the shorter side at [`PAGE_MIN_SIDE`] and gives up length on the
/// longer one. Nothing for a tile with no cells.
#[must_use]
pub fn page_size(cells: (u16, u16), cell_px: Option<(u32, u32)>, drawn: (u32, u32)) -> (u32, u32) {
    if cells.0 == 0 || cells.1 == 0 || drawn.0 == 0 {
        return (0, 0);
    }
    let cell = cell_px
        .filter(|&(width, height)| width > 0 && height > 0)
        .unwrap_or(ASSUMED_CELL_PX);
    let width = u64::from(cells.0) * u64::from(cell.0);
    let height = (u64::from(cells.1) * u64::from(cell.0)).saturating_mul(u64::from(drawn.1))
        / u64::from(drawn.0);
    let short = width.min(height).max(1);
    let up = |side: u64| {
        let side = if short < u64::from(PAGE_MIN_SIDE) {
            side.saturating_mul(u64::from(PAGE_MIN_SIDE)) / short
        } else {
            side
        };
        u32::try_from(side).unwrap_or(u32::MAX)
    };
    let (width, height) = fit_pixels(up(width), up(height), PAGE_MAX_PIXELS);
    let long_max = u32::try_from(PAGE_MAX_PIXELS / u64::from(PAGE_MIN_SIDE)).unwrap_or(u32::MAX);
    if width < height {
        (width.max(PAGE_MIN_SIDE), height.min(long_max))
    } else {
        (width.min(long_max), height.max(PAGE_MIN_SIDE))
    }
}

/// The `[browser]` settings the tile reads: whether it opens at all, and the
/// page it opens on when no address is given.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConfig {
    /// `[browser] enabled`.
    pub enabled: bool,
    /// `[browser] home`, already admitted by [`admit_url`].
    pub home: String,
}

impl Default for BrowserConfig {
    /// On, opening on the empty page.
    fn default() -> Self {
        Self {
            enabled: true,
            home: BLANK.to_owned(),
        }
    }
}

impl BrowserConfig {
    /// The settings from their two parts.
    #[must_use]
    pub fn new(enabled: bool, home: String) -> Self {
        Self { enabled, home }
    }
}

/// Why an address was not opened. Its [`std::fmt::Display`] is the notice a
/// person is shown.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlRefusal {
    /// Nothing was typed.
    Empty,
    /// The address carries a control character, a newline or a NUL among
    /// them.
    ControlCharacter,
    /// The address names a scheme outside `http`, `https` and
    /// `about:blank`, lowercased.
    Scheme(String),
    /// The address is no host the tile can read, as typed.
    Malformed {
        /// The address as typed.
        address: String,
        /// What is wrong with it, in words a notice can carry.
        problem: &'static str,
    },
}

impl std::fmt::Display for UrlRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(
                f,
                "The browser needs an address. Type one after the command \
                 (:View browser open https://example.org)."
            ),
            Self::ControlCharacter => write!(
                f,
                "The browser refused an address with a control character in it; type the \
                 address again."
            ),
            Self::Scheme(scheme) => write!(
                f,
                "The browser opens http, https and {BLANK} addresses, so it refused a {}: address.",
                quoted(scheme)
            ),
            Self::Malformed { address, problem } => write!(
                f,
                "The browser cannot open {}: {problem}. Write the address in full \
                 (https://host/path).",
                quoted(address)
            ),
        }
    }
}

impl std::error::Error for UrlRefusal {}

/// The problem a host the tile cannot read at all is refused with.
const NO_HOST: &str = "it names no host the browser can read";

/// The problem an address with user details before its host is refused
/// with: `user@` can dress one host as another.
const CREDENTIALS: &str = "a user name or password stands before its host";

/// The problem a host followed by a colon and nothing else is refused with.
const EMPTY_PORT: &str = "the colon after its host has no port after it";

/// The problem an IPv6 address without its brackets is refused with.
const BARE_IPV6: &str = "an IPv6 address goes in brackets ([::1]:8080)";

/// Scheme words read as the scheme they name before a colon, even where
/// only digits follow it, so `javascript:1` is refused as `javascript:`
/// and never opened as a host called `javascript`.
const SCHEME_WORDS: [&str; 18] = [
    "http",
    "https",
    "javascript",
    "vbscript",
    "file",
    "data",
    "blob",
    "about",
    "chrome",
    "chrome-extension",
    "devtools",
    "view-source",
    "filesystem",
    "mailto",
    "ftp",
    "ws",
    "wss",
    "intent",
];

/// The first [`QUOTED_CHARS`] characters of `text`, marked where cut.
fn quoted(text: &str) -> String {
    let mut out: String = text.chars().take(QUOTED_CHARS).collect();
    if text.chars().nth(QUOTED_CHARS).is_some() {
        out.push(TRUNCATION_MARK);
    }
    out
}

/// The address the tile opens for `input`, or why it opens none.
///
/// Only `http`, `https` and [`BLANK`] are admitted, the scheme matched in any
/// case and written back lowercase. A bare loopback host (`localhost`,
/// `127.0.0.1`, `[::1]`, each with any port and path) becomes `http://` and
/// the input, and any other bare host or word (`docs.rs`) `https://` and the
/// input. Any other scheme (`javascript:`, `file:`, `data:`, `chrome:`,
/// `devtools:`, `view-source:`, `blob:` and the rest) is refused, as is an
/// address with a control character anywhere in it, a host that is not one,
/// user details before its host, or an IPv6 address without its brackets.
/// A space after the host is written as `%20`.
pub fn admit_url(input: &str) -> Result<String, UrlRefusal> {
    if input.chars().any(char::is_control) {
        return Err(UrlRefusal::ControlCharacter);
    }
    let text = input.trim();
    if text.is_empty() {
        return Err(UrlRefusal::Empty);
    }
    let malformed = |problem| UrlRefusal::Malformed {
        address: text.to_owned(),
        problem,
    };
    if text.eq_ignore_ascii_case(BLANK) {
        return Ok(BLANK.to_owned());
    }
    let (scheme, rest) = match scheme_of(text) {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(UrlRefusal::Scheme(scheme));
            }
            let Some(after) = rest.strip_prefix("//") else {
                return Err(malformed(NO_HOST));
            };
            (scheme, after)
        }
        None => (String::new(), text),
    };
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = host_of(authority).map_err(malformed)?;
    let scheme = match scheme.as_str() {
        "" if is_loopback(host) => "http",
        "" => "https",
        typed => typed,
    };
    Ok(format!("{scheme}://{authority}{}", spaces_encoded(path)))
}

/// The scheme `text` starts with and what follows its colon, or `None`
/// where it starts with a host: one with a port (`intranet:8080`), with an
/// empty port (`example.com:`), with user details (`user:pass@host`), a
/// dotted name, `localhost`, or an IPv6 address. A [`SCHEME_WORDS`] word is
/// always a scheme.
fn scheme_of(text: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = text.split_once(':')?;
    let mut chars = scheme.chars();
    let named = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !named {
        return None;
    }
    if rest.starts_with("//")
        || SCHEME_WORDS
            .iter()
            .any(|word| word.eq_ignore_ascii_case(scheme))
    {
        return Some((scheme, rest));
    }
    let authority = text.split(['/', '?', '#']).next().unwrap_or_default();
    let port = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.contains('@')
        || scheme.contains('.')
        || scheme.eq_ignore_ascii_case("localhost")
        || port.bytes().all(|b| b.is_ascii_digit())
        || looks_like_ipv6(authority);
    (!host).then_some((scheme, rest))
}

/// Whether `text` is spelled as an IPv6 address: hex digits, dots and at
/// least two colons.
fn looks_like_ipv6(text: &str) -> bool {
    text.matches(':').count() >= 2
        && text
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
}

/// The host `authority`, everything between `scheme://` (or the start of a
/// bare address) and the path, names, or the problem that keeps it from
/// naming one. A host is one or more letters, digits, `-`, `.` and `_`, or
/// an IPv6 address in brackets, with an optional port of digits after a
/// colon.
fn host_of(authority: &str) -> Result<&str, &'static str> {
    if authority.contains('@') {
        return Err(CREDENTIALS);
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => {
            let (inside, after) = bracketed.split_once(']').ok_or(NO_HOST)?;
            if !looks_like_ipv6(inside) && inside != "::" {
                return Err(NO_HOST);
            }
            match after {
                "" => (inside, None),
                _ => (inside, Some(after.strip_prefix(':').ok_or(NO_HOST)?)),
            }
        }
        None => match authority.split_once(':') {
            Some((_, port)) if port.contains(':') => return Err(BARE_IPV6),
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    let readable = |c: char| c.is_alphanumeric() || matches!(c, '-' | '.' | '_');
    if host.is_empty() || (!authority.starts_with('[') && !host.chars().all(readable)) {
        return Err(NO_HOST);
    }
    match port {
        Some("") => Err(EMPTY_PORT),
        Some(port) if !port.bytes().all(|b| b.is_ascii_digit()) => Err(NO_HOST),
        _ => Ok(host),
    }
}

/// Whether `host` is this machine: `localhost`, an address in
/// `127.0.0.0/8`, or `::1`.
fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
        || host
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `path` with each whitespace character percent-encoded, so a space typed
/// in a search reaches the page as `%20`.
fn spaces_encoded(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_whitespace() {
            let mut bytes = [0; 4];
            for byte in c.encode_utf8(&mut bytes).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `c` is a Unicode format character (general category Cf): the
/// bidirectional controls, zero-width joiners and spaces, the byte-order
/// mark and the rest, each of which changes how the text around it reads
/// while taking no cell of its own.
fn is_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0xAD | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// `text` without its format characters, for painting text a page wrote.
fn shown(text: &str) -> std::borrow::Cow<'_, str> {
    if text.chars().any(is_format) {
        text.chars().filter(|&c| !is_format(c)).collect()
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// How the tile reads its keys.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowseMode {
    /// Keys are the tile's own: scroll, history, open, close.
    #[default]
    Normal,
    /// Every key goes to the page until `<Esc>`.
    Insert,
    /// Keys type an address on the tile's bottom edge, until `<CR>` opens
    /// it or `<Esc>` drops it.
    Address,
    /// A label stands over every link, button and field on screen, and
    /// keys type a label until it names one, which is clicked.
    Hints,
}

/// What one key typed in [`BrowseMode::Hints`] did.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintStep {
    /// The key began more than one label; fewer stand now.
    Narrowed,
    /// The keys typed spell in full the label of the element at this place
    /// of the page's answer.
    Chosen(usize),
    /// No label begins with the keys typed.
    Missed,
}

/// The browser tile's state on the overlay stack, in both placements.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserState {
    generation: u64,
    url: String,
    title: String,
    mode: BrowseMode,
    frame: Option<LiveFrame>,
    /// The sizes the browser was last told: the CSS pixels the page is
    /// laid out at, the largest frame the tile shows, and the cells it
    /// stands in.
    size: ((u32, u32), (u32, u32), (u16, u16)),
    /// The most frames a second the browser was last told the tile shows.
    fps: Option<u32>,
    visible: bool,
    pending: Option<char>,
    pressed: bool,
    typed: String,
    hints: Vec<hints::Hint>,
    hint_request: u64,
    hint_open: bool,
    scheme: Option<bool>,
}

impl BrowserState {
    /// A tile opening `url`, with no page reported yet.
    #[must_use]
    pub fn open(url: String) -> Self {
        Self {
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            url,
            title: String::new(),
            mode: BrowseMode::Normal,
            frame: None,
            size: ((0, 0), (0, 0), (0, 0)),
            fps: None,
            visible: true,
            pending: None,
            pressed: false,
            typed: String::new(),
            hints: Vec::new(),
            hint_request: 0,
            hint_open: false,
            scheme: None,
        }
    }

    /// The generation of the browser this tile shows.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The page's address: the one the browser last reported, or the one
    /// the tile asked for before it has reported any.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The page's title, empty before the browser has reported one.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// How the tile reads its keys.
    #[must_use]
    pub fn mode(&self) -> BrowseMode {
        self.mode
    }

    /// Sets how the tile reads its keys, and drops a key half typed, an
    /// address or a label half typed, and the hints shown. `false` when the
    /// mode was already `mode`.
    pub fn set_mode(&mut self, mode: BrowseMode) -> bool {
        self.pending = None;
        self.typed.clear();
        self.hints.clear();
        std::mem::replace(&mut self.mode, mode) != mode
    }

    /// Enters [`BrowseMode::Hints`] with no hints yet, answering the number
    /// the request for them carries. A reply carrying any other number is
    /// for a request this one replaced.
    pub fn begin_hints(&mut self) -> u64 {
        let _ = self.set_mode(BrowseMode::Hints);
        self.hint_request = self.hint_request.wrapping_add(1);
        self.hint_open = true;
        self.hint_request
    }

    /// The number the latest hint request carried.
    #[must_use]
    pub fn hint_request(&self) -> u64 {
        self.hint_request
    }

    /// Whether an answer for browser `generation` to hint request `request`
    /// is still awaited: the tile is in hint mode for that request and no
    /// answer has been taken.
    #[must_use]
    pub fn awaits_hints(&self, generation: u64, request: u64) -> bool {
        generation == self.generation
            && request == self.hint_request
            && self.mode == BrowseMode::Hints
            && self.hints.is_empty()
    }

    /// Takes the browser's answer to the hint request awaited (see
    /// [`BrowserState::awaits_hints`]): the links, buttons and fields on
    /// screen. Answers how many hints stand. A page with none the tile can
    /// draw a label for leaves hint mode.
    pub fn take_hints(&mut self, targets: Vec<HintTarget>) -> usize {
        self.hints = hints::hints(targets, self.size.0, self.size.2);
        if self.hints.is_empty() {
            let _ = self.set_mode(BrowseMode::Normal);
        }
        self.hints.len()
    }

    /// Whether hint mode has ended since the browser was last asked for
    /// hints, noting that the browser has been told. `true` once for each
    /// [`BrowserState::begin_hints`], after the mode left.
    pub fn take_ended_hints(&mut self) -> bool {
        let ended = self.hint_open && self.mode != BrowseMode::Hints;
        if ended {
            self.hint_open = false;
        }
        ended
    }

    /// Types `key` toward a label in [`BrowseMode::Hints`]. Upper case reads
    /// as lower case. The mode is left as it stands: the caller leaves it
    /// on [`HintStep::Chosen`] and [`HintStep::Missed`].
    pub fn type_hint(&mut self, key: char) -> HintStep {
        self.typed.push(key.to_ascii_lowercase());
        let typed = self.typed.as_str();
        let mut left = self
            .hints
            .iter()
            .filter(|hint| hint.label.starts_with(typed));
        match (left.next(), left.next()) {
            (None, _) => HintStep::Missed,
            (Some(hint), None) if hint.label == typed => HintStep::Chosen(hint.element),
            _ => HintStep::Narrowed,
        }
    }

    /// Takes back the last key typed toward a label. `false` when none was
    /// typed.
    pub fn erase_hint(&mut self) -> bool {
        self.typed.pop().is_some()
    }

    /// The labels to draw: each one the keys typed so far begin, placed,
    /// with what is left of it to type.
    #[must_use]
    pub fn shown_hints(&self) -> Vec<HintMark> {
        if self.mode != BrowseMode::Hints {
            return Vec::new();
        }
        self.hints
            .iter()
            .filter_map(|hint| {
                let (col, row) = hint.at;
                let rest = hint.label.strip_prefix(self.typed.as_str())?;
                Some(HintMark {
                    col,
                    row,
                    label: rest.to_owned(),
                })
            })
            .collect()
    }

    /// Whether pages were last told view's theme is dark, light, or not
    /// told at all.
    #[must_use]
    pub fn scheme(&self) -> Option<bool> {
        self.scheme
    }

    /// Notes the theme pages were told of. `false` when that is what they
    /// were last told.
    pub fn note_scheme(&mut self, dark: Option<bool>) -> bool {
        std::mem::replace(&mut self.scheme, dark) != dark
    }

    /// The address typed so far in [`BrowseMode::Address`].
    #[must_use]
    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// Edits the address being typed with one key: `<BS>` deletes the last
    /// character, `<C-u>` all of them, and a key that types a character
    /// adds it, `|` and `"` as any other. `false` for a key that changed
    /// nothing.
    pub fn edit_address(&mut self, notation: &str) -> bool {
        match notation {
            "<BS>" => self.typed.pop().is_some(),
            "<C-u>" => {
                let had = !self.typed.is_empty();
                self.typed.clear();
                had
            }
            _ => crate::native::keys::notation_char(notation)
                .map(|c| self.typed.push(c))
                .is_some(),
        }
    }

    /// Adds one pasted `text` to the address being typed, trailing
    /// whitespace dropped and each control character left inside it
    /// standing in as a space, the way the picker takes a paste.
    pub fn paste_address(&mut self, text: &str) {
        self.typed.extend(
            text.trim_end()
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c }),
        );
    }

    /// The frame the browser drew last, or `None` before it has drawn one.
    #[must_use]
    pub fn frame(&self) -> Option<&LiveFrame> {
        self.frame.as_ref()
    }

    /// Notes the address the tile asked the browser to go to, leaving hint
    /// mode.
    pub fn navigate(&mut self, url: String) {
        self.leave_hints();
        self.url = url;
    }

    /// Takes the browser's report of the page it shows when it is for this
    /// tile. `false` for a stale one, which changes nothing. A new address
    /// leaves hint mode, since the labels stand over the page before it.
    pub fn take_page(&mut self, generation: u64, url: String, title: String) -> bool {
        if generation != self.generation {
            return false;
        }
        if url != self.url {
            self.leave_hints();
        }
        self.url = url;
        self.title = title;
        true
    }

    /// Takes a frame the browser drew when it is for this tile. `false` for
    /// a stale one, which changes nothing.
    pub fn take_frame(&mut self, generation: u64, frame: LiveFrame) -> bool {
        if generation != self.generation {
            return false;
        }
        self.frame = Some(frame);
        true
    }

    /// Notes that the browser was told to lay the page out at `page`
    /// pixels and send frames no larger than `frame`, over `cells` cells.
    /// `false` when that is the size it was last told. A new size leaves
    /// hint mode, since the labels stand where the old one put them.
    pub fn note_size(&mut self, page: (u32, u32), frame: (u32, u32), cells: (u16, u16)) -> bool {
        let size = (page, frame, cells);
        let changed = std::mem::replace(&mut self.size, size) != size;
        if changed {
            self.leave_hints();
        }
        changed
    }

    /// Notes that the browser was told the tile shows at most `fps` frames
    /// a second. `false` when that is what it was last told.
    pub fn note_fps(&mut self, fps: Option<u32>) -> bool {
        std::mem::replace(&mut self.fps, fps) != fps
    }

    /// Takes the browser's word on whether it draws the page, when it is
    /// for this tile. `false` for a stale one or no change.
    pub fn take_visible(&mut self, generation: u64, visible: bool) -> bool {
        generation == self.generation && std::mem::replace(&mut self.visible, visible) != visible
    }

    /// The line the tile shows in place of a page the browser holds hidden
    /// and has drawn no frame of, `None` while it draws one.
    #[must_use]
    pub fn hidden_line(&self) -> Option<String> {
        let (width, height) = self.size.0;
        (!self.visible && self.frame.is_none()).then(|| {
            format!(
                "The browser is not drawing this page: it reports the page hidden at {width} by \
                 {height} pixels"
            )
        })
    }

    /// Leaves hint mode, when the tile is in it.
    pub fn leave_hints(&mut self) {
        if self.mode == BrowseMode::Hints {
            let _ = self.set_mode(BrowseMode::Normal);
        }
    }

    /// The first key of a two-key command typed so far: `g` of `gg`.
    #[must_use]
    pub fn pending(&self) -> Option<char> {
        self.pending
    }

    /// The first key of a two-key command typed so far, taken: `g` of `gg`.
    pub fn take_pending(&mut self) -> Option<char> {
        self.pending.take()
    }

    /// Holds `key` as the first of a two-key command.
    pub fn arm(&mut self, key: char) {
        self.pending = Some(key);
    }

    /// Whether a mouse button pressed on the page is still down.
    #[must_use]
    pub fn pressed(&self) -> bool {
        self.pressed
    }

    /// Notes whether a mouse button pressed on the page is still down.
    pub fn set_pressed(&mut self, pressed: bool) {
        self.pressed = pressed;
    }

    /// Appends the tile's title to `out`: the page's title, or its address
    /// before it has one, without the format characters a page can hide
    /// in either.
    pub fn write_title(&self, out: &mut String) {
        out.push_str(&shown(if self.title.is_empty() {
            &self.url
        } else {
            &self.title
        }));
    }

    /// The tile's bottom edge as groups of spans with `budget` cells to
    /// spare: `insert` while keys go to the page or `hints` while labels
    /// stand, then the address, cut
    /// with a mark to fit, or `open` and the end of the address being
    /// typed. Format characters are left out. Nothing comes back wider
    /// than `budget`.
    #[must_use]
    pub fn edge_groups(&self, budget: u16) -> Vec<Vec<Span>> {
        let mark = match self.mode {
            BrowseMode::Normal => None,
            BrowseMode::Insert => Some("insert"),
            BrowseMode::Address => Some("open"),
            BrowseMode::Hints => Some("hints"),
        };
        let mut groups = Vec::new();
        let mut rest = budget;
        if let Some(mark) = mark.filter(|mark| text_width(mark) <= budget) {
            groups.push(vec![Span::new(mark, StyleRole::Ruler)]);
            rest = budget.saturating_sub(text_width(mark).saturating_add(1));
        }
        let text = if self.mode == BrowseMode::Address {
            fit_tail(&shown(&self.typed), rest)
        } else {
            fit(&shown(&self.url), rest)
        };
        groups.extend(text.map(|text| vec![Span::new(text, StyleRole::File)]));
        groups
    }
}

/// `text` whole when it fits in `budget` cells, else cut with
/// [`TRUNCATION_MARK`] to fit, or `None` when not one cell of it fits.
fn fit(text: &str, budget: u16) -> Option<String> {
    let cells = text_width(text);
    if cells <= budget {
        return (cells > 0).then(|| text.to_owned());
    }
    let kept = cut_with_mark(text, budget);
    (!kept.is_empty()).then_some(kept)
}

/// The end of `text` whole when it fits in `budget` cells, else marked
/// with [`TRUNCATION_MARK`] where its start was cut, or `None` when not one
/// cell of it fits.
fn fit_tail(text: &str, budget: u16) -> Option<String> {
    if text_width(text) <= budget {
        return (!text.is_empty()).then(|| text.to_owned());
    }
    let room = budget.checked_sub(1)?;
    let mut used = 0_u16;
    let mut kept = Vec::new();
    for cluster in clusters(text).rev() {
        let cells = cluster_width(cluster);
        if used.saturating_add(cells) > room {
            break;
        }
        used = used.saturating_add(cells);
        kept.push(cluster);
    }
    (!kept.is_empty()).then(|| {
        std::iter::once(TRUNCATION_MARK.to_string())
            .chain(kept.iter().rev().map(|c| (*c).to_owned()))
            .collect()
    })
}

#[cfg(test)]
mod tests;
