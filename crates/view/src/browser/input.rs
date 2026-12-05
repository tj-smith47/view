//! view's key notation and cell coordinates as the page's input events.
//!
//! Keys are dispatched as a US keyboard would produce them: `key`, `code`
//! and `windowsVirtualKeyCode` as the protocol's `Input.dispatchKeyEvent`
//! names them, with the modifier bits it defines. A character no US key
//! types (non-ASCII, wide, emoji) is inserted as text when no modifier but
//! Shift is held, and is reported unsent otherwise.

use serde_json::{json, Map, Value};
use view_core::native::keys::{key_tokens, notation_char};

use super::cdp::{command, insert_text, Command};

/// The `modifiers` bit for Alt (`M-` and `A-`).
pub const ALT: u8 = 1;
/// The `modifiers` bit for Ctrl (`C-`).
pub const CTRL: u8 = 2;
/// The `modifiers` bit for Meta or Command (`D-`).
pub const META: u8 = 4;
/// The `modifiers` bit for Shift (`S-`).
pub const SHIFT: u8 = 8;

/// A mouse button, as `Input.dispatchMouseEvent` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MouseButton {
    /// No button, for a move.
    None,
    /// The primary button.
    Left,
    /// The wheel button.
    Middle,
    /// The secondary button.
    Right,
}

impl MouseButton {
    /// This button's bit in the held-buttons mask.
    #[must_use]
    pub fn bit(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Left => 1,
            Self::Right => 2,
            Self::Middle => 4,
        }
    }
}

/// What a mouse event reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MouseKind {
    /// A button went down.
    Pressed,
    /// A button came up.
    Released,
    /// The pointer moved.
    Moved,
}

/// The events typing `notation` sends the page, in order: each key a
/// key-down and a key-up, and an unmodified character no US key types an
/// `Input.insertText`. A `<...>` the notation does not name types its own
/// characters, as nvim reads it. A key that cannot be sent (a modified
/// character no US key types, a function key past F24) is left out and
/// listed in [`KeyEvents::unsent`], and the keys around it are still sent.
#[must_use]
pub fn key_events(notation: &str) -> KeyEvents {
    let mut out = KeyEvents::default();
    for token in key_tokens(notation) {
        match token_events(token) {
            Mapped::Keys(events) => out.commands.extend(events),
            Mapped::Literal => {
                for c in token.chars() {
                    if let Mapped::Keys(events) = char_events(c, 0) {
                        out.commands.extend(events);
                    }
                }
            }
            Mapped::Unsent => out.unsent.push(token.to_string()),
        }
    }
    out
}

/// What one token of the notation becomes.
enum Mapped {
    Keys(Vec<Command>),
    /// A name the notation does not have: its characters are typed.
    Literal,
    /// A key the notation names that no event can carry.
    Unsent,
}

/// What [`key_events`] made of a notation.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct KeyEvents {
    /// The commands to send, in order.
    pub commands: Vec<Command>,
    /// The keys that could not be sent, each as its notation token.
    pub unsent: Vec<String>,
}

/// A key as a US keyboard reports it: `key`, `code`, the Windows virtual
/// key code, and the text it types unmodified.
struct UsKey {
    key: String,
    code: &'static str,
    vk: u16,
    text: Option<String>,
    shift: bool,
}

/// The modifier prefixes of the notation and their bits. `A-` is the same
/// Alt as `M-`.
const PREFIXES: [(&str, u8); 5] = [
    ("S-", SHIFT),
    ("C-", CTRL),
    ("M-", ALT),
    ("A-", ALT),
    ("D-", META),
];

/// The named keys that type no character: name, `key`, `code`, virtual
/// key code, and the text it types (Enter's carriage return).
const NAMED: [(&str, &str, &str, u16, Option<&str>); 14] = [
    ("CR", "Enter", "Enter", 13, Some("\r")),
    ("BS", "Backspace", "Backspace", 8, None),
    ("Tab", "Tab", "Tab", 9, None),
    ("Esc", "Escape", "Escape", 27, None),
    ("Up", "ArrowUp", "ArrowUp", 38, None),
    ("Down", "ArrowDown", "ArrowDown", 40, None),
    ("Left", "ArrowLeft", "ArrowLeft", 37, None),
    ("Right", "ArrowRight", "ArrowRight", 39, None),
    ("Home", "Home", "Home", 36, None),
    ("End", "End", "End", 35, None),
    ("PageUp", "PageUp", "PageUp", 33, None),
    ("PageDown", "PageDown", "PageDown", 34, None),
    ("Del", "Delete", "Delete", 46, None),
    ("Insert", "Insert", "Insert", 45, None),
];

