//! Chrome DevTools Protocol messages over the `--remote-debugging-pipe`
//! transport: each message is one JSON object followed by a NUL byte.
//!
//! Everything read here comes from a browser rendering pages a person
//! opened, and a page controls its title, its URL and its frame bytes, so
//! every input is hostile: a message, a frame and each kept string has a
//! cap, an over-cap or malformed input is an error, and nothing here
//! panics.

use std::borrow::Cow;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};

#[path = "cdp/hints.rs"]
mod hints;
#[path = "cdp/page.rs"]
mod page;

pub use hints::{hint_targets, locate, located_rect, HINT_SCRIPT};
pub use page::{current_entry, placeholder_title};

/// The largest message [`decode`] accepts and the default cap a [`Framer`]
/// holds a partial message to: room for one frame at
/// [`MAX_FRAME_BASE64_BYTES`] and its envelope.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// The largest JPEG a screencast frame may carry once decoded.
pub const MAX_FRAME_JPEG_BYTES: usize = 8 * 1024 * 1024;

/// The largest base64 text a screencast frame may carry: exactly the
/// encoding of [`MAX_FRAME_JPEG_BYTES`], checked before anything is
/// decoded.
pub const MAX_FRAME_BASE64_BYTES: usize = MAX_FRAME_JPEG_BYTES.div_ceil(3) * 4;

/// The characters of a page title kept for display, the frame title of the
/// tile. A longer title is cut there and ends in `…`.
pub const TITLE_MAX_CHARS: usize = 200;

/// The bytes of a page URL kept, cut on a character boundary past it.
pub const URL_MAX_BYTES: usize = 64 * 1024;

/// The longest method name, session id, target id or frame id accepted.
/// Chromium's own are a few dozen bytes; a longer one is refused.
pub const MAX_NAME_BYTES: usize = 256;

/// The characters of an error reply's message, or of a parse error's text,
/// kept. A parse error can quote the page's own strings.
pub const MAX_ERROR_CHARS: usize = 512;

/// Why a message could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CdpError {
    /// A message, or a partial one a [`Framer`] holds, passed its cap.
    #[error("a browser message of {len} bytes is over the {max}-byte cap")]
    TooLarge {
        /// The bytes seen.
        len: usize,
        /// The cap.
        max: usize,
    },
    /// The bytes are not the JSON the protocol sends.
    #[error("a browser message is not valid JSON: {0}")]
    Json(String),
    /// A JSON object that is neither a reply to a command nor an event.
    #[error("a browser message is neither a reply nor an event")]
    Shape,
    /// A name or id passed [`MAX_NAME_BYTES`].
    #[error("a browser message's {field} of {len} bytes is over the {max}-byte cap")]
    FieldTooLong {
        /// Which field.
        field: &'static str,
        /// Its length in bytes.
        len: usize,
        /// The cap.
        max: usize,
    },
    /// A screencast frame's base64 text passed [`MAX_FRAME_BASE64_BYTES`].
    #[error("a screencast frame of {len} base64 bytes is over the {max}-byte cap")]
    FrameTooLarge {
        /// The base64 bytes the frame carried.
        len: usize,
        /// The cap.
        max: usize,
    },
    /// A screencast frame's data is not base64.
    #[error("a screencast frame is not valid base64")]
    Base64,
}

/// One command to send: the protocol method and its parameters.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Command {
    /// The protocol method, `Domain.method`.
    pub method: &'static str,
    /// Its parameters, a JSON object.
    pub params: Value,
}

impl Command {
    /// This command as bytes for the pipe, with `id` and, for a command
    /// aimed at an attached page, its `session`.
    #[must_use]
    pub fn encode(&self, id: u64, session: Option<&str>) -> Vec<u8> {
        encode(id, session, self.method, self.params.clone())
    }
}

/// A command as bytes for the pipe: one JSON object carrying `id`,
/// `method`, `params` and, when given, `sessionId`, followed by a NUL. JSON
/// text never holds a raw NUL, so the terminator cannot appear inside it.
#[must_use]
pub fn encode(id: u64, session: Option<&str>, method: &str, params: Value) -> Vec<u8> {
    let mut message = json!({ "id": id, "method": method, "params": params });
    if let (Some(session), Some(fields)) = (session, message.as_object_mut()) {
        fields.insert("sessionId".to_string(), Value::from(session));
    }
    let mut bytes = message.to_string().into_bytes();
    bytes.push(0);
    bytes
}

