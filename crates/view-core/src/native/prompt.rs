//! State for a modal confirm-class prompt: nvim's own `msg_show` question
//! (kind `"confirm"`) paired with the answer choices that arrive separately
//! on `cmdline_show`.
//!
//! Every shape captured live against the pinned engine -- `:confirm()`, the
//! swapfile ATTENTION dialog, and `inputlist()` -- arrives as the same
//! `msg_show` kind, `"confirm"`; the difference between a single-key choice
//! prompt and a free-text one is entirely in the paired `cmdline_show`
//! prompt string. See `docs/prompt-overlay-wire-capture.md` for the
//! verbatim captures this reads. `return_prompt` was captured too, and
//! found to no longer exist on the wire at all on the pinned build (removed
//! upstream between the version the as-built doc assumed and this one, per
//! nvim's own `news.txt`); `is_prompt`'s single `kind == "confirm"` check
//! already covers every reachable case, so there is no third code path to
//! add for it.

use std::path::{Path, PathBuf};

use crate::model::{CmdlineState, MessageEntry};
use crate::native::geometry::OverlayBox;
use crate::native::keys::notation_char;

/// The share of the terminal a prompt may take at its widest, and the share
/// it always takes vertically. The width is a ceiling now rather than a
/// fixed size (see [`PromptState::overlay_box`]): a modal stretched across
/// a 263-column terminal to hold "Overwrite?" was the complaint.
const PROMPT_WIDTH_PCT: u16 = 60;
const PROMPT_HEIGHT_PCT: u16 = 40;

/// The cells a framed overlay spends on chrome before any text: one border
/// column and one pad column on each side, per `view_surface::overlay`'s own
/// framing.
const FRAME_CELLS: u16 = 4;

/// The cells `view_surface::overlay` prefixes to an interior row that
/// carries a marker: the prompt mark on the input line, the selection
/// marker on a choice.
const MARKER_CELLS: u16 = 2;

/// The cells a title spends on the spaces around it inside the top border.
const TITLE_MARGIN: u16 = 2;

/// An upper bound on the terminal display columns `s` occupies: one per
/// character, plus a second for every non-ASCII one.
///
/// Deliberately an over-estimate rather than a measurement. This is the cap
/// a modal's width is held to, and `view_surface::overlay` does the real
/// display-width fitting when it lays the rows out -- so a box a column too
/// wide costs a blank cell, while one a column too narrow truncates a
/// translated nvim question mid-word. Every character two columns wide is
/// non-ASCII, so the bound never sits below the truth; `view-core` carries
/// exactly one production dependency by deliberate policy (see its
/// `Cargo.toml`), and a bound that can only err toward roomy is not what
/// would buy a second.
fn cells(s: &str) -> u16 {
    let n = s.chars().count() + s.chars().filter(|c| !c.is_ascii()).count();
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// One accelerator choice parsed from nvim's own bracket/paren convention,
/// e.g. `[Y]es, (N)o: ` -> `{ key: 'y', label: "Yes", default: true }`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    /// The single key that selects this choice, lower-cased: nvim matches
    /// confirm() choices case-insensitively (`:help confirm()`).
    key: char,
    label: String,
    /// Whether this is the bracketed choice, selected by a bare `<CR>`.
    default: bool,
}

/// What this prompt is waiting for. Both wire shapes share one `msg_show`
/// kind; this is derived from the paired `cmdline_show` prompt text, the
/// only place the two actually differ (see the module doc).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    /// The paired `cmdline_show` has not arrived yet. Forwards no key: a
    /// keystroke that races the two events must not reach the engine as an
    /// answer to choices view has not read yet. A key typed once the
    /// question is shown is held and read against the choices when they
    /// arrive (see [`PromptState::hold`]).
    Pending,
    /// A `:confirm()`-style prompt, or the swapfile ATTENTION dialog, which
    /// captures identically: one key resolves it.
    Choices(Vec<Choice>),
    /// A prompt whose `cmdline_show` carries no bracket/paren accelerator
    /// list, so its answer is typed text echoed back by nvim itself on every
    /// `cmdline_show`, submitted with `<CR>`. Two wire-identical shapes share
    /// this variant: nvim's own `inputlist()` (`digits_only: true` -- only a
    /// digit, plus the keys its prompt text documents, resolve it) and the
    /// `nvim_echo(kind = "confirm") + vim.fn.input()` pattern the tree's
    /// create/rename prompts use (`digits_only: false` -- any single
    /// printable character is typed text). [`is_inputlist_prompt`]
    /// distinguishes them by nvim's own fixed `inputlist()` prompt string,
    /// the only place the two differ on the wire (see
    /// `docs/tree-input-prompt-wire-capture.md` for the live capture proving
    /// a plain `input()` carries no such text).
    FreeText { typed: String, digits_only: bool },
}

