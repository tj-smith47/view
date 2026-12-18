//! The agent panel's diff review: the hunks one proposal opened, which one
//! the user is looking at, and what the buffer underneath them is still
//! able to tell this session.
//!
//! A state inside the panel rather than a second top-level overlay: a
//! proposed diff is always the direct consequence of an in-flight agent
//! turn, so it opens as part of the panel's own flow and closes with it.
//! The review is *read* in the file itself -- [`DiffReviewState::marks`]
//! is the whole of its presentation, drawn by nvim as extmarks over the
//! real rows through [`crate::msg::RpcCall::ReviewShow`] -- and the panel
//! keeps only the one summary row that says which file and how far in.
//!
//! Nothing here writes: an accept produces the
//! [`crate::msg::RpcCall::BufSetText`] call that does, and nvim remains the
//! sole owner of every byte in the buffer. The marks are presentation and
//! nothing else -- no view-side shadow of buffer text ever exists, and an
//! extmark shifts with the user's own edits without this state hearing
//! about it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use super::super::ai_event::AgentId;
use super::super::diff::{rebase, BufTextChangedEvent, Hunk, HunkStatus};
use super::super::mappings::review_keys;
use super::super::text::{cut_with_mark, fitting, legend, text_width, LEGEND_GAP};
use super::super::views::Span;
use crate::msg::{
    BufFormat, BufferHandle, Effect, FileFormat, HunkMark, LegendFit, ReviewOpenTarget, RpcCall,
};

/// What the review's buffer is still able to tell this session.
///
/// Separate from each hunk's own [`HunkStatus`] because it answers a
/// different question: a hunk's status says whether *that change* is still
/// anchored, this says whether the *review* can trust anything it holds. A
/// review whose event stream broke has stale hunks, but it also has no way
/// to un-stale them, which is a different offer to make the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewSync {
    /// The resolve for the proposal's path is in flight; no buffer is bound
    /// yet, so nothing may be written.
    Binding,
    /// Bound and attached: edits arrive and hunks rebase against them.
    Live,
    /// The bind waits until the engine has started and no replay is
    /// running: the engine the review was bound to was replaced, or the
    /// review has just opened.
    Rebinding,
    /// The engine could not give the path a buffer handle at all. Terminal:
    /// there is nowhere to write and nothing to attach to.
    Unbindable,
    /// A `BufTextChanged` arrived marked desynced, so an edit for this
    /// buffer was dropped or failed to decode and the hunk geometry here
    /// describes a buffer version that no longer exists. Terminal for this
    /// review: re-diffing would narrow against text that is partly a guess.
    Desynced,
    /// nvim ended the subscription itself (a `:edit!` reload, a wipeout).
    /// Terminal for the same reason as [`Self::Desynced`], plus the harder
    /// one that no further event will ever arrive.
    Detached,
}

impl ReviewSync {
    /// Whether the review may still write to its buffer. False for every
    /// state but [`Self::Live`] -- an accept needs both a bound buffer and
    /// a trustworthy account of where its rows are.
    #[must_use]
    pub fn can_apply(self) -> bool {
        matches!(self, Self::Live)
    }

    /// The reason line shown beside the review's own summary, or `None`
    /// while nothing is wrong.
    #[must_use]
    pub fn notice(self) -> Option<&'static str> {
        match self {
            Self::Binding => Some("resolving the file's buffer"),
            Self::Rebinding => Some("waiting for the editor to be ready"),
            Self::Live => None,
            Self::Unbindable => Some("no buffer for this path, so nothing can be applied"),
            Self::Desynced => Some("lost track of this buffer's edits. Re-open the review"),
            Self::Detached => Some("this buffer's edit stream ended. Re-open the review"),
        }
    }
}

/// Why a verb was refused. Returned rather than silently ignored so the
/// dispatch that ran the verb can say which refusal happened, and so a test
/// can assert the refusal came from this state -- the one place every path
/// goes through -- rather than from the UI merely not offering the key.
///
/// One enum for every verb, and one formatter for it in
/// `update::review::refusal_notice`, so two refusals cannot come to be
/// worded as if they were the same fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The review's buffer is not (or no longer) writable: see
    /// [`ReviewSync::can_apply`].
    NotLive,
    /// The hunk is not [`HunkStatus::Fresh`]. A stale hunk's byte columns
    /// name rows that have changed underneath it, and a resolved one has
    /// already been decided.
    NotFresh,
    /// No hunk of the review is [`HunkStatus::Fresh`], so an accept-all has
    /// nothing to write. Distinct from [`Self::NotFresh`] because the way
    /// forward is: one hunk is re-diffed, a whole review is left.
    NothingFresh,
    /// The hunk is already decided, so there is nothing left to reject
    /// there -- or, for a review-wide reject, nowhere at all.
    NotOpen,
    /// The hunk is not [`HunkStatus::Stale`], so a re-diff has nothing to
    /// re-anchor.
    NotStale,
    /// The hunk is stale and the user's own edits have taken the anchor a
    /// re-diff would need with them (see [`Hunk::anchor_intact`]), so it
    /// can never be made writable again.
    AnchorLost,
    /// The person has left the review, which closes once its last write is
    /// answered, so it takes no further decision. Ending the agent that
    /// proposed it leaves it the same way.
    Left,
}

mod held;

pub use held::Decision;

/// One agent proposal under review.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffReviewState {
    /// The `request_id` the proposal arrived under, so a second proposal
    /// for the same path is a different review rather than a mutation of
    /// this one.
    pub request_id: u64,
    /// The file the agent proposed changes to.
    pub path: PathBuf,
    /// [`Self::path`] as the agent session resolved it, which a write the
    /// agent makes is compared with.
    pub resolved: PathBuf,
    /// Stamped on this review's own `LoadHidden`/`BufAttach` and matched
    /// against every reply, on the `PickerState::generation` precedent: a
    /// reply for a review a later proposal has superseded must never bind
    /// its buffer onto the newer one.
    pub generation: u64,
    /// The buffer nvim holds [`Self::path`] under, once resolved.
    pub buffer: Option<BufferHandle>,
    /// The proposal's hunks, top of the buffer first.
    pub hunks: Vec<Hunk>,
    /// Which hunk the user is on. The panel's scroll window follows
    /// this and nothing else -- hunk-jump is the navigation, so the review
    /// never scrolls over buffer regions no hunk touches.
    pub cursor: usize,
    pub sync: ReviewSync,
    /// Whether this review has already written a hunk. What decides the
    /// next accept's `undojoin`: the first write of a review opens its own
    /// undo entry and every later one joins onto it, per
    /// [`RpcCall::BufSetText`]'s own per-hunk undo contract, so one `u`
    /// retracts the review the user decided rather than one hunk of it
    /// (proven live in `crates/view-engine/tests/diff_review_undo_live.rs`).
    ///
    /// One case does not compose, and it is nvim's, not this state's: an
    /// accept issued when the user's immediately preceding action was an
    /// undo cannot join, because `:undojoin` throws `E790` there and the
    /// engine's documented fallback is to apply the batch un-joined rather
    /// than drop an accepted hunk (see [`RpcCall::BufSetText`] and
    /// `undojoin_true_after_an_undo_falls_back_to_applying_unjoined`). The
    /// hunks accepted before that point stay in their own entry, so the
    /// review then undoes in two steps instead of one. That is the honest
    /// outcome of the user having undone mid-review -- their `u` is what
    /// broke the chain -- and it is why the accept path never treats an
    /// un-joined apply as a failure: the alternative is refusing an accept
    /// the user just made.
    pub written: bool,
    /// The buffer's `b:changedtick` as this review last saw it -- from the
    /// resolve that bound it, then from every edit event folded since.
    ///
    /// Stamped on every write so nvim refuses one computed against text the
    /// buffer no longer holds. It is deliberately the last *seen* tick and
    /// not a re-read: the point is to name the version whose rows these
    /// hunks were computed against, so an edit this review has not folded
    /// yet is exactly what must make the write fail.
    pub changedtick: u64,
    /// The hunks of the write currently on the wire, and what
    /// [`Self::written`] was before it -- everything needed to put the
    /// review back the way it was if nvim refuses that write.
    pub in_flight: Option<InFlight>,
    /// The agent session that proposed it.
    agent: AgentId,
    /// Whether [`Self::path`] resolves outside the session directory, in
    /// which case it is the resolved absolute path and the summary row says
    /// so.
    pub outside: bool,
    /// The tool call the proposal came on, matched against an open
    /// permission request for the same change.
    pub tool_call_id: String,
    /// Set once the person leaves the review. A leave with a write still
    /// on the wire closes when that write's answer lands.
    pub leaving: bool,
    /// The tick the last write started from and the tick it produced once
    /// nvim confirmed it. An edit inside that span is the write's own; any
    /// other edit is the person's, and the next accept opens an undo entry
    /// of its own.
    own_ticks: Option<(u64, Option<u64>)>,
    /// Whether the attach's own announcement, the first event after a
    /// bind, has been folded. It carries the buffer's tick at the attach,
    /// and a tick other than the bound one is an edit made between the two
    /// that no event reported.
    announced: bool,
    /// Set when the announcement showed such an edit, so the caller binds
    /// this review again.
    moved_unseen: bool,
    /// A write still on the wire when the review was unbound. The next
    /// bind reads from the buffer whether it landed.
    unconfirmed: Option<InFlight>,
    /// The accepted hunks the last bind found missing from the buffer.
    lost: Vec<usize>,
    /// The key each of [`review_keys`] is set on, in its order.
    keys: Vec<String>,
    /// Decisions made while a write waited for its answer, in the order
    /// they were made. Each is taken once the write before it is answered
    /// and its edit folded, so none names rows the buffer has left.
    held: VecDeque<Decision>,
}