/// The function keys a keyboard reports a virtual key code for.
const MAX_FUNCTION_KEY: u16 = 24;

/// US punctuation: the unshifted character, its shifted one, `code` and
/// virtual key code.
const PUNCTUATION: [(char, char, &str, u16); 11] = [
    ('`', '~', "Backquote", 192),
    ('-', '_', "Minus", 189),
    ('=', '+', "Equal", 187),
    ('[', '{', "BracketLeft", 219),
    (']', '}', "BracketRight", 221),
    ('\\', '|', "Backslash", 220),
    (';', ':', "Semicolon", 186),
    ('\'', '"', "Quote", 222),
    (',', '<', "Comma", 188),
    ('.', '>', "Period", 190),
    ('/', '?', "Slash", 191),
];

/// The digits' shifted characters, `)` over 0 through `(` over 9.
const SHIFTED_DIGITS: [char; 10] = [')', '!', '@', '#', '$', '%', '^', '&', '*', '('];

/// The US key that types `c`, `None` for a character no US key types.
fn us_char(c: char) -> Option<UsKey> {
    let key = |code: &'static str, vk: u16, shift: bool| UsKey {
        key: c.to_string(),
        code,
        vk,
        text: Some(c.to_string()),
        shift,
    };
    const LETTER_CODES: [&str; 26] = [
        "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK",
        "KeyL", "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV",
        "KeyW", "KeyX", "KeyY", "KeyZ",
    ];
    const DIGIT_CODES: [&str; 10] = [
        "Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8",
        "Digit9",
    ];
    let byte = u8::try_from(c).ok()?;
    if byte.is_ascii_alphabetic() {
        let upper = byte.to_ascii_uppercase();
        let code = LETTER_CODES.get(usize::from(upper - b'A'))?;
        return Some(key(code, u16::from(upper), byte.is_ascii_uppercase()));
    }
    if byte.is_ascii_digit() {
        let code = DIGIT_CODES.get(usize::from(byte - b'0'))?;
        return Some(key(code, u16::from(byte), false));
    }
    if c == ' ' {
        return Some(key("Space", 32, false));
    }
    if let Some(at) = SHIFTED_DIGITS.iter().position(|&d| d == c) {
        let code = DIGIT_CODES.get(at)?;
        let vk = 48 + u16::try_from(at).ok()?;
        return Some(key(code, vk, true));
    }
    PUNCTUATION.iter().find_map(|&(plain, shifted, code, vk)| {
        (c == plain || c == shifted).then(|| key(code, vk, c == shifted))
    })
}

/// The named key `name` (case ignored), `None` for a name the notation
/// does not have.
fn us_named(name: &str) -> Option<UsKey> {
    if let Some(&(_, key, code, vk, text)) =
        NAMED.iter().find(|row| row.0.eq_ignore_ascii_case(name))
    {
        return Some(UsKey {
            key: key.to_string(),
            code,
            vk,
            text: text.map(String::from),
            shift: false,
        });
    }
    if let Some(c) = notation_char(&format!("<{name}>")) {
        return us_char(c);
    }
    let number: u16 = name
        .strip_prefix(['F', 'f'])
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))?
        .parse()
        .ok()?;
    if !(1..=MAX_FUNCTION_KEY).contains(&number) {
        return None;
    }
    let code = FUNCTION_CODES.get(usize::from(number - 1))?;
    Some(UsKey {
        key: (*code).to_string(),
        code,
        vk: 111 + number,
        text: None,
        shift: false,
    })
}

/// The `code` of each function key, F1 to F24.
const FUNCTION_CODES: [&str; MAX_FUNCTION_KEY as usize] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15",
    "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
];

/// The last function key nvim names; F25 and past have no key code.
const NVIM_MAX_FUNCTION_KEY: u16 = 37;