/// The envelope every message shares. Unknown fields are skipped without
/// being kept, and `result`/`params` stay unparsed text, so a message
/// costs no more memory than its own bytes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    id: Option<u64>,
    method: Option<String>,
    session_id: Option<String>,
    result: Option<Box<RawValue>>,
    error: Option<ErrorBody>,
    params: Option<Box<RawValue>>,
}

#[derive(Deserialize)]
struct ErrorBody {
    code: i64,
    #[serde(default)]
    message: String,
}

/// One message read from the browser.
#[derive(Debug)]
#[non_exhaustive]
pub enum Incoming {
    /// The reply to the command sent with `id`.
    Response {
        /// The command's id.
        id: u64,
        /// The result object, unparsed until a caller asks for a field.
        result: Box<RawValue>,
    },
    /// The command sent with `id` failed.
    Error {
        /// The command's id.
        id: u64,
        /// The protocol's error code.
        code: i64,
        /// Its message as it may be shown ([`display_url`] drops the same
        /// characters), cut at [`MAX_ERROR_CHARS`].
        message: String,
    },
    /// Something happened in the browser or in a page.
    Event {
        /// The protocol event, `Domain.event`.
        method: String,
        /// The page session it happened in, `None` for the browser itself.
        session: Option<String>,
        /// Its parameters, unparsed until [`Incoming::event`] reads them.
        params: Box<RawValue>,
    },
}

/// Reads one message: the bytes between two NULs, with or without the
/// trailing NUL.
///
/// # Errors
///
/// [`CdpError::TooLarge`] past [`MAX_MESSAGE_BYTES`], [`CdpError::Json`]
/// for bytes that are not a JSON object, [`CdpError::Shape`] for an object
/// that is neither a reply nor an event, and [`CdpError::FieldTooLong`] for
/// a method or session id past [`MAX_NAME_BYTES`].
pub fn decode(bytes: &[u8]) -> Result<Incoming, CdpError> {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(CdpError::TooLarge {
            len: bytes.len(),
            max: MAX_MESSAGE_BYTES,
        });
    }
    let envelope: Envelope = parse(bytes)?;
    let session = envelope
        .session_id
        .map(|session| bounded_name("sessionId", session))
        .transpose()?;
    match (envelope.id, envelope.method) {
        (Some(id), None) => match (envelope.result, envelope.error) {
            (Some(result), None) => Ok(Incoming::Response { id, result }),
            (None, Some(error)) => Ok(Incoming::Error {
                id,
                code: error.code,
                message: display_cut(&error.message, MAX_ERROR_CHARS),
            }),
            _ => Err(CdpError::Shape),
        },
        (None, Some(method)) => Ok(Incoming::Event {
            method: bounded_name("method", method)?,
            session,
            params: match envelope.params {
                Some(params) => params,
                None => empty_params()?,
            },
        }),
        _ => Err(CdpError::Shape),
    }
}

fn parse<'a, T: Deserialize<'a>>(text: &'a [u8]) -> Result<T, CdpError> {
    serde_json::from_slice(text)
        .map_err(|err| CdpError::Json(display_cut(&err.to_string(), MAX_ERROR_CHARS)))
}

fn parse_str<'a, T: Deserialize<'a>>(text: &'a RawValue) -> Result<T, CdpError> {
    parse(text.get().as_bytes())
}

fn empty_params() -> Result<Box<RawValue>, CdpError> {
    RawValue::from_string("{}".to_string()).map_err(|err| CdpError::Json(err.to_string()))
}

fn bounded_name(field: &'static str, name: String) -> Result<String, CdpError> {
    if name.len() > MAX_NAME_BYTES {
        return Err(CdpError::FieldTooLong {
            field,
            len: name.len(),
            max: MAX_NAME_BYTES,
        });
    }
    Ok(name)
}

/// The first `max` characters of `text` a page may show
/// ([`display_text`]): error text quotes the page's own strings and is shown
/// as it arrives.
fn display_cut(text: &str, max: usize) -> String {
    display_text(text).take(max).collect()
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn cut_bytes(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        // the cut text is kept for the page's life, and the capacity the
        // whole URL needed would stay allocated beside it
        text.shrink_to_fit();
    }
    text
}

