//! Crossterm key event to nvim input notation encoding.

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use view_core::model::TermCaps;
use view_core::msg::{Key, Msg};
use view_core::native::keys::canonical_keys;

use crate::fkeys::{FunctionKeys, Lookup, Sym};

/// Encodes a crossterm [`KeyEvent`] as an nvim `nvim_input` notation string.
///
/// Plain printable characters pass through as themselves, except `<`,
/// which nvim reserves as the start of a special-key sequence and which is
/// therefore written `<lt>`. Named keys (arrows, `Enter`, `Esc`, function
/// keys, ...) map to their nvim `<Name>` form.
///
/// When `Ctrl` and/or `Alt` are held, the result is wrapped as
/// `<C-...>`, `<M-...>`, or `<C-M-...>`. `Shift` is folded into the
/// wrapper for named keys (`<C-S-CR>`) but dropped for plain characters,
/// since crossterm already reports the shifted character itself (`A`,
/// with no `SHIFT` bit on an `a`). `Super` (a kitty-protocol-only bit,
/// spelled `D-` after nvim's own `<D-...>` cmd-key notation) always wraps
/// and always keeps `Shift` explicit, since a desktop chord's Shift is
/// part of its own spelling, which the terminal has not folded into the
/// character.
///
/// `BackTab` (crossterm's dedicated code for Shift+Tab, always reachable
/// on the legacy parser on both Unix and Windows) maps to `<S-Tab>`. The
/// shift semantics are baked into that mapping already, so the `Shift`
/// wrapper is never applied a second time even if crossterm also sets the
/// `SHIFT` modifier bit alongside `BackTab`; the result is always
/// `<S-Tab>` (or `<C-S-Tab>` with `Ctrl` held too), never `<S-S-Tab>`.
///
/// Plain, unmodified space passes through as a literal `" "`, byte-identical
/// to typed input. Space held with `Ctrl` and/or `Alt` uses the named token
/// `Space` instead of embedding the raw space character, producing
/// `<C-Space>` / `<M-Space>` rather than the malformed `<C- >`.
///
/// Returns `None` for key data view does not forward to nvim: key-release
/// events (only reported when a terminal's keyboard-enhancement protocol
/// is enabled) and key codes with no nvim input equivalent, such as media
/// keys and bare modifier keys.
///
/// A `Ctrl` chord is named after the character nvim names it after, which
/// for six of them is not the one the terminal reported
/// ([`nvim_control_char`]). Events crossterm's own parser produced go
/// through [`encode_terminal_key`] instead, which repairs one more
/// disagreement this cannot see from the event alone.
///
/// `view-oracle`'s compat harness (`crates/view-oracle/src/compat.rs`'s
/// `resolve_key_token`) maintains its own independent, hardcoded inverse of
/// this table to type notation into a pty as real keypress bytes;
/// dependency direction keeps the two crates from sharing the table
/// directly, so a change here that is not mirrored there would silently
/// desync what a compat scenario types from what this encoder actually
/// forwards, undetected by either crate's own tests.
#[must_use]
pub(crate) fn encode_key(ev: &KeyEvent) -> Option<String> {
    spell_key(ev, false)
}

/// [`encode_key`], with the `Shift` on a plain character spelled out when
/// `keep_shift` is set.
fn spell_key(ev: &KeyEvent, keep_shift: bool) -> Option<String> {
    if ev.kind == KeyEventKind::Release {
        return None;
    }

    let code = match ev.code {
        KeyCode::Char(c) if ev.modifiers.contains(KeyModifiers::CONTROL) => {
            KeyCode::Char(nvim_control_char(c))
        }
        code => code,
    };
    let (mut bare, always_bracketed) = key_token(code)?;
    let is_plain_char = matches!(code, KeyCode::Char(c) if c != '<');
    // BackTab already means Shift+Tab; some terminals additionally set the
    // SHIFT bit on the event, which would otherwise double up the prefix.
    let shift_baked_in = matches!(ev.code, KeyCode::BackTab);

    // While Super is held, kitty_key stops folding a shifted char into
    // itself (a desktop chord's Shift is part of its own spelling), so the
    // Shift bit needs spelling out here even for a plain character.
    let super_held = ev.modifiers.contains(KeyModifiers::SUPER);

    let prefix = modifier_prefix(
        ev.modifiers,
        shift_baked_in
            || ((!is_plain_char || super_held || keep_shift)
                && ev.modifiers.contains(KeyModifiers::SHIFT)),
    );

    let wrap = always_bracketed || !prefix.is_empty();
    // Space has no dedicated KeyCode; it arrives as Char(' '). Unmodified it
    // must stay a literal space for byte-identical typing, but once wrapped
    // in a modifier prefix the raw space would render as the malformed
    // "<C- >", so swap in the named token only in the wrapped case.
    if wrap && code == KeyCode::Char(' ') {
        bare = "Space".to_string();
    }

    Some(if wrap {
        format!("<{prefix}{bare}>")
    } else {
        bare
    })
}

/// The `C-S-M-D-` part of a key's name, in nvim's order, with the Shift
/// spelled only where `shift` says so.
fn modifier_prefix(mods: KeyModifiers, shift: bool) -> String {
    [
        (mods.contains(KeyModifiers::CONTROL), "C-"),
        (shift, "S-"),
        (mods.contains(KeyModifiers::ALT), "M-"),
        (mods.contains(KeyModifiers::SUPER), "D-"),
    ]
    .into_iter()
    .filter_map(|(held, part)| held.then_some(part))
    .collect()
}

/// Translates raw bytes read during the startup capability probe (before
/// the real input reader -- the runtime loop's inline drain on unix, the
/// dedicated input thread elsewhere -- exists) into nvim input notation
/// strings, so [`Term::init`](crate::terminal::Term::init)'s
/// caller can forward anything the user typed at spawn instead of losing
/// it (see [`tiers::detect`](crate::tiers::detect) for how this residue is
/// separated from the probe's own capability replies).
///
/// The same decoder the runtime loop's own drain uses, entered here with
/// the terminal already drained to `EAGAIN`: what it holds is what the
/// probe's window caught, and there is no later read to resolve a run left
/// half-arrived, so this entry point forces one rather than waiting.
/// Printable ASCII passes through as literal characters (matching
/// `encode_key`'s plain-char case, including `<` becoming `<lt>`);
/// `\r` maps to `<CR>`, `\t` to `<Tab>`, `0x7f` to `<BS>`, and the
/// remaining C0 controls to the `<C-...>` chord they spell -- `\n`
/// included, because the terminal is in raw mode and `Enter` sends `\r`
/// there (`plain_key`). A run of continuous non-ASCII bytes (`0x80..`) is
/// decoded as one UTF-8 str and forwarded char-by-char if valid, dropped
/// if not (a mid-codepoint chunk boundary can produce invalid UTF-8 here,
/// and guessing at a replacement is worse than dropping a still-rare
/// case).
///
/// `ESC` immediately followed by `[` or `O` opens a CSI or SS3 sequence --
/// an arrow, a function key, a keypad key, a keyboard-protocol report (SS3
/// is what a DECCKM application-cursor mode inherited from the spawning
/// shell encodes arrows as, e.g. `ESC O A` for Up). One the tables below
/// name decodes into the key it is, through the same `encode_key` every
/// keystroke after startup goes through.
///
/// One they do not is consumed whole and typed as nothing: the bytes it
/// had accumulated are dropped and the read goes on from the one after
/// them. Typing `<lt>0;24;10M` out of an SGR mouse report is nine
/// keystrokes nobody pressed, and `h` out of `ESC [ h` is a `dd` waiting
/// to happen; the keys behind the run are the user's either way and
/// survive either way.
///
/// A string sequence (`ESC P`, `ESC ]`, `ESC ^`, `ESC _`, `ESC X`) is a
/// report too and is consumed through its terminator -- but only once the
/// terminator has arrived: those same two bytes are Alt+Shift+P and
/// Alt+`]`, which cannot be held back waiting for a string that may never
/// come.
///
/// A sequence whose final byte has not arrived is unfinished rather than
/// unknown, and the difference is a whole keystroke: dropped now, its tail
/// arrives alone in the next read and types an arrow's `A` into the buffer.
/// `decode_residue` reports the length of such a tail so a caller that
/// can wait for the rest does; this one has no read left to wait for and
/// so reads it as the chord its bytes spell -- `<M-[>` for a run that
/// stopped after its introducer, the same reading the engine's own timer
/// arrives at. A bracketed paste is the exception, dropped rather than
/// forced, because its payload would otherwise be typed as commands.
///
/// `ESC` and one key in the same run are Alt and that key -- for a
/// multi-byte character as much as for a printable ASCII one, and for a
/// whole sequence as much as for a single byte, so `ESC ESC` is `<M-Esc>`
/// and `ESC ESC [ A` is `<M-Up>`. A lone trailing `ESC` is the Escape key,
/// which is what it becomes once nothing can arrive behind it.
///
/// `registered` is the keys the session registers in nvim, as
/// [`registered_keys`] writes them, which a kitty report may reach by its
/// base-layout key (see `kitty_notation`).
#[must_use]
pub fn encode_residue_bytes(residue: &[u8], registered: &[String]) -> Vec<String> {
    decode_residue_forced(residue, registered)
        .into_iter()
        .filter_map(|msg| match msg {
            Msg::Key(key) => Some(key.notation),
            // a paste has no notation: handed to `nvim_input` its text
            // would run as normal-mode commands. Only a caller holding the
            // message channel can deliver one
            _ => None,
        })
        .collect()
}

/// What one run of residue bytes decodes to.
pub(crate) struct ResidueDecode {
    /// The messages the run's complete bytes represent, in wire order.
    pub(crate) msgs: Vec<Msg>,
    /// How many bytes at the end of the run are the opening of a sequence
    /// whose final byte -- or, for a bracketed paste, whose closer -- has
    /// not arrived. Zero unless the run ends mid-sequence.
    ///
    /// A caller that runs out of time with one of these in hand drops it,
    /// and for a paste that means the whole paste rather than part of it:
    /// half a paste delivered is text truncated silently, and the bytes
    /// behind the cut reach the next reader as literal keys, which in
    /// normal mode are commands. Losing it whole is the answer that cannot
    /// corrupt a buffer.
    // read by the unix descriptor loop, which is the only reader that can
    // run out of time holding a partial sequence
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) unfinished: usize,
    /// Whether the unfinished tail is an answer through tmux that the read
    /// cut ([`decode_residue_through_tmux`]), and then whether its head is
    /// whole, which no keyboard writes. `None` for any other tail.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) cut_answer: Option<bool>,
    /// Whether the run held an answer to a status question, which types
    /// nothing.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) status_answered: bool,
}

/// [`encode_residue_bytes`]'s decode, in full: the messages and the tail
/// that only the bytes still in flight can resolve.
// read by the unix descriptor loop alone
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn decode_residue(residue: &[u8], registered: &[String]) -> ResidueDecode {
    decode_residue_under(residue, registered, crate::fkeys::installed())
}

/// [`decode_residue`] for a session whose probe sent graphics queries
/// wrapped for tmux, which holds `caps`. An answer to either is taken
/// wherever it stands between keys: it is folded onto `caps`, the upgrade is
/// one of the messages where it changed them, and the answer types nothing.
/// Inside a bracketed paste the same bytes are pasted text.
///
/// The terminal writes an answer whole, so each `ESC` in front of one is a
/// key of its own, read as it is once its key timeout has passed. An answer
/// the read cut is the unfinished tail, with every byte behind it.
// read by the unix descriptor loop alone
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn decode_residue_through_tmux(
    residue: &[u8],
    registered: &[String],
    caps: &mut TermCaps,
) -> ResidueDecode {
    decode(residue, registered, crate::fkeys::installed(), Some(caps))
}

/// [`decode_residue`] with the function keys of a given terminal type.
pub(crate) fn decode_residue_under(
    residue: &[u8],
    registered: &[String],
    fkeys: &FunctionKeys,
) -> ResidueDecode {
    decode(residue, registered, fkeys, None)
}

/// What stands at an `ESC` of the top-level pass in a session that reads
/// answers through tmux.
enum AtEscape {
    /// A key, for the key decoder.
    Key,
    /// This many bytes are accounted for: an answer, or the escapes typed
    /// in front of one.
    Past(usize),
    /// An answer the read cut, and whether its head is whole.
    Cut(bool),
}

/// Reads `run`, which opens with `ESC`, for an answer through tmux, folding
/// a whole one onto `caps`.
fn answer_through_tmux(run: &[u8], caps: &mut TermCaps, msgs: &mut Vec<Msg>) -> AtEscape {
    use crate::tiers::TmuxAnswer;
    let escapes = run.iter().take_while(|&&byte| byte == 0x1b).count() - 1;
    match crate::tiers::tmux_answer(&run[escapes..]) {
        TmuxAnswer::No => AtEscape::Key,
        _ if escapes > 0 => {
            let alt = if escapes > 1 {
                KeyModifiers::ALT
            } else {
                KeyModifiers::NONE
            };
            msgs.extend(forced_key(KeyCode::Esc, alt));
            AtEscape::Past(escapes)
        }
        TmuxAnswer::Whole(len) => {
            let upgraded = crate::tiers::tmux_answer_upgraded(&run[..len], *caps);
            if upgraded != *caps {
                *caps = upgraded;
                msgs.push(Msg::CapsAnsweredLate(upgraded));
            }
            AtEscape::Past(len)
        }
        TmuxAnswer::Cut { head } => AtEscape::Cut(head),
    }
}

/// The decode behind [`decode_residue_under`] and
/// [`decode_residue_through_tmux`]: `answers` holds the capabilities of a
/// session that reads answers through tmux, and is `None` for any other.
fn decode(
    residue: &[u8],
    registered: &[String],
    fkeys: &FunctionKeys,
    mut answers: Option<&mut TermCaps>,
) -> ResidueDecode {
    let mut msgs = Vec::new();
    let mut status_answered = false;
    let mut i = 0;
    while i < residue.len() {
        match residue[i] {
            0x1b => {
                let run = &residue[i..];
                if let Some(len) = crate::tiers::da1_answer_len(run) {
                    status_answered = true;
                    i += len;
                    continue;
                }
                let at = match answers.as_deref_mut() {
                    Some(caps) => answer_through_tmux(run, caps, &mut msgs),
                    None => AtEscape::Key,
                };
                match at {
                    AtEscape::Key => {}
                    AtEscape::Past(len) => {
                        i += len;
                        continue;
                    }
                    AtEscape::Cut(head) => {
                        return ResidueDecode {
                            msgs,
                            unfinished: residue.len() - i,
                            cut_answer: Some(head),
                            status_answered,
                        }
                    }
                }
                match escape_run(run, KeyModifiers::NONE, registered, fkeys) {
                    Escape::Decoded { len, msg } => {
                        msgs.extend(msg);
                        i += len;
                    }
                    Escape::Unknown { len } => i += len,
                    Escape::Unfinished => {
                        return ResidueDecode {
                            msgs,
                            unfinished: residue.len() - i,
                            cut_answer: None,
                            status_answered,
                        }
                    }
                }
            }
            b if b >= 0x80 => match utf8_char(&residue[i..]) {
                Utf8::Char(decoded, len) => {
                    msgs.push(key_msg(decoded.to_string()));
                    i += len;
                }
                Utf8::Unfinished => {
                    return ResidueDecode {
                        msgs,
                        unfinished: residue.len() - i,
                        cut_answer: None,
                        status_answered,
                    }
                }
                Utf8::Invalid => i += 1,
            },
            byte => {
                if let Escape::Decoded { msg, .. } = control_byte(byte, KeyModifiers::NONE, fkeys) {
                    msgs.extend(msg);
                }
                i += 1;
            }
        }
    }
    ResidueDecode {
        msgs,
        unfinished: 0,
        cut_answer: None,
        status_answered,
    }
}

/// [`decode_residue`]'s answer for a run whose escape timeout has expired:
/// the engine waits `ttimeoutlen` for the rest of a key code and then
/// reads what it has as an Alt chord over the byte that never became a
/// sequence (`tui/input.c` handing the run to termkey forced,
/// `driver-csi.c`'s `peekkey_csi` and `termkey.c`'s `peekkey_simple`), so
/// `ESC [` is `<M-[>` and `ESC O` is `<M-O>`, with the parameters behind
/// an unfinished introducer typed as the characters they are. An `ESC`
/// with nothing behind it is the Escape key; the `ESC`s in front of it are
/// Alt, so `ESC ESC` is `<M-Esc>`.
///
/// Only an escape run is flushed this way. A character or a bracketed
/// paste cut in half by a read boundary is dropped instead, which is
/// [`ResidueDecode::unfinished`]'s own rule for a caller that has run out
/// of reads: half a paste typed into a buffer runs its body as normal-mode
/// commands, and the lead byte of a half-arrived character read as Latin-1
/// is a key nobody pressed. What the `ESC`s in front of either spell is
/// still delivered, so `ESC` and half an `e-acute` is `<Esc>`. termkey's
/// own forced pass eats the fragment the same way and emits its invalid
/// codepoint for it; dropping it is what this decoder does with every
/// byte run no character encodes ([`Utf8::Invalid`]).
pub(crate) fn decode_residue_forced(residue: &[u8], registered: &[String]) -> Vec<Msg> {
    decode_residue_forced_under(residue, registered, crate::fkeys::installed())
}

/// [`decode_residue_forced`] with the function keys of a given terminal
/// type.
pub(crate) fn decode_residue_forced_under(
    residue: &[u8],
    registered: &[String],
    fkeys: &FunctionKeys,
) -> Vec<Msg> {
    let decoded = decode_residue_under(residue, registered, fkeys);
    let mut msgs = decoded.msgs;
    let held = &residue[residue.len() - decoded.unfinished..];
    if !forceable(held) {
        return msgs;
    }
    // termkey's terminfo driver gives way on a forced read to the drivers
    // behind it, so a run the table holds as part of a longer key string
    // is read as though the table had none (`ESC [ [` under `linux`)
    let untabled = decode_residue_under(held, registered, &FunctionKeys::default());
    if untabled.unfinished < held.len() {
        msgs.extend(untabled.msgs);
        let rest = &held[held.len() - untabled.unfinished..];
        msgs.extend(decode_residue_forced_under(rest, registered, fkeys));
        return msgs;
    }
    // every leading `ESC` but the last is Alt over what follows, which is
    // how the engine's own reader composes the chord -- and why a run of
    // nothing but escapes collapses to one chord rather than to a key per
    // byte
    let opened = held.iter().take_while(|&&byte| byte == 0x1b).count();
    let alt = if opened > 1 {
        KeyModifiers::ALT
    } else {
        KeyModifiers::NONE
    };
    match held.get(opened) {
        Some(&byte) if byte.is_ascii() => {
            msgs.extend(forced_key(
                KeyCode::Char(char::from(byte)),
                KeyModifiers::ALT,
            ));
            msgs.extend(decode_residue_under(&held[opened + 1..], registered, fkeys).msgs);
        }
        // nothing behind the escapes, or a character the read cut in half:
        // `char::from(u8)` is Latin-1, so forcing the lead byte of a
        // multi-byte character types one nobody pressed
        _ => msgs.extend(forced_key(KeyCode::Esc, alt)),
    }
    msgs
}