/// Where an already-open confirm-class prompt's answer goes.
///
/// Every prompt built through [`PromptState::from_entry`] is relayed from a
/// real nvim `msg_show`, blocked in its own input loop until the accepted
/// key reaches it as `RpcCall::Input`. [`PromptState::ai_trust_prompt`] and
/// [`PromptState::external_write_conflict_prompt`] are the two exceptions:
/// view raises both questions itself, with nothing on the wire waiting for
/// an answer, so each resolves locally instead. `update()`'s key-routing arm
/// reads this to decide which of the two an accepted key does, and the
/// lazy-dismiss timing `Msg::Key` applies to a resolved nvim prompt (see
/// that arm's own doc) must never fire for either local case, since neither
/// has a paired `cmdline_show` to have gone quiet.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    Engine,
    AiTrust { project_root: PathBuf, verb: String },
    ExternalWriteConflict { path: PathBuf },
    DvrBranch { at: u64 },
}

/// One open confirm-class prompt: the question text plus whatever choices
/// or free-text state its paired `cmdline_show` has revealed so far.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptState {
    message: String,
    answer: Answer,
    origin: Origin,
    /// Whether the key already forwarded to the engine is one that ends
    /// this prompt, so the `cmdline_hide` it causes can be told apart from
    /// the wire-identical one an unmatched key's re-arm produces. See
    /// [`PromptState::note_answer`].
    answered: bool,
    /// Whether a frame carrying this question has reached the terminal.
    /// See [`PromptState::note_shown`].
    shown: bool,
    /// Input typed at the question before its choices arrived. See
    /// [`PromptState::hold`].
    held: Vec<Held>,
}

/// One piece of input a question kept until its choices arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Held {
    /// A key, in the notation it would be sent in.
    Key(String),
    /// A paste, already in the keys a text question is typed with.
    Text(String),
}

impl PromptState {
    /// `Some` for a `msg_show` that opens a confirm-class prompt (nvim's
    /// `"confirm"` kind -- see `MessageEntry::is_prompt`), `None` for every
    /// other message. The returned state answers no keys yet: its choices
    /// arrive separately, from the `cmdline_show` `update` feeds through
    /// `PromptState::learn_cmdline`.
    #[must_use]
    pub fn from_entry(e: &MessageEntry) -> Option<Self> {
        if !e.is_prompt() {
            return None;
        }
        Some(Self {
            message: e.lines().join("\n"),
            answer: Answer::Pending,
            origin: Origin::Engine,
            answered: false,
            shown: false,
            held: Vec::new(),
        })
    }

    /// The per-project AI trust confirm: view raises this itself the first
    /// time a session invokes an AI feature with `Model::ai_trusted` still
    /// `false`, rather than relaying an nvim `msg_show`. Its choices are
    /// known up front (`Yes`/`No`, `No` bracketed as the default, so a
    /// stray `<CR>` declines and trust is given by `y` alone), unlike
    /// [`PromptState::from_entry`]'s `Answer::Pending` start, since there is
    /// no paired `cmdline_show` to learn them from. `message` is the
    /// question text; owned by the caller (`update/mod.rs`'s
    /// `open_ai_trust_prompt`) so this module carries no AI-specific prose
    /// of its own. `verb` is the pending `Msg::FeatureInvoke`'s own field,
    /// carried through so an affirmative answer can re-dispatch the
    /// invocation this gate interrupted -- see `PromptState::ai_trust_verb`.
    #[must_use]
    pub fn ai_trust_prompt(project_root: PathBuf, verb: String, message: String) -> Self {
        Self {
            message,
            answer: Answer::Choices(vec![
                Choice {
                    key: 'y',
                    label: "Yes".to_string(),
                    default: false,
                },
                Choice {
                    key: 'n',
                    label: "No".to_string(),
                    default: true,
                },
            ]),
            origin: Origin::AiTrust { project_root, verb },
            answered: false,
            shown: false,
            held: Vec::new(),
        }
    }