/// Splits the bytes read from the pipe into whole messages.
///
/// A read can end anywhere, so the bytes after the last NUL are held until
/// the rest arrives. What is held, and the memory reserved for it, never
/// passes the cap: a message that
/// would is reported once as [`CdpError::TooLarge`], its bytes are dropped
/// as they arrive, and reading resumes after its NUL.
#[derive(Debug)]
pub struct Framer {
    held: Vec<u8>,
    cap: usize,
    discarding: bool,
}

impl Default for Framer {
    fn default() -> Self {
        Self::new(MAX_MESSAGE_BYTES)
    }
}

impl Framer {
    /// A framer holding at most `cap` bytes of a partial message.
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            held: Vec::new(),
            cap,
            discarding: false,
        }
    }

    /// The bytes of a partial message held now.
    #[cfg(test)]
    #[must_use]
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Takes the next read and returns every message it completed, without
    /// their NULs, in order. An empty message between two NULs is skipped.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Result<Vec<u8>, CdpError>> {
        let mut out = Vec::new();
        let mut pieces = bytes.split(|&b| b == 0).peekable();
        while let Some(piece) = pieces.next() {
            let terminated = pieces.peek().is_some();
            if self.discarding {
                if terminated {
                    self.discarding = false;
                }
                continue;
            }
            let len = self.held.len() + piece.len();
            if len > self.cap {
                out.push(Err(CdpError::TooLarge { len, max: self.cap }));
                self.held = Vec::new();
                self.discarding = !terminated;
                continue;
            }
            if len > self.held.capacity() {
                // doubling past the cap would reserve up to twice what the
                // framer may hold
                let grown = self
                    .held
                    .capacity()
                    .saturating_mul(2)
                    .max(len)
                    .min(self.cap);
                self.held.reserve_exact(grown - self.held.len());
            }
            self.held.extend_from_slice(piece);
            if terminated && !self.held.is_empty() {
                out.push(Ok(std::mem::take(&mut self.held)));
            }
        }
        out
    }
}

/// The geometry of a screencast frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct FrameMetadata {
    /// Top offset in DIP.
    pub offset_top: f64,
    /// The page's scale factor.
    pub page_scale_factor: f64,
    /// Device screen width in DIP.
    pub device_width: f64,
    /// Device screen height in DIP.
    pub device_height: f64,
    /// Horizontal scroll offset in CSS pixels.
    pub scroll_offset_x: f64,
    /// Vertical scroll offset in CSS pixels.
    pub scroll_offset_y: f64,
    /// When the frame was captured, seconds since the epoch.
    pub timestamp: Option<f64>,
}

/// One `Page.screencastFrame`, its JPEG decoded from base64.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ScreencastFrame {
    /// The page session the frame came from.
    pub session: Option<String>,
    /// The event's own `sessionId` field, which [`screencast_frame_ack`]
    /// hands back to release the next frame. It names the screencast
    /// session the frame belongs to, unrelated to [`Self::session`].
    pub ack: i64,
    /// The JPEG bytes, at most [`MAX_FRAME_JPEG_BYTES`].
    pub jpeg: Vec<u8>,
    /// The frame's geometry.
    pub metadata: FrameMetadata,
}