/// One key of a forced run, or nothing when nvim has no notation for it.
fn forced_key(code: KeyCode, mods: KeyModifiers) -> Option<Msg> {
    encode_key(&KeyEvent::new(code, mods)).map(key_msg)
}

/// Whether an unfinished tail is one an escape timeout may flush.
///
/// A bracketed paste is the exception: its closer arrives when the pasted
/// text ends, which no keystroke timeout bounds, and flushing one would
/// type the pasted body into the buffer as normal-mode commands. The
/// opener is what identifies it, so a read cut off inside those six bytes
/// is flushed like any other run -- nvim reads that boundary the same way,
/// and a terminal writes the opener whole. `ESC`s in front of an opener do
/// not hide it: they fold over a key, never over a paste.
pub(crate) fn forceable(held: &[u8]) -> bool {
    let opened = held.iter().take_while(|&&byte| byte == 0x1b).count();
    // the escapes folding over a run do not hide what it is: an unfinished
    // paste behind one is still a paste
    opened > 0 && !held[opened - 1..].starts_with(PASTE_OPEN)
}

/// `ESC [` and `ESC O`: the two bytes a sequence opens with, and where
/// its parameters start.
const ESCAPE_INTRODUCER_LEN: usize = 2;

/// The bracketed-paste parameters and closer, as the terminal writes them
/// around pasted text once `EnableBracketedPaste` is in force -- which it
/// is from the moment view enters the alternate screen, before the
/// capability probe has finished.
const PASTE_OPEN_PARAMS: &[u8] = b"200";

/// The spec's string terminator. `BEL` is the other one terminals write,
/// and both end a report here for the same reason they do in the
/// capability probe's own scan.
const STRING_TERMINATOR: &[u8] = b"\x1b\\";
const PASTE_OPEN: &[u8] = b"\x1b[200~";
const PASTE_CLOSE: &[u8] = b"\x1b[201~";

/// How the residue decoder reads one `ESC [` / `ESC O` run.
enum Escape {
    /// A complete sequence `len` bytes long, and the message it is (`None`
    /// for one with no nvim equivalent, which is consumed all the same).
    Decoded { len: usize, msg: Option<Msg> },
    /// Complete, and nothing this decoder's tables name: `len` bytes that
    /// type nothing, the reading crossterm takes of the same run.
    Unknown { len: usize },
    /// Its final byte, or its paste closer, has not arrived.
    Unfinished,
}

/// One `ESC` run, whatever kind it is, with the modifiers the `ESC`s in
/// front of it have already spelled.
///
/// `held` is how an Alt chord composes: the terminal writes one for every
/// key it can, and `ESC` in front of any of those runs is Alt held over
/// whatever the rest of it decodes to.
///
/// A run the terminal type names a function key comes first, as nvim's
/// terminfo driver comes before its CSI one.
fn escape_run(
    run: &[u8],
    held: KeyModifiers,
    registered: &[String],
    fkeys: &FunctionKeys,
) -> Escape {
    if let Some(len) = string_sequence_len(run) {
        return Escape::Unknown { len };
    }
    match fkeys.lookup(run) {
        Some(Lookup::Key { len, key }) => term_key(len, key.sym, key.mods | held),
        Some(Lookup::Partial) => Escape::Unfinished,
        None if matches!(run.get(1), Some(&b'[') | Some(&b'O')) => {
            escape_sequence(run, held, registered)
        }
        None => alt_key(run, held, registered, fkeys),
    }
}

fn escape_sequence(run: &[u8], held: KeyModifiers, registered: &[String]) -> Escape {
    if run.get(1) == Some(&b'O') {
        // SS3 is exactly three bytes: introducer and one final
        let Some(&final_byte) = run.get(2) else {
            return Escape::Unfinished;
        };
        return match ss3_key(final_byte) {
            Some(sym) => term_key(3, sym, held),
            // termkey reads an SS3 it has no key for as Alt+O, and the
            // byte behind it as a key of its own
            None => decoded(2, KeyCode::Char('O'), held | KeyModifiers::ALT),
        };
    }
    csi_sequence(run, held, registered)
}

fn csi_sequence(run: &[u8], held: KeyModifiers, registered: &[String]) -> Escape {
    let mut at = ESCAPE_INTRODUCER_LEN;
    // parameter and intermediate bytes both precede the final byte, and
    // neither can be mistaken for it: the ranges do not overlap
    while run.get(at).is_some_and(|byte| (0x20..=0x3f).contains(byte)) {
        at += 1;
    }
    let Some(&final_byte) = run.get(at) else {
        return Escape::Unfinished;
    };
    let params = &run[ESCAPE_INTRODUCER_LEN..at];
    let len = at + 1;
    if final_byte == b'~' && params == PASTE_OPEN_PARAMS {
        return paste(run, len);
    }
    // the focus reports view asks for, read ahead of the key table so
    // neither is taken as an Escape and a letter
    if matches!(final_byte, b'I' | b'O') && params.is_empty() && held.is_empty() {
        let msg = if final_byte == b'I' {
            Msg::FocusGained
        } else {
            Msg::FocusLost
        };
        return Escape::Decoded {
            len,
            msg: Some(msg),
        };
    }
    let fields = param_fields(params);
    let modifier = modifiers(field(&fields, 1)) | held;
    let unnamed = Escape::Unknown { len };
    // as written, since an empty field and a `0` both parse to 0
    let codepoint = params
        .split(|&byte| byte == b';')
        .next()
        .unwrap_or_default();
    match final_byte {
        // termkey's names for the VT220's Find and Select keys, which an
        // entry that names Home and End `CSI 1 ~` and `CSI 4 ~` has
        // already taken above
        b'~' if matches!(field(&fields, 0), Some(1 | 4)) && fields.len() <= 2 => {
            let name = if field(&fields, 0) == Some(1) {
                "Find"
            } else {
                "Select"
            };
            term_key(len, Sym::Named(name), modifier)
        }
        b'~' => match tilde_key(&fields) {
            Some((code, mods)) => decoded(len, code, mods | held),
            None => unnamed,
        },
        // an empty codepoint field, which nvim reads as -1 and types as
        // U+00FF. With no field at all nvim reads the codepoint from a slot
        // the key before it left set, so the same bytes crash it after one
        // key and type `ÿ` after another, and view reads them as the empty
        // field
        b'u' if codepoint.is_empty() && modifier.is_empty() => {
            decoded(len, KeyCode::Char('\u{ff}'), modifier)
        }
        // nvim keeps a Shift on both of these apart from the key
        b'u' if codepoint.is_empty() => term_key(len, Sym::Named("\u{ff}"), modifier),
        // a codepoint of 0, which nvim reads as Ctrl+Space
        b'u' if codepoint.iter().all(|&byte| byte == b'0') => {
            term_key(len, Sym::Named("Space"), modifier | KeyModifiers::CONTROL)
        }
        // the kitty keyboard protocol's own form, which a terminal keeps
        // speaking for as long as some earlier process left it pushed. Its
        // modifier field carries the event type as a sub-parameter, and a
        // release is not a keypress
        b'u' => match kitty_notation(&fields, held, registered) {
            Some(notation) => Escape::Decoded {
                len,
                msg: notation.map(key_msg),
            },
            None => unnamed,
        },
        // read under an `ESC` in front of it, nvim types that `ESC` as the
        // Escape key and drops the report all the same
        b'I' | b'O' if fields.is_empty() && held.contains(KeyModifiers::ALT) => {
            escape_key(len, held.difference(KeyModifiers::ALT))
        }
        // a focus report under some other held modifier, which typed
        // through would insert at the line start or open a line above
        b'I' | b'O' if fields.is_empty() => Escape::Decoded { len, msg: None },
        // `CSI R` is a cursor-position report in every form a terminal
        // sends one unasked, and crossterm names none of those a key: bare
        // it is an error there, typing nothing, and with a row and column
        // it is the report. Two spellings are F3. One is the modifier form
        // `CSI ; m R`, whose first parameter no position report leaves
        // empty. Read off the bytes rather than the parsed fields: a field
        // that is missing and a field that is a literal `0` both parse to
        // 0, and `CSI 0 R` is a report crossterm types nothing from. The
        // other is xterm's and tmux's `CSI 1 ; m R`, the same bytes as a
        // report from row 1: view asks for a position only inside the
        // capability probe, which consumes its own answer, so behind it
        // these are keys
        b'R' if params.starts_with(b";") => decoded(len, KeyCode::F(3), modifier),
        b'R' if params.starts_with(b"1;")
            && fields.len() == 2
            && matches!(field(&fields, 1), Some(2..=16)) =>
        {
            decoded(len, KeyCode::F(3), modifier)
        }
        b'R' => Escape::Decoded { len, msg: None },
        // X10 reports press and release alike with `M`, so a bare `CSI m`
        // is no report, and termkey types nothing for it
        b'm' if params.is_empty() => Escape::Decoded { len, msg: None },
        b'M' | b'm' => mouse_report(run, params, final_byte, len),
        _ => match cursor_key(final_byte) {
            Some(code) => decoded(len, code, modifier),
            None => unnamed,
        },
    }
}

/// The three mouse encodings a terminal answers `EnableMouseCapture` with,
/// as the [`Msg::Mouse`] each is, or the sequence it still is when the
/// button spells no button this vocabulary has.
///
/// `?1006h` (SGR) is what a modern terminal takes, and it is the only one
/// of the three that can spell a release: its parameters open with `<` and
/// its final byte is lowercase for a release, uppercase for a press. A
/// terminal that took `?1015h` instead answers in rxvt's form, the same
/// parameters without the `<` and with the button biased by 32; one that
/// took neither answers X10's, where the button and both coordinates are
/// three raw bytes behind the final rather than parameters at all -- which
/// is why that form is the one that can be cut short by the end of a read.
///
/// Both coordinates are one-based on the wire and zero-based in every
/// consumer, and a terminal that reports a zero saturates rather than
/// wrapping to the far edge of the screen.
fn mouse_report(run: &[u8], params: &[u8], final_byte: u8, len: usize) -> Escape {
    if params.is_empty() {
        let Some(report) = run.get(len..len + X10_REPORT_LEN) else {
            return Escape::Unfinished;
        };
        return mouse_decoded(
            len + X10_REPORT_LEN,
            report[0].wrapping_sub(X10_BIAS),
            u16::from(report[1].wrapping_sub(X10_BIAS)),
            u16::from(report[2].wrapping_sub(X10_BIAS)),
            final_byte,
        );
    }
    let sgr = params.first() == Some(&b'<');
    let fields = param_fields(if sgr { &params[1..] } else { params });
    let (Some(button), Some(column), Some(row)) =
        (field(&fields, 0), field(&fields, 1), field(&fields, 2))
    else {
        return Escape::Unknown { len };
    };
    let Ok(button) = u8::try_from(button) else {
        return Escape::Unknown { len };
    };
    mouse_decoded(
        len,
        if sgr {
            button
        } else {
            button.wrapping_sub(X10_BIAS)
        },
        saturate_u16(column),
        saturate_u16(row),
        final_byte,
    )
}

/// X10's three-byte report and the offset every one of its fields carries,
/// so a coordinate stays a printable byte.
const X10_REPORT_LEN: usize = 3;
const X10_BIAS: u8 = 32;

/// One decoded mouse report as the message it is, with the one-based wire
/// coordinates brought down to the zero-based cell the rest of view counts
/// in.
fn mouse_decoded(len: usize, button: u8, column: u16, row: u16, final_byte: u8) -> Escape {
    let Some((kind, modifiers)) = mouse_kind(button) else {
        return Escape::Unknown { len };
    };
    // only SGR distinguishes a release, and it does it with the case of the
    // final byte rather than in the button field: the other two forms
    // report every release as button 3 and cannot say which button it was
    let kind = match (final_byte, kind) {
        (b'm', MouseEventKind::Down(button)) => MouseEventKind::Up(button),
        (_, kind) => kind,
    };
    Escape::Decoded {
        len,
        msg: Some(Msg::Mouse(crate::mouse::encode_mouse(&MouseEvent {
            kind,
            column: column.saturating_sub(1),
            row: row.saturating_sub(1),
            modifiers,
        }))),
    }
}

/// The button field of a mouse report, split into the event it describes
/// and the modifiers held while it happened. `None` for a button no nvim
/// action names -- the report is consumed either way, never typed.
fn mouse_kind(button: u8) -> Option<(MouseEventKind, KeyModifiers)> {
    // the button number is split across two ranges of the same field: the
    // low pair, and the two high bits a terminal reports the extra buttons
    // (wheel and beyond) in
    let number = (button & 0b0000_0011) | ((button & 0b1100_0000) >> 4);
    let dragging = button & 0b0010_0000 != 0;
    let kind = match (number, dragging) {
        (0, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false) => MouseEventKind::Down(MouseButton::Right),
        (0, true) => MouseEventKind::Drag(MouseButton::Left),
        (1, true) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true) => MouseEventKind::Drag(MouseButton::Right),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (3..=5, true) => MouseEventKind::Moved,
        (4, false) => MouseEventKind::ScrollUp,
        (5, false) => MouseEventKind::ScrollDown,
        (6, false) => MouseEventKind::ScrollLeft,
        (7, false) => MouseEventKind::ScrollRight,
        _ => return None,
    };
    let mut modifiers = KeyModifiers::empty();
    if button & 0b0000_0100 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if button & 0b0000_1000 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if button & 0b0001_0000 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    Some((kind, modifiers))
}

/// A wire coordinate as the `u16` a cell position is, with anything past
/// the widest terminal there is clamped rather than wrapped.
fn saturate_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// The kitty protocol's `key:shifted:base` alternate keys, which the
/// "report alternate keys" flag adds to every key the terminal encodes:
/// with `Shift` held a terminal reports both what the key is and what it
/// typed, and the one that reaches the buffer is the second, so Alt+Shift+2
/// is `<M-@>`. The Shift the terminal has already applied is dropped, so
/// `Shift`+`a` does not arrive as `<S-a>`. The base-layout key and an empty
/// shifted field (`key::base`) name no other key, and the key code stands,
/// with the Shift held over it (see [`spell_kitty`]).
fn kitty_key(fields: &[Vec<u32>]) -> Option<(KeyCode, KeyModifiers)> {
    let mods = modifiers(field(fields, 1));
    match fields.first()?.get(1) {
        // Under Super a desktop chord's own Shift is part of its spelling
        // (`<S-D-f>`), and under Ctrl nvim keeps the Shift apart from the
        // key (`<C-S-a>`), so both keep the key code and the Shift bit.
        Some(&shifted)
            if shifted != 0
                && mods.contains(KeyModifiers::SHIFT)
                && !mods.intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL) =>
        {
            Some((char_key(shifted)?, mods.difference(KeyModifiers::SHIFT)))
        }
        _ => Some((char_key(field(fields, 0)?)?, mods)),
    }
}

/// A key `kitty_key` read, spelled with the Shift it still carries where
/// nvim's own reader keeps it apart from the key: under Super, on a letter
/// under Ctrl (`<C-S-a>`), and under Alt without Ctrl (`<S-M-2>`). A
/// letter under Alt alone is its capital, as nvim folds `<S-M-a>` into
/// `<M-A>`. Ctrl on any other character drops the Shift, so Ctrl+Shift+6
/// stays the `<C-^>` a legacy terminal sends.
fn spell_kitty(code: KeyCode, mods: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    let letter = matches!(code, KeyCode::Char(c) if c.is_ascii_alphabetic());
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let (code, mods) = match code {
        KeyCode::Char(c)
            if letter
                && !ctrl
                && !mods.contains(KeyModifiers::SUPER)
                && mods.contains(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
        {
            (
                KeyCode::Char(c.to_ascii_uppercase()),
                mods.difference(KeyModifiers::SHIFT),
            )
        }
        code => (code, mods),
    };
    let keep_shift = (ctrl && letter) || (!ctrl && mods.contains(KeyModifiers::ALT));
    spell_key(&KeyEvent::new_with_kind(code, mods, kind), keep_shift)
}

/// The character Shift types on `base` on a US keyboard, the layout the
/// desktop chords are spelled on.
fn us_shifted(base: char) -> Option<char> {
    const SHIFTED: [(char, char); 21] = [
        ('1', '!'),
        ('2', '@'),
        ('3', '#'),
        ('4', '$'),
        ('5', '%'),
        ('6', '^'),
        ('7', '&'),
        ('8', '*'),
        ('9', '('),
        ('0', ')'),
        ('-', '_'),
        ('=', '+'),
        ('[', '{'),
        (']', '}'),
        ('\\', '|'),
        (';', ':'),
        ('\'', '"'),
        (',', '<'),
        ('.', '>'),
        ('/', '?'),
        ('`', '~'),
    ];
    if base.is_ascii_lowercase() {
        return Some(base.to_ascii_uppercase());
    }
    SHIFTED
        .iter()
        .find(|(key, _)| *key == base)
        .map(|&(_, shifted)| shifted)
}

/// The Unicode blocks of the Latin script whose keys a layout types as
/// letters of their own: Basic Latin through Latin Extended-B, Latin
/// Extended Additional, and Latin Extended-C, -D and -E.
const LATIN: [std::ops::RangeInclusive<char>; 5] = [
    '\0'..='\u{024F}',
    '\u{1E00}'..='\u{1EFF}',
    '\u{2C60}'..='\u{2C7F}',
    '\u{A720}'..='\u{A7FF}',
    '\u{AB30}'..='\u{AB6F}',
];

/// One kitty report as the key nvim is sent, `None` inside for a release,
/// or `None` for a report that names no key.
///
/// The key typed is the key sent, with two exceptions that reach a key the
/// session registers, a desktop chord among them. A key outside the Latin
/// alphabet (Cyrillic, Greek) reaches a chord held with Alt, Ctrl or Super
/// by the key in the same place on a US keyboard, the base-layout key the
/// report carries; a Latin letter with a diacritic (AZERTY é, Czech ě,
/// Welsh ẃ) is sent as typed. And Alt+Shift on a terminal that reports no
/// shifted key sends the key code and the Shift bit, which the US Shift
/// table reads, so Alt+Shift+2 is `<M-@>` under either flag set.
fn kitty_notation(
    fields: &[Vec<u32>],
    held: KeyModifiers,
    registered: &[String],
) -> Option<Option<String>> {
    let kind = event_kind(fields);
    let (code, mods) = kitty_key(fields)?;
    let typed = spell_kitty(code, mods | held, kind);
    let mods = modifiers(field(fields, 1)) | held;
    if !mods.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SUPER) {
        return Some(typed);
    }
    let key = fields.first()?;
    let ascii = |code: &u32| char::from_u32(*code).filter(char::is_ascii_graphic);
    let shift = mods.contains(KeyModifiers::SHIFT)
        && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
    let unshifted = key.get(1).is_none_or(|&shifted| shifted == 0);
    let chord_key = match key.first().and_then(|&code| char::from_u32(code)) {
        Some(typed_key) if typed_key.is_ascii_graphic() => {
            (shift && unshifted).then_some(typed_key)
        }
        Some(typed_key) if LATIN.iter().any(|block| block.contains(&typed_key)) => None,
        _ => key.get(2).and_then(ascii),
    };
    let chord = chord_key.and_then(|chord_key| {
        if shift {
            spell_kitty(
                KeyCode::Char(us_shifted(chord_key)?),
                mods.difference(KeyModifiers::SHIFT),
                kind,
            )
        } else {
            spell_kitty(KeyCode::Char(chord_key), mods, kind)
        }
    });
    Some(match chord {
        Some(chord) if Some(&chord) != typed.as_ref() && is_registered(&chord, registered) => {
            Some(chord)
        }
        _ => typed,
    })
}