    /// The out-of-band write conflict confirm: view raises this itself when
    /// `RpcCall::Checktime` answers `found: true, fired: true` for `path` --
    /// nvim's own mtime bookkeeping found a genuine external change against
    /// a buffer carrying local edits it left untouched (see
    /// `docs/checktime-wire-capture.md`, case 3). Its choices are known up
    /// front the same way [`PromptState::ai_trust_prompt`]'s are, bracketed
    /// default first: "Reload" discards the local edits (re-drives
    /// `RpcCall::Checktime` with `force: true`), "Keep local" leaves the
    /// buffer exactly as it is and issues nothing further. `message` is
    /// owned by the caller (`update/mod.rs`) so this module carries no
    /// AI-specific prose of its own.
    #[must_use]
    pub fn external_write_conflict_prompt(path: PathBuf, message: String) -> Self {
        Self {
            message,
            answer: Answer::Choices(vec![
                Choice {
                    key: 'r',
                    label: "Reload".to_string(),
                    default: true,
                },
                Choice {
                    key: 'k',
                    label: "Keep local".to_string(),
                    default: false,
                },
            ]),
            origin: Origin::ExternalWriteConflict { path },
            answered: false,
            shown: false,
            held: Vec::new(),
        }
    }

    /// `Some` when this prompt resolves locally instead of forwarding an
    /// accepted key to the engine as `RpcCall::Input` -- the project root
    /// the AI trust decision applies to. See [`Origin`]'s own doc.
    #[must_use]
    pub(crate) fn ai_trust_project_root(&self) -> Option<&Path> {
        match &self.origin {
            Origin::AiTrust { project_root, .. } => Some(project_root),
            _ => None,
        }
    }

    /// The `verb` half of an open [`PromptState::ai_trust_prompt`]'s pending
    /// `FeatureInvoke`, for a caller resolving the prompt to re-dispatch it
    /// on an affirmative answer -- `None` for the same engine-relayed case
    /// [`PromptState::ai_trust_project_root`] returns `None` for.
    #[must_use]
    pub(crate) fn ai_trust_verb(&self) -> Option<&str> {
        match &self.origin {
            Origin::AiTrust { verb, .. } => Some(verb.as_str()),
            _ => None,
        }
    }

    /// `Some` when this prompt resolves locally to an
    /// [`PromptState::external_write_conflict_prompt`] answer -- the path
    /// the conflict applies to. See [`Origin`]'s own doc.
    #[must_use]
    pub(crate) fn external_write_conflict_path(&self) -> Option<&Path> {
        match &self.origin {
            Origin::ExternalWriteConflict { path } => Some(path),
            _ => None,
        }
    }

    /// The DVR branch confirm, raised by view for frame `at` once the disk
    /// check answers. It names what replacing the editor loses or cannot
    /// reproduce: `unsaved` buffers, files `changed` on disk since
    /// recording began, a disk the remote host could not check, and the
    /// engine restarts `crossed` before that frame.
    #[must_use]
    pub fn dvr_branch_prompt(
        at: u64,
        unsaved: &[String],
        changed: &[String],
        crossed: usize,
        unverifiable: bool,
    ) -> Self {
        let mut message = format!(
            "Branch from frame {at}? This replaces the editor with one the \
             recorded input is replayed into."
        );
        if !unsaved.is_empty() {
            message.push_str(&format!(" Unsaved: {}.", unsaved.join(", ")));
        }
        if !changed.is_empty() {
            message.push_str(&format!(" Changed on disk: {}.", changed.join(", ")));
        }
        if unverifiable {
            message.push_str(" Disk not checked for changed files.");
        }
        match crossed {
            0 => {}
            1 => message.push_str(
                " The engine restarted once before that frame, and the \
                 replay runs in one engine.",
            ),
            n => message.push_str(&format!(
                " The engine restarted {n} times before that frame, and the \
                 replay runs in one engine."
            )),
        }
        Self {
            message,
            answer: Answer::Choices(vec![
                Choice {
                    key: 'y',
                    label: "Branch".to_string(),
                    default: true,
                },
                Choice {
                    key: 'n',
                    label: "Cancel".to_string(),
                    default: false,
                },
            ]),
            origin: Origin::DvrBranch { at },
            answered: false,
            shown: false,
            held: Vec::new(),
        }
    }

    /// Adds `sentence` to the end of the question.
    pub(crate) fn add_sentence(&mut self, sentence: &str) {
        self.message.push(' ');
        self.message.push_str(sentence);
    }