/// The events view acts on. The browser sends each only after the command
/// its variant names has turned it on.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// A frame of the page, sent once [`start_screencast`] runs.
    ScreencastFrame(ScreencastFrame),
    /// A frame finished navigating, sent once [`page_enable`] runs. Only
    /// the main frame (`main`) moves the tile's URL.
    FrameNavigated {
        /// The page session.
        session: Option<String>,
        /// The frame's id.
        frame_id: String,
        /// Whether it is the page's main frame.
        main: bool,
        /// Its URL as the page set it, fragment included, cut at
        /// [`URL_MAX_BYTES`];
        /// [`display_url`] gives the text to show.
        url: String,
    },
    /// A frame's URL changed without a new document (a fragment, or the
    /// history API a single-page app navigates with), sent once
    /// [`page_enable`] runs. Only the main frame's id, the one the last
    /// [`Event::FrameNavigated`] with `main` named, moves the tile's URL.
    NavigatedWithinDocument {
        /// The page session.
        session: Option<String>,
        /// The frame's id.
        frame_id: String,
        /// Its new URL as the page set it, cut at [`URL_MAX_BYTES`];
        /// [`display_url`] gives the text to show.
        url: String,
    },
    /// A target's title or URL changed, sent once [`discover_targets`]
    /// runs.
    TargetInfoChanged {
        /// The target.
        target_id: String,
        /// Its title for display ([`display_title`]), with each unpaired
        /// UTF-16 surrogate a page's script can put in it read as U+FFFD,
        /// and empty when the field is no string.
        title: String,
        /// Its URL as the page set it, cut at [`URL_MAX_BYTES`];
        /// [`display_url`] gives the text to show.
        url: String,
    },
    /// A page's renderer died: `Target.targetCrashed` once
    /// [`discover_targets`] runs, or `Inspector.targetCrashed` in a page
    /// session once [`inspector_enable`] runs there.
    TargetCrashed {
        /// The target, `None` when the page's own session reported it.
        target_id: Option<String>,
        /// The page session that reported it.
        session: Option<String>,
    },
    /// A page session ended. Sent for every session [`attach_to_target`]
    /// opened, with no command to turn it on.
    Detached {
        /// The session that ended.
        session: String,
    },
    /// A new target, sent once [`discover_targets`] runs: the page the
    /// browser opened at start, a page opened in a new tab or a popup among
    /// them, and the browser's own workers and views.
    TargetCreated {
        /// The new target.
        target_id: String,
        /// Whether it is a page: a tab or a popup, never a worker, an
        /// extension's background or the browser's own view.
        page: bool,
        /// The target whose page opened it, when one did.
        opener: Option<String>,
        /// Its URL as it stands at creation, often empty or `about:blank`
        /// until its first navigation, cut at [`URL_MAX_BYTES`].
        url: String,
    },
    /// A target is gone, sent once [`discover_targets`] runs.
    TargetDestroyed {
        /// The target.
        target_id: String,
    },
    /// The page's document finished parsing or loading
    /// (`Page.domContentEventFired` or `Page.loadEventFired`), sent once
    /// [`page_enable`] runs: its title is set by then.
    Loaded {
        /// The page session.
        session: Option<String>,
    },
    /// The browser started or stopped drawing the page, sent once
    /// [`start_screencast`] runs. No frame is sent while it is hidden.
    ScreencastVisibility {
        /// The page session.
        session: Option<String>,
        /// Whether it is drawn.
        visible: bool,
    },
}