/// `text` with each default review key in it written as the key `keys`
/// sets in its place, one key per [`review_keys`] row in its order, or as
/// the row's `:View review` form where `keys` leaves it unbound.
#[must_use]
pub fn respell_review_keys(text: &str, keys: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    'scan: while let Some(c) = rest.chars().next() {
        for (key, lhs) in review_keys().iter().zip(keys) {
            if let Some(after) = rest.strip_prefix(key.lhs) {
                if lhs.is_empty() {
                    out.push_str(":View review ");
                    out.push_str(key.verb);
                } else {
                    out.push_str(lhs);
                }
                rest = after;
                continue 'scan;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// One issued [`RpcCall::BufSetText`]'s undo state, kept until nvim either
/// applies it (the edit event lands) or refuses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlight {
    /// The hunks this write marked [`HunkStatus::Accepted`].
    pub hunks: Vec<usize>,
    /// [`DiffReviewState::written`] before the write. Restored on a
    /// refusal: a write that never applied must not leave the next one
    /// joining its undo entry onto whatever the user's own last edit was.
    pub written_before: bool,
    /// The highest tick of an edit folded while the write was on the wire.
    /// Whether that edit was the write's own is known only from the answer.
    pub seen: Option<u64>,
    /// The hunks as they stood before the write marked them accepted, one
    /// per entry of [`Self::hunks`], rebased like open hunks while the
    /// write is on the wire so a refusal can put them back where they are.
    pub before: Vec<Hunk>,
}

/// The rows `hunk` expects the buffer to hold from its anchor's first row:
/// its anchor, or with `applied` the anchor's edge rows around the lines
/// it wrote.
fn expected_rows(hunk: &Hunk, applied: bool) -> Vec<String> {
    if !applied {
        return hunk.anchor_context.clone();
    }
    let lead = hunk
        .anchor_context
        .first()
        .filter(|_| hunk.has_leading_context());
    let trail = hunk
        .anchor_context
        .last()
        .filter(|_| hunk.has_trailing_context());
    lead.into_iter()
        .chain(&hunk.new_lines)
        .chain(trail)
        .cloned()
        .collect()
}

/// The span read to check `expected` from row `start`: one row past it,
/// so a buffer with more rows where the agent's file ended reads as
/// different, and two for an empty expectation, so a buffer whose first
/// row is empty but which goes on does too.
fn check_span(start: u32, expected: &[String]) -> (u32, u32) {
    let len = u32::try_from(expected.len()).unwrap_or(u32::MAX);
    let past = if expected.is_empty() { 2 } else { 1 };
    (start, start.saturating_add(len).saturating_add(past))
}

/// Whether `rows`, read over [`check_span`], hold `expected`. With
/// `trailing` context the row past it may be anything; without, the
/// buffer must end there. An empty expectation matches an empty buffer,
/// which nvim holds as one empty row.
fn rows_match(expected: &[String], trailing: bool, rows: &[String]) -> bool {
    if expected.is_empty() {
        return rows.is_empty() || rows == [String::new()];
    }
    if trailing {
        rows.get(..expected.len()) == Some(expected)
    } else {
        rows == expected
    }
}

/// How many rows `hunk`'s write adds, or removes when negative.
fn row_delta(hunk: &Hunk) -> i64 {
    let added = i64::try_from(hunk.new_lines.len()).unwrap_or(i64::MAX);
    added - i64::from(hunk.old_range.1.saturating_sub(hunk.old_range.0))
}

fn shifted(row: u32, delta: i64) -> u32 {
    u32::try_from((i64::from(row) + delta).max(0)).unwrap_or(u32::MAX)
}

/// Brings every hunk's text to the form nvim holds the rows in, answering
/// whether that changed which rows the hunks cover. Text an agent took from
/// a `'fileformat'` dos file's bytes ends each row with `\r`, and a file
/// with a byte order mark starts its first row with one; nvim holds neither
/// in the rows. A mac file's rows end with `\r` alone, so the agent read
/// the whole file as one row: that one fresh hunk is diffed again with the
/// file split on `\r`, and the proposal's own `\r\n` taken as one line end.
/// A hunk that is not the whole file is left as it is, since the rows above
/// it cannot be counted, and opens stale; so does a file of more than
/// [`MAC_SPLIT_ROWS_MOST`] rows.
fn normalise(hunks: &mut Vec<Hunk>, format: BufFormat) -> bool {
    let reshaped = format.fileformat == FileFormat::Mac && split_mac(hunks);
    for hunk in hunks.iter_mut() {
        if format.fileformat == FileFormat::Dos {
            for row in hunk
                .anchor_context
                .iter_mut()
                .chain(hunk.new_lines.iter_mut())
            {
                if row.ends_with('\r') {
                    row.pop();
                }
            }
        }
        if format.bomb {
            if let Some(first) = hunk.anchor_context.first_mut() {
                if hunk.anchor_start == 0 {
                    strip_bom(first);
                }
            }
            if let Some(first) = hunk.new_lines.first_mut() {
                if hunk.old_range.0 == 0 {
                    strip_bom(first);
                }
            }
        }
    }
    reshaped
}

/// The most rows a mac file's proposal splits into, its two sides
/// together. The split diffs again inside the fold that binds the review,
/// on the loop thread, so its size is bounded here.
const MAC_SPLIT_ROWS_MOST: usize = 1000;

fn split_mac(hunks: &mut Vec<Hunk>) -> bool {
    let [whole] = hunks.as_slice() else {
        return false;
    };
    let rows = whole.anchor_context.iter().chain(&whole.new_lines);
    let spans_file = whole.anchor_start == 0
        && whole.old_range == (0, 1)
        && whole.anchor_context.len() == 1
        && whole.status == HunkStatus::Fresh;
    if !spans_file || !rows.into_iter().any(|row| row.contains('\r')) {
        return false;
    }
    let old = whole.anchor_context.join("\n").replace('\r', "\n");
    let new = whole
        .new_lines
        .join("\n")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if old.matches('\n').count() + new.matches('\n').count() > MAC_SPLIT_ROWS_MOST {
        return false;
    }
    *hunks = super::super::diff::hunk::diff(Some(&old), &new);
    true
}

fn strip_bom(row: &mut String) {
    if let Some(rest) = row.strip_prefix('\u{feff}') {
        *row = rest.to_owned();
    }
}

impl DiffReviewState {
    /// A review of `hunks` against `path`, not yet bound to a buffer.
    #[must_use]
    pub fn new(request_id: u64, path: PathBuf, generation: u64, hunks: Vec<Hunk>) -> Self {
        Self {
            request_id,
            resolved: path.clone(),
            path,
            generation,
            buffer: None,
            hunks,
            cursor: 0,
            sync: ReviewSync::Binding,
            written: false,
            changedtick: 0,
            in_flight: None,
            agent: AgentId::FIRST,
            outside: false,
            tool_call_id: String::new(),
            leaving: false,
            own_ticks: None,
            announced: false,
            moved_unseen: false,
            unconfirmed: None,
            lost: Vec::new(),
            keys: super::super::mappings::default_review_lhs(),
            held: VecDeque::new(),
        }
    }

    /// This review, with its keys set on `keys`, one per
    /// [`review_keys`] row in its order. A list of another length is left
    /// unused.
    #[must_use]
    pub fn with_keys(self, keys: Vec<String>) -> Self {
        if keys.len() == review_keys().len() {
            Self { keys, ..self }
        } else {
            self
        }
    }

    /// This review, of a proposal carried on tool call `tool_call_id`.
    #[must_use]
    pub fn with_tool_call(self, tool_call_id: String) -> Self {
        Self {
            tool_call_id,
            ..self
        }
    }

    /// This review, of a file the agent session resolved to `resolved`.
    #[must_use]
    pub fn with_resolved(self, resolved: PathBuf) -> Self {
        Self { resolved, ..self }
    }

    /// This review, proposed by `agent`.
    #[must_use]
    pub fn with_agent(self, agent: AgentId) -> Self {
        Self { agent, ..self }
    }

    /// This review, of a path that resolves outside the session directory
    /// when `outside`.
    #[must_use]
    pub fn with_outside(self, outside: bool) -> Self {
        Self { outside, ..self }
    }

    /// This review, waiting for the gate every bind passes before it binds
    /// (see [`Self::take_rebind`]).
    #[must_use]
    pub fn waiting(self) -> Self {
        Self {
            sync: ReviewSync::Rebinding,
            ..self
        }
    }

    /// The agent session that proposed this review.
    #[must_use]
    pub fn agent(&self) -> AgentId {
        self.agent
    }

    /// The effect that starts the binding: nvim owns buffer identity, so
    /// the path the agent named has to be resolved there before anything
    /// can attach to it or write into it. Also acquires this review's one
    /// hidden-buffer hold on `path` -- released exactly once, by
    /// [`Self::close_effects`], whichever way this review ends. A path with
    /// a window already open resolves onto that same buffer (see
    /// `docs/hidden-buffer-wire-capture.md`); nothing here or in
    /// `close_effects` needs to know which case it is, since
    /// `RpcCall::ReleaseHidden`'s decrement-to-zero delete is guarded on the
    /// engine side, not by nvim itself: a buffer any window still shows, or
    /// one this connection never created, is never deleted regardless of
    /// what this review's own count reaches.
    ///
    /// The same call reads back the buffer's text over every hunk the bind
    /// checks, which [`Self::bind_with_format`] checks them against: an
    /// open hunk's anchor, and an accepted hunk's written lines. With a
    /// write left unconfirmed by an unbind, a second set of spans follows,
    /// read as if that write had landed.
    #[must_use]
    pub fn bind_effect(&self) -> Effect {
        let mut rows = self.check_spans(false);
        if self.two_readings() {
            rows.extend(self.check_spans(true));
        }
        Effect::Rpc(RpcCall::LoadHidden {
            path: self.path.to_string_lossy().into_owned(),
            generation: self.generation,
            rows,
        })
    }

    /// What [`Self::bind_effect`] reads back from a buffer that still holds
    /// the text the agent proposed against and every accepted hunk.
    #[must_use]
    pub fn proposed_rows(&self) -> Vec<Vec<String>> {
        (0..self.hunks.len())
            .map(|index| self.expectation(index, false).unwrap_or_default())
            .collect()
    }

    /// The rows the bind expects for the hunk at `index`, or `None` for a
    /// hunk it does not check: a rejected one, and a stale one whose anchor
    /// is already lost. `applied` says whether an unconfirmed write is
    /// taken to have landed.
    fn expectation(&self, index: usize, applied: bool) -> Option<Vec<String>> {
        let hunk = self.hunks.get(index)?;
        match hunk.status {
            HunkStatus::Accepted => Some(expected_rows(
                hunk,
                applied || !self.two_readings() || !self.is_unconfirmed(index),
            )),
            HunkStatus::Fresh => Some(expected_rows(hunk, false)),
            HunkStatus::Stale if hunk.anchor_intact => Some(expected_rows(hunk, false)),
            HunkStatus::Stale | HunkStatus::Rejected => None,
        }
    }

    /// Whether a write left unconfirmed by an unbind waits for the next
    /// bind to read whether it landed.
    #[must_use]
    pub fn has_unconfirmed_write(&self) -> bool {
        self.unconfirmed.is_some()
    }

    fn is_unconfirmed(&self, index: usize) -> bool {
        self.unconfirmed
            .as_ref()
            .is_some_and(|write| write.hunks.contains(&index))
    }

    /// Whether the bind reads the buffer twice, as if the unconfirmed write
    /// had not landed and as if it had. Only while no edit was folded
    /// during that write: every hunk is then where it stood before it, and
    /// the write's own rows decide. Once an edit was folded, the hunks
    /// already follow whatever it was, and the unconfirmed hunks are read
    /// once, as landed where they stand.
    fn two_readings(&self) -> bool {
        self.unconfirmed
            .as_ref()
            .is_some_and(|write| write.seen.is_none())
    }

    /// How far the rows of the hunk at `index` move when the unconfirmed
    /// write landed: the rows each unconfirmed hunk above it added.
    fn shift(&self, index: usize, applied: bool) -> i64 {
        let Some(hunk) = self.hunks.get(index).filter(|_| applied) else {
            return 0;
        };
        let Some(write) = self.unconfirmed.as_ref() else {
            return 0;
        };
        write
            .hunks
            .iter()
            .filter(|other| **other != index)
            .filter_map(|other| self.hunks.get(*other))
            .filter(|other| other.old_range.1 <= hunk.old_range.0)
            .map(row_delta)
            .sum()
    }

    fn check_spans(&self, applied: bool) -> Vec<(u32, u32)> {
        (0..self.hunks.len())
            .map(|index| {
                let start = self.hunks.get(index).map_or(0, |hunk| hunk.anchor_start);
                self.expectation(index, applied).map_or((0, 0), |expected| {
                    check_span(shifted(start, self.shift(index, applied)), &expected)
                })
            })
            .collect()
    }

    fn holds(&self, index: usize, applied: bool, rows: Option<&Vec<String>>) -> bool {
        let Some(expected) = self.expectation(index, applied) else {
            return true;
        };
        let trailing = self
            .hunks
            .get(index)
            .is_some_and(Hunk::has_trailing_context);
        rows.is_some_and(|rows| rows_match(&expected, trailing, rows))
    }

    /// [`Self::bind_with_format`] for a buffer whose file is written with
    /// `\n` and no byte order mark.
    #[must_use]
    pub fn bind(
        &mut self,
        generation: u64,
        buf: Option<BufferHandle>,
        changedtick: u64,
        rows: &[Vec<String>],
    ) -> Vec<Effect> {
        self.bind_with_format(generation, buf, changedtick, rows, BufFormat::default())
    }

    /// Folds one `Msg::HiddenBufferLoaded` in, returning the attach that
    /// follows a successful bind. A reply whose generation is not this
    /// review's is dropped and answers no effects.
    ///
    /// `rows` is the buffer's text over each span [`Self::bind_effect`]
    /// asked for, and `format` how nvim writes the buffer's file; the
    /// hunks' text is first brought to the form nvim holds the rows in. An
    /// open hunk whose rows are not the text the agent proposed against
    /// opens stale with no anchor to re-diff against, so nothing is written
    /// over text the agent never saw. A stale hunk whose carried anchor is
    /// gone loses it. An accepted hunk whose written lines are gone is
    /// listed in [`Self::lost`]. A write left unconfirmed counts as landed
    /// when the buffer holds every one of its hunks' lines, and its hunks
    /// are offered again otherwise.
    ///
    /// A proposal from a mac file that the bind splits into rows stays
    /// binding and answers the read over its new rows, or nothing when it
    /// changes only line ends, which leaves the review with no hunk.
    #[must_use]
    pub fn bind_with_format(
        &mut self,
        generation: u64,
        buf: Option<BufferHandle>,
        changedtick: u64,
        rows: &[Vec<String>],
        format: BufFormat,
    ) -> Vec<Effect> {
        if generation != self.generation || self.sync != ReviewSync::Binding {
            return Vec::new();
        }
        let Some(buf) = buf else {
            self.sync = ReviewSync::Unbindable;
            return Vec::new();
        };
        if normalise(&mut self.hunks, format) {
            // the rows were read over spans of the agent's rows, which no
            // longer name the rows these hunks cover; the new hold is
            // taken before the first is let go. A proposal that changed
            // only line ends has nothing left to read.
            if self.hunks.is_empty() {
                return Vec::new();
            }
            return vec![
                self.bind_effect(),
                Effect::Rpc(RpcCall::ReleaseHidden {
                    path: self.path.to_string_lossy().into_owned(),
                }),
            ];
        }
        self.buffer = Some(buf);
        self.changedtick = changedtick;
        self.sync = ReviewSync::Live;
        self.announced = false;
        self.moved_unseen = false;
        let count = self.hunks.len();
        let doubled = self.two_readings() && rows.len() == count * 2;
        let applied = doubled
            && self.unconfirmed.as_ref().is_some_and(|write| {
                write
                    .hunks
                    .iter()
                    .all(|index| self.holds(*index, true, rows.get(count + index)))
            });
        let answered = rows.len() == count || doubled;
        let offset = if applied { count } else { 0 };
        let held: Vec<bool> = (0..count)
            .map(|index| answered && self.holds(index, applied, rows.get(offset + index)))
            .collect();
        let shifts: Vec<i64> = (0..count).map(|index| self.shift(index, applied)).collect();
        let unconfirmed = self.unconfirmed.take();
        let pending = unconfirmed
            .as_ref()
            .map(|write| write.hunks.as_slice())
            .unwrap_or_default();
        self.lost.clear();
        for (index, hunk) in self.hunks.iter_mut().enumerate() {
            let delta = shifts.get(index).copied().unwrap_or(0);
            hunk.old_range = (
                shifted(hunk.old_range.0, delta),
                shifted(hunk.old_range.1, delta),
            );
            hunk.anchor_start = shifted(hunk.anchor_start, delta);
            let holds = held.get(index).copied().unwrap_or(false);
            match hunk.status {
                HunkStatus::Accepted if pending.contains(&index) && !doubled && !holds => {
                    if let Some(before) = unconfirmed.as_ref().and_then(|write| {
                        let at = write.hunks.iter().position(|pending| *pending == index)?;
                        write.before.get(at)
                    }) {
                        hunk.clone_from(before);
                    }
                    hunk.status = HunkStatus::Stale;
                    hunk.anchor_intact = false;
                }
                HunkStatus::Accepted if pending.contains(&index) && doubled && !applied => {
                    hunk.status = HunkStatus::Fresh;
                    if !holds {
                        hunk.status = HunkStatus::Stale;
                        hunk.anchor_intact = false;
                    }
                }
                HunkStatus::Accepted if !holds => self.lost.push(index),
                HunkStatus::Fresh if !holds => {
                    hunk.status = HunkStatus::Stale;
                    hunk.anchor_intact = false;
                }
                HunkStatus::Stale if !holds => hunk.anchor_intact = false,
                _ => {}
            }
        }
        vec![Effect::Rpc(RpcCall::BufAttach {
            buf,
            generation: self.generation,
        })]
    }

    /// The accepted hunks, by index, that the last bind found missing from
    /// the buffer: an engine that came back without the text they wrote.
    #[must_use]
    pub fn lost(&self) -> &[usize] {
        &self.lost
    }

    /// The effects that end this review: the detach that stops its
    /// subscription (when one is still live) and the release of the one
    /// hidden-buffer hold [`Self::bind_effect`] acquired. Called exactly
    /// once per review, by whichever of the two paths ends it -- an
    /// explicit abandon (`q`) or every hunk reaching a final status -- so
    /// the hold's acquire/release pair stays 1:1 regardless of which path
    /// ends it or how many hunks were ever accepted.
    ///
    /// The release fires even for a review that never bound (`self.buffer`
    /// is `None`): `bind_effect` and this are the one acquire/release pair
    /// per review, so a review abandoned before its resolve ever answered
    /// still owes the release its bind already sent.
    ///
    /// A review unbound from a replaced engine and not yet bound again has
    /// taken nothing from the engine now running, so it owes nothing.
    #[must_use]
    pub fn close_effects(&self) -> Vec<Effect> {
        if self.sync == ReviewSync::Rebinding {
            return Vec::new();
        }
        let detach = self
            .buffer
            .filter(|_| matches!(self.sync, ReviewSync::Live | ReviewSync::Desynced));
        let mut effects = Vec::with_capacity(3);
        // Ahead of the detach, and for a detached review too: the
        // decoration outlives the subscription that maintained it (nvim
        // ends one on a `:edit!` reload, which leaves the buffer and this
        // namespace on it very much alive), and marks left behind would
        // offer keys no review answers.
        if let Some(buf) = self.buffer {
            effects.push(Effect::Rpc(RpcCall::ReviewClear {
                buf,
                keys: self.keys.clone(),
            }));
        }
        if let Some(buf) = detach {
            effects.push(Effect::Rpc(RpcCall::BufDetach { buf }));
        }
        effects.push(Effect::Rpc(RpcCall::ReleaseHidden {
            path: self.path.to_string_lossy().into_owned(),
        }));
        effects
    }

    /// Folds one buffer change into every hunk. A desynced event also
    /// retires the review itself, not only its hunks: nothing left in this
    /// session can re-anchor them, so the state has to say so rather than
    /// leave a re-diff key that would narrow against a guess.
    pub fn apply_change(&mut self, change: &BufTextChangedEvent) {
        if self.buffer != Some(change.buf) || change.generation != self.generation {
            return;
        }
        // a tick that moved with no text (an undo back to the same text)
        // shifts no row and answers no write; a desynced one still retires
        // every hunk, since edits were lost before it
        let text_moved = change.firstline != change.lastline || !change.linedata.is_empty();
        if !std::mem::replace(&mut self.announced, true) && !text_moved && !change.desynced {
            if change.changedtick != self.changedtick {
                self.moved_unseen = true;
            }
            return;
        }
        if text_moved || change.desynced {
            rebase(&mut self.hunks, change);
        }
        let tick = change.changedtick;
        if let Some(in_flight) = self.in_flight.as_mut() {
            if text_moved || change.desynced {
                rebase(&mut in_flight.before, change);
            }
            in_flight.seen = Some(in_flight.seen.map_or(tick, |seen| seen.max(tick)));
        } else if !self
            .own_ticks
            .is_some_and(|(from, to)| tick > from && to.is_some_and(|to| tick <= to))
        {
            self.written = false;
        }
        self.changedtick = self.changedtick.max(tick);
        if change.desynced {
            self.sync = ReviewSync::Desynced;
        }
    }

    /// Whether the attach's announcement showed an edit made between the
    /// bind and the attach, which no event reported: the caller binds the
    /// review again with [`Self::rebind_here`].
    #[must_use]
    pub fn moved_unseen(&self) -> bool {
        self.moved_unseen
    }

    /// Folds one `Msg::BufDetached` in: the subscription died on nvim's own
    /// initiative, so no further edit will ever be reported and every open
    /// hunk is un-anchorable from here on.
    pub fn note_detached(&mut self, buf: BufferHandle, generation: u64) {
        if self.buffer != Some(buf) || generation != self.generation {
            return;
        }
        crate::native::diff::rebase::stale_all(&mut self.hunks);
        self.sync = ReviewSync::Detached;
    }

    /// Whether any hunk still awaits a decision.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.hunks.iter().any(|hunk| hunk.status.is_open())
    }

    /// Whether the review is done: nothing is left to decide, or the person
    /// left it, and no write or held decision is waiting for nvim's answer.
    /// A write's answer can still put its hunks back, so the review and its
    /// outcome line wait for it.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        (self.leaving || !self.is_open()) && self.in_flight.is_none() && self.held.is_empty()
    }

    /// Whether the bind found every hunk stale: the buffer no longer holds
    /// the text the agent proposed against anywhere the proposal touches.
    #[must_use]
    pub fn all_stale(&self) -> bool {
        !self.hunks.is_empty()
            && self
                .hunks
                .iter()
                .all(|hunk| hunk.status == HunkStatus::Stale)
    }

    /// Puts the review back to waiting for a bind under `generation` after
    /// the engine it was bound to was replaced. A write still on the wire
    /// is left unconfirmed, and the next bind reads whether it landed. The
    /// decisions held behind it are dropped and answered, since the bind can
    /// find other text than the one they were made on. The new engine has
    /// none of the old buffer's undo history, so the next write opens an
    /// entry of its own.
    pub fn unbind(&mut self, generation: u64) -> Vec<Decision> {
        if let Some(in_flight) = self.in_flight.take() {
            self.unconfirmed = Some(in_flight);
        }
        let dropped = self.drop_held();
        self.generation = generation;
        self.buffer = None;
        self.sync = ReviewSync::Rebinding;
        self.written = false;
        self.own_ticks = None;
        self.changedtick = 0;
        dropped
    }

    /// Binds the review again under `generation` on the engine it is bound
    /// to, when the buffer moved in a way it cannot account for: the
    /// subscription and decoration end, the bind's read is asked, and the
    /// hold is released only after the new one is taken, so the buffer is
    /// never let go of between the two. Answers the effects and the held
    /// decisions [`Self::unbind`] dropped.
    #[must_use]
    pub fn rebind_here(&mut self, generation: u64) -> (Vec<Effect>, Vec<Decision>) {
        let mut effects = self.close_effects();
        let release = effects.pop();
        let dropped = self.unbind(generation);
        self.sync = ReviewSync::Binding;
        effects.push(self.bind_effect());
        effects.extend(release);
        (effects, dropped)
    }

    /// The bind owed by a review waiting for one, or `None` for a review
    /// that owes none. The caller asks only once the engine has started
    /// and no replay is running.
    #[must_use]
    pub fn take_rebind(&mut self) -> Option<Effect> {
        if self.sync != ReviewSync::Rebinding {
            return None;
        }
        self.sync = ReviewSync::Binding;
        Some(self.bind_effect())
    }

    /// Moves the cursor to the next still-open hunk, wrapping. The review's
    /// primary navigation: the scroll window follows the cursor, so this is
    /// what puts the next decision on screen without ever scrolling across
    /// buffer regions the proposal does not touch.
    pub fn next_hunk(&mut self) {
        self.jump(true);
    }

    /// [`Self::next_hunk`]'s counterpart.
    pub fn prev_hunk(&mut self) {
        self.jump(false);
    }

    fn jump(&mut self, forward: bool) {
        let len = self.hunks.len();
        if len == 0 {
            return;
        }
        for step in 1..=len {
            let offset = if forward { step } else { len - step };
            let candidate = (self.cursor + offset) % len;
            if self.is_undecided(candidate) {
                self.cursor = candidate;
                return;
            }
        }
    }

    /// Accepts the hunk the cursor is on, producing the one
    /// [`RpcCall::BufSetText`] that writes it.
    ///
    /// Refused for anything but a [`HunkStatus::Fresh`] hunk on a
    /// [`ReviewSync::Live`] review -- the refusal is here, in the state
    /// every dispatch path goes through, rather than in whichever keys the
    /// UI happens to offer, so an "accept anyway" affordance added later
    /// would have to change this and its test rather than route around it.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotLive`] for a review that may not write, and
    /// [`Refusal::NotFresh`] for a hunk that is stale or already decided.
    pub fn accept(&mut self, index: usize) -> Result<Vec<Effect>, Refusal> {
        if !self.sync.can_apply() {
            return Err(Refusal::NotLive);
        }
        let Some(buf) = self.buffer else {
            return Err(Refusal::NotLive);
        };
        let Some(hunk) = self.hunks.get_mut(index) else {
            return Err(Refusal::NotFresh);
        };
        if hunk.status != HunkStatus::Fresh {
            return Err(Refusal::NotFresh);
        }
        Ok(self.write(buf, &[index]))
    }

    /// Marks `indices` accepted and answers the one write that applies all
    /// of them.
    ///
    /// One call, never one per hunk: the batch's edits are applied bottom
    /// of the buffer first inside nvim's own chunk, so no hunk's rows can
    /// shift before a later hunk in the same batch is written, and the
    /// whole batch stands or falls on a single `expected_changedtick`
    /// check. Emitting a call per hunk would leave every call after the
    /// first unguarded -- the first call's own apply moves the tick, so
    /// only the first could carry an expectation at all.
    fn write(&mut self, buf: BufferHandle, indices: &[usize]) -> Vec<Effect> {
        let mut edits = Vec::new();
        let mut before = Vec::with_capacity(indices.len());
        for index in indices {
            let Some(hunk) = self.hunks.get_mut(*index) else {
                continue;
            };
            edits.extend(hunk.edits());
            before.push(hunk.clone());
            hunk.status = HunkStatus::Accepted;
        }
        if edits.is_empty() {
            return Vec::new();
        }
        let undojoin = self.written;
        self.own_ticks = Some((self.changedtick, None));
        self.in_flight = Some(InFlight {
            hunks: indices.to_vec(),
            written_before: self.written,
            seen: None,
            before,
        });
        self.written = true;
        vec![Effect::Rpc(RpcCall::BufSetText {
            buf,
            edits,
            undojoin,
            expected_changedtick: Some(self.changedtick),
            generation: self.generation,
        })]
    }

    /// Folds one `Msg::BufWriteApplied` in: the write landed, so there is
    /// nothing left to roll back and the next write names the tick this
    /// one produced -- never the tick from before it, which the buffer has
    /// already moved past. An edit folded while the write was on the wire
    /// with a later tick than the write produced was someone else's, so
    /// the next accept opens an undo entry of its own.
    ///
    /// While anything could still be written (a decision held behind the
    /// write, or a hunk still undecided in a review the person has not
    /// left), the answer counts only once the write's own edit has been
    /// folded: those hunks name rows that edit moves. Before that the write
    /// is left on the wire, and [`Self::write_unconfirmed`] says so.
    pub fn note_write_applied(&mut self, buf: BufferHandle, generation: u64, changedtick: u64) {
        if self.buffer != Some(buf) || generation != self.generation {
            return;
        }
        let unfolded = self
            .in_flight
            .as_ref()
            .is_some_and(|write| write.seen.is_none_or(|seen| seen < changedtick));
        let writable = !self.held.is_empty() || (!self.leaving && self.is_open());
        if unfolded && writable {
            return;
        }
        if let Some(in_flight) = self.in_flight.take() {
            if in_flight.seen.is_some_and(|seen| seen > changedtick) {
                self.written = false;
            }
        }
        self.changedtick = self.changedtick.max(changedtick);
        if let Some((_, to)) = self.own_ticks.as_mut() {
            *to = Some(changedtick);
        }
    }

    /// Folds one `Msg::BufWriteRefused` in: the write never applied, so the
    /// hunks it claimed go back to being decisions the user owes, where
    /// the edits folded meanwhile have moved them, and the undo state goes
    /// back to what it was. They come back [`HunkStatus::Stale`] rather
    /// than `Fresh` because the buffer provably moved under them, and
    /// re-diff (`R`) is what makes them writable again. Any edit folded
    /// while the write was on the wire was someone else's. The writes
    /// held behind it are dropped and answered, since they were made on
    /// text the buffer never came to hold; the held rejects and re-diffs
    /// stay for [`Self::replay_held`].
    pub fn note_write_refused(&mut self, buf: BufferHandle, generation: u64) -> Vec<Decision> {
        if self.buffer != Some(buf) || generation != self.generation {
            return Vec::new();
        }
        let Some(in_flight) = self.in_flight.take() else {
            return Vec::new();
        };
        let dropped = self.drop_held_writes();
        self.own_ticks = None;
        self.written = in_flight.written_before && in_flight.seen.is_none();
        for (index, before) in in_flight.hunks.into_iter().zip(in_flight.before) {
            if let Some(hunk) = self.hunks.get_mut(index) {
                if hunk.status == HunkStatus::Accepted {
                    *hunk = before;
                    hunk.status = HunkStatus::Stale;
                }
            }
        }
        dropped
    }

    /// Whether `buf` and `generation` name this review's write still on the
    /// wire, whose answer is lost: the caller binds again with
    /// [`Self::rebind_here`], which reads whether it landed.
    #[must_use]
    pub fn write_unconfirmed(&self, buf: BufferHandle, generation: u64) -> bool {
        self.buffer == Some(buf) && generation == self.generation && self.in_flight.is_some()
    }

    /// Accepts every [`HunkStatus::Fresh`] hunk as one write, bottom of the
    /// buffer first.
    ///
    /// The order is load-bearing: every edit in the batch was computed
    /// against the same pre-accept buffer, so applying top-down would have
    /// each accepted hunk shift the rows of every hunk below it. The
    /// executor sorts a batch descending for exactly this reason; the order
    /// is stated here as well so the batch reads the way it applies.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotLive`] for a review that may not write at all, and
    /// [`Refusal::NothingFresh`] when no hunk is left for the batch to
    /// carry -- never an empty write, so a caller cannot read "nothing
    /// happened" as "it worked".
    pub fn accept_all(&mut self) -> Result<Vec<Effect>, Refusal> {
        if !self.sync.can_apply() {
            return Err(Refusal::NotLive);
        }
        let Some(buf) = self.buffer else {
            return Err(Refusal::NotLive);
        };
        let mut order: Vec<usize> = (0..self.hunks.len())
            .filter(|i| self.hunks[*i].status == HunkStatus::Fresh)
            .collect();
        if order.is_empty() {
            return Err(Refusal::NothingFresh);
        }
        order.sort_by_key(|i| std::cmp::Reverse(self.hunks[*i].old_range));
        Ok(self.write(buf, &order))
    }

    /// Declines the hunk at `index`. Terminal: a later re-diff of this
    /// review never re-offers it.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotOpen`] for a hunk that is already decided, or an
    /// index no hunk answers to.
    pub fn reject(&mut self, index: usize) -> Result<(), Refusal> {
        let Some(hunk) = self.hunks.get_mut(index) else {
            return Err(Refusal::NotOpen);
        };
        if !hunk.status.is_open() {
            return Err(Refusal::NotOpen);
        }
        hunk.status = HunkStatus::Rejected;
        Ok(())
    }

    /// Declines every hunk still open.
    ///
    /// [`Self::accept_all`]'s counterpart, and the reason it exists is the
    /// same: a proposal a reader has decided against as a whole is one
    /// decision, not one per hunk. Unlike accept-all it takes stale hunks
    /// too -- rejecting needs nothing anchored, since nothing is written.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotOpen`] when no hunk was still open to decline.
    pub fn reject_all(&mut self) -> Result<(), Refusal> {
        let mut any = false;
        for hunk in &mut self.hunks {
            if hunk.status.is_open() {
                hunk.status = HunkStatus::Rejected;
                any = true;
            }
        }
        if any {
            Ok(())
        } else {
            Err(Refusal::NotOpen)
        }
    }

    /// Re-anchors the stale hunk at `index` against the text the rebase
    /// carried forward for it.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotLive`] on a review whose buffer state is no longer
    /// trustworthy at all, for the reason [`ReviewSync`]'s own doc gives;
    /// [`Refusal::NotStale`] for a hunk with nothing to re-anchor; and
    /// [`Refusal::AnchorLost`] once the user's own edits have taken the
    /// context the re-diff would narrow against with them.
    pub fn re_diff(&mut self, index: usize) -> Result<(), Refusal> {
        if !self.sync.can_apply() {
            return Err(Refusal::NotLive);
        }
        let Some(hunk) = self.hunks.get_mut(index) else {
            return Err(Refusal::NotStale);
        };
        if hunk.status != HunkStatus::Stale {
            return Err(Refusal::NotStale);
        }
        if !hunk.anchor_intact {
            return Err(Refusal::AnchorLost);
        }
        hunk.re_diff();
        Ok(())
    }

    /// The review's summary rows in the panel: which file and which hunk of
    /// how many, then the sync notice when the buffer can no longer be
    /// trusted.
    ///
    /// The keys are on the hunk's own header ([`Self::marks`]), where the
    /// eye is when the decision is made, and nowhere else.
    #[must_use]
    pub fn summary_rows(&self, cwd: &Path, home: Option<&Path>) -> Vec<Vec<Span>> {
        let open = self.hunks.iter().filter(|h| h.status.is_open()).count();
        let shown = display_proposed_path(&self.path, self.outside, cwd, home);
        let mut rows = vec![vec![Span::plain(format!(
            "Review {shown}: hunk {}/{}, {open} open",
            (self.cursor + 1).min(self.hunks.len().max(1)),
            self.hunks.len()
        ))]];
        if let Some(notice) = self.sync.notice() {
            rows.push(vec![Span::plain(notice.to_string())]);
        }
        rows
    }

    /// Every open hunk as its buffer draws it, the ones [`Self::marks`]
    /// draws: the first row it replaces, one past the last, how many
    /// virtual lines hang off it (the header on the current hunk, at the
    /// most rows any of its fits takes, then the added lines), and whether
    /// it is the current hunk.
    #[must_use]
    pub fn open_hunk_rows(&self) -> Vec<(u32, u32, u32, bool)> {
        self.hunks
            .iter()
            .enumerate()
            .filter(|(_, hunk)| hunk.status.is_open())
            .map(|(index, hunk)| {
                let current = index == self.cursor;
                let header = if current { HEADER_ROWS_MOST } else { 0 };
                let virt = header.saturating_add(hunk.new_lines.len());
                (
                    hunk.old_range.0,
                    hunk.old_range.1,
                    u32::try_from(virt).unwrap_or(u32::MAX),
                    current,
                )
            })
            .collect()
    }

    /// Every open hunk's presentation in the buffer itself, top of the
    /// buffer first.
    ///
    /// Only the open ones: an accepted hunk's lines are already the
    /// buffer's own text and a rejected one is not on offer, so either
    /// still drawn would be view asserting a change nobody can act on.
    ///
    /// Nothing here is styled by view -- see [`HunkMark`] for why the
    /// highlight groups are nvim's and are resolved on the engine side.
    #[must_use]
    pub fn marks(&self) -> Vec<HunkMark> {
        self.hunks
            .iter()
            .enumerate()
            .filter(|(_, hunk)| hunk.status.is_open())
            .map(|(index, hunk)| {
                let (row, end_row) = hunk.old_range;
                HunkMark {
                    row,
                    end_row,
                    // A pure insertion replaces no row, so it hangs off the
                    // row it is inserted before and is drawn above it; every
                    // other hunk hangs off the last row it replaces, where
                    // the proposed lines read as following the removed ones.
                    anchor: if end_row > row { end_row - 1 } else { row },
                    added: hunk.new_lines.clone(),
                    stale: hunk.status == HunkStatus::Stale,
                    current: index == self.cursor,
                    header: if index == self.cursor {
                        self.header(index)
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect()
    }

    /// The current hunk's header at every width it can be drawn in, widest
    /// first: where the user is in the review, then either the keys that
    /// decide this hunk or the reason nothing here can be decided any more,
    /// and last the keys that leave it.
    ///
    /// Split by kind, so which row a key is on does not move with the
    /// hunk's state: what decides *this* hunk on the first row, what moves
    /// between hunks and out of the review on the last. See
    /// [`header_rows`] for what a narrow window gives up, and in what order.
    fn header(&self, index: usize) -> Vec<LegendFit> {
        let position = format!("hunk {}/{}", index + 1, self.hunks.len());
        if let Some(notice) = self.sync.notice() {
            return legend_fits(
                &position,
                Status::Notice(notice),
                "",
                &self.respelled(LEAVE_HINT),
            );
        }
        let hunk = self.hunks.get(index);
        let stale = hunk.is_some_and(|hunk| hunk.status == HunkStatus::Stale);
        let anchored = hunk.is_some_and(|hunk| hunk.anchor_intact);
        // A stale hunk has no accept to offer (`accept` refuses it), so its
        // header names only the keys that do work on it, dropping the one
        // that would answer with a refusal notice. A second edit inside
        // its anchor narrows the offer again: `re_diff` refuses a hunk
        // whose context the user has since changed, and the key it would
        // be pressed with must stop being advertised in the same fold that
        // takes the anchor (see [`Self::presentation_stamp`], which is
        // what re-issues this).
        let (status, keys) = match (stale, anchored) {
            _ if self.is_claimed(index) => (Status::Label(QUEUED_LABEL), ""),
            (false, _) => (Status::Keys, KEY_HINT),
            (true, true) => (Status::Label(STALE_LABEL), STALE_KEY_HINT),
            (true, false) => (Status::Label(UNANCHORED_LABEL), UNANCHORED_KEY_HINT),
        };
        legend_fits(
            &position,
            status,
            &self.respelled(keys),
            &self.respelled(NAV_HINT),
        )
    }

    /// `hint` with each default review key in it written as the key this
    /// review sets in its place.
    fn respelled(&self, hint: &str) -> String {
        respell_review_keys(hint, &self.keys)
    }

    /// The call that draws this review in its buffer, or `None` for a
    /// review with no buffer to draw in (still binding, or unbindable).
    ///
    /// `focus` decides whether the review comes to the user or merely
    /// repaints under them; see [`RpcCall::ReviewShow`]'s own doc.
    #[must_use]
    pub fn show_effect(&self, focus: bool, open_target: ReviewOpenTarget) -> Option<Effect> {
        let buf = self.buffer?;
        Some(Effect::Rpc(RpcCall::ReviewShow {
            buf,
            marks: self.marks(),
            cursor_row: self
                .hunks
                .get(self.cursor)
                .map_or(0, |hunk| hunk.old_range.0),
            focus,
            open_target,
            keys: self.keys.clone(),
        }))
    }

    /// What a repaint depends on, cheaply: how many open hunks have gone
    /// stale, how many of them have lost the anchor a re-diff needs, and
    /// whether the review as a whole still trusts its buffer.
    ///
    /// The gate on re-issuing [`Self::show_effect`] after folding an edit
    /// (`update::review::on_buf_text_changed`), so ordinary typing
    /// somewhere else in the reviewed buffer costs no RPC at all. Counts
    /// rather than the vectors themselves because a fold only ever moves
    /// either flag one way -- it can stale a hunk and it can break an
    /// anchor, never the reverse -- so a count moving is exactly "some
    /// hunk's presentation changed", and it stays O(hunks) with no
    /// allocation on a path that runs once per keystroke.
    ///
    /// The anchor term is the one a second edit inside an already-stale
    /// hunk's anchor moves. The status is `Stale` before and after, but
    /// `Self::header` stops offering the re-diff key that
    /// [`Self::re_diff`] would now refuse, and a header advertising a key
    /// nothing answers is the one thing this gate must never leave
    /// standing on screen.
    ///
    /// `old_range` is deliberately absent, and so is [`Self::cursor`]. An
    /// extmark shifts with the user's own edit natively, so a hunk whose
    /// rows moved is already drawn where it belongs; stamping those rows
    /// would re-issue the whole payload for every keystroke that adds or
    /// removes a line above a hunk, which is precisely the per-keystroke
    /// traffic this gate exists to prevent. The cursor moves only for a
    /// verb, and every verb repaints on its own path rather than through
    /// this gate.
    #[must_use]
    pub fn presentation_stamp(&self) -> (usize, usize, ReviewSync) {
        let mut stale = 0;
        let mut unanchored = 0;
        for hunk in self.hunks.iter().filter(|hunk| hunk.status.is_open()) {
            if hunk.status == HunkStatus::Stale {
                stale += 1;
            }
            if !hunk.anchor_intact {
                unanchored += 1;
            }
        }
        (stale, unanchored, self.sync)
    }

    /// What the transcript records when this review ends: what was decided
    /// and in which file, or that the proposal was dismissed with
    /// decisions still owed.
    ///
    /// The review's own sentence rather than the caller's, so the two ways
    /// it can end cannot describe the same outcome differently.
    #[must_use]
    pub fn outcome(&self, cwd: &Path, home: Option<&Path>) -> String {
        let open = self.hunks.iter().filter(|h| h.status.is_open()).count();
        let path = display_proposed_path(&self.path, self.outside, cwd, home);
        let accepted = count(&self.hunks, HunkStatus::Accepted);
        if open > 0 && accepted > 0 {
            return format!("accepted {accepted} hunks in {path} and left {open} undecided");
        }
        if open > 0 {
            return format!("discarded the proposal for {path}. {open} hunks were left undecided");
        }
        let rejected = count(&self.hunks, HunkStatus::Rejected);
        format!("accepted {accepted} and rejected {rejected} hunks in {path}")
    }
}

/// `path` as the agent panel prints it: relative to `cwd` when it is
/// inside it, else relative to `~` when it is inside `home`, else as
/// given. The workspace itself prints as `.` and the home as `~`.
///
/// An agent names files by absolute path, and the workspace prefix it
/// repeats on every row is the part a reader already knows.
#[must_use]
pub fn display_path(path: &Path, cwd: &Path, home: Option<&Path>) -> String {
    // an empty base strips nothing and would report every absolute path as
    // already relative to it
    let inside = |base: &Path| {
        (!base.as_os_str().is_empty())
            .then(|| path.strip_prefix(base).ok())
            .flatten()
    };
    if let Some(rest) = inside(cwd) {
        return if rest.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            rest.display().to_string()
        };
    }
    if let Some(rest) = home.and_then(inside) {
        return if rest.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            Path::new("~").join(rest).display().to_string()
        };
    }
    path.display().to_string()
}

/// The file a proposal changes, as the agent panel prints it: `path` as
/// [`display_path`] gives it, followed by `, outside this project` when
/// `outside` says it resolves outside the session directory.
#[must_use]
pub fn display_proposed_path(
    path: &Path,
    outside: bool,
    cwd: &Path,
    home: Option<&Path>,
) -> String {
    let shown = display_path(path, cwd, home);
    if outside {
        format!("{shown}, outside this project")
    } else {
        shown
    }
}

/// How many hunks are in `status`.
fn count(hunks: &[Hunk], status: HunkStatus) -> usize {
    hunks.iter().filter(|hunk| hunk.status == status).count()
}

/// A hint's entries, in the order it lists them.
fn entries(hint: &str) -> Vec<&str> {
    hint.split(LEGEND_GAP)
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// What follows the position on the header's first row.
#[derive(Debug, Clone, Copy)]
enum Status<'a> {
    /// The decision keys, straight after the position.
    Keys,
    /// A word naming the hunk's state, then its keys: shown whole or not
    /// at all.
    Label(&'a str),
    /// The reason the review can no longer be acted on: prose, cut to end
    /// in the mark where it runs past the row.
    Notice(&'a str),
}

/// The header's rows at `room` cells, at most [`HEADER_ROWS_MOST`] of them.
///
/// Wide, the first row is the position, the status and as many of `keys`,
/// first to last, as fit whole, and the second is `nav` with its last
/// entry, the way out, always kept. Where not even the first key fits
/// beside the position (or a label does not fit beside it whole), the keys
/// take a row of their own under the position, as many as fit whole, and
/// a room narrower than the first key shows its key over its word on two
/// rows. A room narrower than the way out shows the way out's key over its
/// word the same way. A row is wider than `room` only where the position,
/// or one half of the first key or the way out, alone is.
fn header_rows(position: &str, status: Status, keys: &str, nav: &str, room: u16) -> Vec<String> {
    let lead = match status {
        Status::Keys => None,
        Status::Label(label) => {
            Some(format!("{position} -- {label}")).filter(|lead| text_width(lead) <= room)
        }
        Status::Notice(notice) => {
            let head = format!("{position} -- ");
            Some(cut_with_mark(
                notice,
                room.saturating_sub(text_width(&head)),
            ))
            .filter(|cut| !cut.is_empty())
            .map(|cut| format!("{head}{cut}"))
        }
    };
    // a label that did not fit leaves its keys off the position's row, so
    // no key ever stands where the word explaining it was dropped
    let keys_beside = lead.is_some() || matches!(status, Status::Keys);
    let (first, sep) = match lead {
        Some(lead) => (lead, " "),
        None => (position.to_owned(), " -- "),
    };
    let keys = entries(keys);
    let beside = if keys_beside {
        fitting(
            &keys,
            room.saturating_sub(text_width(&first).saturating_add(text_width(sep))),
        )
    } else {
        Vec::new()
    };
    let mut rows = Vec::with_capacity(HEADER_ROWS_MOST);
    if beside.is_empty() {
        rows.push(first);
        let own = fitting(&keys, room);
        if !own.is_empty() {
            rows.push(own.join(LEGEND_GAP));
        } else if let Some((key, word)) = keys.first().and_then(|first| first.split_once(' ')) {
            rows.extend([key.to_owned(), word.to_owned()]);
        }
    } else {
        rows.push(format!("{first}{sep}{}", beside.join(LEGEND_GAP)));
    }
    let nav = legend(&entries(nav), room);
    match nav.split_once(' ') {
        Some((key, word)) if text_width(&nav) > room => {
            rows.extend([key.to_owned(), word.to_owned()]);
        }
        _ => rows.push(nav),
    }
    rows
}

/// The header at every width it can be drawn in, widest first: each entry
/// is what [`header_rows`] draws for every room from its own width up to
/// the previous entry's, so the first one that fits a window is the fit
/// for that window, and the last is what a window too narrow for any of
/// them draws.
fn legend_fits(position: &str, status: Status, keys: &str, nav: &str) -> Vec<LegendFit> {
    let mut fits: Vec<LegendFit> = Vec::new();
    let mut room = u16::MAX;
    loop {
        let rows = header_rows(position, status, keys, nav, room);
        let width = rows.iter().map(|row| text_width(row)).max().unwrap_or(0);
        let floor = width > room;
        if fits.last().is_none_or(|last| last.rows != rows) {
            fits.push(LegendFit { width, rows });
        }
        match width.checked_sub(1) {
            Some(narrower) if !floor => room = narrower,
            _ => break,
        }
    }
    fits
}

/// The review's own keys, on the current hunk's header in the buffer.
/// Buffer-local nvim mappings rather than
/// panel keys (see `docs/keymaps.md`): a reviewed buffer stays editable,
/// so claiming bare `a`/`x`/`q` in it for the length of a review would
/// break the one contract -- ordinary nvim keys do ordinary nvim things --
/// that everything else here is built on.
///
/// Entries are set [`LEGEND_GAP`] apart and listed in the order a narrow
/// window drops them, last first: accept all goes before reject, since
/// rejecting one hunk at a time still decides every one.
///
/// One line rather than a continuation on purpose: `ai-conformance.sh`
/// reads this constant out of the source to know what to look for on
/// screen, and its reader takes the value from a single `const` line. The
/// same holds for every hint beside it.
const KEY_HINT: &str = "<leader>ha accept  <leader>hx reject  <leader>hA accept all";

/// The word that says a hunk's buffer has moved under it, before
/// [`STALE_KEY_HINT`].
const STALE_LABEL: &str = "stale:";

/// [`KEY_HINT`] for a hunk the buffer has moved under: re-diff in place of
/// the accept that would be refused.
const STALE_KEY_HINT: &str = "<leader>hR re-diff  <leader>hx reject";

/// The word that says a decision on the hunk waits for an earlier write's
/// answer. It names no key: a second press of the same decision is ignored.
const QUEUED_LABEL: &str = "queued";

/// The words that say a stale hunk's anchor is gone, before
/// [`UNANCHORED_KEY_HINT`].
const UNANCHORED_LABEL: &str = "stale, anchor gone:";

/// [`STALE_KEY_HINT`] for a stale hunk whose anchor the user's own later
/// edits have taken with them: `re_diff` refuses that hunk for good, so the
/// header stops naming the key rather than offering one whose only answer
/// is a refusal notice.
const UNANCHORED_KEY_HINT: &str = "<leader>hx reject";

/// The row under every [`KEY_HINT`] variant: moving between hunks and
/// leaving, which no hunk's own state can take away. The last entry is the
/// way out, which every width keeps.
const NAV_HINT: &str = "]c next  [c prev  <leader>hq leave";

/// The most rows any fit of a header takes: the position, then the first
/// decision key and the way out, each as its key over its word.
const HEADER_ROWS_MOST: usize = 5;

/// The one key a review whose buffer can no longer be trusted still has,
/// standing in for [`NAV_HINT`] under the sync notice that says why nothing
/// else is on offer.
const LEAVE_HINT: &str = "<leader>hq leave";

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::native::diff::hunk;

    /// A review key set to `""` is unbound, and a hint names the `:View`
    /// form that still reaches its action.
    #[test]
    fn an_unbound_review_key_is_named_by_its_view_form() {
        let mut keys = super::super::super::mappings::default_review_lhs();
        keys[0] = String::new();
        keys[5] = "<F7>".to_owned();
        assert_eq!(
            respell_review_keys(KEY_HINT, &keys),
            ":View review accept accept  <leader>hx reject  <leader>hA accept all"
        );
        assert_eq!(
            respell_review_keys(NAV_HINT, &keys),
            "<F7> next  [c prev  <leader>hq leave"
        );
    }

    /// `Effect` carries no `PartialEq` (see its own doc), so an effect
    /// assertion goes through the `RpcCall` inside it, which does.
    fn rpc(effect: &Effect) -> &RpcCall {
        match effect {
            Effect::Rpc(call) => call,
            other => panic!("expected an Rpc effect, got {other:?}"),
        }
    }

    /// A review set on keys `[keys]` moved installs those keys and names
    /// them in its header in place of the defaults.
    #[test]
    fn a_moved_review_key_is_set_and_named_in_the_header() {
        let mut keys = crate::native::mappings::default_review_lhs();
        keys[0] = "<F7>".to_owned();
        keys[4] = "<F8>".to_owned();
        let state = review().with_keys(keys.clone());
        let effect = state
            .show_effect(true, ReviewOpenTarget::Split)
            .expect("a bound review draws");
        let RpcCall::ReviewShow {
            keys: set, marks, ..
        } = rpc(&effect)
        else {
            panic!("show_effect emits only ReviewShow")
        };
        assert_eq!(set, &keys);
        let rows = widest(&marks[0]).join("\n");
        assert!(rows.contains("<F7>") && rows.contains("<F8>"), "{rows}");
        assert!(
            !rows.contains("<leader>ha") && !rows.contains("<leader>hq"),
            "{rows}"
        );
    }

    /// The rows a window wide enough for every entry shows.
    fn widest(mark: &HunkMark) -> Vec<String> {
        mark.header
            .first()
            .map(|fit| fit.rows.clone())
            .unwrap_or_default()
    }

    /// The fit a window whose text area is `room` cells wide draws: the
    /// first one that fits, else the narrowest, which is the choice the
    /// engine makes.
    fn drawn(fits: &[LegendFit], room: u16) -> &LegendFit {
        fits.iter()
            .find(|fit| fit.width <= room)
            .or_else(|| fits.last())
            .expect("a header carries at least one fit")
    }

    /// Every header the review draws, at every width from 1 to 140 cells:
    /// the first row is the position, alone or followed by its whole
    /// status; the keys on any row are whole entries and a leading run of
    /// their hint in its own order; the first decision key is shown
    /// wherever a row can hold it; the way out ends the last row, or its
    /// key and its word take the last two; no fit takes more than
    /// [`HEADER_ROWS_MOST`] rows; and no row is wider than the window
    /// unless the position or half of the way out alone is.
    #[test]
    fn the_header_keeps_whole_entries_the_position_and_the_way_out_at_every_width() {
        let cases: [(Status, &str, &str); 5] = [
            (Status::Keys, KEY_HINT, NAV_HINT),
            (Status::Label(STALE_LABEL), STALE_KEY_HINT, NAV_HINT),
            (
                Status::Label(UNANCHORED_LABEL),
                UNANCHORED_KEY_HINT,
                NAV_HINT,
            ),
            (
                Status::Notice(ReviewSync::Detached.notice().expect("a notice")),
                "",
                LEAVE_HINT,
            ),
            (
                Status::Notice(ReviewSync::Unbindable.notice().expect("a notice")),
                "",
                LEAVE_HINT,
            ),
        ];
        let position = "hunk 1/12";
        for (status, keys, nav) in cases {
            let fits = legend_fits(position, status, keys, nav);
            assert!(
                fits.windows(2).all(|pair| pair[0].width > pair[1].width),
                "widest first, each narrower than the last: {fits:?}"
            );
            let want = entries(keys);
            let most = fits.iter().map(|fit| fit.rows.len()).max().unwrap_or(0);
            assert!(
                most <= HEADER_ROWS_MOST && (want.is_empty() || most == HEADER_ROWS_MOST),
                "the most rows a fit takes is the count the keep-clear span uses: {fits:?}"
            );
            for room in 1..=140_u16 {
                let fit = drawn(&fits, room);
                let rows = &fit.rows;
                assert!(rows.len() <= HEADER_ROWS_MOST, "at {room}: {fit:?}");
                let first = &rows[0];
                let after = match status {
                    Status::Keys => first.strip_prefix("hunk 1/12 -- "),
                    Status::Label(label) => first
                        .strip_prefix(&format!("hunk 1/12 -- {label}"))
                        .map(|rest| rest.trim_start_matches(' ')),
                    Status::Notice(notice) => {
                        let rest = first.strip_prefix("hunk 1/12 -- ");
                        assert!(
                            rest.is_none_or(|rest| rest == notice
                                || rest.ends_with(crate::native::text::TRUNCATION_MARK)),
                            "at {room} a notice is whole or ends in the mark: {first:?}"
                        );
                        rest.map(|_| "")
                    }
                };
                assert!(
                    after.is_some() || first == position,
                    "at {room} the first row starts with the whole lead or is the position: {first:?}"
                );
                let (way_out_rows, middle) =
                    if rows.len() >= 2 && rows[rows.len() - 2..] == ["<leader>hq", "leave"] {
                        assert!(room < text_width(LEAVE_HINT), "at {room}: {fit:?}");
                        (2, &rows[1..rows.len() - 2])
                    } else {
                        (1, &rows[1..rows.len() - 1])
                    };
                let mut shown = entries(after.unwrap_or_default());
                match middle {
                    [] => {}
                    [row] => {
                        assert!(shown.is_empty(), "at {room} keys on two rows: {fit:?}");
                        shown = entries(row);
                    }
                    [key, word] => {
                        assert!(
                            shown.is_empty() && room < text_width(want[0]),
                            "at {room} the first key is split with room for it whole: {fit:?}"
                        );
                        assert_eq!(
                            format!("{key} {word}"),
                            want[0],
                            "at {room} the first key over its word: {fit:?}"
                        );
                        shown = vec![want[0]];
                    }
                    _ => panic!("at {room} too many rows between: {fit:?}"),
                }
                assert_eq!(
                    shown,
                    want[..shown.len()],
                    "at {room} the decision keys are not a leading run of whole entries: {fit:?}"
                );
                if let Some(&first_key) = want.first() {
                    let (key, _) = first_key.split_once(' ').expect("a key and its word");
                    assert!(
                        room < text_width(key) || shown.first() == Some(&first_key),
                        "at {room} a row can hold {key:?}, so {first_key:?} is shown: {fit:?}"
                    );
                }
                if way_out_rows == 1 {
                    let last = rows.last().expect("a last row");
                    let nav_want = entries(nav);
                    let nav_got = entries(last);
                    let (way_out, rest) = nav_got.split_last().expect("the way out");
                    assert_eq!(*way_out, LEAVE_HINT, "at {room}: {last:?}");
                    assert_eq!(
                        rest,
                        &nav_want[..rest.len()],
                        "at {room} the moving keys are not a leading run of whole entries: {last:?}"
                    );
                }
                let floor = text_width(position).max(text_width("<leader>hq"));
                assert!(
                    fit.width <= room.max(floor),
                    "at {room} the header is {} wide: {fit:?}",
                    fit.width
                );
            }
            let wide = drawn(&fits, 140);
            assert!(
                wide.rows.len() == 2 && wide.rows[0].ends_with(keys) && wide.rows[1] == nav,
                "a wide window shows every entry on two rows: {wide:?}"
            );
        }
    }

    /// A window narrower than the decision keys drops them last first, so
    /// accept and reject outlast accept all, and the moving keys go before
    /// the way out. Where accept no longer fits beside the position it
    /// takes a row of its own, and narrower still its key over its word.
    #[test]
    fn a_narrow_header_drops_accept_all_first_and_keeps_accept_and_the_way_out() {
        let fits = legend_fits("hunk 1/1", Status::Keys, KEY_HINT, NAV_HINT);
        assert_eq!(
            drawn(&fits, 50).rows,
            [
                "hunk 1/1 -- <leader>ha accept  <leader>hx reject",
                "]c next  [c prev  <leader>hq leave",
            ]
        );
        assert_eq!(
            drawn(&fits, 30).rows,
            ["hunk 1/1 -- <leader>ha accept", "]c next  <leader>hq leave"]
        );
        assert_eq!(
            drawn(&fits, 28).rows,
            ["hunk 1/1", "<leader>ha accept", "]c next  <leader>hq leave"],
            "accept takes a row of its own before it is dropped"
        );
        assert_eq!(
            drawn(&fits, 17).rows,
            ["hunk 1/1", "<leader>ha accept", "<leader>hq leave"]
        );
        assert_eq!(
            drawn(&fits, 16).rows,
            ["hunk 1/1", "<leader>ha", "accept", "<leader>hq leave"],
            "a window narrower than accept shows its key over its word"
        );
        assert_eq!(
            drawn(&fits, 15).rows,
            ["hunk 1/1", "<leader>ha", "accept", "<leader>hq", "leave"],
            "a window narrower than the way out takes a row before it cuts it"
        );
        assert_eq!(
            drawn(&fits, 4).rows,
            ["hunk 1/1", "<leader>ha", "accept", "<leader>hq", "leave"]
        );
    }

    /// A label is a word and is shown whole or not at all: where it does
    /// not fit beside the position, the row is the position alone and the
    /// keys take the row under it.
    #[test]
    fn a_label_too_wide_for_the_header_is_dropped_whole() {
        let fits = legend_fits(
            "hunk 1/12",
            Status::Label(STALE_LABEL),
            STALE_KEY_HINT,
            NAV_HINT,
        );
        assert_eq!(
            drawn(&fits, 20).rows,
            [
                "hunk 1/12 -- stale:",
                "<leader>hR re-diff",
                "<leader>hq leave"
            ]
        );
        assert_eq!(
            drawn(&fits, 18).rows,
            ["hunk 1/12", "<leader>hR re-diff", "<leader>hq leave"],
            "no cut label: {fits:?}"
        );
    }

    /// The reason a review can no longer be acted on is prose: past the
    /// window's edge it ends in the mark, the position before it intact.
    #[test]
    fn a_notice_too_wide_for_the_header_ends_in_the_mark() {
        let notice = ReviewSync::Detached.notice().expect("a notice");
        let fits = legend_fits("hunk 1/1", Status::Notice(notice), "", LEAVE_HINT);
        let row = &drawn(&fits, 30).rows[0];
        assert!(row.starts_with("hunk 1/1 -- this buffer"), "{row:?}");
        assert!(
            row.ends_with(crate::native::text::TRUNCATION_MARK),
            "{row:?}"
        );
        assert!(text_width(row) <= 30, "{row:?}");
        assert_eq!(drawn(&fits, 13).rows[0], "hunk 1/1", "no room for a word");
        assert_eq!(drawn(&fits, 13).rows[1..], ["<leader>hq", "leave"]);
    }

    fn review() -> DiffReviewState {
        let mut state = DiffReviewState::new(
            1,
            PathBuf::from("/tmp/a.rs"),
            3,
            hunk::diff(Some("a\nb\nc\nd\ne\nf\ng\n"), "a\nB\nc\nd\ne\nF\ng\n"),
        );
        assert_eq!(
            state
                .bind(3, Some(BufferHandle(9)), 11, &state.proposed_rows())
                .len(),
            1
        );
        state
    }

    #[test]
    fn a_review_built_without_an_agent_belongs_to_the_first() {
        let state = DiffReviewState::new(1, PathBuf::from("/tmp/a.rs"), 3, Vec::new());
        assert_eq!(state.agent(), AgentId::FIRST);
    }

    #[test]
    fn a_review_names_the_agent_that_proposed_it() {
        let state = DiffReviewState::new(1, PathBuf::from("/tmp/a.rs"), 3, Vec::new())
            .with_agent(AgentId(2));
        assert_eq!(state.agent(), AgentId(2));
    }

    #[test]
    fn binding_resolves_then_attaches() {
        let mut state = DiffReviewState::new(1, PathBuf::from("/tmp/a.rs"), 3, Vec::new());
        assert_eq!(
            rpc(&state.bind_effect()),
            &RpcCall::LoadHidden {
                path: "/tmp/a.rs".to_string(),
                generation: 3,
                rows: Vec::new(),
            }
        );
        let effects = state.bind(3, Some(BufferHandle(9)), 11, &state.proposed_rows());
        assert_eq!(effects.len(), 1);
        assert_eq!(
            rpc(&effects[0]),
            &RpcCall::BufAttach {
                buf: BufferHandle(9),
                generation: 3,
            }
        );
        assert_eq!(state.sync, ReviewSync::Live);
    }

    #[test]
    fn a_bind_reply_for_a_superseded_generation_is_dropped() {
        let mut state = DiffReviewState::new(1, PathBuf::from("/tmp/a.rs"), 3, Vec::new());
        assert!(state
            .bind(2, Some(BufferHandle(9)), 11, &state.proposed_rows())
            .is_empty());
        assert_eq!(state.buffer, None);
        assert_eq!(state.sync, ReviewSync::Binding);
    }

    #[test]
    fn a_path_with_no_buffer_leaves_the_review_unbindable() {
        let mut state = DiffReviewState::new(1, PathBuf::from("/tmp/a.rs"), 3, Vec::new());
        assert!(state.bind(3, None, 0, &state.proposed_rows()).is_empty());
        assert_eq!(state.sync, ReviewSync::Unbindable);
        assert!(!state.sync.can_apply());
    }

    #[test]
    fn accepting_a_fresh_hunk_writes_it_unjoined_and_the_next_one_joined() {
        let mut state = review();
        let expected = state.hunks[0].edits();
        let first = state.accept(0).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(
            rpc(&first[0]),
            &RpcCall::BufSetText {
                buf: BufferHandle(9),
                edits: expected,
                undojoin: false,
                expected_changedtick: Some(11),
                generation: 3,
            }
        );
        assert_eq!(state.hunks[0].status, HunkStatus::Accepted);
        let second = state.accept(1).unwrap();
        let RpcCall::BufSetText { undojoin, .. } = rpc(&second[0]) else {
            panic!("accept emits exactly one BufSetText")
        };
        assert!(
            *undojoin,
            "every accept after a review's first joins onto it"
        );
    }

    #[test]
    fn accepting_a_stale_hunk_is_refused() {
        let mut state = review();
        state.hunks[0].status = HunkStatus::Stale;
        assert_eq!(state.accept(0).err(), Some(Refusal::NotFresh));
        assert_eq!(state.hunks[0].status, HunkStatus::Stale);
        assert!(!state.written);
    }

    #[test]
    fn accepting_on_a_desynced_review_is_refused_before_any_hunk_is_looked_at() {
        let mut state = review();
        state.sync = ReviewSync::Desynced;
        assert_eq!(state.accept(0).err(), Some(Refusal::NotLive));
        assert_eq!(state.hunks[0].status, HunkStatus::Fresh);
    }

    /// The ordering contract: every edit in the batch was computed against
    /// the same pre-accept buffer, so it has to apply bottom-up or the
    /// later hunks' rows are wrong by the time they are written. One call,
    /// not one per hunk: a per-hunk call after the first could carry no
    /// `expected_changedtick` at all, since the first call's own apply
    /// moves the tick.
    #[test]
    fn accept_all_issues_one_batched_call_bottom_of_the_buffer_first() {
        let mut state = review();
        let effects = state.accept_all().expect("two fresh hunks accept");
        assert_eq!(effects.len(), 1, "one write, not one per hunk");
        let RpcCall::BufSetText {
            edits,
            undojoin,
            expected_changedtick,
            ..
        } = rpc(&effects[0])
        else {
            panic!("accept_all emits only BufSetText")
        };
        let rows: Vec<u32> = edits.iter().map(|edit| edit.start_row).collect();
        assert!(
            rows[0] > rows[1],
            "accept-all must apply bottom-up; got start rows {rows:?}"
        );
        assert!(!undojoin, "the first write of a review joins nothing");
        assert_eq!(
            *expected_changedtick,
            Some(11),
            "the batch stands or falls on the tick it was computed against"
        );
    }

    /// A write nvim refuses never happened: the hunks it claimed go back to
    /// being decisions the user owes, and the undo state goes back too --
    /// otherwise the next accept would join its undo entry onto whatever
    /// the user's own last edit was.
    #[test]
    fn a_refused_write_puts_its_hunks_and_the_undo_state_back() {
        let mut state = review();
        let _ = state.accept(0).unwrap();
        assert_eq!(state.hunks[0].status, HunkStatus::Accepted);
        assert!(state.written);

        state.note_write_refused(BufferHandle(9), 3);

        assert_eq!(
            state.hunks[0].status,
            HunkStatus::Stale,
            "a hunk whose write was refused is not applied, and the buffer \
             provably moved under it"
        );
        assert!(
            !state.written,
            "a write that never applied must not make the next one join"
        );
        assert_eq!(state.in_flight, None);
    }

    /// A refusal naming another buffer, or a superseded review, is not this
    /// review's to answer.
    #[test]
    fn a_refusal_for_another_buffer_or_generation_is_ignored() {
        let mut state = review();
        let _ = state.accept(0).unwrap();
        state.note_write_refused(BufferHandle(11), 3);
        state.note_write_refused(BufferHandle(9), 4);
        assert_eq!(state.hunks[0].status, HunkStatus::Accepted);
    }

    /// The edit event that lands after a write is that write's own
    /// confirmation: there is nothing left to roll back, and the tick the
    /// next write names is the one that event carried.
    /// An edit folded while a write is on the wire is not taken as the
    /// write's own: nvim refusing the write afterwards puts the hunk back,
    /// rebased over that edit, and the next accept opens its own undo
    /// entry.
    #[test]
    fn an_edit_folded_before_a_refusal_leaves_the_write_unaccepted() {
        let mut state = review();
        let _ = state.accept(0).unwrap();
        state.written = true;
        if let Some(in_flight) = state.in_flight.as_mut() {
            in_flight.written_before = true;
        }
        state.apply_change(&BufTextChangedEvent {
            buf: BufferHandle(9),
            generation: 3,
            firstline: 0,
            lastline: 0,
            linedata: vec!["new top".to_string()],
            changedtick: 12,
            desynced: false,
        });
        assert!(state.in_flight.is_some(), "only the answer settles a write");
        state.note_write_refused(BufferHandle(9), 3);
        assert_eq!(state.hunks[0].status, HunkStatus::Stale);
        assert_eq!(
            state.hunks[0].old_range,
            (2, 3),
            "the hunk comes back where the edit moved it"
        );
        assert!(!state.written, "the edit was someone else's");
        assert!(state.is_open());
        assert!(state
            .outcome(Path::new("/tmp"), None)
            .contains("hunks were left undecided"));
    }

    /// An edit folded before the applied answer, with a tick the write
    /// produced, was the write's own; one past it was someone else's.
    #[test]
    fn the_applied_answer_decides_which_folded_edits_were_the_writes() {
        let own = BufTextChangedEvent {
            buf: BufferHandle(9),
            generation: 3,
            firstline: 1,
            lastline: 2,
            linedata: vec!["B".to_string()],
            changedtick: 12,
            desynced: false,
        };
        let mut state = review();
        let _ = state.accept(0).unwrap();
        state.apply_change(&own);
        state.note_write_applied(BufferHandle(9), 3, 12);
        assert_eq!(state.hunks[0].status, HunkStatus::Accepted);
        assert!(state.written);
        assert_eq!(state.in_flight, None);

        let mut state = review();
        let _ = state.accept(0).unwrap();
        state.apply_change(&own);
        state.apply_change(&BufTextChangedEvent {
            firstline: 3,
            lastline: 4,
            linedata: vec!["typed".to_string()],
            changedtick: 13,
            ..own.clone()
        });
        state.note_write_applied(BufferHandle(9), 3, 12);
        assert!(!state.written, "tick 13 was not the write's");
        assert_eq!(
            state.changedtick, 13,
            "the next write names the newest tick"
        );
    }

    /// A refusal arriving after the review moved on to a later write is not
    /// that write's, and leaves it alone.
    #[test]
    fn a_stray_refusal_after_a_confirmed_write_rolls_nothing_back() {
        let mut state = review();
        let _ = state.accept(0).unwrap();
        state.apply_change(&first_written(12));
        state.note_write_applied(BufferHandle(9), 3, 12);
        state.note_write_refused(BufferHandle(9), 3);
        assert_eq!(state.hunks[0].status, HunkStatus::Accepted);
    }

    #[test]
    fn accept_all_skips_a_stale_hunk_rather_than_forcing_it() {
        let mut state = review();
        state.hunks[1].status = HunkStatus::Stale;
        let effects = state
            .accept_all()
            .expect("the fresh hunk is still accepted");
        let RpcCall::BufSetText { edits, .. } = rpc(&effects[0]) else {
            panic!("accept_all emits only BufSetText")
        };
        assert_eq!(edits.len(), 1, "only the fresh hunk is in the batch");
        assert_eq!(state.hunks[1].status, HunkStatus::Stale);
    }

    #[test]
    fn a_change_for_another_buffer_is_not_folded_in() {
        let mut state = review();
        let change = BufTextChangedEvent {
            buf: BufferHandle(11),
            generation: 3,
            firstline: 1,
            lastline: 2,
            linedata: vec!["different".to_string()],
            changedtick: 1,
            desynced: false,
        };
        state.apply_change(&change);
        assert_eq!(state.hunks[0].status, HunkStatus::Fresh);
    }

    #[test]
    fn a_desynced_change_retires_the_whole_review_not_only_its_hunks() {
        let mut state = review();
        let change = BufTextChangedEvent {
            buf: BufferHandle(9),
            generation: 3,
            firstline: 0,
            lastline: 0,
            linedata: vec!["x".to_string()],
            changedtick: 1,
            desynced: true,
        };
        state.apply_change(&change);
        assert_eq!(state.sync, ReviewSync::Desynced);
        assert!(state.hunks.iter().all(|h| h.status == HunkStatus::Stale));
        assert_eq!(
            state.re_diff(0).err(),
            Some(Refusal::NotLive),
            "a desynced review may not re-diff"
        );
        assert_eq!(state.accept(0).err(), Some(Refusal::NotLive));
    }

    #[test]
    fn a_detach_retires_the_review_and_stales_every_open_hunk() {
        let mut state = review();
        state.note_detached(BufferHandle(9), 3);
        assert_eq!(state.sync, ReviewSync::Detached);
        assert!(state.hunks.iter().all(|h| h.status == HunkStatus::Stale));
        assert_eq!(state.accept(0).err(), Some(Refusal::NotLive));
        let effects = state.close_effects();
        assert!(
            !effects
                .iter()
                .any(|e| matches!(rpc(e), RpcCall::BufDetach { .. })),
            "nvim already ended the subscription; asking it to detach again \
             names a subscription that no longer exists"
        );
        assert_eq!(effects.len(), 2);
        assert_eq!(
            rpc(&effects[0]),
            &RpcCall::ReviewClear {
                buf: BufferHandle(9),
                keys: crate::native::mappings::default_review_lhs(),
            },
            "the decoration outlives the subscription and is still this \
             review's to take back off the buffer"
        );
        assert_eq!(
            rpc(&effects[1]),
            &RpcCall::ReleaseHidden {
                path: "/tmp/a.rs".to_string(),
            },
            "the hidden-buffer hold this review's bind acquired is still owed \
             a release even though the edit subscription already ended"
        );
    }

    #[test]
    fn closing_a_live_review_undecorates_detaches_and_releases_the_hidden_hold() {
        let state = review();
        let effects = state.close_effects();
        assert_eq!(effects.len(), 3);
        assert_eq!(
            rpc(&effects[0]),
            &RpcCall::ReviewClear {
                buf: BufferHandle(9),
                keys: crate::native::mappings::default_review_lhs(),
            }
        );
        assert_eq!(
            rpc(&effects[1]),
            &RpcCall::BufDetach {
                buf: BufferHandle(9),
            }
        );
        assert_eq!(
            rpc(&effects[2]),
            &RpcCall::ReleaseHidden {
                path: "/tmp/a.rs".to_string(),
            }
        );
    }

    #[test]
    fn a_detach_for_another_buffer_leaves_the_review_alone() {
        let mut state = review();
        state.note_detached(BufferHandle(11), 3);
        assert_eq!(state.sync, ReviewSync::Live);
    }

    #[test]
    fn hunk_jump_skips_resolved_hunks_and_wraps() {
        let mut state = review();
        assert_eq!(state.cursor, 0);
        state.next_hunk();
        assert_eq!(state.cursor, 1);
        state.next_hunk();
        assert_eq!(state.cursor, 0, "the jump wraps rather than stopping");
        state.hunks[1].status = HunkStatus::Rejected;
        state.next_hunk();
        assert_eq!(
            state.cursor, 0,
            "a resolved hunk is not a decision the user still owes"
        );
    }

    #[test]
    fn prev_hunk_walks_backwards() {
        let mut state = review();
        state.prev_hunk();
        assert_eq!(state.cursor, 1);
    }

    #[test]
    fn rejecting_a_hunk_is_terminal() {
        let mut state = review();
        assert!(state.reject(0).is_ok());
        assert_eq!(state.hunks[0].status, HunkStatus::Rejected);
        assert_eq!(
            state.reject(0).err(),
            Some(Refusal::NotOpen),
            "a decided hunk has nothing left to decline"
        );
    }

    #[test]
    fn a_review_with_every_hunk_decided_is_no_longer_open() {
        let mut state = review();
        state.accept_all().expect("every hunk is fresh");
        assert!(!state.is_open());
    }

    #[test]
    fn the_summary_names_the_file_and_the_hunk_count() {
        let state = review();
        let rows = state.summary_rows(Path::new("/work"), None);
        assert_eq!(
            rows,
            vec![vec![Span::plain("Review /tmp/a.rs: hunk 1/2, 2 open")]]
        );
    }

    /// Every key a review offers is read once on screen: on the current
    /// hunk's header in the buffer, and on no row of the panel.
    #[test]
    fn the_review_keys_appear_once_on_screen() {
        for sync in [ReviewSync::Live, ReviewSync::Detached] {
            let mut state = review();
            state.sync = sync;
            let panel: Vec<String> = state
                .summary_rows(Path::new("/tmp"), None)
                .iter()
                .flatten()
                .map(|span| span.text.to_string())
                .collect();
            let headers: Vec<String> = state
                .marks()
                .into_iter()
                .flat_map(|mark| widest(&mark))
                .collect();
            for hint in [
                KEY_HINT,
                STALE_KEY_HINT,
                UNANCHORED_KEY_HINT,
                NAV_HINT,
                LEAVE_HINT,
            ] {
                for key in hint
                    .split_whitespace()
                    .filter(|word| word.starts_with("<leader>") || matches!(*word, "]c" | "[c"))
                {
                    let seen = panel
                        .iter()
                        .chain(&headers)
                        .map(|row| row.matches(key).count())
                        .sum::<usize>();
                    assert!(
                        seen <= 1,
                        "{key} is on screen {seen} times under {sync:?}: panel {panel:?}, headers {headers:?}"
                    );
                    assert!(
                        panel.iter().all(|row| !row.contains(key)),
                        "{key} is in the panel under {sync:?}: {panel:?}"
                    );
                }
            }
            assert!(
                headers.iter().any(|row| row.contains("<leader>hq")),
                "the way out is on the hunk under {sync:?}: {headers:?}"
            );
        }
    }

    /// A review of a path outside the project says so on its summary row.
    #[test]
    fn a_review_outside_the_project_says_so_on_its_summary_row() {
        let home = Some(Path::new("/home/me"));
        let cwd = Path::new("/home/me/work");
        let under_home = Path::new("~").join(".ssh/keys").display().to_string();
        for (path, shown) in [
            ("/home/me/.ssh/keys", under_home.as_str()),
            ("/etc/hosts", "/etc/hosts"),
        ] {
            let state =
                DiffReviewState::new(1, PathBuf::from(path), 3, Vec::new()).with_outside(true);
            assert_eq!(
                state.summary_rows(cwd, home)[0],
                vec![Span::plain(format!(
                    "Review {shown}, outside this project: hunk 1/0, 0 open"
                ))]
            );
            assert_eq!(
                state.outcome(cwd, home),
                format!("accepted 0 and rejected 0 hunks in {shown}, outside this project")
            );
        }
    }

    /// The four places the panel prints a path, each fed the same paths:
    /// inside the workspace, the workspace itself, inside the home, the home
    /// itself, and outside both.
    #[test]
    fn every_panel_path_is_relative_to_the_workspace() {
        let cwd = Path::new("/home/me/work");
        let home = Some(Path::new("/home/me"));
        // the tilde joins the rest with the platform's own separator
        let under_home = Path::new("~").join(".cache/x/a.rs").display().to_string();
        let cases = [
            ("/home/me/work/src/a.rs", "src/a.rs"),
            ("/home/me/work", "."),
            ("/home/me/.cache/x/a.rs", under_home.as_str()),
            ("/home/me", "~"),
            ("/etc/hosts", "/etc/hosts"),
        ];
        for (path, shown) in cases {
            assert_eq!(display_path(Path::new(path), cwd, home), shown);
            let state = DiffReviewState::new(1, PathBuf::from(path), 3, Vec::new());
            assert_eq!(
                state.summary_rows(cwd, home)[0],
                vec![Span::plain(format!("Review {shown}: hunk 1/0, 0 open"))]
            );
            assert_eq!(
                state.outcome(cwd, home),
                format!("accepted 0 and rejected 0 hunks in {shown}")
            );
            let mut panel = crate::native::ai_panel::AiPanelState::new();
            panel.set_workspace(cwd.to_path_buf(), home.map(Path::to_path_buf));
            panel.pending_diff = Some(DiffReviewState::new(
                1,
                PathBuf::from("/home/me/work/b.rs"),
                3,
                Vec::new(),
            ));
            panel.pending_diff_next = Some(state);
            let view = panel.view(40, 80, false);
            let review: Vec<String> = view
                .review
                .iter()
                .flatten()
                .map(|span| span.text.to_string())
                .collect();
            assert!(
                review.contains(&format!(
                    "{shown} is queued and opens when this review ends"
                )),
                "{review:?}"
            );
        }
        assert_eq!(
            display_path(Path::new("/a/b"), Path::new(""), None),
            "/a/b",
            "an unset workspace strips nothing"
        );
    }

    /// The hints are what the user reads; `review_keys()` is what the
    /// engine actually sets on the buffer. A key advertised on the header
    /// that nothing installs, or an installed key nothing ever names, is
    /// the same failure seen from either side.
    #[test]
    fn the_hints_name_exactly_the_keys_a_review_installs() {
        let hints = [
            KEY_HINT,
            STALE_KEY_HINT,
            UNANCHORED_KEY_HINT,
            NAV_HINT,
            LEAVE_HINT,
        ];
        let installed = crate::native::mappings::review_keys();
        for key in installed {
            assert!(
                hints.iter().any(|hint| hint.contains(key.lhs)),
                "{} is installed on the buffer but no hint offers it",
                key.lhs
            );
        }
        for hint in hints {
            for token in hint
                .split_whitespace()
                .filter(|word| word.starts_with("<leader>") || matches!(*word, "]c" | "[c"))
            {
                assert!(
                    installed.iter().any(|key| key.lhs == token),
                    "{token} is offered in a hint but no review installs it: {hint}"
                );
            }
        }
    }

    #[test]
    fn the_summary_says_why_a_broken_review_cannot_be_acted_on() {
        let mut state = review();
        state.sync = ReviewSync::Detached;
        let rows = state.summary_rows(Path::new("/work"), None);
        assert!(
            rows[1][0].text.contains("edit stream ended"),
            "a review that cannot apply must say so: {rows:?}"
        );
    }

    /// A replacement marks the rows it replaces and hangs its proposed
    /// lines off the last of them; the header belongs to the cursor's hunk
    /// and to no other, so the keys are on screen exactly once.
    #[test]
    fn marks_name_the_replaced_rows_and_header_only_the_current_hunk() {
        let state = review();
        let marks = state.marks();
        assert_eq!(marks.len(), 2);
        assert_eq!((marks[0].row, marks[0].end_row), (1, 2));
        assert_eq!(marks[0].anchor, 1, "the last row the hunk replaces");
        assert_eq!(marks[0].added, vec!["B".to_string()]);
        assert!(!marks[0].stale);
        assert!(marks[0].current);
        let header = widest(&marks[0]);
        assert_eq!(
            header.len(),
            2,
            "the hint is split over rows so the panel cannot cover its tail: {header:?}"
        );
        assert!(header[0].starts_with("hunk 1/2 --"), "{header:?}");
        assert!(header[0].contains("<leader>ha accept"), "{header:?}");
        assert!(header[1].contains("]c next"), "{header:?}");
        assert!(header[1].contains("<leader>hq leave"), "{header:?}");
        assert!(
            !marks[1].current && marks[1].header.is_empty(),
            "one copy of the keys, at the decision being made: {marks:?}"
        );
    }

    /// A pure insertion replaces nothing, so it highlights nothing: its
    /// mark is an empty row span the engine draws above, and a pure
    /// deletion is the mirror image with no lines to add.
    #[test]
    fn a_pure_insertion_spans_no_row_and_a_pure_deletion_adds_no_line() {
        let insert = DiffReviewState::new(
            1,
            PathBuf::from("/tmp/a.rs"),
            3,
            hunk::diff(Some("a\nb\n"), "a\nNEW\nb\n"),
        );
        let marks = insert.marks();
        assert_eq!(marks.len(), 1);
        assert_eq!(
            marks[0].row, marks[0].end_row,
            "an insertion replaces no row, so nothing is highlighted as \
             removed: {marks:?}"
        );
        assert_eq!(marks[0].anchor, marks[0].row);
        assert_eq!(marks[0].added, vec!["NEW".to_string()]);

        let delete = DiffReviewState::new(
            1,
            PathBuf::from("/tmp/a.rs"),
            3,
            hunk::diff(Some("a\nb\nc\n"), "a\nc\n"),
        );
        let marks = delete.marks();
        assert_eq!(marks.len(), 1);
        assert!(marks[0].end_row > marks[0].row, "{marks:?}");
        assert!(
            marks[0].added.is_empty(),
            "a deletion proposes no line: {marks:?}"
        );
    }

    /// A hunk the buffer moved under says so where the decision is made,
    /// and offers the key that makes it decidable again rather than the
    /// accept that would be refused.
    #[test]
    fn a_stale_current_hunk_carries_the_stale_flag_and_the_re_diff_key() {
        let mut state = review();
        state.hunks[0].status = HunkStatus::Stale;
        let marks = state.marks();
        assert!(marks[0].stale);
        let header = marks[0]
            .header
            .first()
            .map(|fit| fit.rows.join("\n"))
            .unwrap_or_default();
        assert!(header.contains("<leader>hR re-diff"), "{header}");
        assert!(!header.contains("<leader>ha accept"), "{header}");
    }

    /// A review that can no longer be acted on has to say so at the code,
    /// not only in the panel, and still name the way out.
    #[test]
    fn a_broken_review_replaces_the_keys_with_the_reason_and_the_way_out() {
        let mut state = review();
        state.sync = ReviewSync::Detached;
        let header = state.marks()[0]
            .header
            .first()
            .map(|fit| fit.rows.join("\n"))
            .unwrap_or_default();
        assert!(header.contains("edit stream ended"), "{header}");
        assert!(header.contains(LEAVE_HINT), "{header}");
    }

    /// Only decisions the user still owes are drawn: an accepted hunk's
    /// lines are the buffer's own text by then, and a rejected one is not
    /// on offer.
    #[test]
    fn a_decided_hunk_leaves_no_mark_behind() {
        let mut state = review();
        assert!(state.reject(0).is_ok());
        let marks = state.marks();
        assert_eq!(marks.len(), 1);
        assert_eq!((marks[0].row, marks[0].end_row), (5, 6));
    }

    /// The gate on repainting: a fold that stales nothing and breaks
    /// nothing leaves the stamp where it was, so typing elsewhere in a
    /// reviewed buffer costs no RPC.
    #[test]
    fn the_presentation_stamp_moves_only_when_a_hunk_or_the_sync_changes() {
        let mut state = DiffReviewState::new(
            1,
            PathBuf::from("/tmp/a.rs"),
            3,
            hunk::diff(Some("a\nb\nc\nd\ne\nf\ng\nh\n"), "a\nB\nc\nd\ne\nf\ng\nh\n"),
        );
        assert_eq!(
            state
                .bind(3, Some(BufferHandle(9)), 11, &state.proposed_rows())
                .len(),
            1
        );
        let before = state.presentation_stamp();
        state.apply_change(&BufTextChangedEvent {
            buf: BufferHandle(9),
            generation: 3,
            firstline: 6,
            lastline: 7,
            linedata: vec!["G".to_string()],
            changedtick: 12,
            desynced: false,
        });
        assert_eq!(
            state.presentation_stamp(),
            before,
            "an edit outside every anchor changes nothing on screen"
        );
        state.hunks[0].status = HunkStatus::Stale;
        assert_ne!(state.presentation_stamp(), before);
    }

    /// The gate's second term. A hunk that is stale already goes on being
    /// stale when the next edit takes its anchor, so a stamp counting only
    /// statuses would swallow the repaint -- and leave a header offering
    /// the re-diff key that `re_diff` now refuses.
    #[test]
    fn the_stamp_moves_when_a_second_edit_takes_an_already_stale_hunks_anchor() {
        let mut state = review();
        state.hunks[0].status = HunkStatus::Stale;
        let before = state.presentation_stamp();
        state.hunks[0].anchor_intact = false;
        assert_ne!(
            state.presentation_stamp(),
            before,
            "the hunk still offers one key fewer than it did: {:?}",
            state.hunks[0]
        );
    }

    /// The header and the gate move together: a stale hunk whose anchor is
    /// gone names the keys that still work and none that do not.
    #[test]
    fn a_stale_hunk_whose_anchor_is_gone_stops_offering_the_re_diff_key() {
        let mut state = review();
        state.hunks[0].status = HunkStatus::Stale;
        state.hunks[0].anchor_intact = false;
        let header = state.marks()[0]
            .header
            .first()
            .map(|fit| fit.rows.join("\n"))
            .unwrap_or_default();
        assert!(!header.contains("<leader>hR"), "{header}");
        assert!(header.contains("<leader>hx reject"), "{header}");
        assert!(header.contains("<leader>hq leave"), "{header}");
    }

    /// Every refusal names itself, so the dispatch that ran the verb can
    /// say which one happened instead of repainting an identical screen.
    #[test]
    fn a_re_diff_says_which_of_its_refusals_happened() {
        let mut state = review();
        assert_eq!(
            state.re_diff(0).err(),
            Some(Refusal::NotStale),
            "a fresh hunk has nothing to re-anchor"
        );
        state.hunks[0].status = HunkStatus::Stale;
        assert!(state.re_diff(0).is_ok());
        state.hunks[0].status = HunkStatus::Stale;
        state.hunks[0].anchor_intact = false;
        assert_eq!(state.re_diff(0).err(), Some(Refusal::AnchorLost));
    }

    /// An accept-all with nothing to write refuses rather than answering
    /// an empty batch a caller could read as a write that happened.
    #[test]
    fn accept_all_refuses_a_review_with_no_fresh_hunk_left() {
        let mut state = review();
        for hunk in &mut state.hunks {
            hunk.status = HunkStatus::Stale;
        }
        assert_eq!(state.accept_all().err(), Some(Refusal::NothingFresh));
        state.sync = ReviewSync::Detached;
        assert_eq!(
            state.accept_all().err(),
            Some(Refusal::NotLive),
            "a review that may not write says that first"
        );
    }

    #[test]
    fn show_effect_carries_the_marks_the_cursor_row_and_the_focus() {
        let mut state = review();
        state.next_hunk();
        let effect = state
            .show_effect(true, ReviewOpenTarget::Split)
            .expect("a bound review draws");
        let RpcCall::ReviewShow {
            buf,
            marks,
            cursor_row,
            focus,
            open_target,
            ..
        } = rpc(&effect)
        else {
            panic!("show_effect emits only ReviewShow")
        };
        assert_eq!(*buf, BufferHandle(9));
        assert_eq!(marks.len(), 2);
        assert_eq!(*cursor_row, 5, "the row the second hunk starts at");
        assert!(*focus);
        assert_eq!(*open_target, ReviewOpenTarget::Split);
    }

    #[test]
    fn an_unbound_review_has_nothing_to_draw_in() {
        let state = DiffReviewState::new(1, PathBuf::from("/tmp/a.rs"), 3, Vec::new());
        assert!(state.show_effect(true, ReviewOpenTarget::Current).is_none());
    }

    #[test]
    fn reject_all_declines_every_open_hunk_including_the_stale_ones() {
        let mut state = review();
        state.hunks[0].status = HunkStatus::Stale;
        assert!(state.reject_all().is_ok());
        assert!(state.hunks.iter().all(|h| h.status == HunkStatus::Rejected));
        assert!(!state.is_open());
        assert_eq!(
            state.reject_all().err(),
            Some(Refusal::NotOpen),
            "nothing left to decline"
        );
    }

    #[test]
    fn the_outcome_counts_the_decisions_or_says_the_proposal_was_dismissed() {
        let mut state = review();
        assert_eq!(
            state.outcome(Path::new("/tmp"), None),
            "discarded the proposal for a.rs. 2 hunks were left undecided"
        );
        let _ = state.accept(0).unwrap();
        assert!(state.reject(1).is_ok());
        assert_eq!(
            state.outcome(Path::new("/work"), None),
            "accepted 1 and rejected 1 hunks in /tmp/a.rs"
        );
    }

    fn undojoin_of(effects: &[Effect]) -> Option<bool> {
        effects.iter().find_map(|effect| match effect {
            Effect::Rpc(RpcCall::BufSetText { undojoin, .. }) => Some(*undojoin),
            _ => None,
        })
    }

    /// An accept after the person's own edit opens an undo entry of its
    /// own: a single `u` then takes back the accept and leaves their edit.
    #[test]
    fn an_accept_after_the_persons_own_edit_does_not_join_it() {
        let mut state = review();
        assert_eq!(undojoin_of(&state.accept(0).unwrap()), Some(false));
        state.apply_change(&BufTextChangedEvent {
            buf: BufferHandle(9),
            generation: 3,
            firstline: 1,
            lastline: 2,
            linedata: vec!["B".to_string()],
            changedtick: 12,
            desynced: false,
        });
        state.note_write_applied(BufferHandle(9), 3, 12);
        state.apply_change(&BufTextChangedEvent {
            buf: BufferHandle(9),
            generation: 3,
            firstline: 3,
            lastline: 4,
            linedata: vec!["typed".to_string()],
            changedtick: 13,
            desynced: false,
        });
        assert_eq!(undojoin_of(&state.accept(1).unwrap()), Some(false));
    }

    /// The review's own write folded back keeps the next accept joined.
    #[test]
    fn an_accept_after_only_the_reviews_own_write_joins_it() {
        let mut state = review();
        let _ = state.accept(0).unwrap();
        state.apply_change(&first_written(12));
        state.note_write_applied(BufferHandle(9), 3, 12);
        assert_eq!(undojoin_of(&state.accept(1).unwrap()), Some(true));
    }

    /// A hunk running to the end of the agent's file reads one row past it,
    /// so a buffer the person added rows to below it opens the hunk stale,
    /// and no write lands in the middle of their line.
    #[test]
    fn a_hunk_at_the_end_of_the_agents_file_is_stale_when_the_buffer_runs_on() {
        let hunks = hunk::diff(
            Some(
                "a
b
",
            ),
            "a
B
",
        );
        let mut state = DiffReviewState::new(1, PathBuf::from("/tmp/a.rs"), 3, hunks);
        assert!(matches!(
            rpc(&state.bind_effect()),
            RpcCall::LoadHidden { rows, .. } if rows == &[(0, 3)]
        ));
        let rows = vec![vec!["a".to_string(), "b".to_string(), "typed".to_string()]];
        let _ = state.bind(3, Some(BufferHandle(9)), 11, &rows);
        assert_eq!(state.hunks[0].status, HunkStatus::Stale);
        assert!(matches!(state.accept(0), Err(Refusal::NotFresh)));
    }

    /// A tick that moved with no text, after the attach's announcement,
    /// shifts no hunk and leaves the write on the wire waiting.
    #[test]
    fn a_tick_that_moved_with_no_text_shifts_nothing_and_answers_no_write() {
        let mut state = DiffReviewState::new(
            1,
            PathBuf::from("/w/a.rs"),
            7,
            hunk::diff(Some("a\nb\nc\n"), "A\nb\nC\n"),
        );
        let rows = state.proposed_rows();
        let _ = state.bind(7, Some(BufferHandle(3)), 10, &rows);
        state.apply_change(&tick_only(3, 7, 10));
        let _ = state.accept(0).unwrap_or_default();
        state.apply_change(&tick_only(3, 7, 11));
        assert_eq!(state.changedtick, 11);
        assert_eq!(state.hunks[1].status, HunkStatus::Fresh);
        assert_eq!(state.hunks[1].old_range, (2, 3));
        assert!(
            !state.is_finished(),
            "the write is still waiting for its answer"
        );
    }

    /// A write on the wire when the engine went is left for the next bind
    /// to read, and the review owes that bind once.
    #[test]
    fn unbinding_leaves_an_unanswered_write_unconfirmed_and_owes_one_bind() {
        let mut state = review();
        let _ = state.accept(0).unwrap();
        state.unbind(8);
        assert_eq!(state.hunks[0].status, HunkStatus::Accepted);
        assert_eq!(state.buffer, None);
        assert!(matches!(state.accept(1), Err(Refusal::NotLive)));
        assert!(
            state.close_effects().is_empty(),
            "nothing was taken from the engine the review now waits for"
        );
        let bind = state.take_rebind();
        let Some(RpcCall::LoadHidden {
            generation: 8,
            rows,
            ..
        }) = bind.as_ref().map(rpc)
        else {
            panic!("the bind is asked once")
        };
        assert_eq!(
            rows.len(),
            state.hunks.len() * 2,
            "the buffer is read as if the write had not landed and as if it had"
        );
        assert!(state.take_rebind().is_none(), "one bind, not one per frame");
    }

    /// nvim's report of [`review`]'s first hunk written: row 1 now `B`.
    fn first_written(changedtick: u64) -> BufTextChangedEvent {
        BufTextChangedEvent {
            linedata: vec!["B".to_string()],
            firstline: 1,
            lastline: 2,
            ..tick_only(9, 3, changedtick)
        }
    }

    fn tick_only(buf: u64, generation: u64, changedtick: u64) -> BufTextChangedEvent {
        BufTextChangedEvent {
            buf: BufferHandle(buf),
            generation,
            firstline: 0,
            lastline: 0,
            linedata: Vec::new(),
            changedtick,
            desynced: false,
        }
    }

    fn spans(effect: &Effect) -> Vec<(u32, u32)> {
        match rpc(effect) {
            RpcCall::LoadHidden { rows, .. } => rows.clone(),
            other => panic!("expected LoadHidden, got {other:?}"),
        }
    }

    fn owned(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|row| (*row).to_string()).collect()
    }

    /// The attach's announcement at the bound tick changes nothing; one at
    /// a later tick is an edit no event reported, and the review binds
    /// again: decoration and subscription end, the read is asked, and the
    /// old hold goes only after the new one is taken.
    #[test]
    fn an_edit_between_the_bind_and_the_attach_binds_the_review_again() {
        let mut state = review();
        state.apply_change(&tick_only(9, 3, 11));
        assert!(!state.moved_unseen());
        assert_eq!(state.sync, ReviewSync::Live);

        let mut state = review();
        state.apply_change(&tick_only(9, 3, 12));
        assert!(state.moved_unseen());
        assert_eq!(state.changedtick, 11, "the unseen edit is not adopted");
        let (effects, _) = state.rebind_here(4);
        let calls: Vec<&RpcCall> = effects.iter().map(rpc).collect();
        assert!(
            matches!(
                calls.as_slice(),
                [
                    RpcCall::ReviewClear { .. },
                    RpcCall::BufDetach { .. },
                    RpcCall::LoadHidden { generation: 4, .. },
                    RpcCall::ReleaseHidden { .. },
                ]
            ),
            "{calls:?}"
        );
        assert_eq!(state.sync, ReviewSync::Binding);
        assert!(matches!(state.accept(0), Err(Refusal::NotLive)));
    }

    /// After an engine replacement a stale hunk keeps its carried anchor
    /// only while the new engine's buffer still holds it.
    #[test]
    fn a_stale_hunk_loses_its_anchor_when_the_new_engine_does_not_hold_it() {
        for (rows, intact) in [(["a", "bb", "c"], true), (["a", "b", "c"], false)] {
            let mut state = review();
            state.apply_change(&BufTextChangedEvent {
                buf: BufferHandle(9),
                generation: 3,
                firstline: 1,
                lastline: 2,
                linedata: vec!["bb".to_string()],
                changedtick: 12,
                desynced: false,
            });
            assert_eq!(state.hunks[0].status, HunkStatus::Stale);
            assert!(state.hunks[0].anchor_intact);
            state.unbind(5);
            let bind = state.take_rebind().unwrap();
            assert_eq!(spans(&bind)[0], (0, 4));
            let mut read = state.proposed_rows();
            read[0] = owned(&rows);
            let _ = state.bind(5, Some(BufferHandle(9)), 2, &read);
            assert_eq!(state.hunks[0].anchor_intact, intact, "{rows:?}");
            assert_eq!(state.re_diff(0).err() == Some(Refusal::AnchorLost), !intact);
        }
    }

    /// A new file's hunk matches an empty buffer only: a buffer whose first
    /// row is empty but which goes on is a file that exists.
    #[test]
    fn a_new_file_hunk_does_not_match_a_buffer_that_goes_on_past_an_empty_row() {
        for (rows, fresh) in [
            (Vec::new(), true),
            (owned(&[""]), true),
            (owned(&["", "kept"]), false),
        ] {
            let mut state =
                DiffReviewState::new(1, PathBuf::from("/w/new.rs"), 3, hunk::diff(None, "x\n"));
            assert_eq!(spans(&state.bind_effect()), vec![(0, 2)]);
            let _ = state.bind(3, Some(BufferHandle(9)), 1, std::slice::from_ref(&rows));
            assert_eq!(
                state.hunks[0].status == HunkStatus::Fresh,
                fresh,
                "{rows:?}"
            );
        }
    }

    /// A rebind reads every accepted hunk's written lines, and lists the
    /// ones the buffer no longer holds.
    #[test]
    fn a_rebind_lists_the_accepted_hunks_the_buffer_no_longer_holds() {
        for (first, lost) in [(["a", "B", "c"], Vec::new()), (["a", "b", "c"], vec![0])] {
            let mut state = review();
            let _ = state.accept(0).unwrap();
            state.apply_change(&first_written(12));
            state.note_write_applied(BufferHandle(9), 3, 12);
            state.unbind(5);
            let bind = state.take_rebind().unwrap();
            assert_eq!(spans(&bind).len(), 2, "nothing is left unconfirmed");
            let mut read = state.proposed_rows();
            read[0] = owned(&first);
            let _ = state.bind(5, Some(BufferHandle(9)), 2, &read);
            assert_eq!(state.lost(), lost.as_slice(), "{first:?}");
        }
    }

    /// A write left unconfirmed counts as landed when the buffer holds its
    /// lines, which moves the hunks below it, and is offered again when
    /// the buffer holds the text it was computed against.
    #[test]
    fn an_unconfirmed_write_is_read_back_from_the_buffer() {
        let proposal = || {
            DiffReviewState::new(
                1,
                PathBuf::from("/tmp/a.rs"),
                3,
                hunk::diff(Some("a\nb\nc\nd\ne\nf\ng\n"), "a\nB\nB2\nc\nd\ne\nF\ng\n"),
            )
        };
        let mut landed = proposal();
        let _ = landed.bind(3, Some(BufferHandle(9)), 11, &landed.proposed_rows());
        let _ = landed.accept(0).unwrap();
        landed.unbind(5);
        let bind = landed.take_rebind().unwrap();
        assert_eq!(spans(&bind)[3], (5, 9), "hunk 2 read one row lower");
        let mut read = landed.proposed_rows();
        read.push(owned(&["a", "B", "B2", "c"]));
        read.push(owned(&["e", "f", "g"]));
        let _ = landed.bind(5, Some(BufferHandle(9)), 2, &read);
        assert_eq!(landed.hunks[0].status, HunkStatus::Accepted);
        assert_eq!(landed.hunks[1].status, HunkStatus::Fresh);
        assert_eq!(landed.hunks[1].old_range, (6, 7));
        assert!(landed.lost().is_empty());

        let mut refused = proposal();
        let _ = refused.bind(3, Some(BufferHandle(9)), 11, &refused.proposed_rows());
        let _ = refused.accept(0).unwrap();
        refused.unbind(5);
        let _ = refused.take_rebind().unwrap();
        let mut read = refused.proposed_rows();
        read[0] = owned(&["a", "b", "c"]);
        read.push(owned(&["a", "b", "c", "d"]));
        read.push(owned(&["d", "e", "f"]));
        let _ = refused.bind(5, Some(BufferHandle(9)), 2, &read);
        assert_eq!(refused.hunks[0].status, HunkStatus::Fresh);
        assert_eq!(refused.hunks[1].old_range, (5, 6));
    }

    /// A proposal taken from a dos file's bytes, or one starting with a
    /// byte order mark, matches the rows nvim holds once the bind's format
    /// is applied, and writes rows without the carriage returns or mark.
    #[test]
    fn a_proposal_from_a_dos_or_bom_file_matches_the_rows_nvim_holds() {
        let cases = [
            (
                "a\r\nb\r\nc\r\n",
                "a\r\nB\r\nc\r\n",
                BufFormat {
                    fileformat: FileFormat::Dos,
                    bomb: false,
                },
                ["a", "b", "c"],
                "B",
            ),
            (
                "\u{feff}a\nb\nc\n",
                "\u{feff}A\nb\nc\n",
                BufFormat {
                    fileformat: FileFormat::Unix,
                    bomb: true,
                },
                ["a", "b", ""],
                "A",
            ),
        ];
        for (old, new, format, rows, written) in cases {
            let mut state =
                DiffReviewState::new(1, PathBuf::from("/w/a.rs"), 3, hunk::diff(Some(old), new));
            let read: Vec<String> = owned(&rows).into_iter().filter(|r| !r.is_empty()).collect();
            let read = vec![read];
            let mut unix = state.clone();
            let _ = unix.bind(3, Some(BufferHandle(9)), 1, &read);
            assert_eq!(unix.hunks[0].status, HunkStatus::Stale, "{old:?}");
            let _ = state.bind_with_format(3, Some(BufferHandle(9)), 1, &read, format);
            assert_eq!(state.hunks[0].status, HunkStatus::Fresh, "{old:?}");
            assert_eq!(state.hunks[0].new_lines, vec![written.to_string()]);
        }
    }

    /// A proposal taken from a mac file's bytes is one row to the agent,
    /// and many to nvim: the bind splits it on `\r`, reads the buffer again
    /// over the rows that gives, and then binds fresh and writes rows.
    #[test]
    fn a_proposal_from_a_mac_file_is_read_again_and_matches_the_rows_nvim_holds() {
        let mac = BufFormat {
            fileformat: FileFormat::Mac,
            bomb: false,
        };
        let mut state = DiffReviewState::new(
            1,
            PathBuf::from("/w/a.rs"),
            3,
            hunk::diff(Some("a\rb\rc\r"), "a\rB\rc\r"),
        );
        let effects =
            state.bind_with_format(3, Some(BufferHandle(9)), 1, &[owned(&["a", "b"])], mac);
        let calls: Vec<&RpcCall> = effects.iter().map(rpc).collect();
        let [RpcCall::LoadHidden {
            generation: 3,
            rows,
            ..
        }, RpcCall::ReleaseHidden { .. }] = calls.as_slice()
        else {
            panic!("a reshaped proposal reads the buffer again: {effects:?}")
        };
        assert_eq!(state.sync, ReviewSync::Binding);
        assert_eq!(rows, &vec![(0, 4)]);

        let _ =
            state.bind_with_format(3, Some(BufferHandle(9)), 1, &[owned(&["a", "b", "c"])], mac);
        assert_eq!(state.sync, ReviewSync::Live);
        assert_eq!(state.hunks.len(), 1);
        assert_eq!(state.hunks[0].status, HunkStatus::Fresh);
        assert_eq!(state.hunks[0].new_lines, vec!["B".to_string()]);
        assert_eq!(state.hunks[0].old_range, (1, 2));
    }

    fn mac_review(old: &str, new: &str) -> DiffReviewState {
        DiffReviewState::new(1, PathBuf::from("/w/a.rs"), 3, hunk::diff(Some(old), new))
    }

    const MAC: BufFormat = BufFormat {
        fileformat: FileFormat::Mac,
        bomb: false,
    };

    /// A proposal whose new text ends its rows with `\r\n` on a mac file
    /// splits into the rows nvim holds, with no blank row between them.
    #[test]
    fn a_crlf_proposal_on_a_mac_file_splits_into_rows_without_blank_ones() {
        let mut state = mac_review("a\rb\rc\r", "a\r\nB\r\nc\r\n");
        let effects =
            state.bind_with_format(3, Some(BufferHandle(9)), 1, &[owned(&["a", "b"])], MAC);
        assert!(matches!(
            effects.first().map(rpc),
            Some(RpcCall::LoadHidden { .. })
        ));
        assert_eq!(state.hunks.len(), 1);
        assert_eq!(state.hunks[0].new_lines, vec!["B".to_string()]);
        assert_eq!(state.hunks[0].old_range, (1, 2));
    }

    /// A mac file's proposal that changes only its line ends has nothing
    /// left to write once split: the bind reads nothing more and leaves the
    /// review with no hunk.
    #[test]
    fn a_mac_proposal_that_changes_only_line_ends_leaves_no_hunk() {
        let mut state = mac_review("a\rb\r", "a\r\nb\r\n");
        let effects =
            state.bind_with_format(3, Some(BufferHandle(9)), 1, &[owned(&["a", "b"])], MAC);
        assert!(effects.is_empty(), "{effects:?}");
        assert!(state.hunks.is_empty());
        assert_eq!(state.sync, ReviewSync::Binding);
    }

    /// A mac file past the split's row bound is left as the agent's one
    /// row, which matches nothing nvim holds, and opens stale.
    #[test]
    fn a_mac_file_past_the_split_bound_is_left_whole_and_opens_stale() {
        let old = "a\r".repeat(MAC_SPLIT_ROWS_MOST);
        let new = format!("B\r{}", "a\r".repeat(MAC_SPLIT_ROWS_MOST - 1));
        let mut state = mac_review(&old, &new);
        let effects =
            state.bind_with_format(3, Some(BufferHandle(9)), 1, &[owned(&["a", "a"])], MAC);
        assert!(matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::BufAttach { .. })]
        ));
        assert_eq!(state.hunks.len(), 1);
        assert_eq!(state.hunks[0].status, HunkStatus::Stale);
        let small = "a\r".repeat(MAC_SPLIT_ROWS_MOST / 4);
        let mut split = mac_review(&small, &format!("B\r{small}"));
        let rows = split.proposed_rows();
        let effects = split.bind_with_format(3, Some(BufferHandle(9)), 1, &rows, MAC);
        assert!(
            matches!(effects.first().map(rpc), Some(RpcCall::LoadHidden { .. })),
            "a file under the bound is split: {effects:?}"
        );
    }
}