/// The single keys among the left-hand sides `lhs`, each in the one
/// spelling [`canonical_keys`] gives every spelling nvim reads as that key,
/// so `<A-f>`, `<m-f>` and `<M-f>` are one registered key.
#[must_use]
pub fn registered_keys<'a>(lhs: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    lhs.into_iter()
        .filter_map(|lhs| <[String; 1]>::try_from(canonical_keys(lhs)).ok())
        .map(|[key]| key)
        .collect()
}

/// Whether the one key `chord` spells is among `registered`.
fn is_registered(chord: &str, registered: &[String]) -> bool {
    matches!(canonical_keys(chord).as_slice(), [key] if registered.contains(key))
}

/// The string sequences a terminal reports with -- DCS, OSC, SOS, PM, APC
/// -- as the length of one, terminator included, or `None` when these
/// bytes are not one (yet).
///
/// A terminator that has not arrived reads as `None` rather than as an
/// unfinished sequence, so `ESC P` and `ESC ]` alone are the Alt+Shift+P
/// and Alt+`]` they also are. What decides between the two readings is
/// which mistake is worse and which case is real: an unrequested report
/// arriving in the window is ordinary, and typing its body into the buffer
/// runs it as normal-mode commands, while the reading this loses -- a user
/// typing `Alt+]`, then text, then `Ctrl+G`, all inside one read -- is not
/// something a keyboard produces. A whole terminated string in one run is
/// therefore the report, whatever else it could have spelled.
fn string_sequence_len(run: &[u8]) -> Option<usize> {
    if !matches!(run.get(1)?, b'P' | b']' | b'^' | b'_' | b'X') {
        return None;
    }
    let body = run.get(2..)?;
    let st = body
        .windows(STRING_TERMINATOR.len())
        .position(|window| window == STRING_TERMINATOR)
        .map(|at| at + STRING_TERMINATOR.len());
    let bel = body.iter().position(|&byte| byte == 0x07).map(|at| at + 1);
    Some(2 + [st, bel].into_iter().flatten().min()?)
}

/// `ESC` and one key in the same run: the key with Alt held, which is the
/// engine's own reading. termkey decodes the bytes after the `ESC` as a
/// key in their own right and ors `ALT` into whatever that turns out to be
/// (`peekkey_simple`), so the fold applies to a multi-byte character and
/// to a whole sequence exactly as it does to one ASCII byte -- `ESC ESC` is
/// `<M-Esc>` and `ESC ESC [ A` is `<M-Up>`. Where the chord that produces
/// is bound to nothing, nvim degrades it back to `<Esc>` and the key
/// (`getchar.c`), so a session that maps neither sees the same two
/// keystrokes either way.
///
/// One run is never that chord: a bracketed paste. The engine does not
/// fold one either -- `tui/input.c`'s `handle_raw_buffer` cuts its buffer
/// at every `ESC` after the first, so the escape in front of an opener
/// reaches termkey alone and the opener reaches `handle_bracketed_paste`
/// as the paste it is. Folded here instead, the opener would be eaten and
/// the tail left behind flushed at the next escape timeout, with the
/// pasted body typed into the buffer as normal-mode commands.
///
/// An `ESC` with nothing behind it is unfinished: the byte that would make
/// it a chord may be in the read that has not happened yet, and the engine
/// waits `ttimeoutlen` for it before reading the `ESC` alone
/// ([`decode_residue_forced`]). A character cut short by the end of the
/// read is unfinished for the same reason.
fn alt_key(run: &[u8], held: KeyModifiers, registered: &[String], fkeys: &FunctionKeys) -> Escape {
    let alt = held | KeyModifiers::ALT;
    match run.get(1) {
        None => Escape::Unfinished,
        Some(&0x1b) if run[1..].starts_with(PASTE_OPEN) => escape_key(1, held),
        Some(&0x1b) => match escape_run(&run[1..], alt, registered, fkeys) {
            Escape::Decoded { len, msg } => Escape::Decoded { len: len + 1, msg },
            Escape::Unknown { len } => Escape::Unknown { len: len + 1 },
            Escape::Unfinished => Escape::Unfinished,
        },
        Some(&byte) if byte >= 0x80 => match utf8_char(&run[1..]) {
            Utf8::Char(typed, len) => decoded(1 + len, KeyCode::Char(typed), alt),
            Utf8::Unfinished => Escape::Unfinished,
            // an `ESC` in front of bytes no character encodes: the escape
            // is the user's keystroke and the rest is the terminal's noise.
            // Only this level's Alt is dropped -- `held` is what the
            // escapes in front of this one already spelled
            Utf8::Invalid => escape_key(1, held),
        },
        Some(&byte) => match control_byte(byte, alt, fkeys) {
            Escape::Decoded { len, msg } => Escape::Decoded { len: len + 1, msg },
            _ => escape_key(1, held),
        },
    }
}

/// The Escape key itself, carrying whatever modifiers the `ESC`s in front
/// of it spelled.
fn escape_key(len: usize, held: KeyModifiers) -> Escape {
    decoded(len, KeyCode::Esc, held)
}

/// One character off the front of a byte run.
enum Utf8 {
    /// The character and the number of bytes it took.
    Char(char, usize),
    /// The run ends part-way through a character, so the rest of it is in
    /// the read that has not happened yet.
    Unfinished,
    /// Bytes no character encodes to. Dropping them is the only answer
    /// that cannot type something nobody pressed.
    Invalid,
}

fn utf8_char(run: &[u8]) -> Utf8 {
    let first = |text: &str| {
        text.chars()
            .next()
            .map_or(Utf8::Invalid, |typed| Utf8::Char(typed, typed.len_utf8()))
    };
    match std::str::from_utf8(run) {
        Ok(text) => first(text),
        // a character can be whole with the error behind it, and the
        // difference between the two errors is the whole point: bytes that
        // ran out mid-character are a tail to wait for, bytes that no
        // character encodes to are a tail to drop
        Err(err) => match std::str::from_utf8(&run[..err.valid_up_to()]) {
            Ok(text) if !text.is_empty() => first(text),
            _ if err.error_len().is_none() => Utf8::Unfinished,
            _ => Utf8::Invalid,
        },
    }
}

/// One byte outside any sequence, read as the key nvim reads it as.
///
/// The C0 controls are how a terminal spells `Ctrl` with a letter (`0x17`
/// is `Ctrl`+`w`, the byte being the letter's position in the alphabet),
/// and dropping them costs the window every `<C-...>` mapping a user has.
/// Only the four a keyboard has a key of its own for -- `Enter`, `Tab`,
/// `Esc`, `Backspace` -- keep that name instead.
///
/// nvim's own reading, not crossterm's, and the two part at `0x1c..=0x1f`:
/// crossterm names those `Ctrl`+`4`..`7`, while nvim's input layer names
/// them `<C-\>`, `<C-]>`, `<C-^>` and `<C-_>` -- the escape out of
/// terminal mode, the tag jump, the alternate file, and the byte most
/// terminals send for `Ctrl`+`/`. A user's mapping is written against the
/// nvim name, so the crossterm name reaches nvim as a key nobody bound.
/// The letter and named-key rows are `:help key-notation` of the pinned
/// engine (`runtime/doc/intro.txt` lines 128-143, v0.12.4); that table has
/// no row for `0x1c..=0x1f` at all, so those four come from the same
/// engine's own answer to each byte typed at its tty:
/// `keytrans(getcharstr())`.
fn plain_key(byte: u8) -> Option<(KeyCode, KeyModifiers)> {
    let code = match byte {
        // raw mode is what makes this a chord table rather than a line
        // discipline's: `Enter` sends `\r` here, so `\n` is the `Ctrl`+`j`
        // it also is, which is the same reading crossterm takes with the
        // mode on
        b'\r' => KeyCode::Enter,
        b'\t' => KeyCode::Tab,
        0x1b => KeyCode::Esc,
        0x7f => KeyCode::Backspace,
        0 => return Some((KeyCode::Char(' '), KeyModifiers::CONTROL)),
        0x01..=0x1a => {
            let letter = byte - 1 + b'a';
            return Some((KeyCode::Char(letter as char), KeyModifiers::CONTROL));
        }
        // the byte is the punctuation character's own code with bits 6-7
        // cleared, exactly as a letter's is
        0x1c..=0x1f => {
            let punctuation = byte + 0x40;
            return Some((KeyCode::Char(punctuation as char), KeyModifiers::CONTROL));
        }
        b if (0x20..=0x7e).contains(&b) => KeyCode::Char(b as char),
        _ => return None,
    };
    Some((code, KeyModifiers::NONE))
}

/// One byte outside an escape run: the key the terminal type names it
/// (the stty erase character is Backspace, Interix's DEL is Delete), else
/// the chord [`plain_key`] reads.
fn control_byte(byte: u8, held: KeyModifiers, fkeys: &FunctionKeys) -> Escape {
    if let Some(Lookup::Key { len: 1, key }) = fkeys.lookup(&[byte]) {
        return term_key(1, key.sym, key.mods | held);
    }
    match plain_key(byte) {
        Some((code, mods)) => decoded(1, code, mods | held),
        None => Escape::Unknown { len: 1 },
    }
}

/// A key termkey names, as nvim types it.
fn term_key(len: usize, sym: Sym, mods: KeyModifiers) -> Escape {
    match sym {
        Sym::Code(code) => decoded(len, code, mods),
        Sym::Named(name) => Escape::Decoded {
            len,
            msg: Some(key_msg(format!(
                "<{}{name}>",
                modifier_prefix(mods, mods.contains(KeyModifiers::SHIFT))
            ))),
        },
        // nvim's input layer types Suspend as Ctrl+Z whatever is held
        Sym::Suspend => decoded(len, KeyCode::Char('z'), KeyModifiers::CONTROL),
        Sym::Unnamed => Escape::Decoded { len, msg: None },
    }
}

fn decoded(len: usize, code: KeyCode, mods: KeyModifiers) -> Escape {
    Escape::Decoded {
        len,
        msg: encode_key(&KeyEvent::new(code, mods)).map(key_msg),
    }
}

fn paste(run: &[u8], body_at: usize) -> Escape {
    let Some(end) = run[body_at..]
        .windows(PASTE_CLOSE.len())
        .position(|window| window == PASTE_CLOSE)
    else {
        return Escape::Unfinished;
    };
    Escape::Decoded {
        len: body_at + end + PASTE_CLOSE.len(),
        msg: Some(Msg::Paste(
            String::from_utf8_lossy(&run[body_at..body_at + end]).into_owned(),
        )),
    }
}

/// The numeric parameters of a CSI, each split into its sub-parameters,
/// with an omitted or unreadable one as `0` -- a value none of the tables
/// below accepts, so it resolves to the same "not a key this decoder
/// names" as any other unknown.
///
/// Sub-parameters are not decoration: the kitty protocol spells an
/// alternate key as `base:shifted` and an event type as `mods:event`, and
/// a parser that splits on `;` alone reads the whole field as unparseable
/// and types the `:` into the buffer.
fn param_fields(params: &[u8]) -> Vec<Vec<u32>> {
    if params.is_empty() {
        return Vec::new();
    }
    params
        .split(|&byte| byte == b';')
        .map(|field| {
            field
                .split(|&byte| byte == b':')
                .map(|sub| {
                    std::str::from_utf8(sub)
                        .ok()
                        .and_then(|digits| digits.parse().ok())
                        .unwrap_or(0)
                })
                .collect()
        })
        .collect()
}

/// Parameter `at`, as the first of its sub-parameters -- the base key of a
/// kitty `base:shifted` pair, and the plain value of every other field.
fn field(fields: &[Vec<u32>], at: usize) -> Option<u32> {
    fields.get(at)?.first().copied()
}

/// The kitty event type, carried as the modifier field's second
/// sub-parameter: 1 press, 2 repeat, 3 release. [`encode_key`] is what
/// then drops a release, so this decode and crossterm's agree on which
/// events become keys.
fn event_kind(fields: &[Vec<u32>]) -> KeyEventKind {
    match fields.get(1).and_then(|field| field.get(1)) {
        Some(2) => KeyEventKind::Repeat,
        Some(3) => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    }
}

/// xterm's modifier parameter: a bitfield offset by one, so an absent
/// parameter and a `1` both mean no modifier held.
fn modifiers(field: Option<u32>) -> KeyModifiers {
    let bits = field.unwrap_or(1).saturating_sub(1);
    let mut mods = KeyModifiers::NONE;
    if bits & 0b001 != 0 {
        mods |= KeyModifiers::SHIFT;
    }
    if bits & 0b010 != 0 {
        mods |= KeyModifiers::ALT;
    }
    if bits & 0b100 != 0 {
        mods |= KeyModifiers::CONTROL;
    }
    if bits & 0b1000 != 0 {
        mods |= KeyModifiers::SUPER;
    }
    mods
}

/// The final byte of a cursor or editing-key sequence, in the spelling CSI
/// and SS3 share.
///
/// `R` reaches this from SS3 alone: as a CSI final it is answered above,
/// where the same byte is a cursor-position report.
fn cursor_key(final_byte: u8) -> Option<KeyCode> {
    Some(match final_byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        b'Z' => KeyCode::BackTab,
        _ => return None,
    })
}

/// A `~`-terminated CSI: the keypad and function keys, plus xterm's
/// `modifyOtherKeys` form (`CSI 27 ; mods ; code ~`), which spells an
/// ordinary key whose modifiers the legacy encoding could not carry.
fn tilde_key(fields: &[Vec<u32>]) -> Option<(KeyCode, KeyModifiers)> {
    if fields.len() == 3 && field(fields, 0) == Some(27) {
        return Some((char_key(field(fields, 2)?)?, modifiers(field(fields, 1))));
    }
    let code = keypad_key(field(fields, 0)?)?;
    Some((code, modifiers(field(fields, 1))))
}

/// The keys an SS3 final names in termkey: the cursor keys, and the
/// keypad in application mode, whose keys nvim names apart from the main
/// block's where it has a name for them.
fn ss3_key(final_byte: u8) -> Option<Sym> {
    let named = |name| Some(Sym::Named(name));
    let char = |typed| Some(Sym::Code(KeyCode::Char(typed)));
    match final_byte {
        b'E' => Some(Sym::Unnamed),
        b'M' => Some(Sym::Code(KeyCode::Enter)),
        b'X' => char('='),
        b'j' => char('*'),
        b'k' => char('+'),
        b'l' => char(','),
        b'm' => char('-'),
        b'o' => char('/'),
        b'n' => named("kDel"),
        b'p' => named("kInsert"),
        b'q' => named("kEnd"),
        b's' => named("kPageDown"),
        b'u' => named("kOrigin"),
        b'w' => named("kHome"),
        b'y' => named("kPageUp"),
        b'r' => Some(Sym::Code(KeyCode::Down)),
        b't' => Some(Sym::Code(KeyCode::Left)),
        b'v' => Some(Sym::Code(KeyCode::Right)),
        b'x' => Some(Sym::Code(KeyCode::Up)),
        _ => cursor_key(final_byte).map(Sym::Code),
    }
}

fn keypad_key(code: u32) -> Option<KeyCode> {
    Some(match code {
        7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F(u8::try_from(code - 10).ok()?),
        17..=21 => KeyCode::F(u8::try_from(code - 11).ok()?),
        23..=26 => KeyCode::F(u8::try_from(code - 12).ok()?),
        // F15 and F16 are 28 and 29, F17 to F20 are 31 to 34, as nvim's
        // own CSI driver numbers them
        28..=29 => KeyCode::F(u8::try_from(code - 13).ok()?),
        31..=34 => KeyCode::F(u8::try_from(code - 14).ok()?),
        _ => return None,
    })
}

/// A codepoint as the key that produces it. The four control codes are
/// named rather than passed through as characters, matching what
/// [`encode_key`] receives for the same keys from crossterm's own parser,
/// so `CSI 13 ; 2 u` is `<S-CR>` here and there alike.
fn char_key(code: u32) -> Option<KeyCode> {
    Some(match code {
        8 | 127 => KeyCode::Backspace,
        9 => KeyCode::Tab,
        13 => KeyCode::Enter,
        27 => KeyCode::Esc,
        0 => return None,
        FUNCTIONAL_FIRST..=FUNCTIONAL_LAST => functional_key(code)?,
        _ => KeyCode::Char(char::from_u32(code)?),
    })
}

/// The private-use block the kitty keyboard protocol spells its functional
/// keys in, which are keys rather than characters: passed through as
/// characters they type a glyph no font has and no user pressed.
const FUNCTIONAL_FIRST: u32 = 57358;
const FUNCTIONAL_LAST: u32 = 57454;