impl Incoming {
    /// The event this message carries, `Ok(None)` for a reply or an event
    /// view does not act on.
    ///
    /// # Errors
    ///
    /// [`CdpError::Json`] for parameters missing a field the event must
    /// carry, [`CdpError::FieldTooLong`] for an id past [`MAX_NAME_BYTES`],
    /// and for a frame, [`CdpError::FrameTooLarge`] or [`CdpError::Base64`].
    pub fn event(&self) -> Result<Option<Event>, CdpError> {
        let Self::Event {
            method,
            session,
            params,
        } = self
        else {
            return Ok(None);
        };
        let session = session.clone();
        Ok(Some(match method.as_str() {
            "Page.screencastFrame" => Event::ScreencastFrame(screencast_frame(params, session)?),
            "Page.frameNavigated" => {
                let wire: FrameNavigatedWire = parse_str(params)?;
                Event::FrameNavigated {
                    session,
                    frame_id: bounded_name("frameId", wire.frame.id)?,
                    main: wire.frame.parent_id.is_none(),
                    url: cut_bytes(
                        wire.frame.url + wire.frame.url_fragment.as_deref().unwrap_or(""),
                        URL_MAX_BYTES,
                    ),
                }
            }
            "Page.navigatedWithinDocument" => {
                let wire: NavigatedWithinDocumentWire = parse_str(params)?;
                Event::NavigatedWithinDocument {
                    session,
                    frame_id: bounded_name("frameId", wire.frame_id)?,
                    url: cut_bytes(wire.url, URL_MAX_BYTES),
                }
            }
            "Target.targetInfoChanged" => {
                let wire: TargetInfoChangedWire = parse_str(params)?;
                let info = wire.target_info;
                Event::TargetInfoChanged {
                    target_id: bounded_name("targetId", info.target_id)?,
                    title: display_title(&lossy_text(&info.title)),
                    url: cut_bytes(info.url, URL_MAX_BYTES),
                }
            }
            "Target.targetCreated" => {
                let wire: TargetCreatedWire = parse_str(params)?;
                let info = wire.target_info;
                Event::TargetCreated {
                    target_id: bounded_name("targetId", info.target_id)?,
                    page: info.kind == "page",
                    opener: info
                        .opener_id
                        .map(|opener| bounded_name("openerId", opener))
                        .transpose()?,
                    url: cut_bytes(info.url, URL_MAX_BYTES),
                }
            }
            "Target.targetCrashed" => {
                let wire: TargetIdWire = parse_str(params)?;
                Event::TargetCrashed {
                    target_id: Some(bounded_name("targetId", wire.target_id)?),
                    session,
                }
            }
            "Page.domContentEventFired" | "Page.loadEventFired" => Event::Loaded { session },
            "Page.screencastVisibilityChanged" => Event::ScreencastVisibility {
                visible: page::screencast_visible(params)?,
                session,
            },
            "Inspector.targetCrashed" => Event::TargetCrashed {
                target_id: None,
                session,
            },
            "Target.detachedFromTarget" => {
                let wire: SessionIdWire = parse_str(params)?;
                Event::Detached {
                    session: bounded_name("sessionId", wire.session_id)?,
                }
            }
            "Target.targetDestroyed" => {
                let wire: TargetIdWire = parse_str(params)?;
                Event::TargetDestroyed {
                    target_id: bounded_name("targetId", wire.target_id)?,
                }
            }
            _ => return Ok(None),
        }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScreencastFrameWire<'a> {
    #[serde(borrow)]
    data: Cow<'a, str>,
    session_id: i64,
    metadata: MetadataWire,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetadataWire {
    offset_top: f64,
    page_scale_factor: f64,
    device_width: f64,
    device_height: f64,
    scroll_offset_x: f64,
    scroll_offset_y: f64,
    timestamp: Option<f64>,
}

#[derive(Deserialize)]
struct FrameNavigatedWire {
    frame: FrameWire,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameWire {
    id: String,
    parent_id: Option<String>,
    /// The document's address without its fragment.
    url: String,
    /// The fragment, `#` included, when the address has one.
    url_fragment: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NavigatedWithinDocumentWire {
    frame_id: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetInfoChangedWire {
    target_info: TargetInfoWire,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetInfoWire {
    target_id: String,
    // read unparsed so an unpaired surrogate from `document.title` cannot
    // fail the whole event and leave the tile showing the previous page's
    // title and URL
    title: Box<RawValue>,
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetCreatedWire {
    target_info: CreatedInfoWire,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedInfoWire {
    target_id: String,
    #[serde(rename = "type", default)]
    kind: String,
    opener_id: Option<String>,
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetIdWire {
    target_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIdWire {
    session_id: String,
}

/// The JSON string `raw` with each unpaired surrogate escape as U+FFFD,
/// empty when `raw` is no string.
fn lossy_text(raw: &RawValue) -> String {
    struct Lossy(String);
    struct LossyVisitor;
    impl serde::de::Visitor<'_> for LossyVisitor {
        type Value = Lossy;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a string")
        }
        fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Lossy, E> {
            Ok(Lossy(text.to_string()))
        }
        fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Lossy, E> {
            Ok(Lossy(String::from_utf8_lossy(bytes).into_owned()))
        }
    }
    impl<'de> Deserialize<'de> for Lossy {
        fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
            // serde_json hands a string's bytes over as WTF-8, an unpaired
            // surrogate included, where a `String` refuses the whole value
            de.deserialize_bytes(LossyVisitor)
        }
    }
    serde_json::from_str::<Lossy>(raw.get())
        .map(|text| text.0)
        .unwrap_or_default()
}

fn screencast_frame(
    params: &RawValue,
    session: Option<String>,
) -> Result<ScreencastFrame, CdpError> {
    let wire: ScreencastFrameWire<'_> = parse_str(params)?;
    if wire.data.len() > MAX_FRAME_BASE64_BYTES {
        return Err(CdpError::FrameTooLarge {
            len: wire.data.len(),
            max: MAX_FRAME_BASE64_BYTES,
        });
    }
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(wire.data.as_bytes())
        .map_err(|_| CdpError::Base64)?;
    let m = wire.metadata;
    Ok(ScreencastFrame {
        session,
        ack: wire.session_id,
        jpeg,
        metadata: FrameMetadata {
            offset_top: m.offset_top,
            page_scale_factor: m.page_scale_factor,
            device_width: m.device_width,
            device_height: m.device_height,
            scroll_offset_x: m.scroll_offset_x,
            scroll_offset_y: m.scroll_offset_y,
            timestamp: m.timestamp,
        },
    })
}

/// `title` as the tile shows it: the characters [`display_url`] drops are
/// dropped, and it is cut at [`TITLE_MAX_CHARS`] with `…` when longer.
#[must_use]
pub fn display_title(title: &str) -> String {
    let mut kept = display_text(title);
    let mut shown: String = kept.by_ref().take(TITLE_MAX_CHARS).collect();
    if kept.next().is_some() {
        shown.pop();
        shown.push('…');
    }
    shown
}

/// `url` as the tile shows it: the characters [`display_text`] drops are
/// dropped. The raw URL stays the one copied or navigated to. A host name
/// spelled in look-alike letters of another script is shown as written.
#[must_use]
pub fn display_url(url: &str) -> String {
    display_text(url).collect()
}

/// The characters of `text` a page may show on view's screen: every
/// character `view_core::printable::withheld` names dropped and a tab shown
/// as a space, so a page cannot move the cursor, restyle the terminal,
/// reverse the reading order or hide text behind characters that draw
/// nothing.
fn display_text(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter_map(view_core::printable::shown)
}

/// `Page.enable`, which turns on the `Page.frameNavigated` and
/// `Page.navigatedWithinDocument` events.
#[must_use]
pub fn page_enable() -> Command {
    command("Page.enable", json!({}))
}

/// `Target.setDiscoverTargets`, which turns on the
/// `Target.targetCreated`, `Target.targetInfoChanged`,
/// `Target.targetCrashed` and `Target.targetDestroyed` events.
#[must_use]
pub fn discover_targets() -> Command {
    command("Target.setDiscoverTargets", json!({ "discover": true }))
}

/// `Inspector.enable`, which turns on the `Inspector.targetCrashed` event
/// in the page session it is sent to.
#[must_use]
pub fn inspector_enable() -> Command {
    command("Inspector.enable", json!({}))
}

/// `Target.createTarget`: a new page at `url`.
#[must_use]
pub fn create_target(url: &str) -> Command {
    command("Target.createTarget", json!({ "url": url }))
}

/// `Target.attachToTarget` with `flatten`, so the page's commands and
/// events travel on this pipe tagged with the session id the reply names.
#[must_use]
pub fn attach_to_target(target_id: &str) -> Command {
    command(
        "Target.attachToTarget",
        json!({ "targetId": target_id, "flatten": true }),
    )
}

/// `Emulation.setDeviceMetricsOverride`: the page laid out at `width` by
/// `height` CSS pixels and drawn at `scale` device pixels per CSS pixel.
#[must_use]
pub fn set_device_metrics(width: u32, height: u32, scale: f64) -> Command {
    command(
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": width,
            "height": height,
            "deviceScaleFactor": usable_scale(scale),
            "mobile": false,
        }),
    )
}

/// `Target.closeTarget`: closes the page `target_id`.
#[must_use]
pub fn close_target(target_id: &str) -> Command {
    command("Target.closeTarget", json!({ "targetId": target_id }))
}

/// `Browser.close`: the browser saves its profile and exits.
#[must_use]
pub fn browser_close() -> Command {
    command("Browser.close", json!({}))
}

/// `Browser.setDownloadBehavior` denying every download.
#[must_use]
pub fn deny_downloads() -> Command {
    command("Browser.setDownloadBehavior", json!({ "behavior": "deny" }))
}

/// `Page.startScreencast`: JPEG frames at `quality` (0 to 100), no larger
/// than `max_width` by `max_height` device pixels.
#[must_use]
pub fn start_screencast(max_width: u32, max_height: u32, quality: u8) -> Command {
    command(
        "Page.startScreencast",
        json!({
            "format": "jpeg",
            "quality": quality.min(100),
            "maxWidth": max_width,
            "maxHeight": max_height,
        }),
    )
}

/// `Page.screencastFrameAck` for a frame whose event carried `ack` as its
/// `sessionId`, which releases the next frame.
#[must_use]
pub fn screencast_frame_ack(ack: i64) -> Command {
    command("Page.screencastFrameAck", json!({ "sessionId": ack }))
}

/// `Page.navigate` to `url`.
#[must_use]
pub fn navigate(url: &str) -> Command {
    command("Page.navigate", json!({ "url": url }))
}

/// `Page.reload`.
#[must_use]
pub fn reload() -> Command {
    command("Page.reload", json!({}))
}

/// `Page.getNavigationHistory`, whose reply [`history_entry`] reads.
#[must_use]
pub fn get_navigation_history() -> Command {
    command("Page.getNavigationHistory", json!({}))
}

/// `Page.navigateToHistoryEntry` to the entry `entry_id`.
#[must_use]
pub fn navigate_to_history_entry(entry_id: i64) -> Command {
    command(
        "Page.navigateToHistoryEntry",
        json!({ "entryId": entry_id }),
    )
}

/// `Input.insertText`: `text` typed into the focused element as one edit.
#[must_use]
pub fn insert_text(text: &str) -> Command {
    command("Input.insertText", json!({ "text": text }))
}

/// `Emulation.setEmulatedMedia` asking pages for `prefers-color-scheme`
/// dark or light.
#[must_use]
pub fn emulate_color_scheme(dark: bool) -> Command {
    let value = if dark { "dark" } else { "light" };
    command(
        "Emulation.setEmulatedMedia",
        json!({ "features": [{ "name": "prefers-color-scheme", "value": value }] }),
    )
}

/// `Page.createIsolatedWorld` in `frame_id`, named `world_name`. A script
/// run there sees the page's DOM through globals of its own, and none of
/// the page's JavaScript.
#[must_use]
pub fn create_isolated_world(frame_id: &str, world_name: &str) -> Command {
    command(
        "Page.createIsolatedWorld",
        json!({ "frameId": frame_id, "worldName": world_name }),
    )
}

/// `Runtime.evaluate` of `expression` in the execution context
/// `context_id`, its result returned by value, with no user gesture, no
/// promise waited on, and an error after [`EVALUATE_MS`] milliseconds.
#[must_use]
pub fn evaluate_in(context_id: i64, expression: &str) -> Command {
    command(
        "Runtime.evaluate",
        json!({
            "expression": expression,
            "contextId": context_id,
            "returnByValue": true,
            "userGesture": false,
            "timeout": EVALUATE_MS,
        }),
    )
}

/// How long a page has to run a script view evaluates in it.
pub const EVALUATE_MS: u64 = 1000;

/// The `executionContextId` of a `Page.createIsolatedWorld` reply.
#[must_use]
pub fn execution_context_id(result: &RawValue) -> Option<i64> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        execution_context_id: i64,
    }
    parse_str::<Wire>(result)
        .ok()
        .map(|wire| wire.execution_context_id)
}

/// The `targetId` of a `Target.createTarget` reply.
#[must_use]
pub fn target_id(result: &RawValue) -> Option<String> {
    let wire: TargetIdWire = parse_str(result).ok()?;
    bounded_name("targetId", wire.target_id).ok()
}

/// The `sessionId` of a `Target.attachToTarget` reply.
#[must_use]
pub fn session_id(result: &RawValue) -> Option<String> {
    let wire: SessionIdWire = parse_str(result).ok()?;
    bounded_name("sessionId", wire.session_id).ok()
}

/// The `errorText` of a `Page.navigate` reply, which names why the
/// navigation failed, or `None` for one that went ahead.
#[must_use]
pub fn navigate_error(result: &RawValue) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        error_text: Option<String>,
    }
    let wire: Wire = parse_str(result).ok()?;
    wire.error_text
        .filter(|text| !text.is_empty())
        .map(|text| display_title(&text))
}

/// The history entry `step` places from the current one in a
/// `Page.getNavigationHistory` reply (`-1` back, `1` forward), `None` past
/// either end.
#[must_use]
pub fn history_entry(result: &RawValue, step: i8) -> Option<i64> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        current_index: i64,
        entries: Vec<EntryWire>,
    }
    #[derive(Deserialize)]
    struct EntryWire {
        id: i64,
    }
    let wire: Wire = parse_str(result).ok()?;
    let at = wire.current_index.checked_add(i64::from(step))?;
    wire.entries
        .get(usize::try_from(at).ok()?)
        .map(|entry| entry.id)
}

pub(crate) fn command(method: &'static str, params: Value) -> Command {
    Command { method, params }
}

fn usable_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

#[cfg(test)]
#[path = "cdp/tests.rs"]
mod tests;