    /// The frame an open [`PromptState::dvr_branch_prompt`] branches from.
    #[must_use]
    pub fn dvr_branch_at(&self) -> Option<u64> {
        match self.origin {
            Origin::DvrBranch { at } => Some(at),
            _ => None,
        }
    }

    /// What raised this prompt, in words. The match names every origin, so
    /// a new one fails to compile here until it has a name. Its sample in
    /// the walks over prompt kinds is not forced.
    #[cfg(test)]
    pub(crate) fn origin_name(&self) -> &'static str {
        match self.origin {
            Origin::Engine => "prompt nvim relays",
            Origin::AiTrust { .. } => "agent trust prompt",
            Origin::ExternalWriteConflict { .. } => "write conflict prompt",
            Origin::DvrBranch { .. } => "branch confirm",
        }
    }

    /// Whether an already-[`accepts`](Self::accepts)-ed `notation` selects
    /// this prompt's bracketed default choice, for a caller resolving a
    /// two-choice confirm to the bool its effect carries. `<CR>` follows the default the
    /// same way [`PromptState::view`] reads it; every other accepted key --
    /// including `<Esc>` -- is the non-default answer, since a two-choice
    /// confirm has exactly one alternative to its default. `false` for a
    /// prompt with no choices yet (`Answer::Pending`) or free-text state,
    /// neither of which this method's one caller ever reaches.
    #[must_use]
    pub(crate) fn accepted_is_default(&self, notation: &str) -> bool {
        let Answer::Choices(choices) = &self.answer else {
            return false;
        };
        if notation == "<CR>" {
            return choices.iter().any(|c| c.default);
        }
        let Some(c) = notation_char(notation) else {
            return false;
        };
        choices
            .iter()
            .any(|choice| choice.default && choice.key == c.to_ascii_lowercase())
    }

    /// Reads this prompt's choices (or free-text echo) off the paired
    /// `cmdline_show`. Covers both the first arrival and every re-arm after
    /// an unmatched key, since the two look identical on the wire (captured
    /// in `docs/prompt-overlay-wire-capture.md`).
    pub(crate) fn learn_cmdline(&mut self, cmdline: &CmdlineState) {
        // a re-armed question is unanswered again: the `cmdline_show` that
        // brings the choices back is nvim saying the last key did not end
        // it after all
        self.answered = false;
        self.answer = match parse_choices(&cmdline.prompt) {
            Some(choices) => Answer::Choices(choices),
            None => Answer::FreeText {
                typed: cmdline.content.iter().map(|(_, t)| t.as_str()).collect(),
                digits_only: is_inputlist_prompt(&cmdline.prompt),
            },
        };
    }

    /// Whether this prompt is one whose answer is typed text -- the
    /// `vim.fn.input()` shape the tree's create and rename prompts use (see
    /// `Answer::FreeText`).
    ///
    /// `inputlist()` is deliberately not one: it accepts a digit and the
    /// keys its own prompt text documents, so text pasted into it is not an
    /// answer it has any way to hold.
    #[must_use]
    pub fn takes_typed_text(&self) -> bool {
        matches!(
            self.answer,
            Answer::FreeText {
                digits_only: false,
                ..
            }
        )
    }

    /// Whether `notation` is one of this prompt's captured choice keys.
    ///
    /// A choice prompt accepts its accelerator letters case-insensitively,
    /// `<CR>` (selects the bracketed default), and `<Esc>` or `<C-c>`
    /// (cancels) -- all of them empirically resolve the dialog rather than
    /// re-arming it. A free-text prompt accepts a digit, `<BS>`, `<CR>`,
    /// `<Esc>`, `<C-c>`, and `q` -- the keys its own prompt text documents
    /// as accepted, and the cancel nvim reads as `<Esc>`
    /// ("...or click with the mouse (q or empty cancels)"). Every other key
    /// is refused: nvim re-arms the prompt rather than dismissing it, and
    /// the overlay must do the same.
    #[must_use]
    pub fn accepts(&self, notation: &str) -> bool {
        match &self.answer {
            Answer::Pending => false,
            Answer::Choices(choices) => {
                if matches!(notation, "<CR>" | "<Esc>" | "<C-c>") {
                    return true;
                }
                let Some(c) = notation_char(notation) else {
                    return false;
                };
                choices
                    .iter()
                    .any(|choice| choice.key == c.to_ascii_lowercase())
            }
            Answer::FreeText {
                digits_only: true, ..
            } => {
                matches!(notation, "<CR>" | "<Esc>" | "<C-c>" | "<BS>" | "q")
                    || notation_char(notation).is_some_and(|c| c.is_ascii_digit())
            }
            // an ordinary `input()` prompt (see `Answer::FreeText`'s doc):
            // `q` is not nvim's documented cancel key here the way it is
            // for `inputlist()`, since it is an ordinary character a
            // filename can contain, so it falls through to the
            // single-printable-char check like any other letter, with no
            // special case
            Answer::FreeText {
                digits_only: false, ..
            } => {
                matches!(notation, "<CR>" | "<Esc>" | "<C-c>" | "<BS>")
                    || notation_char(notation).is_some_and(|c| !c.is_control())
            }
        }
    }

    /// Whether an [`accepts`](Self::accepts)-ed `notation` ends this prompt
    /// rather than re-arming it.
    ///
    /// nvim answers both with the same `cmdline_hide`
    /// (`docs/prompt-overlay-wire-capture.md` section 1: an unmatched key
    /// re-arms via `cmdline_hide` + `cmdline_show` alone), so which one a
    /// hide is cannot be read off the wire and is named here instead. Every
    /// key a choice prompt accepts resolves it; a free-text `input()` echoes
    /// each printable it takes and ends only on `<CR>`, `<Esc>` or `<C-c>`,
    /// with `inputlist()` adding the `q` its own prompt text documents.
    #[must_use]
    fn resolves(&self, notation: &str) -> bool {
        match &self.answer {
            Answer::Pending => false,
            Answer::Choices(_) => self.accepts(notation),
            Answer::FreeText {
                digits_only: true, ..
            } => matches!(notation, "<CR>" | "<Esc>" | "<C-c>" | "q"),
            Answer::FreeText {
                digits_only: false, ..
            } => matches!(notation, "<CR>" | "<Esc>" | "<C-c>"),
        }
    }

    /// Records the key about to be forwarded to the blocked engine, so the
    /// `cmdline_hide` that key causes retires this overlay instead of it
    /// waiting for some later, unrelated keystroke to notice.
    pub(crate) fn note_answer(&mut self, notation: &str) {
        self.answered = self.resolves(notation);
    }

    /// Records that a frame carrying this question reached the terminal.
    ///
    /// A key read before then was typed at whatever stood there before the
    /// question: the tail of the command that raised it, or keys held
    /// behind that command and replayed once it ran. The `n` of a batched
    /// `:View ai open` would otherwise decline the AI trust question
    /// nobody saw.
    pub fn note_shown(&mut self) {
        self.shown = true;
    }

    /// Whether [`note_shown`](Self::note_shown) has run, so a key may
    /// answer this question.
    #[must_use]
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// Whether the paired `cmdline_show` has yet to bring this question's
    /// choices.
    #[must_use]
    pub(crate) fn awaits_choices(&self) -> bool {
        matches!(self.answer, Answer::Pending)
    }

    /// Keeps a key typed at a shown question whose choices have not
    /// arrived. nvim flushes the question and its answer line in two
    /// batches, so a frame can carry the question alone, and a key typed
    /// at it is meant for it.
    pub(crate) fn hold(&mut self, held: Held) {
        self.held.push(held);
    }

    /// What [`hold`](Self::hold) kept, in the order it was typed.
    pub(crate) fn take_held(&mut self) -> Vec<Held> {
        std::mem::take(&mut self.held)
    }

    /// Whether nvim asked this question from its own input loop, which
    /// reads every key itself.
    #[must_use]
    pub(crate) fn relays_the_engine(&self) -> bool {
        matches!(self.origin, Origin::Engine)
    }

    /// Whether input arriving now may answer this prompt: input read after
    /// the box was painted, or input a submit hold lets go (`releasing`)
    /// where nvim relays the question, since that input was typed behind
    /// the line that asks it. View's own questions decide trust or a
    /// write, so input a hold kept answers none of them.
    pub(crate) fn answerable(&self, releasing: bool) -> bool {
        if releasing {
            self.relays_the_engine()
        } else {
            self.shown()
        }
    }

    /// Whether the last key forwarded from this prompt was one that ends
    /// it, which is what makes the next `cmdline_hide` a resolution rather
    /// than a re-arm.
    #[must_use]
    pub(crate) fn answered(&self) -> bool {
        self.answered
    }

    /// Where this prompt sits on the terminal: a centered modal no wider
    /// than the text it actually holds, and never more than
    /// `PROMPT_WIDTH_PCT` of the terminal however long the question runs.
    /// A question wider than that wraps, and `Model::overlay_rect` grows
    /// the box past `PROMPT_HEIGHT_PCT` when the wrapped rows need it.
    ///
    /// The one place a prompt's placement is decided, so every raiser
    /// (nvim's own `confirm`, the AI trust gate, the external-write
    /// conflict) gets the same box instead of three copies of a share that
    /// could drift apart.
    #[must_use]
    pub fn overlay_box(&self) -> OverlayBox {
        OverlayBox::new(PROMPT_WIDTH_PCT, PROMPT_HEIGHT_PCT).with_max_width(self.content_width())
    }

    /// The cells this prompt's own content needs, frame and padding
    /// included.
    fn content_width(&self) -> u16 {
        let view = self.view();
        // the marker widths `view_surface::overlay` prefixes: the prompt
        // mark on the input line, the selection marker on every choice
        let widest = view
            .message
            .split('\n')
            .map(cells)
            .max()
            .unwrap_or(0)
            .max(cells(&view.title).saturating_add(TITLE_MARGIN))
            .max(cells(&view.input).saturating_add(MARKER_CELLS))
            .max(
                view.choices
                    .iter()
                    .map(|c| cells(c).saturating_add(MARKER_CELLS))
                    .max()
                    .unwrap_or(0),
            );
        widest.saturating_add(FRAME_CELLS)
    }

    /// This prompt's paint-facing projection.
    ///
    /// Single-style rows are enough: nvim's own accelerator convention
    /// already names one choice the default, and the existing
    /// selected-row highlight (the same mechanism a picker's candidate row
    /// uses) is exactly the right amount of emphasis for it. Nothing here
    /// needs a style change mid-row, so this does not need per-span style.
    #[must_use]
    pub fn view(&self) -> super::views::PromptView {
        let base = super::views::PromptView::new("Confirm", self.message.clone());
        match &self.answer {
            Answer::Pending => base,
            Answer::Choices(choices) => {
                let selected = choices.iter().position(|c| c.default);
                let view = base.with_choices(choices.iter().map(|c| c.label.clone()).collect());
                match selected {
                    Some(idx) => view.with_selected(idx),
                    None => view,
                }
            }
            Answer::FreeText { typed, .. } => base.with_input(typed.clone()),
        }
    }
}