/// A functional codepoint as the key it names, mirroring crossterm's
/// `translate_functional_key_code` so a kitty terminal answering late in
/// the window produces the same key it would a millisecond afterwards.
///
/// The media keys and the bare modifier keys resolve to `None`: nvim has
/// no notation for either, and [`key_token`] drops crossterm's own events
/// for them the same way -- so both readings end as a consumed sequence
/// that types nothing.
fn functional_key(code: u32) -> Option<KeyCode> {
    Some(match code {
        57358 => KeyCode::CapsLock,
        57359 => KeyCode::ScrollLock,
        57360 => KeyCode::NumLock,
        57361 => KeyCode::PrintScreen,
        57362 => KeyCode::Pause,
        57363 => KeyCode::Menu,
        57376..=57398 => KeyCode::F(u8::try_from(code - 57376 + 13).ok()?),
        57399..=57408 => KeyCode::Char(char::from_u32(code - 57399 + u32::from(b'0'))?),
        57409 => KeyCode::Char('.'),
        57410 => KeyCode::Char('/'),
        57411 => KeyCode::Char('*'),
        57412 => KeyCode::Char('-'),
        57413 => KeyCode::Char('+'),
        57414 => KeyCode::Enter,
        57415 => KeyCode::Char('='),
        57416 => KeyCode::Char(','),
        57417 => KeyCode::Left,
        57418 => KeyCode::Right,
        57419 => KeyCode::Up,
        57420 => KeyCode::Down,
        57421 => KeyCode::PageUp,
        57422 => KeyCode::PageDown,
        57423 => KeyCode::Home,
        57424 => KeyCode::End,
        57425 => KeyCode::Insert,
        57426 => KeyCode::Delete,
        57427 => KeyCode::KeypadBegin,
        _ => return None,
    })
}

fn key_msg(notation: impl Into<String>) -> Msg {
    Msg::Key(Key {
        notation: notation.into(),
    })
}

/// Maps a [`KeyCode`] to its bare nvim notation name and whether that name
/// must always render inside `<...>` even without modifiers.
///
/// Plain characters (other than `<`) return `always_bracketed: false` so
/// [`encode_key`] can emit them unwrapped when no modifier applies.
/// The character nvim names a `Ctrl` chord after, which for six of them is
/// not the character the terminal reported.
///
/// nvim's input layer folds a `Ctrl` chord onto the C0 byte the reported
/// character's code carries, so `Ctrl` and a backtick becomes `<C-@>` --
/// the name nvim also spells `<Nul>`, both of them the same `\x80\xffX` on
/// the wire -- and the `{|}~` quartet becomes the `[\]^` one; `Ctrl`+`6` is
/// the separate legacy alias for `<C-^>`, which is where `^` sits on a US
/// keyboard. Only the keyboard protocol ever reports these as characters --
/// a legacy terminal sends the C0 byte itself, which [`plain_key`] names
/// directly -- so the fold is what makes a protocol terminal's chord land
/// on the mapping the same chord fires without it.
///
/// Read off the pinned engine (v0.12.4) by typing each `CSI <code>;5u` at
/// its own tty and asking `keytrans(getcharstr())` for the name it gave.
fn nvim_control_char(c: char) -> char {
    match c {
        '`' => '@',
        '{' => '[',
        '|' => '\\',
        '}' => ']',
        '~' | '6' => '^',
        c => c,
    }
}

/// The C0 bytes a terminal with no keyboard protocol in force sends for
/// the four `Ctrl` chords crossterm names after digits, in `0x1c..=0x1f`
/// order.
const CROSSTERM_DIGIT_CHORDS: [(char, char); 4] = [('4', '\\'), ('5', ']'), ('6', '^'), ('7', '_')];

/// The nvim name for a key crossterm's own parser read off the terminal.
///
/// The name nvim gives `ev` where the terminal's entry names the bytes the
/// Windows console sends nvim for it: `Some(None)` for a key nvim types
/// nothing for, `None` where the entry names no key there. The console
/// hands view the key and its modifiers and hands nvim xterm's bytes, so
/// a `TERM` whose entry lists `\x1b[1;2P` as `kf13` makes Shift+F1 nvim's
/// `<F13>`.
#[cfg(any(not(unix), test))]
pub(crate) fn console_key(ev: &KeyEvent, fkeys: &FunctionKeys) -> Option<Option<String>> {
    if ev.kind == KeyEventKind::Release {
        return None;
    }
    let bytes = console_bytes(ev)?;
    let Some(Lookup::Key { len, key }) = fkeys.lookup(&bytes) else {
        return None;
    };
    match term_key(len, key.sym, key.mods) {
        Escape::Decoded { len, msg } if len == bytes.len() => Some(msg.and_then(|msg| match msg {
            Msg::Key(key) => Some(key.notation),
            _ => None,
        })),
        _ => None,
    }
}

/// The xterm bytes the Windows console sends a program reading VT input
/// for a key a terminfo entry can name, the modifier written as
/// `1 + Shift + 2 Alt + 4 Ctrl`.
#[cfg(any(not(unix), test))]
fn console_bytes(ev: &KeyEvent) -> Option<Vec<u8>> {
    let held = ev.modifiers;
    if !(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL).contains(held) {
        return None;
    }
    let m = 1
        + u8::from(held.contains(KeyModifiers::SHIFT))
        + 2 * u8::from(held.contains(KeyModifiers::ALT))
        + 4 * u8::from(held.contains(KeyModifiers::CONTROL));
    let letter = |last: char| match m {
        1 => format!("\x1b[{last}"),
        m => format!("\x1b[1;{m}{last}"),
    };
    let tilde = |code: u8| match m {
        1 => format!("\x1b[{code}~"),
        m => format!("\x1b[{code};{m}~"),
    };
    let sequence = match ev.code {
        KeyCode::F(number @ 1..=4) => {
            let last = char::from(b'P' + number - 1);
            if m == 1 {
                format!("\x1bO{last}")
            } else {
                letter(last)
            }
        }
        KeyCode::F(number @ 5..=12) => {
            tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(number - 5)])
        }
        KeyCode::Up => letter('A'),
        KeyCode::Down => letter('B'),
        KeyCode::Right => letter('C'),
        KeyCode::Left => letter('D'),
        KeyCode::Home => letter('H'),
        KeyCode::End => letter('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::BackTab if m <= 2 => String::from("\x1b[Z"),
        _ => return None,
    };
    Some(sequence.into_bytes())
}

/// `encode_key` names the key the event says it is; this repairs the one
/// place crossterm's legacy-byte table disagrees with nvim's before it
/// does. A terminal with no keyboard protocol in force spells `<C-\>`,
/// `<C-]>`, `<C-^>` and `<C-_>` as the bare bytes `0x1c..=0x1f`, which
/// crossterm reads as `Ctrl`+`4`..`7` and nvim reads as those four
/// punctuation chords -- and the nvim name is the one a user's mapping is
/// written against (`<C-\><C-n>`, a tag jump, the alternate file).
///
/// Under the kitty keyboard protocol those bytes never arrive: the
/// terminal reports every `Ctrl` chord as `CSI u`, where `Ctrl`+`4` and
/// `Ctrl`+`\` are separate keys that keep their own names -- which is what
/// `kitty_kbd` distinguishes. It is the protocol view actually pushed, not
/// the terminal's advertised capability: a push that never happened leaves
/// the terminal sending legacy bytes whatever it can speak.
#[must_use]
pub fn encode_terminal_key(ev: &KeyEvent, kitty_kbd: bool) -> Option<String> {
    let mut ev = *ev;
    if !kitty_kbd && ev.modifiers.contains(KeyModifiers::CONTROL) {
        if let KeyCode::Char(typed) = ev.code {
            if let Some(&(_, chord)) = CROSSTERM_DIGIT_CHORDS
                .iter()
                .find(|(digit, _)| *digit == typed)
            {
                ev.code = KeyCode::Char(chord);
            }
        }
    }
    encode_key(&ev)
}