/// The macOS editing chords and the editing command each carries in
/// `Input.dispatchKeyEvent`'s `commands` field: modifier bits, `code`,
/// command.
///
/// On macOS the browser runs these chords' editing through the
/// application's key bindings, which a dispatched event never reaches, so
/// without the command the chord does nothing. The protocol defines the
/// field on every platform ("Editing commands to send with the key event
/// (e.g., 'selectAll') (default: [])."), and elsewhere none of these chords
/// has a binding of its own for the command to run twice.
const EDITING: [(u8, &str, &str); 11] = [
    (META, "KeyA", "selectAll"),
    (META, "KeyC", "copy"),
    (META, "KeyX", "cut"),
    (META, "KeyV", "paste"),
    (META, "KeyZ", "undo"),
    (META | SHIFT, "KeyZ", "redo"),
    (META, "ArrowLeft", "moveToLeftEndOfLine"),
    (META, "ArrowRight", "moveToRightEndOfLine"),
    (META, "ArrowUp", "moveToBeginningOfDocument"),
    (META, "ArrowDown", "moveToEndOfDocument"),
    (META, "Backspace", "deleteToBeginningOfLine"),
];

/// What one token of the notation becomes.
fn token_events(token: &str) -> Mapped {
    let Some((modifiers, rest)) = token
        .strip_prefix('<')
        .and_then(|t| t.strip_suffix('>'))
        .filter(|inner| !inner.is_empty())
        .map(split_modifiers)
    else {
        return match notation_char(token) {
            Some(c) => char_events(c, 0),
            None => Mapped::Literal,
        };
    };
    if let Some(c) = notation_char(rest) {
        return char_events(c, modifiers);
    }
    if let Some(us) = us_named(rest) {
        return Mapped::Keys(us_events(&us, modifiers));
    }
    let past_f24 = rest
        .strip_prefix(['F', 'f'])
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|digits| digits.parse::<u16>().ok())
        .is_some_and(|n| (MAX_FUNCTION_KEY + 1..=NVIM_MAX_FUNCTION_KEY).contains(&n));
    if past_f24 {
        Mapped::Unsent
    } else {
        Mapped::Literal
    }
}

/// The events typing `c` with `modifiers` held.
fn char_events(c: char, modifiers: u8) -> Mapped {
    let silent = modifiers & (CTRL | ALT | META) != 0;
    // nvim reads <C-A> as <C-a>: Ctrl, Alt and Meta fold a letter's case
    // unless Shift is written, and Shift with a digit or punctuation types
    // the character printed above it
    let c = if modifiers & SHIFT != 0 {
        shifted(c)
    } else if silent {
        c.to_ascii_lowercase()
    } else {
        c
    };
    match us_char(c) {
        Some(us) => Mapped::Keys(us_events(&us, modifiers)),
        None if silent => Mapped::Unsent,
        None => Mapped::Keys(vec![insert_text(&c.to_string())]),
    }
}

/// The character Shift turns `c` into on a US keyboard, `c` itself when
/// Shift changes nothing.
fn shifted(c: char) -> char {
    if let Some(digit) = c.to_digit(10) {
        return usize::try_from(digit)
            .ok()
            .and_then(|at| SHIFTED_DIGITS.get(at))
            .copied()
            .unwrap_or(c);
    }
    PUNCTUATION
        .iter()
        .find(|row| row.0 == c)
        .map_or(c.to_ascii_uppercase(), |row| row.1)
}

/// The key-down and key-up for `key` with `modifiers` held.
fn us_events(key: &UsKey, modifiers: u8) -> Vec<Command> {
    let mut modifiers = modifiers;
    let silent = modifiers & (CTRL | ALT | META) != 0;
    if key.shift {
        modifiers |= SHIFT;
    }
    let text = key.text.as_deref().filter(|_| !silent);
    let mut down = Map::new();
    down.insert(
        "type".into(),
        Value::from(if text.is_some() {
            "keyDown"
        } else {
            "rawKeyDown"
        }),
    );
    down.insert("key".into(), Value::from(key.key.as_str()));
    down.insert("code".into(), Value::from(key.code));
    down.insert("windowsVirtualKeyCode".into(), Value::from(key.vk));
    down.insert("modifiers".into(), Value::from(modifiers));
    if let Some(text) = text {
        down.insert("text".into(), Value::from(text));
        down.insert("unmodifiedText".into(), Value::from(text));
    }
    if let Some(&(_, _, editing)) = EDITING
        .iter()
        .find(|row| row.0 == modifiers && row.1 == key.code)
    {
        down.insert("commands".into(), json!([editing]));
    }
    let up = json!({
        "type": "keyUp",
        "key": key.key,
        "code": key.code,
        "windowsVirtualKeyCode": key.vk,
        "modifiers": modifiers,
    });
    vec![
        command("Input.dispatchKeyEvent", Value::Object(down)),
        command("Input.dispatchKeyEvent", up),
    ]
}