/// Parses a `cmdline_show` prompt string into accelerator choices, or
/// `None` if it does not follow nvim's `[X]abel, (Y)abel: ` convention
/// (an `inputlist()` free-text prompt, captured as plain instructional
/// text with no leading bracket on its first segment).
fn parse_choices(prompt_text: &str) -> Option<Vec<Choice>> {
    let trimmed = prompt_text.trim_end();
    let trimmed = trimmed.strip_suffix(':').unwrap_or(trimmed).trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let mut choices = Vec::new();
    for segment in trimmed.split(", ") {
        let mut chars = segment.chars();
        let open = chars.next()?;
        let (close, default) = match open {
            '[' => (']', true),
            '(' => (')', false),
            _ => return None,
        };
        let key = chars.next()?;
        if chars.next() != Some(close) {
            return None;
        }
        let rest: String = chars.collect();
        choices.push(Choice {
            key: key.to_ascii_lowercase(),
            label: format!("{key}{rest}"),
            default,
        });
    }
    (!choices.is_empty()).then_some(choices)
}

/// True when a `cmdline_show` prompt string is nvim's own `inputlist()`
/// prompt, identified by the fixed instructional suffix nvim appends to
/// every `inputlist()` invocation regardless of the caller's own text.
/// Anything else sharing the wire shape (the tree's `vim.fn.input()`
/// prompts, e.g. "New file: ") is a different, non-digit-only free-text
/// prompt and must not match this.
fn is_inputlist_prompt(prompt_text: &str) -> bool {
    prompt_text.contains("Type number and <Enter>")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn entry(kind: &str, content: &str) -> MessageEntry {
        // MessageEntry has no public constructor -- built the same way
        // `model.rs`'s own tests do, through a real `Messages::push`.
        let mut messages = crate::model::Messages::default();
        messages.push(kind.to_string(), vec![(0, content.to_string())], false);
        messages.entries.into_iter().next().expect("just pushed")
    }

    fn cmdline_prompt(prompt: &str) -> CmdlineState {
        CmdlineState {
            content: vec![],
            pos: 0,
            firstc: String::new(),
            prompt: prompt.to_string(),
            indent: 0,
            level: 1,
        }
    }

    #[test]
    fn from_entry_is_none_for_a_non_prompt_message() {
        assert!(PromptState::from_entry(&entry("echomsg", "hi")).is_none());
    }

    #[test]
    fn from_entry_is_some_for_a_confirm_kind_message() {
        let state = PromptState::from_entry(&entry("confirm", "Save changes?"));
        assert!(state.is_some());
    }

    #[test]
    fn a_pending_prompt_accepts_nothing() {
        let state = PromptState::from_entry(&entry("confirm", "Save changes?")).unwrap();
        assert!(!state.accepts("y"));
        assert!(!state.accepts("<CR>"));
    }

    #[test]
    fn an_unmatched_key_is_refused_so_the_prompt_stays_open() {
        // a naive "any key resolves the prompt" implementation passes every
        // other test in this module and only this one catches it
        let mut state = PromptState::from_entry(&entry("confirm", "Save changes?")).unwrap();
        state.learn_cmdline(&cmdline_prompt("[Y]es, (N)o: "));
        assert!(!state.accepts("z"), "an unmatched key must not be accepted");
        assert!(!state.accepts("q"), "q is not one of this prompt's choices");
    }

    #[test]
    fn accepts_matches_captured_choice_keys_case_insensitively() {
        let mut state = PromptState::from_entry(&entry("confirm", "Save changes?")).unwrap();
        state.learn_cmdline(&cmdline_prompt("[Y]es, (N)o: "));
        assert!(state.accepts("y"));
        assert!(state.accepts("Y"));
        assert!(state.accepts("n"));
        assert!(state.accepts("N"));
        assert!(!state.accepts("a"));
    }

    #[test]
    fn accepts_cr_and_esc_on_a_choice_prompt() {
        let mut state = PromptState::from_entry(&entry("confirm", "Save changes?")).unwrap();
        state.learn_cmdline(&cmdline_prompt("[Y]es, (N)o: "));
        assert!(
            state.accepts("<CR>"),
            "bare <CR> selects the bracketed default"
        );
        assert!(state.accepts("<Esc>"), "<Esc> cancels the dialog");
    }

    #[test]
    fn the_attention_dialogs_five_choices_all_parse() {
        let mut state =
            PromptState::from_entry(&entry("confirm", "Found a swap file by the name \"...\""))
                .unwrap();
        state.learn_cmdline(&cmdline_prompt(
            "[O]pen Read-Only, (E)dit anyway, (R)ecover, (Q)uit, (A)bort: ",
        ));
        for key in ["o", "e", "r", "q", "a"] {
            assert!(state.accepts(key), "{key} should be an accepted choice");
        }
        assert!(!state.accepts("y"));
    }

    #[test]
    fn an_inputlist_prompt_is_free_text_not_choices() {
        let mut state =
            PromptState::from_entry(&entry("confirm", "Select an option:\n1. one\n2. two"))
                .unwrap();
        state.learn_cmdline(&cmdline_prompt(
            "Type number and <Enter> or click with the mouse (q or empty cancels): ",
        ));
        assert!(state.accepts("1"));
        assert!(state.accepts("2"));
        assert!(state.accepts("<CR>"));
        assert!(state.accepts("<BS>"));
        assert!(state.accepts("q"));
        assert!(!state.accepts("z"));
    }

    /// A typed `<` arrives as `<lt>` and is text a file name can hold.
    #[test]
    fn a_free_text_prompt_accepts_a_named_key_that_types_a_character() {
        let mut state = PromptState::from_entry(&entry("confirm", "New file:")).unwrap();
        state.learn_cmdline(&cmdline_prompt("New file: "));
        assert!(state.takes_typed_text());
        assert!(state.accepts("<lt>"));
        assert!(!state.accepts("<Up>"));
    }

    #[test]
    fn free_text_input_echoes_what_nvim_itself_reports_typed() {
        let mut state = PromptState::from_entry(&entry("confirm", "Select an option:")).unwrap();
        state.learn_cmdline(&CmdlineState {
            content: vec![(0, "1".to_string())],
            pos: 1,
            firstc: String::new(),
            prompt: "Type number and <Enter> or click with the mouse (q or empty cancels): "
                .to_string(),
            indent: 0,
            level: 1,
        });
        assert_eq!(state.view().input, "1");
    }

    #[test]
    fn view_carries_the_question_and_the_choices_with_the_default_selected() {
        let mut state = PromptState::from_entry(&entry("confirm", "Save changes?")).unwrap();
        state.learn_cmdline(&cmdline_prompt("[Y]es, (N)o: "));
        let view = state.view();
        assert_eq!(view.message, "Save changes?");
        assert_eq!(view.choices, vec!["Yes".to_string(), "No".to_string()]);
        assert_eq!(view.selected, Some(0));
    }

    /// The modal the user met was 60% of a 263-column terminal wide to ask
    /// a three-word question, with the selected choice reverse-videoed
    /// across all of it. The box follows the widest row it actually holds.
    #[test]
    fn a_confirm_is_sized_to_its_own_content_rather_than_to_its_share() {
        let mut state = PromptState::from_entry(&entry("confirm", "Save changes?")).unwrap();
        state.learn_cmdline(&cmdline_prompt("[Y]es, (N)o: "));
        let rect = state.overlay_box().rect(263, 88);
        // "Save changes?" is the widest row at 13 cells; the frame and its
        // padding add the other four
        assert_eq!(rect.width, 17);
        assert_eq!(rect.col, (263 - 17) / 2, "and it is still centered");
    }

    /// The choices, not the question, can be the widest row -- the box has
    /// to fit whichever wins, plus the selection marker they are painted
    /// with.
    #[test]
    fn a_confirm_whose_choices_outrun_its_question_is_sized_to_the_choices() {
        let mut state = PromptState::from_entry(&entry("confirm", "Overwrite?")).unwrap();
        state.learn_cmdline(&cmdline_prompt("[R]eload the buffer, (K)eep local edits: "));
        let rect = state.overlay_box().rect(263, 88);
        assert_eq!(rect.width, "Reload the buffer".len() as u16 + 2 + 4);
    }

    /// nvim ships translated messages, and a wide glyph occupies two
    /// terminal columns while counting as one `char` -- a box sized by
    /// character count truncates such a question at half its length.
    #[test]
    fn a_question_in_wide_glyphs_is_sized_by_columns_rather_than_characters() {
        let question = "文件已被外部修改";
        let state = PromptState::from_entry(&entry("confirm", question)).unwrap();
        let rect = state.overlay_box().rect(263, 88);
        let columns = question.chars().count() as u16 * 2;
        assert!(
            rect.width >= columns + 4,
            "{} cells cannot hold {columns} columns of question plus its frame",
            rect.width
        );
    }

    #[test]
    fn a_question_longer_than_the_share_still_stops_at_the_share() {
        let state = PromptState::from_entry(&entry("confirm", &"q".repeat(400))).unwrap();
        let rect = state.overlay_box().rect(263, 88);
        assert_eq!(rect.width, 263 * 60 / 100, "the share stays the ceiling");
    }

    const LONG_TRUST: &str = "Trust /home/someone/work/a-project-with-a-long-name to \
        launch an AI agent? Agents can read and write files in this project.";

    #[test]
    fn a_question_wider_than_its_box_wraps_and_keeps_every_glyph() {
        let state = PromptState::ai_trust_prompt(
            PathBuf::from("/p"),
            "open".to_string(),
            LONG_TRUST.to_string(),
        );
        let view = state.view();
        let rows = view.message_rows(40);
        assert!(rows.len() > 1, "{rows:?}");
        assert!(
            rows.iter()
                .all(|row| crate::native::text::text_width(row) <= 40),
            "a row runs past the box: {rows:?}"
        );
        let glyphs = |text: &str| text.chars().filter(|c| *c != ' ').collect::<String>();
        assert_eq!(
            glyphs(&rows.concat()),
            glyphs(LONG_TRUST),
            "a glyph was lost at a break"
        );
        let expected = u16::try_from(rows.len() + 4).unwrap();
        assert_eq!(
            view.rows_at(40),
            expected,
            "message, input, rule, 2 choices"
        );
    }

    #[test]
    fn a_question_sent_over_several_lines_keeps_its_breaks() {
        let state = PromptState::from_entry(&entry("confirm", "first\nsecond")).unwrap();
        assert_eq!(state.view().message_rows(80), ["first", "second"]);
    }

    #[test]
    fn a_pending_prompt_view_has_no_choices_yet() {
        let state = PromptState::from_entry(&entry("confirm", "Save changes?")).unwrap();
        let view = state.view();
        assert!(view.choices.is_empty());
        assert_eq!(view.selected, None);
    }
}
