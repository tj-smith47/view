//! The requests nvim blocks on until view answers, and the answers.

/// Engine-initiated requests, decoded to a closed vocabulary in
/// `view-engine`; unknown methods never reach core (the reader auto-errors
/// them, as built).
///
/// The engine BLOCKS awaiting the reply, so every arm MUST produce exactly
/// one `Effect::Reply`; the reply routes through the writer thread's
/// channel and never blocks the loop. Future request kinds (modal prompts,
/// a clipboard provider) extend this enum; the one-reply-per-arm dispatch
/// seam is the fixed contract any new variant must honor.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub enum EngineRequest {
    VimEnter {
        token: ReplyToken,
        /// `g:mapleader` as the user's config left it, or
        /// [`DEFAULT_MAPLEADER`](super::DEFAULT_MAPLEADER) where it set none or set it empty, which
        /// is the leader nvim itself falls back to.
        leader: String,
    },
    /// `"+p`/`"*p`: the injected `g:clipboard.paste` closure blocks nvim on
    /// this `rpcrequest`, so the loop must delegate rather than answer
    /// inline -- see
    /// [`Effect::ClipboardRead`](super::Effect::ClipboardRead). `register`
    /// is `'+'` or `'*'`; view wires both to the same backend (see
    /// `Effect::ClipboardRead`'s doc for why).
    ClipboardGet { token: ReplyToken, register: char },
    /// `"+yy`/`"*yy`: the injected `g:clipboard.copy` closure blocks nvim on
    /// this `rpcrequest` the same way `ClipboardGet` does, so a copy and a
    /// paste that race each other serialize through the same one-token,
    /// one-reply contract instead of one silently overtaking the other.
    /// `regtype` is nvim's own copy of the register type for these `lines`,
    /// forwarded unchanged from the `copy` closure's second argument -- see
    /// [`RegisterType`] for why the system-clipboard backend needs it at
    /// all.
    ClipboardSet {
        token: ReplyToken,
        register: char,
        lines: Vec<String>,
        regtype: RegisterType,
    },
}

/// Identifies the pending msgpack-RPC request a reply must answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplyToken {
    pub msgid: u64,
}

/// nvim's register type for a `g:clipboard` copy/paste, per `:help
/// setreg()`. Only the two shapes this provider's system-clipboard backend
/// distinguishes: `Charwise` for `"v"`, `Linewise` for `"V"`. A blockwise
/// regtype (`"\x16{width}"`, `:help blockwise-visual`) decodes to
/// `Charwise` -- the system clipboard is plain text with no column-block
/// concept to keep one for, and falling back loses only the block shape,
/// never the copied text.
///
/// This is the fix for the cross-process yank/paste divergence a
/// same-session round trip through view alone could not catch: nvim's own
/// shell-based clipboard providers signal linewise by writing a trailing
/// `\n` onto the plain text they hand the system clipboard tool (and read
/// that same trailing `\n` back to reconstruct it), which is the exact
/// signal a `char`-only register model has no field to carry. Threading
/// this enum end to end -- into [`EngineRequest::ClipboardSet`],
/// [`Effect::ClipboardWrite`](super::Effect::ClipboardWrite),
/// [`Effect::Osc52Copy`](super::Effect::Osc52Copy), and back out as half
/// of the `[lines, regtype]` pair [`ReplyValue::ClipboardLines`] answers a
/// paste with -- is what lets `view-native::clipboard`'s text/line
/// conversion apply that same trailing-newline convention instead of
/// discarding the one signal nvim itself relies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterType {
    Charwise,
    Linewise,
}

impl RegisterType {
    /// Decodes nvim's own regtype string (`"v"`, `"V"`, or a blockwise
    /// `"\x16{width}"`) into the two shapes this provider keeps. Any string
    /// not starting with `'V'` decodes to `Charwise`, matching nvim's own
    /// default when a `g:clipboard.paste` closure omits a regtype
    /// entirely (see [`RegisterType`]'s doc).
    #[must_use]
    pub fn from_nvim(regtype: &str) -> Self {
        match regtype.chars().next() {
            Some('V') => Self::Linewise,
            _ => Self::Charwise,
        }
    }

    /// nvim's own wire spelling for this shape, used when answering a
    /// paste with the `[lines, regtype]` pair form (see
    /// `docs/clipboard-provider-wire-capture.md`).
    #[must_use]
    pub fn as_nvim_str(self) -> &'static str {
        match self {
            Self::Charwise => "v",
            Self::Linewise => "V",
        }
    }
}

/// The value an `Effect::Reply` sends back to the engine.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum ReplyValue {
    Nil,
    /// The system clipboard's current lines and register type, answering
    /// [`EngineRequest::ClipboardGet`] with the `[lines, regtype]` pair
    /// form `g:clipboard.paste` accepts -- the shape
    /// `docs/clipboard-provider-wire-capture.md` verified against the
    /// pinned engine and the one that round-trips linewise/charwise
    /// fidelity through `"+yy`/`"+p` (see [`RegisterType`]'s doc for why a
    /// bare list, which nvim would default to charwise, is not enough).
    ClipboardLines {
        lines: Vec<String>,
        regtype: RegisterType,
    },
}