/// The modifier bits `inner` opens with (case ignored) and the key after
/// them. The last character is always the key, so `<C-->` is Ctrl with `-`.
fn split_modifiers(inner: &str) -> (u8, &str) {
    let mut bits = 0;
    let mut rest = inner;
    while rest.chars().nth(1).is_some() {
        let Some(&(_, bit)) = PREFIXES.iter().find(|(prefix, _)| {
            rest.get(..2)
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        }) else {
            break;
        };
        bits |= bit;
        rest = &rest[2..];
    }
    (bits, rest)
}

/// The CSS pixel at the centre of `cell` (column, row, from the tile's top
/// left), for cells `cell_px` device pixels wide and high drawn at `scale`
/// device pixels per CSS pixel. A cell's share of the page is fractional
/// when the page's pixels do not divide evenly by its cells. A scale that
/// is not a positive number is read as 1.
#[must_use]
pub fn css_point(cell: (u16, u16), cell_px: (f64, f64), scale: f64) -> (f64, f64) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let axis = |at: u16, px: f64| (f64::from(at) + 0.5) * px / scale;
    (axis(cell.0, cell_px.0), axis(cell.1, cell_px.1))
}

/// `Input.dispatchMouseEvent` for `kind` with `button` at the centre of
/// `cell` ([`css_point`]).
///
/// `buttons` is the mask of the buttons held as the event happens, each
/// [`MouseButton::bit`]: a press includes the button pressed, a release
/// leaves out the button released, and a move during a drag carries the
/// buttons still down with the drag's `button`. `clicks` is the press's
/// count in a run of clicks (2 for the second press of a double click) and
/// is sent with a press or a release, never with a move.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn mouse_at(
    cell: (u16, u16),
    cell_px: (f64, f64),
    scale: f64,
    button: MouseButton,
    kind: MouseKind,
    buttons: u8,
    clicks: u8,
) -> Command {
    mouse_at_point(
        css_point(cell, cell_px, scale),
        button,
        kind,
        buttons,
        clicks,
    )
}

/// `Input.dispatchMouseEvent` for `kind` with `button` at the CSS pixel
/// `point`, `buttons` and `clicks` as [`mouse_at`] reads them.
#[must_use]
pub fn mouse_at_point(
    point: (f64, f64),
    button: MouseButton,
    kind: MouseKind,
    buttons: u8,
    clicks: u8,
) -> Command {
    let (x, y) = point;
    let name = match button {
        MouseButton::None => "none",
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    };
    let mut params = json!({ "x": x, "y": y, "button": name, "buttons": buttons, "modifiers": 0 });
    let (kind, clicks) = match kind {
        MouseKind::Pressed => ("mousePressed", Some(clicks)),
        MouseKind::Released => ("mouseReleased", Some(clicks)),
        MouseKind::Moved => ("mouseMoved", None),
    };
    if let Some(fields) = params.as_object_mut() {
        fields.insert("type".into(), Value::from(kind));
        if let Some(clicks) = clicks {
            fields.insert("clickCount".into(), Value::from(clicks));
        }
    }
    command("Input.dispatchMouseEvent", params)
}

/// `Input.dispatchMouseEvent` turning the wheel over `cell` by `delta`
/// CSS pixels (x, y; a positive y scrolls the page down).
#[must_use]
pub fn wheel_at(cell: (u16, u16), cell_px: (f64, f64), scale: f64, delta: (f64, f64)) -> Command {
    let (x, y) = css_point(cell, cell_px, scale);
    let finite = |d: f64| if d.is_finite() { d } else { 0.0 };
    command(
        "Input.dispatchMouseEvent",
        json!({
            "type": "mouseWheel",
            "x": x,
            "y": y,
            "deltaX": finite(delta.0),
            "deltaY": finite(delta.1),
            "modifiers": 0,
        }),
    )
}

#[cfg(test)]
#[path = "input/tests.rs"]
mod tests;