fn key_token(code: KeyCode) -> Option<(String, bool)> {
    Some(match code {
        KeyCode::Char('<') => ("lt".to_string(), true),
        KeyCode::Char(c) => (c.to_string(), false),
        KeyCode::Backspace => ("BS".to_string(), true),
        KeyCode::Enter => ("CR".to_string(), true),
        KeyCode::Esc => ("Esc".to_string(), true),
        KeyCode::Tab => ("Tab".to_string(), true),
        KeyCode::BackTab => ("Tab".to_string(), true),
        KeyCode::Up => ("Up".to_string(), true),
        KeyCode::Down => ("Down".to_string(), true),
        KeyCode::Left => ("Left".to_string(), true),
        KeyCode::Right => ("Right".to_string(), true),
        KeyCode::Home => ("Home".to_string(), true),
        KeyCode::End => ("End".to_string(), true),
        KeyCode::PageUp => ("PageUp".to_string(), true),
        KeyCode::PageDown => ("PageDown".to_string(), true),
        KeyCode::Delete => ("Del".to_string(), true),
        KeyCode::Insert => ("Insert".to_string(), true),
        KeyCode::F(n) => (format!("F{n}"), true),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn plain_chars_pass_through() {
        assert_eq!(
            encode_key(&key(KeyCode::Char('a'), KeyModifiers::NONE)).unwrap(),
            "a"
        );
        assert_eq!(
            encode_key(&key(KeyCode::Char('A'), KeyModifiers::SHIFT)).unwrap(),
            "A"
        );
    }

    #[test]
    fn special_chars_nvim_escapes() {
        assert_eq!(
            encode_key(&key(KeyCode::Char('<'), KeyModifiers::NONE)).unwrap(),
            "<lt>"
        );
    }

    #[test]
    fn named_keys() {
        assert_eq!(
            encode_key(&key(KeyCode::Enter, KeyModifiers::NONE)).unwrap(),
            "<CR>"
        );
        assert_eq!(
            encode_key(&key(KeyCode::Esc, KeyModifiers::NONE)).unwrap(),
            "<Esc>"
        );
        assert_eq!(
            encode_key(&key(KeyCode::Backspace, KeyModifiers::NONE)).unwrap(),
            "<BS>"
        );
        assert_eq!(
            encode_key(&key(KeyCode::Tab, KeyModifiers::NONE)).unwrap(),
            "<Tab>"
        );
        assert_eq!(
            encode_key(&key(KeyCode::Up, KeyModifiers::NONE)).unwrap(),
            "<Up>"
        );
        assert_eq!(
            encode_key(&key(KeyCode::F(5), KeyModifiers::NONE)).unwrap(),
            "<F5>"
        );
    }

    #[test]
    fn modifier_wrapping() {
        assert_eq!(
            encode_key(&key(KeyCode::Char('x'), KeyModifiers::CONTROL)).unwrap(),
            "<C-x>"
        );
        assert_eq!(
            encode_key(&key(KeyCode::Char('x'), KeyModifiers::ALT)).unwrap(),
            "<M-x>"
        );
        assert_eq!(
            encode_key(&key(
                KeyCode::Enter,
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            ))
            .unwrap(),
            "<C-S-CR>"
        );
    }

    #[test]
    fn backtab_maps_to_shift_tab() {
        assert_eq!(
            encode_key(&key(KeyCode::BackTab, KeyModifiers::NONE)).unwrap(),
            "<S-Tab>"
        );
    }

    #[test]
    fn backtab_with_shift_bit_does_not_double_wrap() {
        assert_eq!(
            encode_key(&key(KeyCode::BackTab, KeyModifiers::SHIFT)).unwrap(),
            "<S-Tab>"
        );
    }

    /// The producing half of the sidebar resize keys: `update`'s routing
    /// answers exactly these two spellings, so a change here that stopped
    /// wrapping shift onto an arrow would leave the whole feature
    /// unreachable with every one of its own tests still green.
    #[test]
    fn shift_arrows_encode_as_the_sidebar_resize_notations() {
        assert_eq!(
            encode_key(&key(KeyCode::Left, KeyModifiers::SHIFT)).unwrap(),
            "<S-Left>"
        );
        assert_eq!(
            encode_key(&key(KeyCode::Right, KeyModifiers::SHIFT)).unwrap(),
            "<S-Right>"
        );
    }

    #[test]
    fn ctrl_space_uses_named_token() {
        assert_eq!(
            encode_key(&key(KeyCode::Char(' '), KeyModifiers::CONTROL)).unwrap(),
            "<C-Space>"
        );
    }

    #[test]
    fn alt_space_uses_named_token() {
        assert_eq!(
            encode_key(&key(KeyCode::Char(' '), KeyModifiers::ALT)).unwrap(),
            "<M-Space>"
        );
    }

    #[test]
    fn plain_space_stays_literal() {
        assert_eq!(
            encode_key(&key(KeyCode::Char(' '), KeyModifiers::NONE)).unwrap(),
            " "
        );
    }

    #[test]
    fn residue_printable_ascii_passes_through_as_literal_chars() {
        assert_eq!(
            encode_residue_bytes(b"itypeahead-marker", &[]),
            vec![
                "i", "t", "y", "p", "e", "a", "h", "e", "a", "d", "-", "m", "a", "r", "k", "e", "r"
            ]
        );
    }

    /// nvim reads the codepoint of `CSI u` with no field from a slot the
    /// key before it set, so its reading is undefined and differs by build:
    /// alone `ESC CSI u` types `<M-ÿ>`; after `CSI A` the Homebrew 0.12.4
    /// build crashes on both forms where the release build types `ÿ` or
    /// `<M-ý>` and garbage; after `CSI ; u` the bare one types `ÿ`. With no
    /// reading of nvim's to match, view types the empty field's.
    #[test]
    fn a_csi_u_with_no_codepoint_field_reads_as_an_empty_one() {
        assert_eq!(encode_residue_bytes(b"\x1b[u", &[]), vec!["\u{ff}"]);
        assert_eq!(encode_residue_bytes(b"\x1b\x1b[u", &[]), vec!["<M-\u{ff}>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[;u", &[]), vec!["\u{ff}"]);
    }

    #[test]
    fn residue_lt_byte_is_escaped_like_encode_key_does() {
        assert_eq!(encode_residue_bytes(b"<", &[]), vec!["<lt>"]);
    }

    #[test]
    fn residue_cr_lf_tab_backspace_map_to_named_tokens() {
        assert_eq!(encode_residue_bytes(b"\r", &[]), vec!["<CR>"]);
        // raw mode: `Enter` is `\r`, and `\n` is the chord that sends it
        assert_eq!(encode_residue_bytes(b"\n", &[]), vec!["<C-j>"]);
        assert_eq!(encode_residue_bytes(b"\t", &[]), vec!["<Tab>"]);
        assert_eq!(encode_residue_bytes(b"\x7f", &[]), vec!["<BS>"]);
    }

    #[test]
    fn residue_control_bytes_are_the_chords_they_spell() {
        // dropped, every `<C-...>` mapping a user has is dead for the
        // window; typed as their bytes they are not keys at all
        assert_eq!(encode_residue_bytes(b"\x17", &[]), vec!["<C-w>"]);
        assert_eq!(encode_residue_bytes(b"\x04", &[]), vec!["<C-d>"]);
        assert_eq!(encode_residue_bytes(b"\x12", &[]), vec!["<C-r>"]);
        // `Ctrl`+`h` and `Backspace` are different keys and different
        // bytes, as crossterm also reports them
        assert_eq!(encode_residue_bytes(b"\x08", &[]), vec!["<C-h>"]);
        assert_eq!(encode_residue_bytes(b"\x00", &[]), vec!["<C-Space>"]);
        // the four nvim names after punctuation and crossterm after
        // digits: `<C-\><C-n>` is the documented way out of terminal mode
        // and `<C-4>` is a key no vim user has ever bound
        assert_eq!(encode_residue_bytes(b"\x1c", &[]), vec!["<C-\\>"]);
        assert_eq!(encode_residue_bytes(b"\x1f", &[]), vec!["<C-_>"]);
        // and with `ESC` in front, the same chord with Alt held
        assert_eq!(encode_residue_bytes(b"\x1b\x17", &[]), vec!["<C-M-w>"]);
    }

    /// Every byte a terminal with no keyboard protocol in force can send
    /// outside a sequence, with the name the pinned engine's own input
    /// layer gives it: nvim v0.12.4 typed each of these at its tty and
    /// answered `keytrans(getcharstr())` with the name in the row.
    ///
    /// Two rows spell a name nvim writes differently and resolves
    /// identically: it answers `<NL>` for `0x0a` and an uppercase `<C-A>`
    /// for each letter, and `nvim_replace_termcodes` maps `<NL>`/`<C-j>`
    /// both to `0x0a` and `<C-A>`/`<C-a>` both to `0x01`. The lowercase
    /// spelling is the one view's own `[keys]` notation is written in.
    const NVIM_CONTROL_BYTE_NAMES: &[(u8, &str)] = &[
        (0x00, "<C-Space>"),
        (0x01, "<C-a>"),
        (0x02, "<C-b>"),
        (0x03, "<C-c>"),
        (0x04, "<C-d>"),
        (0x05, "<C-e>"),
        (0x06, "<C-f>"),
        (0x07, "<C-g>"),
        (0x08, "<C-h>"),
        (0x09, "<Tab>"),
        (0x0a, "<C-j>"),
        (0x0b, "<C-k>"),
        (0x0c, "<C-l>"),
        (0x0d, "<CR>"),
        (0x0e, "<C-n>"),
        (0x0f, "<C-o>"),
        (0x10, "<C-p>"),
        (0x11, "<C-q>"),
        (0x12, "<C-r>"),
        (0x13, "<C-s>"),
        (0x14, "<C-t>"),
        (0x15, "<C-u>"),
        (0x16, "<C-v>"),
        (0x17, "<C-w>"),
        (0x18, "<C-x>"),
        (0x19, "<C-y>"),
        (0x1a, "<C-z>"),
        (0x1b, "<Esc>"),
        (0x1c, "<C-\\>"),
        (0x1d, "<C-]>"),
        (0x1e, "<C-^>"),
        (0x1f, "<C-_>"),
        (0x7f, "<BS>"),
    ];

    /// The whole legacy byte table walked by value, so a byte that reaches
    /// nvim under a name nvim never gave it fails naming itself rather
    /// than waiting for a user to press it.
    #[test]
    fn every_legacy_control_byte_carries_the_name_nvim_gives_it() {
        for byte in (0x00..=0x1f_u8).chain(std::iter::once(0x7f)) {
            let row = NVIM_CONTROL_BYTE_NAMES.iter().find(|(row, _)| *row == byte);
            assert!(
                row.is_some(),
                "byte 0x{byte:02x} has no row in the table read off the pinned engine"
            );
            let name = row.unwrap().1;
            assert_eq!(
                encode_residue_bytes(&[byte], &[]),
                vec![name.to_string()],
                "byte 0x{byte:02x}"
            );
        }
        assert_eq!(
            NVIM_CONTROL_BYTE_NAMES.len(),
            33,
            "the table is 0x00..=0x1f and 0x7f exactly: a duplicated row hides the byte it \
             shadows from the walk above"
        );
    }

    /// crossterm reads `0x1c..=0x1f` as `Ctrl` with a digit; nvim reads
    /// the same bytes as the four punctuation chords, and a mapping is
    /// written against nvim's name.
    #[test]
    fn a_legacy_terminals_ctrl_digits_are_the_chords_nvim_names() {
        for (digit, nvim) in [
            ('4', "<C-\\>"),
            ('5', "<C-]>"),
            ('6', "<C-^>"),
            ('7', "<C-_>"),
        ] {
            let ev = key(KeyCode::Char(digit), KeyModifiers::CONTROL);
            assert_eq!(encode_terminal_key(&ev, false).unwrap(), nvim);
        }
    }

    /// With the protocol pushed those bytes never arrive and the digits a
    /// terminal reports are the digit keys it says they are -- except
    /// `Ctrl`+`6`, which nvim's own input layer answers as `<C-^>` in
    /// either encoding.
    #[test]
    fn a_protocol_terminals_ctrl_digits_keep_their_own_name() {
        for (digit, nvim) in [
            ('4', "<C-4>"),
            ('5', "<C-5>"),
            ('6', "<C-^>"),
            ('7', "<C-7>"),
        ] {
            let ev = key(KeyCode::Char(digit), KeyModifiers::CONTROL);
            assert_eq!(encode_terminal_key(&ev, true).unwrap(), nvim);
        }
    }

    /// The protocol's own decode, which reports the chord's character
    /// rather than a C0 byte: the four punctuation chords arrive under
    /// their own names with no repair, and `Ctrl`+`4` is never rewritten
    /// into one of them.
    #[test]
    fn a_protocol_terminals_ctrl_chords_are_decoded_as_the_keys_reported() {
        for (report, nvim) in [
            (&b"\x1b[92;5u"[..], "<C-\\>"),
            (b"\x1b[93;5u", "<C-]>"),
            (b"\x1b[94;5u", "<C-^>"),
            (b"\x1b[95;5u", "<C-_>"),
            (b"\x1b[52;5u", "<C-4>"),
            (b"\x1b[53;5u", "<C-5>"),
            (b"\x1b[55;5u", "<C-7>"),
        ] {
            assert_eq!(encode_residue_bytes(report, &[]), vec![nvim.to_string()]);
        }
    }

    /// The chords nvim folds onto another character's C0 byte, which only
    /// the protocol ever reports as characters at all.
    #[test]
    fn a_protocol_terminals_folded_chords_reach_nvim_folded() {
        for (report, nvim) in [
            (&b"\x1b[54;5u"[..], "<C-^>"),
            (b"\x1b[96;5u", "<C-@>"),
            (b"\x1b[123;5u", "<C-[>"),
            (b"\x1b[124;5u", "<C-\\>"),
            (b"\x1b[125;5u", "<C-]>"),
            (b"\x1b[126;5u", "<C-^>"),
        ] {
            assert_eq!(encode_residue_bytes(report, &[]), vec![nvim.to_string()]);
        }
    }

    /// `Super` is a kitty-protocol-only bit (field bit `0b1000`), so the
    /// only way it reaches this decoder is the protocol's own `u`-terminated
    /// form, and it always wraps as `<D-...>`.
    #[test]
    fn a_super_chord_decodes_with_its_modifier() {
        assert_eq!(
            encode_residue_bytes(b"\x1b[102;9u", &[]),
            vec!["<D-f>".to_string()]
        );
    }

    /// Alt+Shift+2 under the pushed flags reports the shifted key beside the
    /// key code, and reads as the `@` it typed. An empty shifted field
    /// beside a base-layout key names no other key. Under the first flag
    /// alone the Shift bit still arrives and is kept: `<S-M-2>`, which is no
    /// `<M-2>`, and on a letter the capital.
    #[test]
    fn an_alt_shift_digit_reads_as_the_symbol_it_types() {
        assert_eq!(encode_residue_bytes(b"\x1b[50:64;4u", &[]), vec!["<M-@>"]);
        assert_eq!(
            encode_residue_bytes(b"\x1b[50:64:50;4u", &[]),
            vec!["<M-@>"]
        );
        assert_eq!(
            encode_residue_bytes(b"\x1b[1092::97;3u", &[]),
            vec!["<M-ф>"]
        );
        assert_eq!(encode_residue_bytes(b"\x1b[50;4u", &[]), vec!["<S-M-2>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[97;4u", &[]), vec!["<M-A>"]);
    }

    /// Ctrl+Shift on a letter keeps the Shift, as nvim's own reader does, so
    /// a `<C-S-a>` mapping fires and Ctrl+Shift+a is no `<C-a>`; under
    /// either flag set, and on a named key. Ctrl+Shift+6 stays `<C-^>`.
    #[test]
    fn ctrl_shift_keeps_its_shift_on_a_letter() {
        for (report, nvim) in [
            (&b"\x1b[97:65;6u"[..], "<C-S-a>"),
            (b"\x1b[97;6u", "<C-S-a>"),
            (b"\x1b[97;5u", "<C-a>"),
            (b"\x1b[9;6u", "<C-S-Tab>"),
            (b"\x1b[54:94;6u", "<C-^>"),
        ] {
            assert_eq!(
                encode_residue_bytes(report, &[]),
                vec![nvim.to_string()],
                "{}",
                String::from_utf8_lossy(report)
            );
        }
    }

    /// One kitty report decoded with `registered` as the keys the session
    /// registers.
    fn decode_registered(report: &[u8], registered: &[&str]) -> Vec<String> {
        encode_residue_bytes(report, &registered_keys(registered.iter().copied()))
    }

    /// The key typed is the key sent on every Latin layout: AZERTY's Alt+A
    /// and Super+A, Dvorak's Alt+, and Alt+U and German Alt+Shift+2 keep
    /// what they typed though the US key in the same place is a chord. A
    /// layout typing other letters reaches a chord by the US key in the
    /// same place where that key is registered (Cyrillic Alt+ф is `<M-a>`,
    /// Alt+ц `<M-w>`, and Alt+ы stays `<M-ы>`), and so does
    /// Alt+Shift on a terminal that reports no shifted key, through the US
    /// Shift table (`50;4u` is `<M-@>`). A Latin letter with a diacritic
    /// keeps what it typed though the US key under it is a chord (AZERTY
    /// Alt+é is `<M-é>`, Czech Alt+ě `<M-ě>`, Welsh Alt+ẃ `<M-ẃ>`). With
    /// nothing registered every report keeps what it typed.
    #[test]
    fn the_key_typed_is_the_key_sent_on_every_layout() {
        let mut chords: Vec<&str> = view_core::native::chords::desktop_chords()
            .iter()
            .flat_map(|chord| [chord.with_super, chord.with_alt])
            .collect();
        chords.push("<M-a>");
        for (layout, report, typed, sent) in [
            ("US", &b"\x1b[50:64;4u"[..], "<M-@>", "<M-@>"),
            ("US, no alternates", b"\x1b[50;4u", "<S-M-2>", "<M-@>"),
            ("AZERTY", b"\x1b[97::113;3u", "<M-a>", "<M-a>"),
            ("AZERTY", b"\x1b[97::113;9u", "<D-a>", "<D-a>"),
            ("AZERTY", b"\x1b[113::97;7u", "<C-M-q>", "<C-M-q>"),
            ("AZERTY", b"\x1b[38:49:49;10u", "<S-D-&>", "<S-D-&>"),
            ("Dvorak", b"\x1b[44::119;3u", "<M-,>", "<M-,>"),
            ("Dvorak", b"\x1b[117::102;3u", "<M-u>", "<M-u>"),
            ("German", b"\x1b[50:34:50;4u", "<M-\">", "<M-\">"),
            ("Cyrillic", b"\x1b[1092::97;3u", "<M-\u{444}>", "<M-a>"),
            ("Cyrillic", b"\x1b[1094::119;3u", "<M-\u{446}>", "<M-w>"),
            (
                "Cyrillic",
                b"\x1b[1099::115;3u",
                "<M-\u{44b}>",
                "<M-\u{44b}>",
            ),
            ("AZERTY", b"\x1b[233::50;3u", "<M-\u{e9}>", "<M-\u{e9}>"),
            ("AZERTY", b"\x1b[232::55;3u", "<M-\u{e8}>", "<M-\u{e8}>"),
            ("Czech", b"\x1b[283::50;3u", "<M-\u{11b}>", "<M-\u{11b}>"),
            (
                "Welsh",
                b"\x1b[7811::119;3u",
                "<M-\u{1e83}>",
                "<M-\u{1e83}>",
            ),
        ] {
            let name = format!("{layout} {}", String::from_utf8_lossy(report));
            assert_eq!(decode_registered(report, &[]), [typed], "{name}");
            assert_eq!(decode_registered(report, &chords), [sent], "{name}");
        }
    }

    /// A key registered in any spelling nvim reads as that key is reached by
    /// the base-layout key: Cyrillic Alt+а, in the place of `f`, is `<M-f>`
    /// whether the config wrote `<M-f>`, `<A-f>` or `<m-f>`, Ctrl+Alt+а
    /// reaches `<M-C-f>` and `<c-a-f>`, and Super+Shift+а reaches `<D-F>`
    /// and `<D-S-f>`, which the decode spells `<S-D-f>`.
    #[test]
    fn a_registered_key_is_reached_in_every_spelling() {
        for (spelling, report, sent) in [
            ("<M-f>", &b"\x1b[1072::102;3u"[..], "<M-f>"),
            ("<A-f>", b"\x1b[1072::102;3u", "<M-f>"),
            ("<m-f>", b"\x1b[1072::102;3u", "<M-f>"),
            ("<M-C-f>", b"\x1b[1072::102;7u", "<C-M-f>"),
            ("<c-a-f>", b"\x1b[1072::102;7u", "<C-M-f>"),
            ("<D-F>", b"\x1b[1072:1040:102;10u", "<S-D-f>"),
            ("<D-S-f>", b"\x1b[1072:1040:102;10u", "<S-D-f>"),
        ] {
            assert_eq!(decode_registered(report, &[spelling]), [sent], "{spelling}");
        }
    }

    /// What a US-layout kitty terminal reports for `spelling` with the
    /// first flag alone (`alternates` false) or with the alternate-key flag
    /// too, and whether the spelling needs the shifted key to be named.
    fn kitty_report(spelling: &str, alternates: bool) -> (Vec<u8>, bool) {
        const SHIFTED: [(char, char); 13] = [
            ('!', '1'),
            ('@', '2'),
            ('#', '3'),
            ('$', '4'),
            ('%', '5'),
            ('^', '6'),
            ('&', '7'),
            ('*', '8'),
            ('(', '9'),
            (')', '0'),
            ('_', '-'),
            ('+', '='),
            ('<', ','),
        ];
        let mut rest = spelling
            .strip_prefix('<')
            .and_then(|inner| inner.strip_suffix('>'))
            .expect("a chord is spelled in angle brackets");
        let mut bits = 0_u32;
        while rest.len() > 1 {
            let bit = match rest.get(..2) {
                Some("S-") => 1,
                Some("M-") => 2,
                Some("C-") => 4,
                Some("D-") => 8,
                _ => break,
            };
            bits |= bit;
            rest = &rest[2..];
        }
        let named = |code: &str, end: char| {
            let report = if end == 'u' {
                format!("\x1b[{code};{}u", bits + 1)
            } else {
                format!("\x1b[1;{}{end}", bits + 1)
            };
            (report.into_bytes(), false)
        };
        match rest {
            "Left" => return named("", 'D'),
            "Right" => return named("", 'C'),
            "Up" => return named("", 'A'),
            "Down" => return named("", 'B'),
            "Home" => return named("", 'H'),
            "CR" => return named("13", 'u'),
            "Tab" => return named("9", 'u'),
            "Space" => return named("32", 'u'),
            "BS" => return named("127", 'u'),
            _ => {}
        }
        let mut chars = rest.chars();
        let typed = chars.next().expect("a key");
        assert!(chars.next().is_none(), "{spelling}: an unknown key name");
        let (base, needs_shift) = match SHIFTED.iter().find(|(symbol, _)| *symbol == typed) {
            Some(&(_, base)) => (base, true),
            None if typed.is_ascii_uppercase() => (typed.to_ascii_lowercase(), true),
            None => (typed, false),
        };
        if needs_shift {
            bits |= 1;
        }
        let shifted = SHIFTED
            .iter()
            .find(|(_, unshifted)| *unshifted == base)
            .map_or(base.to_ascii_uppercase(), |&(symbol, _)| symbol);
        let code = if alternates && bits & 1 != 0 && shifted != base {
            format!("{}:{}", u32::from(base), u32::from(shifted))
        } else {
            u32::from(base).to_string()
        };
        let folds = needs_shift && bits & (4 | 8) == 0;
        (format!("\x1b[{code};{}u", bits + 1).into_bytes(), folds)
    }

    /// Every desktop chord, in both its Super and its Alt spelling, decodes
    /// to that spelling from the bytes a kitty-protocol terminal sends under
    /// the flags view pushes, and under the first flag alone, which loses
    /// the shifted key: the Shift bit and the key code read through the US
    /// layout give the chord back (`<M-@>` from Alt+Shift+2), where the
    /// spelling the decode reaches alone would be `<S-M-2>`.
    #[test]
    fn every_desktop_chord_decodes_under_both_flag_sets() {
        let chords = view_core::native::chords::desktop_chords();
        let registered: Vec<&str> = chords
            .iter()
            .flat_map(|chord| [chord.with_super, chord.with_alt])
            .collect();
        let mut through_the_layout = Vec::new();
        for chord in chords {
            for spelling in [chord.with_super, chord.with_alt] {
                for alternates in [true, false] {
                    let (report, folds) = kitty_report(spelling, alternates);
                    assert_eq!(
                        decode_registered(&report, &registered),
                        [spelling],
                        "{}: {spelling} from {:?}",
                        chord.id,
                        String::from_utf8_lossy(&report)
                    );
                    let alone = decode_registered(&report, &[]);
                    if alone != [spelling] {
                        assert!(folds && !alternates, "{spelling}: {alone:?}");
                        through_the_layout.push(spelling);
                    }
                }
            }
        }
        through_the_layout.sort_unstable();
        assert_eq!(
            through_the_layout,
            [
                "<M-!>", "<M-#>", "<M-$>", "<M-%>", "<M-&>", "<M-(>", "<M-*>", "<M-+>", "<M-@>",
                "<M-^>", "<M-_>"
            ]
        );
    }

    /// The existing behaviour a `Super`-free shifted pair keeps: the
    /// shifted character stands for itself and `Shift` folds away, exactly
    /// as an unmodified terminal report already behaved before `Super`
    /// existed.
    #[test]
    fn a_shifted_key_with_no_super_still_folds() {
        assert_eq!(
            encode_residue_bytes(b"\x1b[102:70;2u", &[]),
            vec!["F".to_string()]
        );
    }

    /// The field this decoder reads `Super` off of is one only the kitty
    /// keyboard protocol's `u`-terminated report ever carries; the legacy
    /// `ESC`-prefixed spelling every other terminal sends has no field to
    /// carry it in; at the modifier bits `alt_key` ORs in there, so a
    /// chord decoded off that path never comes out `D-`-prefixed.
    #[test]
    fn a_super_chord_on_a_terminal_with_no_protocol_never_arrives() {
        for byte in 0x20u8..=0x7e {
            let run = [0x1b, byte];
            for notation in encode_residue_bytes(&run, &[]) {
                assert!(
                    !notation.contains("D-"),
                    "legacy Alt+{} decoded as {notation}",
                    byte as char
                );
            }
        }
    }

    /// Reads a bracketed notation's leading `<C-…><S-…><M-…><D-…>` prefix
    /// (any subset, table order) off into modifier bits, leaving the base
    /// token -- the desktop chord table's own vocabulary (an arrow, `CR`,
    /// `Tab`, `BS`, `Space`, or one printable character), read back
    /// independent of `encode_key`/`encode_residue_bytes` so building an
    /// event or a byte run from it and running that through the real
    /// encoder is an independent check on the table.
    fn split_notation(notation: &str) -> (KeyModifiers, &str) {
        let inner = notation
            .strip_prefix('<')
            .and_then(|n| n.strip_suffix('>'))
            .expect("every desktop chord spelling is bracketed");
        let mut mods = KeyModifiers::empty();
        let mut rest = inner;
        loop {
            rest = if let Some(r) = rest.strip_prefix("C-") {
                mods |= KeyModifiers::CONTROL;
                r
            } else if let Some(r) = rest.strip_prefix("S-") {
                mods |= KeyModifiers::SHIFT;
                r
            } else if let Some(r) = rest.strip_prefix("M-") {
                mods |= KeyModifiers::ALT;
                r
            } else if let Some(r) = rest.strip_prefix("D-") {
                mods |= KeyModifiers::SUPER;
                r
            } else {
                break;
            };
        }
        (mods, rest)
    }

    /// The crossterm event the kitty keyboard protocol reports for a
    /// bracketed notation.
    fn kitty_event_for(notation: &str) -> KeyEvent {
        let (mods, base) = split_notation(notation);
        let code = match base {
            "Left" => KeyCode::Left,
            "Right" => KeyCode::Right,
            "Up" => KeyCode::Up,
            "Down" => KeyCode::Down,
            "Home" => KeyCode::Home,
            "CR" => KeyCode::Enter,
            "Tab" => KeyCode::Tab,
            "BS" => KeyCode::Backspace,
            "Space" => KeyCode::Char(' '),
            _ => KeyCode::Char(base.chars().next().expect("single-char base token")),
        };
        KeyEvent::new(code, mods)
    }

    fn arrow_bytes(letter: char, shift: bool) -> Vec<u8> {
        if shift {
            format!("\x1b[1;2{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    }

    /// The raw bytes a terminal with no kitty keyboard protocol sends for a
    /// bracketed notation: `Alt` is a leading `ESC` over whatever
    /// `Ctrl`/`Shift`/the base key send on their own, the same composition
    /// [`alt_key`] reads back on the decode side.
    fn legacy_bytes_for(notation: &str) -> Vec<u8> {
        let (mods, base) = split_notation(notation);
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let shift = mods.contains(KeyModifiers::SHIFT);
        let mut bytes = match base {
            "Left" => arrow_bytes('D', shift),
            "Right" => arrow_bytes('C', shift),
            "Up" => arrow_bytes('A', shift),
            "Down" => arrow_bytes('B', shift),
            "Home" => arrow_bytes('H', shift),
            "Tab" if shift => b"\x1b[Z".to_vec(),
            "Tab" => b"\t".to_vec(),
            "CR" => b"\r".to_vec(),
            "Space" if ctrl => vec![0x00],
            "Space" => b" ".to_vec(),
            base => {
                let c = base.chars().next().expect("single-char base token");
                if ctrl {
                    vec![c.to_ascii_lowercase() as u8 - b'a' + 1]
                } else {
                    c.to_string().into_bytes()
                }
            }
        };
        if mods.contains(KeyModifiers::ALT) {
            let mut escaped = vec![0x1b];
            escaped.append(&mut bytes);
            bytes = escaped;
        }
        bytes
    }

    /// Every `with_super` spelling in the desktop chord table is the
    /// protocol's own report for that chord, run through `encode_key`: the
    /// 94 table spellings are bytes the encoder actually emits.
    #[test]
    fn a_super_chord_is_spelled_the_way_the_table_spells_it() {
        for chord in view_core::native::chords::desktop_chords() {
            assert_eq!(
                encode_key(&kitty_event_for(chord.with_super)),
                Some(chord.with_super.to_string()),
                "chord {} with_super {}",
                chord.id,
                chord.with_super
            );
        }
    }

    /// Every `with_alt` spelling is reachable on a terminal with no kitty
    /// keyboard protocol at all: the legacy `ESC`-prefixed bytes for that
    /// chord, decoded independent of the table, come back byte-equal.
    #[test]
    fn every_alt_spelling_is_one_the_legacy_path_delivers() {
        for chord in view_core::native::chords::desktop_chords() {
            assert_eq!(
                encode_residue_bytes(&legacy_bytes_for(chord.with_alt), &[]),
                vec![chord.with_alt.to_string()],
                "chord {} with_alt {}",
                chord.id,
                chord.with_alt
            );
        }
    }

    /// The Alt chord an `ESC` in front of anything spells, which is the
    /// engine's own reading of the pair (termkey recurses past the escape
    /// and ors `KEYMOD_ALT` into whatever it finds). A user whose mapping
    /// is written against the chord gets it; one with no such mapping gets
    /// nvim's own degrade back to `<Esc>` and the key, which is why an
    /// unmapped doubled `ESC` still opens as two Escape keys.
    #[test]
    fn residue_an_escape_in_front_of_a_key_is_that_key_with_alt() {
        assert_eq!(encode_residue_bytes(b"\x1b", &[]), vec!["<Esc>"]);
        assert_eq!(encode_residue_bytes(b"\x1bx", &[]), vec!["<M-x>"]);
        assert_eq!(encode_residue_bytes(b"\x1b\r", &[]), vec!["<M-CR>"]);
        assert_eq!(encode_residue_bytes(b"\x1b<", &[]), vec!["<M-lt>"]);
        // Alt holds over a multi-byte character as much as an ASCII one:
        // crossterm's parser recurses on the bytes behind the `ESC` and
        // ors the modifier into whatever they decode to
        assert_eq!(
            encode_residue_bytes("\x1b\u{e9}".as_bytes(), &[]),
            vec!["<M-\u{e9}>"]
        );
        // two `ESC`s in one run are the Escape key with Alt held, and the
        // sequence behind a doubled `ESC` is that sequence with Alt held
        assert_eq!(encode_residue_bytes(b"\x1b\x1b", &[]), vec!["<M-Esc>"]);
        assert_eq!(encode_residue_bytes(b"\x1b\x1b[A", &[]), vec!["<M-Up>"]);
        // Alt is held, not accumulated: a run of escapes is one chord over
        // the key at the end of it, however many of them the terminal sent
        assert_eq!(encode_residue_bytes(b"\x1b\x1bx", &[]), vec!["<M-x>"]);
        assert_eq!(encode_residue_bytes(b"\x1b\x1b\x1b", &[]), vec!["<M-Esc>"]);
        // noise behind a doubled `ESC` leaves the escape the user pressed
        // carrying the Alt the outer one spelled: only this level's is
        // dropped with the bytes no character encodes
        assert_eq!(encode_residue_bytes(b"\x1b\x1b\x80", &[]), vec!["<M-Esc>"]);
        assert_eq!(encode_residue_bytes(b"\x1b\x80", &[]), vec!["<Esc>"]);
        // and the `ESC` that ends a run is the Escape key: this entry
        // point has no later read to make a chord out of it
        assert_eq!(
            encode_residue_bytes(b"ok\x1b", &[]),
            vec!["o", "k", "<Esc>"]
        );
    }

    #[test]
    fn residue_csi_and_ss3_arrows_decode_as_the_arrows_they_are() {
        // undecoded, the fragment forwards as literal "O","A" and, in
        // normal mode, opens a line and inserts text instead of moving the
        // cursor -- and dropping the buffer from the `ESC` costs every key
        // typed behind it
        assert_eq!(
            encode_residue_bytes(b"ok\x1b[Aon", &[]),
            vec!["o", "k", "<Up>", "o", "n"]
        );
        assert_eq!(
            encode_residue_bytes(b"ok\x1bOAon", &[]),
            vec!["o", "k", "<Up>", "o", "n"]
        );
    }

    #[test]
    fn residue_an_escape_run_no_table_names_is_consumed_whole() {
        // `ESC [ h` is a valid CSI (set mode), read as the sequence and
        // typed as nothing. An SS3 final no key has is nvim's `<M-O>` and
        // the byte after it
        assert_eq!(
            encode_residue_bytes(b"\x1b[hello", &[]),
            vec!["e", "l", "l", "o"]
        );
        assert_eq!(
            encode_residue_bytes(b"\x1bOhello", &[]),
            vec!["<M-O>", "h", "e", "l", "l", "o"]
        );
    }

    #[test]
    fn residue_the_linux_consoles_own_function_keys_decode_as_function_keys() {
        // `CSI [ A`..`CSI [ E` are F1-F5 where the entry lists them, and
        // an unknown sequence ending in its letter where it does not
        let linux = crate::fkeys::FunctionKeys::builtin(Some("linux"));
        let names = |run: &[u8]| -> Vec<String> {
            decode_residue_forced_under(run, &[], &linux)
                .into_iter()
                .filter_map(|msg| match msg {
                    Msg::Key(key) => Some(key.notation),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(names(b"\x1b[[A"), vec!["<F1>"]);
        assert_eq!(names(b"\x1b[[Eok"), vec!["<F5>", "o", "k"]);
        assert_eq!(encode_residue_bytes(b"\x1b[[A", &[]), vec!["A"]);
    }

    #[test]
    fn residue_modified_and_keypad_sequences_carry_their_modifiers() {
        assert_eq!(encode_residue_bytes(b"\x1b[1;5A", &[]), vec!["<C-Up>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[3~", &[]), vec!["<Del>"]);
        assert_eq!(
            encode_residue_bytes(b"\x1b[6;2~", &[]),
            vec!["<S-PageDown>"]
        );
        assert_eq!(encode_residue_bytes(b"\x1b[Z", &[]), vec!["<S-Tab>"]);
    }

    #[test]
    fn residue_keyboard_protocol_forms_decode_like_crossterms_own_parser() {
        // the same bytes `kitty_key_decode`'s pty test drives through
        // crossterm: one terminal, two readers, one answer
        assert_eq!(encode_residue_bytes(b"\x1b[13;2u", &[]), vec!["<S-CR>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[105;5u", &[]), vec!["<C-i>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[27u", &[]), vec!["<Esc>"]);
        // and the run is finished: an Escape the terminal spelled in full
        // must never sit in the pending tail waiting out an escape timeout
        // whose whole job is to resolve a run that stopped short
        assert_eq!(decode_residue(b"\x1b[27u", &[]).unfinished, 0);
        // xterm's modifyOtherKeys spelling of the same kind of key
        assert_eq!(encode_residue_bytes(b"\x1b[27;5;13~", &[]), vec!["<C-CR>"]);
        // an alternate-key pair reports both the key and what it typed,
        // and the buffer gets what it typed
        assert_eq!(encode_residue_bytes(b"\x1b[97:65;2u", &[]), vec!["A"]);
        // a release is not a keypress, and its event type says so
        assert!(encode_residue_bytes(b"\x1b[97;5:3u", &[]).is_empty());
        assert_eq!(encode_residue_bytes(b"\x1b[97;5:1u", &[]), vec!["<C-a>"]);
        // the function-key rows above F12, which the same terminals send,
        // numbered as nvim numbers them
        assert_eq!(encode_residue_bytes(b"\x1b[28~", &[]), vec!["<F15>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[34~", &[]), vec!["<F20>"]);
    }

    /// One key name with its modifiers in a fixed order: nvim writes
    /// `<M-C-F1>` where this encoder writes `<C-M-F1>`, and `nvim_input`
    /// reads both as one key.
    fn same_key(notation: &str) -> String {
        let Some(inner) = notation.strip_prefix('<').and_then(|n| n.strip_suffix('>')) else {
            return notation.to_string();
        };
        let mut parts: Vec<&str> = inner.split('-').collect();
        let key = parts.pop().unwrap_or_default();
        parts.sort_unstable();
        parts.push(key);
        format!("<{}>", parts.join("-"))
    }

    /// Bare nvim v0.12.4 under a pty, each sequence read through
    /// `keytrans(getcharstr())` (`nvim -u NONE -i NONE -n`), one row per
    /// xterm modifier parameter from 2 to 16, F1 to F12 across.
    /// `tmux-256color`, `xterm-256color` (their database entries) and
    /// `xterm-ghostty` (the host had none, so nvim's built-in entry) named
    /// every sequence alike, and `screen-256color`, whose entry stops at
    /// `kf12`, the way an unknown `TERM` does.
    const NVIM_XTERM_LAYOUT: [&str; 15] = [
        "<F13> <F14> <F15> <F16> <F17> <F18> <F19> <F20> <F21> <F22> <F23> <F24>",
        "<F49> <F50> <F51> <F52> <F53> <F54> <F55> <F56> <F57> <F58> <F59> <F60>",
        "<F61> <F62> <F63> <M-S-F4> <M-S-F5> <M-S-F6> <M-S-F7> <M-S-F8> <M-S-F9> <M-S-F10> <M-S-F11> <M-S-F12>",
        "<F25> <F26> <F27> <F28> <F29> <F30> <F31> <F32> <F33> <F34> <F35> <F36>",
        "<F37> <F38> <F39> <F40> <F41> <F42> <F43> <F44> <F45> <F46> <F47> <F48>",
        "<M-C-F1> <M-C-F2> <M-C-F3> <M-C-F4> <M-C-F5> <M-C-F6> <M-C-F7> <M-C-F8> <M-C-F9> <M-C-F10> <M-C-F11> <M-C-F12>",
        "<M-C-S-F1> <M-C-S-F2> <M-C-S-F3> <M-C-S-F4> <M-C-S-F5> <M-C-S-F6> <M-C-S-F7> <M-C-S-F8> <M-C-S-F9> <M-C-S-F10> <M-C-S-F11> <M-C-S-F12>",
        "<D-F1> <D-F2> <D-F3> <D-F4> <D-F5> <D-F6> <D-F7> <D-F8> <D-F9> <D-F10> <D-F11> <D-F12>",
        "<S-D-F1> <S-D-F2> <S-D-F3> <S-D-F4> <S-D-F5> <S-D-F6> <S-D-F7> <S-D-F8> <S-D-F9> <S-D-F10> <S-D-F11> <S-D-F12>",
        "<M-D-F1> <M-D-F2> <M-D-F3> <M-D-F4> <M-D-F5> <M-D-F6> <M-D-F7> <M-D-F8> <M-D-F9> <M-D-F10> <M-D-F11> <M-D-F12>",
        "<M-S-D-F1> <M-S-D-F2> <M-S-D-F3> <M-S-D-F4> <M-S-D-F5> <M-S-D-F6> <M-S-D-F7> <M-S-D-F8> <M-S-D-F9> <M-S-D-F10> <M-S-D-F11> <M-S-D-F12>",
        "<C-D-F1> <C-D-F2> <C-D-F3> <C-D-F4> <C-D-F5> <C-D-F6> <C-D-F7> <C-D-F8> <C-D-F9> <C-D-F10> <C-D-F11> <C-D-F12>",
        "<C-S-D-F1> <C-S-D-F2> <C-S-D-F3> <C-S-D-F4> <C-S-D-F5> <C-S-D-F6> <C-S-D-F7> <C-S-D-F8> <C-S-D-F9> <C-S-D-F10> <C-S-D-F11> <C-S-D-F12>",
        "<M-C-D-F1> <M-C-D-F2> <M-C-D-F3> <M-C-D-F4> <M-C-D-F5> <M-C-D-F6> <M-C-D-F7> <M-C-D-F8> <M-C-D-F9> <M-C-D-F10> <M-C-D-F11> <M-C-D-F12>",
        "<M-C-S-D-F1> <M-C-S-D-F2> <M-C-S-D-F3> <M-C-S-D-F4> <M-C-S-D-F5> <M-C-S-D-F6> <M-C-S-D-F7> <M-C-S-D-F8> <M-C-S-D-F9> <M-C-S-D-F10> <M-C-S-D-F11> <M-C-S-D-F12>",
    ];
    const NVIM_NO_KF: [&str; 15] = [
        "<S-F1> <S-F2> <S-F3> <S-F4> <S-F5> <S-F6> <S-F7> <S-F8> <S-F9> <S-F10> <S-F11> <S-F12>",
        "<M-F1> <M-F2> <M-F3> <M-F4> <M-F5> <M-F6> <M-F7> <M-F8> <M-F9> <M-F10> <M-F11> <M-F12>",
        "<M-S-F1> <M-S-F2> <M-S-F3> <M-S-F4> <M-S-F5> <M-S-F6> <M-S-F7> <M-S-F8> <M-S-F9> <M-S-F10> <M-S-F11> <M-S-F12>",
        "<C-F1> <C-F2> <C-F3> <C-F4> <C-F5> <C-F6> <C-F7> <C-F8> <C-F9> <C-F10> <C-F11> <C-F12>",
        "<C-S-F1> <C-S-F2> <C-S-F3> <C-S-F4> <C-S-F5> <C-S-F6> <C-S-F7> <C-S-F8> <C-S-F9> <C-S-F10> <C-S-F11> <C-S-F12>",
        "<M-C-F1> <M-C-F2> <M-C-F3> <M-C-F4> <M-C-F5> <M-C-F6> <M-C-F7> <M-C-F8> <M-C-F9> <M-C-F10> <M-C-F11> <M-C-F12>",
        "<M-C-S-F1> <M-C-S-F2> <M-C-S-F3> <M-C-S-F4> <M-C-S-F5> <M-C-S-F6> <M-C-S-F7> <M-C-S-F8> <M-C-S-F9> <M-C-S-F10> <M-C-S-F11> <M-C-S-F12>",
        "<D-F1> <D-F2> <D-F3> <D-F4> <D-F5> <D-F6> <D-F7> <D-F8> <D-F9> <D-F10> <D-F11> <D-F12>",
        "<S-D-F1> <S-D-F2> <S-D-F3> <S-D-F4> <S-D-F5> <S-D-F6> <S-D-F7> <S-D-F8> <S-D-F9> <S-D-F10> <S-D-F11> <S-D-F12>",
        "<M-D-F1> <M-D-F2> <M-D-F3> <M-D-F4> <M-D-F5> <M-D-F6> <M-D-F7> <M-D-F8> <M-D-F9> <M-D-F10> <M-D-F11> <M-D-F12>",
        "<M-S-D-F1> <M-S-D-F2> <M-S-D-F3> <M-S-D-F4> <M-S-D-F5> <M-S-D-F6> <M-S-D-F7> <M-S-D-F8> <M-S-D-F9> <M-S-D-F10> <M-S-D-F11> <M-S-D-F12>",
        "<C-D-F1> <C-D-F2> <C-D-F3> <C-D-F4> <C-D-F5> <C-D-F6> <C-D-F7> <C-D-F8> <C-D-F9> <C-D-F10> <C-D-F11> <C-D-F12>",
        "<C-S-D-F1> <C-S-D-F2> <C-S-D-F3> <C-S-D-F4> <C-S-D-F5> <C-S-D-F6> <C-S-D-F7> <C-S-D-F8> <C-S-D-F9> <C-S-D-F10> <C-S-D-F11> <C-S-D-F12>",
        "<M-C-D-F1> <M-C-D-F2> <M-C-D-F3> <M-C-D-F4> <M-C-D-F5> <M-C-D-F6> <M-C-D-F7> <M-C-D-F8> <M-C-D-F9> <M-C-D-F10> <M-C-D-F11> <M-C-D-F12>",
        "<M-C-S-D-F1> <M-C-S-D-F2> <M-C-S-D-F3> <M-C-S-D-F4> <M-C-S-D-F5> <M-C-S-D-F6> <M-C-S-D-F7> <M-C-S-D-F8> <M-C-S-D-F9> <M-C-S-D-F10> <M-C-S-D-F11> <M-C-S-D-F12>",
    ];
    const NVIM_OTHER_SPELLINGS: [(&[u8], &str, &str); 15] = [
        (b"\x1b[13~", "<F3>", "<F3>"),
        (b"\x1b[13;2~", "<S-F3>", "<S-F3>"),
        (b"\x1b[13;5~", "<C-F3>", "<C-F3>"),
        (b"\x1b[25~", "<F13>", "<F13>"),
        (b"\x1b[26~", "<F14>", "<F14>"),
        (b"\x1b[28~", "<F15>", "<F15>"),
        (b"\x1b[29~", "<F16>", "<F16>"),
        (b"\x1b[31~", "<F17>", "<F17>"),
        (b"\x1b[32~", "<F18>", "<F18>"),
        (b"\x1b[33~", "<F19>", "<F19>"),
        (b"\x1b[34~", "<F20>", "<F20>"),
        (b"\x1bOP", "<F1>", "<F1>"),
        (b"\x1bOQ", "<F2>", "<F2>"),
        (b"\x1bOR", "<F3>", "<F3>"),
        (b"\x1bOS", "<F4>", "<F4>"),
    ];

    /// xterm's encoding of F1 to F12 under modifier parameter `m`.
    fn xterm_modified(n: usize, m: usize) -> Vec<u8> {
        const TILDE: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
        if n < 4 {
            format!("\x1b[1;{m}{}", char::from(b"PQRS"[n])).into_bytes()
        } else {
            format!("\x1b[{};{m}~", TILDE[n - 4]).into_bytes()
        }
    }

    #[test]
    fn residue_function_keys_are_named_as_nvim_names_them_under_the_same_term() {
        for (term, nvim, spelled) in [
            ("tmux-256color", NVIM_XTERM_LAYOUT, 1),
            ("xterm-256color", NVIM_XTERM_LAYOUT, 1),
            ("xterm-ghostty", NVIM_XTERM_LAYOUT, 1),
            ("screen-256color", NVIM_NO_KF, 2),
        ] {
            let fkeys = FunctionKeys::builtin(Some(term));
            let view = |bytes: &[u8]| -> Vec<String> {
                decode_residue_forced_under(bytes, &[], &fkeys)
                    .into_iter()
                    .filter_map(|msg| match msg {
                        Msg::Key(key) => Some(same_key(&key.notation)),
                        _ => None,
                    })
                    .collect()
            };
            for (row, names) in nvim.iter().enumerate() {
                for (n, name) in names.split(' ').enumerate() {
                    let bytes = xterm_modified(n, row + 2);
                    assert_eq!(
                        view(&bytes),
                        vec![same_key(name)],
                        "{term}: {:?}",
                        String::from_utf8_lossy(&bytes)
                    );
                }
            }
            for (bytes, under_kf, under_none) in NVIM_OTHER_SPELLINGS {
                let name = if spelled == 1 { under_kf } else { under_none };
                assert_eq!(
                    view(bytes),
                    vec![same_key(name)],
                    "{term}: {:?}",
                    String::from_utf8_lossy(bytes)
                );
            }
        }
    }

    /// The run a terminal type names a function key is read whole, ahead
    /// of the CSI grammar that would end it early, and a cut one waits for
    /// the read that finishes it.
    #[test]
    fn residue_a_function_key_the_term_names_outranks_the_csi_grammar() {
        let rxvt = FunctionKeys::builtin(Some("rxvt"));
        assert_eq!(
            decode_residue_forced_under(b"\x1b[23$j", &[], &rxvt)
                .into_iter()
                .filter_map(|msg| match msg {
                    Msg::Key(key) => Some(key.notation),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            ["<F21>", "j"]
        );
        let interix = FunctionKeys::builtin(Some("interix"));
        assert_eq!(decode_residue_under(b"\x1bF", &[], &interix).unfinished, 2);
        assert_eq!(
            decode_residue_under(b"\x1bF", &[], &FunctionKeys::default()).unfinished,
            0
        );
        assert!(matches!(
            &decode_residue_under(b"\x1b\x1bFA", &[], &interix).msgs[..],
            [Msg::Key(key)] if key.notation == "<M-F10>"
        ));
    }

    /// The kitty protocol's other spelling of a functional key: a
    /// private-use codepoint in a `CSI u`, which crossterm names through
    /// `translate_functional_key_code` and which this table has to name
    /// the same way or a real keypress arrives as a glyph nobody has a key
    /// for.
    #[test]
    fn residue_kitty_functional_codepoints_are_the_keys_crossterm_names() {
        // the empty rows are the keys nvim has no notation for, which
        // crossterm's own events also end as nothing
        let named: [(u32, &[&str]); 15] = [
            (57358, &[]),        // CapsLock
            (57363, &[]),        // Menu
            (57376, &["<F13>"]), // the row `CSI 25 ~` also spells
            (57398, &["<F35>"]), // the last one nvim can name
            (57399, &["0"]),     // the keypad digits, as the digits
            (57408, &["9"]),     // they type
            (57411, &["*"]),
            (57414, &["<CR>"]),   // keypad Enter
            (57417, &["<Left>"]), // the keypad's own arrows
            (57422, &["<PageDown>"]),
            (57426, &["<Del>"]),
            (57427, &[]), // KeypadBegin
            (57430, &[]), // a media key
            (57441, &[]), // a bare modifier key
            (57454, &[]), // the last codepoint in the block
        ];
        for (code, expected) in named {
            assert_eq!(
                encode_residue_bytes(format!("\x1b[{code}u").as_bytes(), &[]),
                expected.to_vec(),
                "CSI {code} u"
            );
        }
        // a modifier rides one exactly as it rides any other key
        assert_eq!(encode_residue_bytes(b"\x1b[57376;5u", &[]), vec!["<C-F13>"]);
        // and nothing in the block reaches the buffer as its glyph
        for code in FUNCTIONAL_FIRST..=FUNCTIONAL_LAST {
            let glyph = char::from_u32(code).map(|typed| typed.to_string());
            assert!(
                !encode_residue_bytes(format!("\x1b[{code}u").as_bytes(), &[])
                    .iter()
                    .any(|notation| Some(notation) == glyph.as_ref()),
                "CSI {code} u types the private-use glyph nobody pressed"
            );
        }
    }

    /// The console keys a terminfo entry can name, by the name a row of
    /// `console.tsv` gives them.
    fn console_code(name: &str) -> KeyCode {
        match name {
            "Up" => KeyCode::Up,
            "Down" => KeyCode::Down,
            "Right" => KeyCode::Right,
            "Left" => KeyCode::Left,
            "Home" => KeyCode::Home,
            "End" => KeyCode::End,
            "Insert" => KeyCode::Insert,
            "Delete" => KeyCode::Delete,
            "PageUp" => KeyCode::PageUp,
            "PageDown" => KeyCode::PageDown,
            "BackTab" => KeyCode::BackTab,
            function => KeyCode::F(function[1..].parse().unwrap()),
        }
    }

    /// Each row of `console.tsv` as the event the console hands view.
    fn console_events() -> Vec<(KeyEvent, Vec<&'static str>)> {
        include_str!("../tests/fixtures/terminfo/console.tsv")
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| {
                let fields: Vec<&str> = line.split('\t').collect();
                let mut mods = KeyModifiers::NONE;
                for (field, held) in fields[1..4].iter().zip([
                    KeyModifiers::SHIFT,
                    KeyModifiers::ALT,
                    KeyModifiers::CONTROL,
                ]) {
                    if *field == "1" {
                        mods |= held;
                    }
                }
                (
                    KeyEvent::new(console_code(fields[0]), mods),
                    fields[4..].to_vec(),
                )
            })
            .collect()
    }

    fn console_name(ev: &KeyEvent, fkeys: &FunctionKeys) -> Vec<String> {
        console_key(ev, fkeys)
            .unwrap_or_else(|| encode_terminal_key(ev, false))
            .map_or_else(Vec::new, |name| canonical_keys(&name))
    }

    /// nvim 0.12.4 on Windows, in a console, named each key with `TERM`
    /// unset (the console's own `vtpcon` entry) and set to
    /// `xterm-256color`, `conemu` and `win32con`.
    #[test]
    fn a_console_key_reaches_nvim_under_the_name_its_term_gives_it() {
        let tables = [
            FunctionKeys::builtin(Some("vtpcon")),
            FunctionKeys::builtin(Some("xterm-256color")),
            FunctionKeys::builtin(Some("conemu")),
            FunctionKeys::builtin(Some("win32con")),
        ];
        let events = console_events();
        assert_eq!(events.len(), 177);
        for (ev, names) in &events {
            assert_eq!(names.len(), tables.len());
            for (table, name) in tables.iter().zip(names) {
                assert_eq!(console_name(ev, table), canonical_keys(name), "{ev:?}");
            }
        }
    }

    /// The console route names a key as the byte decoder names the bytes
    /// the console sends nvim for it, under every family's entry.
    #[test]
    fn a_console_key_is_named_as_its_bytes_are_under_every_entry() {
        let families = [
            "vtpcon",
            "conemu",
            "win32con",
            "xterm-256color",
            "tmux-256color",
            "screen-256color",
            "rxvt-unicode-256color",
            "putty-256color",
            "linux",
            "interix",
            "iterm2",
            "xterm-ghostty",
            "st-256color",
            "vte-256color",
            "cygwin",
            "view-unknown-term",
        ];
        for term in families {
            let table = FunctionKeys::builtin(Some(term));
            for (ev, _) in console_events() {
                let bytes = console_bytes(&ev).unwrap();
                let decoded: Vec<String> = decode_residue_forced_under(&bytes, &[], &table)
                    .into_iter()
                    .filter_map(|msg| match msg {
                        Msg::Key(key) => Some(key.notation),
                        _ => None,
                    })
                    .flat_map(|name| canonical_keys(&name))
                    .collect();
                assert_eq!(console_name(&ev, &table), decoded, "{term} {ev:?}");
            }
        }
        let release = KeyEvent {
            kind: KeyEventKind::Release,
            ..KeyEvent::new(KeyCode::F(1), KeyModifiers::SHIFT)
        };
        let xterm = FunctionKeys::builtin(Some("xterm-256color"));
        assert_eq!(console_key(&release, &xterm), None);
        let held = KeyEvent::new(KeyCode::F(1), KeyModifiers::SUPER | KeyModifiers::SHIFT);
        assert_eq!(console_key(&held, &xterm), None);
    }

    #[test]
    fn residue_a_terminal_report_is_consumed_rather_than_typed() {
        // `CSI R` answers "where is the cursor" and shares its final byte
        // with F3. An empty first parameter is what tells the two apart:
        // a position report always names a row, the modifier form never
        // does
        assert!(encode_residue_bytes(b"\x1b[1;40R", &[]).is_empty());
        assert!(encode_residue_bytes(b"\x1b[2;5R", &[]).is_empty());
        // and a bare one is a report crossterm cannot parse and types
        // nothing from, rather than the F3 that final byte also spells
        assert!(encode_residue_bytes(b"\x1b[R", &[]).is_empty());
        // the one spelling that is the key: a leading `;`, which is the
        // modifier form and never a position
        assert_eq!(encode_residue_bytes(b"\x1b[;5R", &[]), vec!["<C-F3>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[;2R", &[]), vec!["<S-F3>"]);
        // a literal `0` where the modifier form has nothing is a numbered
        // report, which crossterm reads as a position and types nothing
        // from -- the two are one value once parsed, so only the bytes
        // tell them apart
        assert!(encode_residue_bytes(b"\x1b[0R", &[]).is_empty());
        assert!(encode_residue_bytes(b"\x1b[0;5R", &[]).is_empty());
        // xterm's and tmux's modified F3 on row 1, which reaches this
        // decoder only once the probe has consumed its own answer
        assert_eq!(encode_residue_bytes(b"\x1b[1;2R", &[]), vec!["<S-F3>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[1;5R", &[]), vec!["<C-F3>"]);
        assert_eq!(encode_residue_bytes(b"\x1b[1;3R", &[]), vec!["<M-F3>"]);
        // SS3 keeps its own F3, which crossterm names too
        assert_eq!(encode_residue_bytes(b"\x1bOR", &[]), vec!["<F3>"]);
        for report in [
            // an SGR mouse press, which typed through is nine keystrokes
            b"\x1b[<0;24;10M".as_slice(),
            // focus in and out, which are messages of their own
            b"\x1b[I".as_slice(),
            b"\x1b[O".as_slice(),
            // a key no table here names, in a form that cannot be anything
            // but a sequence
            b"\x1b[3;2;9^".as_slice(),
        ] {
            assert!(
                encode_residue_bytes(report, &[]).is_empty(),
                "{report:?} must not reach the buffer"
            );
        }
        // and the keys behind one still do
        assert_eq!(
            encode_residue_bytes(b"\x1b[<0;24;10Mok", &[]),
            vec!["o", "k"]
        );
    }

    #[test]
    fn residue_a_string_report_is_consumed_only_once_its_terminator_lands() {
        // DCS, OSC and APC answers: consumed whole, keys behind them kept
        for report in [
            b"\x1bP1$r0m\x1b\\ok".as_slice(),
            b"\x1b]11;rgb:1f1f/1f1f/1f1f\x07ok".as_slice(),
            b"\x1b_Gi=1;OK\x1b\\ok".as_slice(),
        ] {
            assert_eq!(
                encode_residue_bytes(report, &[]),
                vec!["o", "k"],
                "{report:?} must be consumed whole"
            );
        }
        // without a terminator the same two bytes are the Alt chord they
        // also are
        assert_eq!(encode_residue_bytes(b"\x1bP", &[]), vec!["<M-P>"]);
        assert_eq!(encode_residue_bytes(b"\x1b]", &[]), vec!["<M-]>"]);
    }

    #[test]
    fn residue_a_terminated_string_is_the_report_whatever_it_could_spell() {
        // the ceiling of the rule above, stated: these bytes are also
        // `Alt+]`, `1`, `2`, `Ctrl+G`, and in one read they are read as
        // the report. A terminal sending one unasked is ordinary; a
        // keyboard producing that run inside a single read is not, and
        // typing a report's body runs it as normal-mode commands
        assert!(encode_residue_bytes(b"\x1b]12\x07", &[]).is_empty());
    }

    /// Every modifier combination a legacy terminal can spell, as the
    /// parameter it spells it with: bit 1 shift, bit 2 alt, bit 4 ctrl,
    /// biased by one.
    fn modifier_params() -> impl Iterator<Item = (u32, KeyModifiers)> {
        (0..8).map(|bits| {
            let mut mods = KeyModifiers::empty();
            if bits & 0b001 != 0 {
                mods |= KeyModifiers::SHIFT;
            }
            if bits & 0b010 != 0 {
                mods |= KeyModifiers::ALT;
            }
            if bits & 0b100 != 0 {
                mods |= KeyModifiers::CONTROL;
            }
            (bits + 1, mods)
        })
    }

    /// What one decoded message reads as, for a corpus that has to name
    /// mouse reports and pastes as well as keys.
    fn rendered(msgs: Vec<Msg>) -> Vec<String> {
        msgs.into_iter()
            .map(|msg| match msg {
                Msg::Key(key) => key.notation,
                Msg::Paste(text) => format!("paste:{text}"),
                Msg::Mouse(m) => format!(
                    "mouse:{}:{}:{}:{}:{}",
                    m.button, m.action, m.modifier, m.row, m.col
                ),
                other => format!("{other:?}"),
            })
            .collect()
    }

    /// The whole population the unix read path took over from crossterm's
    /// parser, walked one byte run at a time.
    ///
    /// The expectations are written out by hand from that parser's own
    /// source (crossterm 0.29, `event/sys/unix/parse.rs`) rather than
    /// obtained from it: `parse_event` is private and crossterm's public
    /// reader is built once per process against the real terminal, so no
    /// test can put bytes of its own through it. What each run means is
    /// stated as the `(KeyCode, KeyModifiers)` that parser resolves it to,
    /// leaving the naming of that pair to [`encode_key`], which the tests
    /// above hold to the pinned engine's own answers.
    ///
    /// Four readings are deliberately not crossterm's, and each is pinned
    /// on its own above: an `ESC` in front of another `ESC` or a whole
    /// sequence is Alt over it rather than an Escape key of its own
    /// (`residue_an_escape_in_front_of_a_key_is_that_key_with_alt`), a
    /// trailing `ESC` waits for the byte that would make it a chord
    /// instead of being read at once (same pin), a CSI no table names is
    /// consumed rather than raising an error
    /// (`residue_an_escape_run_no_table_names_is_consumed_whole`), and a
    /// run whose final byte has not arrived is reported as a tail rather
    /// than held in a buffer with no timeout
    /// (`a_run_out_of_time_is_the_alt_chord_its_bytes_spell`). The first
    /// two are the engine's own reading of those bytes, which is the
    /// contract this decoder answers to.
    #[test]
    fn every_crossterm_key_event_decodes_identically() {
        let expected = |code, mods| vec![encode_key(&KeyEvent::new(code, mods)).unwrap()];
        // the cursor and edit keys in both of their spellings, at every
        // modifier a terminal can put on them
        for (final_byte, code) in [
            (b'A', KeyCode::Up),
            (b'B', KeyCode::Down),
            (b'C', KeyCode::Right),
            (b'D', KeyCode::Left),
            (b'H', KeyCode::Home),
            (b'F', KeyCode::End),
        ] {
            assert_eq!(
                encode_residue_bytes(&[0x1b, b'[', final_byte], &[]),
                expected(code, KeyModifiers::NONE)
            );
            assert_eq!(
                encode_residue_bytes(&[0x1b, b'O', final_byte], &[]),
                expected(code, KeyModifiers::NONE)
            );
            for (param, mods) in modifier_params() {
                let run = format!("\x1b[1;{param}{}", char::from(final_byte));
                assert_eq!(
                    encode_residue_bytes(run.as_bytes(), &[]),
                    expected(code, mods),
                    "{run:?}"
                );
            }
        }
        // the keypad and function keys, in the `~` form and the modifier
        // parameter crossterm reads off the same field
        for (param, code) in [
            (2, KeyCode::Insert),
            (3, KeyCode::Delete),
            (5, KeyCode::PageUp),
            (6, KeyCode::PageDown),
            (11, KeyCode::F(1)),
            (12, KeyCode::F(2)),
            (13, KeyCode::F(3)),
            (14, KeyCode::F(4)),
            (15, KeyCode::F(5)),
            (17, KeyCode::F(6)),
            (18, KeyCode::F(7)),
            (19, KeyCode::F(8)),
            (20, KeyCode::F(9)),
            (21, KeyCode::F(10)),
            (23, KeyCode::F(11)),
            (24, KeyCode::F(12)),
        ] {
            assert_eq!(
                encode_residue_bytes(format!("\x1b[{param}~").as_bytes(), &[]),
                expected(code, KeyModifiers::NONE)
            );
            for (modifier, mods) in modifier_params() {
                assert_eq!(
                    encode_residue_bytes(format!("\x1b[{param};{modifier}~").as_bytes(), &[]),
                    expected(code, mods),
                    "CSI {param};{modifier}~"
                );
            }
        }
        // F1-F4's SS3 spelling, the one a terminal sends unmodified
        for (final_byte, code) in [
            (b'P', KeyCode::F(1)),
            (b'Q', KeyCode::F(2)),
            (b'R', KeyCode::F(3)),
            (b'S', KeyCode::F(4)),
        ] {
            assert_eq!(
                encode_residue_bytes(&[0x1b, b'O', final_byte], &[]),
                expected(code, KeyModifiers::NONE)
            );
        }
        // `ESC` and a printable is that key with Alt held, which is how
        // crossterm's parser reads the pair (it recurses on the bytes
        // behind the `ESC` and ors the modifier in)
        for byte in b' '..=b'~' {
            let typed = char::from(byte);
            // except the two bytes an escape sequence opens with, which
            // are that opening until the read that finishes it
            if typed == '[' || typed == 'O' {
                continue;
            }
            assert_eq!(
                encode_residue_bytes(&[0x1b, byte], &[]),
                expected(KeyCode::Char(typed), KeyModifiers::ALT),
                "ESC {typed}"
            );
        }
        // every C0 byte is one key and exactly one, whatever it is named
        for byte in 0x00..=0x1f_u8 {
            assert_eq!(
                encode_residue_bytes(&[byte], &[]).len(),
                1,
                "the byte {byte:#04x} decodes to one key"
            );
        }
        // the kitty protocol's own form for the same keys
        for (code, key) in [
            (13, KeyCode::Enter),
            (27, KeyCode::Esc),
            (9, KeyCode::Tab),
            (127, KeyCode::Backspace),
            (97, KeyCode::Char('a')),
        ] {
            for (param, mods) in modifier_params() {
                // crossterm drops a Shift held with Alt or Ctrl over a
                // letter, which nvim's own reader keeps
                let want = match (code, param) {
                    (97, 4) => vec!["<M-A>".to_string()],
                    (97, 6) => vec!["<C-S-a>".to_string()],
                    (97, 8) => vec!["<C-S-M-a>".to_string()],
                    _ => expected(key, mods),
                };
                assert_eq!(
                    encode_residue_bytes(format!("\x1b[{code};{param}u").as_bytes(), &[]),
                    want,
                    "CSI {code};{param}u"
                );
            }
        }
        // focus in and out reach no key at all, in either decoder: typed
        // through they would open a line or insert at the line start
        assert!(encode_residue_bytes(b"\x1b[I", &[]).is_empty());
        assert!(encode_residue_bytes(b"\x1b[O", &[]).is_empty());
        // a paste is one message however much of an escape sequence its
        // body spells
        assert_eq!(
            rendered(decode_residue(b"\x1b[200~a\x1b[Ab\x1b[201~", &[]).msgs),
            vec!["paste:a\x1b[Ab"]
        );
    }

    /// The mouse forms are the half of the population no key notation can
    /// carry, so they are walked against the [`MouseInput`] they encode to
    /// rather than against a notation.
    ///
    /// Same provenance as the corpus above: read off crossterm's `parse_cb`
    /// and its three mouse parsers by hand.
    #[test]
    fn every_crossterm_mouse_report_decodes_identically() {
        // SGR (`?1006h`), the form a modern terminal answers with: press,
        // drag, release, and each wheel direction, at column 10 row 5 on
        // the wire and one less than that in every cell coordinate
        for (bytes, expected) in [
            (b"\x1b[<0;10;5M".as_slice(), "mouse:left:press::4:9"),
            (b"\x1b[<1;10;5M".as_slice(), "mouse:middle:press::4:9"),
            (b"\x1b[<2;10;5M".as_slice(), "mouse:right:press::4:9"),
            (b"\x1b[<0;10;5m".as_slice(), "mouse:left:release::4:9"),
            (b"\x1b[<32;10;5M".as_slice(), "mouse:left:drag::4:9"),
            (b"\x1b[<35;10;5M".as_slice(), "mouse:move:move::4:9"),
            (b"\x1b[<64;10;5M".as_slice(), "mouse:wheel:up::4:9"),
            (b"\x1b[<65;10;5M".as_slice(), "mouse:wheel:down::4:9"),
            (b"\x1b[<66;10;5M".as_slice(), "mouse:wheel:left::4:9"),
            (b"\x1b[<67;10;5M".as_slice(), "mouse:wheel:right::4:9"),
            // the modifier bits ride in the same field as the button
            (b"\x1b[<4;10;5M".as_slice(), "mouse:left:press:S-:4:9"),
            (b"\x1b[<8;10;5M".as_slice(), "mouse:left:press:M-:4:9"),
            (b"\x1b[<16;10;5M".as_slice(), "mouse:left:press:C-:4:9"),
            (b"\x1b[<28;10;5M".as_slice(), "mouse:left:press:C-S-M-:4:9"),
        ] {
            assert_eq!(
                rendered(decode_residue(bytes, &[]).msgs),
                vec![expected.to_owned()],
                "{bytes:?}"
            );
        }
        // X10's form, where the button and both coordinates are three raw
        // bytes behind the final rather than parameters -- and so the one
        // form of the three that a read boundary can cut in half
        assert_eq!(
            rendered(decode_residue(b"\x1b[M\x20\x2a\x25", &[]).msgs),
            vec!["mouse:left:press::4:9"]
        );
        assert_eq!(decode_residue(b"\x1b[M\x20\x2a", &[]).unfinished, 5);
        // rxvt's (`?1015h`), the same parameters without the `<` and with
        // the button carrying X10's bias
        assert_eq!(
            rendered(decode_residue(b"\x1b[32;10;5M", &[]).msgs),
            vec!["mouse:left:press::4:9"]
        );
        // a button this vocabulary does not name consumes its report
        // rather than typing it
        assert!(decode_residue(b"\x1b[<200;10;5M", &[]).msgs.is_empty());
        // and the keys behind a report are the keys they were
        assert_eq!(
            rendered(decode_residue(b"\x1b[<0;10;5Mok", &[]).msgs),
            vec!["mouse:left:press::4:9", "o", "k"]
        );
    }

    #[test]
    fn a_run_out_of_time_is_the_alt_chord_its_bytes_spell() {
        // the engine's own `ttimeoutlen` flush: what a terminal never
        // finished sending is read as Alt over the byte that failed to
        // open a sequence, with the parameters behind it typed as the
        // characters they are, so a user who presses Escape and nothing
        // else still gets a key rather than a decoder waiting forever
        let notations = |run: &[u8]| {
            decode_residue_forced(run, &[])
                .into_iter()
                .filter_map(|msg| match msg {
                    Msg::Key(key) => Some(key.notation),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(notations(b"\x1b["), vec!["<M-[>"]);
        assert_eq!(notations(b"\x1bO"), vec!["<M-O>"]);
        assert_eq!(notations(b"\x1b[1;5"), vec!["<M-[>", "1", ";", "5"]);
        // an `ESC` with nothing behind it is the Escape key, and the
        // escapes in front of one are Alt over it
        assert_eq!(notations(b"\x1b"), vec!["<Esc>"]);
        assert_eq!(notations(b"\x1b\x1b"), vec!["<M-Esc>"]);
        assert_eq!(notations(b"\x1b\x1b\x1b"), vec!["<M-Esc>"]);
        // a character the read cut in half is unfinished bytes, not a key:
        // its lead byte forced as Latin-1 types one nobody pressed, so the
        // escapes are read alone and the fragment is dropped -- termkey
        // eats the same bytes on its own forced pass
        assert_eq!(notations(b"\x1b\xc3"), vec!["<Esc>"]);
        assert_eq!(notations(b"\x1b\xe2\x82"), vec!["<Esc>"]);
        assert_eq!(notations(b"\x1b\x1b\xc3"), vec!["<M-Esc>"]);
        // the keys in front of a half-arrived run are the keys they were
        assert_eq!(notations(b"ok\x1b["), vec!["o", "k", "<M-[>"]);
        // and a finished run is decoded exactly as it is without this
        assert_eq!(notations(b"\x1b[A"), vec!["<Up>"]);
    }

    #[test]
    fn only_an_escape_run_is_ever_flushed_by_a_timeout() {
        assert!(forceable(b"\x1b["), "a bare CSI introducer waits on a key");
        assert!(forceable(b"\x1bO"));
        // a paste's closer arrives when the pasted text ends, which no
        // keystroke timeout bounds -- and an `ESC` in front of the opener
        // does not make one out of it
        assert!(!forceable(b"\x1b[200~half a paste"));
        assert!(!forceable(b"\x1b\x1b[200~half"));
        // and half a character is not an escape run at all
        assert!(!forceable(&"\u{e9}".as_bytes()[..1]));
        assert!(!forceable(b""));
        // half a paste flushed anyway would type its body as normal-mode
        // commands, so the forced decode drops it rather than splitting it
        assert!(decode_residue_forced(b"\x1b[200~rm -rf", &[]).is_empty());
        // the guard window forces with no wait at all, so a stray `ESC`
        // landing in the same read as an opener is where the body would
        // reach the buffer: the escape is a key and the paste is held
        assert_eq!(
            encode_residue_bytes(b"\x1b\x1b[200~half", &[]),
            vec!["<Esc>"]
        );
        assert_eq!(
            encode_residue_bytes(b"\x1b\x1b[200~rm -rf\x1b[201~", &[]),
            vec!["<Esc>"]
        );
    }

    /// What `bytes` decode to in a session that reads answers through
    /// tmux: each key by its notation, a paste and an upgrade by name, then
    /// the unfinished tail's length and whether it is a cut answer.
    fn through_tmux(bytes: &[u8]) -> (Vec<String>, usize, Option<bool>) {
        let mut caps = TermCaps::default();
        let decoded = decode_residue_through_tmux(bytes, &[], &mut caps);
        let msgs = decoded
            .msgs
            .into_iter()
            .map(|msg| match msg {
                Msg::Key(key) => key.notation,
                Msg::Paste(_) => "paste".to_string(),
                Msg::CapsAnsweredLate(caps) if caps.tmux.answered => "upgrade".to_string(),
                other => format!("{other:?}"),
            })
            .collect();
        (msgs, decoded.unfinished, decoded.cut_answer)
    }

    #[test]
    fn an_answer_through_tmux_is_taken_between_keys_and_never_inside_a_paste() {
        const OK: &[u8] = b"\x1b_Gi=34;OK\x1b\\";
        let join = |parts: &[&[u8]]| parts.concat();
        for (bytes, msgs, unfinished, cut) in [
            (join(&[b"a", OK, b"b"]), vec!["a", "upgrade", "b"], 0, None),
            // a second answer changes nothing and types nothing
            (join(&[OK, b"\x1b[A", OK]), vec!["upgrade", "<Up>"], 0, None),
            (
                join(&[b"\x1b[200~", OK, b"\x1b[201~a"]),
                vec!["paste", "a"],
                0,
                None,
            ),
            // a paste still arriving holds the answer inside it as text
            (join(&[b"\x1b[200~", OK]), vec![], 6 + OK.len(), None),
            (
                join(&[b"\x1b", OK, b"x"]),
                vec!["<Esc>", "upgrade", "x"],
                0,
                None,
            ),
            (
                join(&[b"\x1b\x1b", OK]),
                vec!["<M-Esc>", "upgrade"],
                0,
                None,
            ),
            (join(&[b"a\x1b_G"]), vec!["a"], 3, Some(false)),
            (join(&[b"a\x1b_Gi=33,e=Tbc"]), vec!["a"], 13, Some(true)),
            (join(&[b"\x1b\x1b_Gi=34"]), vec!["<Esc>"], 7, Some(true)),
            // another image's answer is a report like any other
            (join(&[b"\x1b_Gi=31;OK\x1b\\a"]), vec!["a"], 0, None),
            (join(&[b"\x1b_x"]), vec!["<M-_>", "x"], 0, None),
            (join(&[b"\x1b"]), vec![], 1, None),
        ] {
            let msgs: Vec<String> = msgs.into_iter().map(str::to_string).collect();
            assert_eq!(through_tmux(&bytes), (msgs, unfinished, cut), "{bytes:?}");
        }
        // a session that sent nothing wrapped reads none of it as an answer
        let plain = decode_residue(&join(&[b"\x1b", OK]), &[]);
        assert!(plain.msgs.is_empty() && plain.cut_answer.is_none());
    }

    #[test]
    fn residue_a_bracketed_paste_arrives_as_one_paste_not_as_keystrokes() {
        // an `ESC` sharing the read with the opener is a keystroke of its
        // own: folded into `<M-[>` it would swallow the opener and leave
        // the body to be typed as normal-mode commands
        assert!(
            matches!(
                decode_residue(b"\x1b\x1b[200~two words\x1b[201~", &[]).msgs.as_slice(),
                [Msg::Key(key), Msg::Paste(text)]
                    if key.notation == "<Esc>" && text == "two words"
            ),
            "{:?}",
            decode_residue(b"\x1b\x1b[200~two words\x1b[201~", &[]).msgs
        );
        let decoded = decode_residue(b"\x1b[200~two words\x1b[201~a", &[]);
        assert_eq!(decoded.unfinished, 0);
        assert!(
            matches!(
                decoded.msgs.as_slice(),
                [Msg::Paste(text), Msg::Key(key)]
                    if text == "two words" && key.notation == "a"
            ),
            "{:?}",
            decoded.msgs
        );
    }

    #[test]
    fn residue_reports_an_unfinished_tail_rather_than_decoding_half_of_it() {
        // what the late-reply guard keeps back: each of these is one read
        // short of a keypress, and the bytes in front of it are not
        for run in [
            b"ok\x1b[".as_slice(),
            b"ok\x1bO".as_slice(),
            b"ok\x1b[1;5".as_slice(),
            b"ok\x1b[200~half".as_slice(),
        ] {
            let decoded = decode_residue(run, &[]);
            assert_eq!(
                decoded.unfinished,
                run.len() - 2,
                "the whole fragment must be reported for {run:?}"
            );
        }
        // the guard's own entry point has no later read to wait for, so an
        // escape run it holds is forced rather than dropped -- a paste is
        // the one shape that is dropped instead
        assert_eq!(
            encode_residue_bytes(b"ok\x1b[", &[]),
            vec!["o", "k", "<M-[>"]
        );
        assert_eq!(
            encode_residue_bytes(b"ok\x1b[200~half", &[]),
            vec!["o", "k"]
        );
        // half a multi-byte character is a tail too: its second byte is in
        // the read that has not happened yet, and dropped now it would
        // reach that read as bytes no character encodes to
        let split = &"ok\u{e9}".as_bytes()[..3];
        assert_eq!(decode_residue(split, &[]).unfinished, 1);
        assert_eq!(encode_residue_bytes(split, &[]), vec!["o", "k"]);
        // including behind an `ESC`, where the whole chord is the tail
        assert_eq!(
            decode_residue(&"\x1b\u{e9}".as_bytes()[..2], &[]).unfinished,
            2
        );
        // a bare `ESC` is a tail too: the byte that would make it a chord
        // may be in the read that has not happened yet, which is the wait
        // `ttimeoutlen` bounds
        assert_eq!(decode_residue(b"ok\x1b", &[]).unfinished, 1);
    }

    #[test]
    fn residue_valid_utf8_multibyte_run_decodes_char_by_char() {
        assert_eq!(
            encode_residue_bytes("caf\u{e9}".as_bytes(), &[]),
            vec!["c", "a", "f", "\u{e9}"]
        );
    }

    #[test]
    fn residue_invalid_utf8_tail_is_dropped_not_guessed_at() {
        // a lone continuation byte with no valid leading byte: not valid
        // UTF-8 on its own, so it must be dropped rather than produce a
        // replacement character or panic
        let mut bytes = b"ok".to_vec();
        bytes.push(0x80);
        assert_eq!(encode_residue_bytes(&bytes, &[]), vec!["o", "k"]);
    }

    #[test]
    fn residue_control_bytes_keep_their_place_among_the_letters() {
        assert_eq!(
            encode_residue_bytes(b"a\x00b\x07c", &[]),
            vec!["a", "<C-Space>", "b", "<C-g>", "c"]
        );
    }

    #[test]
    fn residue_empty_input_yields_empty_output() {
        assert!(encode_residue_bytes(b"", &[]).is_empty());
    }

    /// The composer's default line break, welded to the encoder that has to
    /// produce it: a modifier held on Enter is the whole binding, so the
    /// notation this table spells it with is the notation `view-core` is
    /// waiting for. Alt reaches this build from nearly every terminal;
    /// Shift only where a keyboard protocol reports it, which is why both
    /// are bound and why the unmodified key still sends the prompt.
    #[test]
    fn a_modified_enter_is_the_notation_the_composers_line_break_is_bound_to() {
        use view_core::native::keys::{Action, KeyBindings, Resolved};

        for m in [KeyModifiers::ALT, KeyModifiers::SHIFT] {
            let notation = encode_key(&key(KeyCode::Enter, m)).expect("Enter encodes");
            assert_eq!(
                KeyBindings::default().resolve(None, &notation),
                Some(Resolved::Act(Action::ComposerNewline)),
                "{notation} is what a held modifier on Enter arrives as"
            );
        }
        let plain = encode_key(&key(KeyCode::Enter, KeyModifiers::NONE)).expect("Enter encodes");
        assert_eq!(
            KeyBindings::default().resolve(None, &plain),
            None,
            "and {plain} is left to the composer's own submit"
        );
    }

    /// `[keys]` is checked for shape in `view-core`, which cannot depend on
    /// this crate and so restates the vocabulary this encoder emits. That
    /// restatement is welded here: every notation a real keystroke can
    /// produce is fed back through the check, so a named key added above
    /// and forgotten there fails as a test rather than as a user's binding
    /// being refused for looking malformed.
    #[test]
    fn every_notation_this_encoder_emits_is_a_key_view_core_accepts() {
        use view_core::native::keys::{Action, Direction, KeyBindings};

        let named = [
            KeyCode::Backspace,
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Delete,
            KeyCode::Insert,
            KeyCode::F(1),
            KeyCode::F(12),
        ];
        // every character a terminal can report rather than a sample of
        // them, so a spelling the Ctrl fold maps onto -- or away from --
        // cannot be missed the way `\`, `]`, `^` and `_` were. It subsumes
        // the legacy bytes too: every code `plain_key` gives one is either
        // a named key above or a character in this range
        let printable = (0x20..=0x7e_u8).map(|byte| KeyCode::Char(byte as char));
        let codes = named.into_iter().chain(printable);
        let mods = [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
        ];
        for code in codes {
            for m in mods {
                let Some(notation) = encode_key(&key(code, m)) else {
                    continue;
                };
                assert!(
                    KeyBindings::default().rebind(
                        Action::Resize(Direction::Wider),
                        std::slice::from_ref(&notation)
                    ),
                    "view-core refuses {notation}, which this encoder emits"
                );
            }
        }
    }

    #[test]
    fn a_focus_in_report_is_focus_gained_and_a_focus_out_is_focus_lost() {
        let decoded = decode_residue_under(b"\x1b[Ia\x1b[O", &[], &FunctionKeys::default());
        assert!(
            matches!(
                decoded.msgs.as_slice(),
                [Msg::FocusGained, Msg::Key(key), Msg::FocusLost] if key.notation == "a"
            ),
            "{:?}",
            decoded.msgs
        );
    }
}
