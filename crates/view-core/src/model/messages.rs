//! The toast stack's model: one message log, its entries, and the
//! selection that decides which of them a stack of a given height shows.
//!
//! Split out of `model.rs` under the module-size ceiling; the types are
//! re-exported from there, so nothing outside this crate names this module.

use std::time::SystemTime;

use crate::native::views::{NoticeLevel, Span, StyleRole};

/// A locally-assigned identity for one [`MessageEntry`], stamped by
/// `Messages::push` from a monotonic per-session counter. Exists to name
/// "the same entry, later": `Msg::ToastExpired`'s idle-timeout callback
/// fires well after the push that scheduled it, by which time
/// `Messages::push` may have appended or replaced other entries at
/// arbitrary positions, so the id -- not an index -- is what the expiry
/// handler matches against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MessageId(u64);

/// One shown message: an echo, an error, a search-count indicator, and
/// so on.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageEntry {
    pub kind: String,
    /// Private so every edit goes through [`Self::set_content`], which
    /// empties the wrap cache the new text would otherwise be painted from.
    content: Vec<(u64, String)>,
    /// Whether this entry is the one locally-raised condition notice (see
    /// `Messages::set_native_condition`) rather than a record of something
    /// that happened. Marked rather than matched on text or kind, so
    /// retracting the condition can never take a real message with it.
    condition: bool,
    /// This entry's identity; see [`MessageId`]. Never set directly --
    /// stamped by `Messages::push` from its own counter.
    id: MessageId,
    /// The notice family this entry was recorded under, for the native
    /// notices that have one (`EngineModel::record_native_notice_once` and
    /// its sticky sibling); `None` for every wire message and for a native
    /// notice raised without one.
    ///
    /// Carried on the entry rather than re-derived from its text because
    /// the two are not recoverable from each other: one family words itself
    /// differently as its subject changes, so the line a user is looking at
    /// in the message history names its family only if the family rode
    /// along with it. That is what lets `d` in the history overlay retract
    /// the standing line of a family whose current wording is not the one
    /// the user selected.
    family: Option<String>,
    /// The notice's level, read off `kind` at push and raised by
    /// [`Self::read_level_from_attr`] for a message whose kind says info but
    /// whose text nvim drew in a warning or error group.
    level: NoticeLevel,
    /// Whether this sticky notice has already stood for the window a
    /// transient one gets, after which ordinary typing takes it down
    /// ([`Messages::dismiss_read_sticky`]). Set by the expiry timer
    /// `EngineModel::record_native_notice_sticky_once` arms, which is the
    /// only clock view-core has.
    stood_its_window: bool,
    /// The clock [`Model::set_now`](crate::model::Model::set_now) held when
    /// the fold that pushed this entry ran. Never read from the entry's own
    /// wall clock, because a notice decoded off the wire carries no
    /// timestamp of its own -- this is the instant view learned of it,
    /// which can trail the instant nvim raised it.
    at: SystemTime,
    /// The rows this entry's lines last wrapped to. A frame reads them
    /// without wrapping again, and they are rebuilt only when the column's
    /// width or the entry's text moves.
    wrapped: WrapCache,
}

/// An entry's wrapped rows with the width they were wrapped to. Every
/// cache compares equal, since it restates the entry's own text, and an
/// edit of that text empties it.
#[derive(Debug, Clone, Default)]
struct WrapCache(Option<(u16, Vec<String>)>);

impl PartialEq for WrapCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for WrapCache {}

/// The level nvim's `msg_show` kind names, which decides both a toast's
/// frame colour and whether it stands until dismissed (error and warn).
///
/// `native_sticky` is view's own notice that a plugin is drawing over a
/// surface view owns, a warning, and `verbose` is nvim's debug channel.
fn kind_level(kind: &str) -> NoticeLevel {
    match kind {
        "emsg" | "echoerr" | "lua_error" | "rpc_error" | "shell_err" => NoticeLevel::Error,
        "wmsg" | "native_sticky" => NoticeLevel::Warn,
        "verbose" => NoticeLevel::Hint,
        _ => NoticeLevel::Info,
    }
}

impl MessageEntry {
    /// The entry's text as decoded off the wire: `(highlight id, text)`
    /// chunks in the order they are shown.
    #[must_use]
    pub fn content(&self) -> &[(u64, String)] {
        &self.content
    }

    /// Replaces the entry's text and empties its wrap cache.
    pub(crate) fn set_content(&mut self, content: Vec<(u64, String)>) {
        self.content = content;
        self.wrapped = WrapCache::default();
    }

    /// The entry's lines wrapped to a box `width` cells wide, from the
    /// cache when it was built for this width.
    fn wrapped(&self, width: u16) -> std::borrow::Cow<'_, [String]> {
        match &self.wrapped.0 {
            Some((at, rows)) if *at == width => std::borrow::Cow::Borrowed(rows),
            _ => std::borrow::Cow::Owned(wrap_toast(&self.lines(), width)),
        }
    }

    /// Fills the cache for `width`, wrapping only when the width moved or
    /// the text was edited since the last fill.
    fn rewrap(&mut self, width: u16) {
        if matches!(&self.wrapped.0, Some((at, _)) if *at == width) {
            return;
        }
        self.wrapped = WrapCache(Some((width, wrap_toast(&self.lines(), width))));
    }

    /// The instant the fold that pushed this entry ran, per
    /// [`Model::set_now`](crate::model::Model::set_now). What the history
    /// overlay and the windowed notification stream render alongside the
    /// entry's text.
    #[must_use]
    pub fn at(&self) -> SystemTime {
        self.at
    }

    /// This entry's identity, stamped when it was pushed. `toast`'s
    /// idle-expiry timer names the entry it was scheduled for by this id,
    /// since positions in `Messages::entries` shift as later messages
    /// arrive.
    #[must_use]
    pub fn id(&self) -> MessageId {
        self.id
    }

    /// The notice family this entry was recorded under, or `None` when it
    /// was recorded without one -- see the field's own doc.
    #[must_use]
    pub fn family(&self) -> Option<&str> {
        self.family.as_deref()
    }

    /// Stamps the family this entry was recorded under.
    ///
    /// Set here rather than through [`Messages::push`] so that the dozens
    /// of wire-message call sites that have no family keep their signature,
    /// and called before the entry reaches `ToastHistory` so the history's
    /// own copy carries it too.
    pub(crate) fn set_family(&mut self, family: Option<&str>) {
        self.family = family.map(str::to_owned);
    }

    /// Raises an info-level entry to the level of the group its first chunk
    /// is drawn in, given the attr ids nvim broadcast for `WarningMsg` and
    /// `ErrorMsg`.
    ///
    /// `vim.notify` at WARN or ERROR reaches the UI as a plain echo whose
    /// chunk carries that group, so its kind alone reads as info.
    pub(crate) fn read_level_from_attr(&mut self, warning: Option<u64>, error: Option<u64>) {
        if self.level != NoticeLevel::Info {
            return;
        }
        let Some(&(attr, _)) = self.content.first() else {
            return;
        };
        // attr 0 is the default style, which no broadcast group resolves to
        if attr == 0 {
            return;
        }
        if Some(attr) == error {
            self.level = NoticeLevel::Error;
        } else if Some(attr) == warning {
            self.level = NoticeLevel::Warn;
        }
    }

    /// This entry's content chunks joined into one string, then split into
    /// one entry per physical line. A `msg_show` content chunk can carry an
    /// embedded `\n` for a genuinely multi-line message (a long `emsg`'s
    /// wrapped continuation, live-observed from a real autocommand error,
    /// and documented in nvim's own `api-ui-events.txt`: "Messages can
    /// contain line breaks") rather than always being exactly one visual
    /// line; a caller that joins the chunks and paints the result as a
    /// single row squashes every line break into one toast row wide enough
    /// to hold all of them concatenated. `view_surface::render` (layer
    /// width/height) and `view_tui::paint::paint_messages` (per-row text)
    /// both call this instead of joining `content` themselves, so sizing
    /// and painting can never disagree about how many rows -- or how wide
    /// -- this entry needs. Always yields at least one (possibly empty)
    /// line, so an entry with no content still reserves its own row.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let joined: String = self.content.iter().map(|(_, t)| t.as_str()).collect();
        joined.split('\n').map(str::to_string).collect()
    }

    /// Whether nvim's own `msg_show` `kind` (per `api-ui-events.txt`'s kind
    /// table) names this an error or a warning: `"emsg"`, `"echoerr"`,
    /// `"wmsg"`, `"lua_error"`, `"rpc_error"`, `"shell_err"`. These must be
    /// read, not silently lost, so they persist until explicitly cleared or
    /// replaced -- never auto-dismissed by incidental user activity and
    /// never evicted from the visible toast stack merely because other
    /// messages arrived after them (`Messages::visible_lines`) -- matching
    /// real nvim's own hit-enter-prompt convention that an error blocks
    /// until acknowledged. The acknowledgement itself is
    /// [`Messages::dismiss_sticky`], which is a deliberate gesture rather
    /// than the ambient activity a transient entry dies of. Every other kind
    /// is transient.
    ///
    /// `"shell_err"` is a `:!cmd`'s stderr: the one channel a failing
    /// external command has to explain itself, and the only reason to look
    /// at the output of a command that went wrong.
    ///
    /// A locally-raised condition notice (`Messages::set_native_condition`)
    /// is persistent by the same argument arrived at from the other side:
    /// it describes a state that is still true, and the user activity that
    /// dismisses a transient entry is exactly the activity a stalled engine
    /// is swallowing, so dismissing on a keypress would erase the notice
    /// with the very keystroke it is there to explain. It is retracted by
    /// whoever raised it, when the condition ends.
    /// Whether this entry is the session's one raised condition notice
    /// (see [`Messages::set_native_condition`]), rather than a record of
    /// something that happened.
    #[must_use]
    pub(crate) fn is_condition(&self) -> bool {
        self.condition
    }

    /// The role every row of this entry's toast is painted in, which also
    /// carries the notice's level to the toast's frame.
    fn toast_role(&self) -> StyleRole {
        if self.condition {
            return StyleRole::Warning;
        }
        match self.level {
            NoticeLevel::Error => StyleRole::NoticeError,
            NoticeLevel::Warn => StyleRole::NoticeWarn,
            NoticeLevel::Hint => StyleRole::NoticeHint,
            _ => StyleRole::Plain,
        }
    }

    #[must_use]
    pub fn is_persistent(&self) -> bool {
        self.condition || Self::is_persistent_kind(&self.kind)
    }

    /// The kind-only half of [`is_persistent`]: whether `kind` alone (no
    /// locally-raised condition flag, since none exists yet) names a kind
    /// that stands until it is replaced or dismissed. `toast::route` matches
    /// on this directly -- it classifies the `kind` string before any
    /// `MessageEntry` exists to ask.
    ///
    /// nvim's error/warning kinds, plus the one view raises itself:
    /// `"native_sticky"` is not a wire kind and can arrive only through
    /// [`EngineModel::record_native_notice_sticky_once`], whose doc carries
    /// the argument for why that notice cannot be transient.
    ///
    /// [`EngineModel::record_native_notice_sticky_once`]:
    /// crate::model::EngineModel::record_native_notice_sticky_once
    /// [`is_persistent`]: Self::is_persistent
    #[must_use]
    pub fn is_persistent_kind(kind: &str) -> bool {
        matches!(kind_level(kind), NoticeLevel::Error | NoticeLevel::Warn)
    }

    /// Whether this entry is the question text of a cmdline prompt that is
    /// still waiting for an answer -- nvim's `"confirm"` kind, which its own
    /// kind table defines as "message preceding a prompt".
    ///
    /// A third lifetime, neither persistent nor transient. nvim emits the
    /// question once as `msg_show` and the answer line separately as
    /// `cmdline_show`; a key that answers none of the offered choices
    /// re-arms the prompt by re-emitting `cmdline_show` ALONE, so a question
    /// dismissed on that keypress leaves an answer line with nothing to
    /// answer. Persistence is equally wrong in the other direction: nvim
    /// sends no `msg_clear` when the prompt resolves, so a question kept
    /// until explicitly cleared would occlude the buffer forever. Its
    /// lifetime is therefore the prompt's: dismissable by user activity,
    /// but only once the cmdline has closed.
    #[must_use]
    pub fn is_prompt(&self) -> bool {
        self.kind == "confirm"
    }

    /// Whether view raised this entry itself rather than decoding it from
    /// nvim's `msg_show`.
    ///
    /// The `"native"` kinds are the marker -- `"native_sticky"` differing
    /// only in lifetime ([`EngineModel::record_native_notice_sticky_once`]),
    /// so every family withdrawal and every de-duplication ranges over both.
    /// Both are reachable from outside `model.rs` only through
    /// [`EngineModel::record_native_notice`] and its siblings and
    /// [`Messages::set_native_condition`], so no wire message can wear one.
    ///
    /// [`EngineModel::record_native_notice`]: crate::model::EngineModel::record_native_notice
    /// [`EngineModel::record_native_notice_sticky_once`]:
    /// crate::model::EngineModel::record_native_notice_sticky_once
    #[must_use]
    pub fn is_native(&self) -> bool {
        Self::is_native_kind(&self.kind)
    }

    /// The kind-only half of [`is_native`](Self::is_native), for the same
    /// reason [`is_persistent_kind`](Self::is_persistent_kind) exists:
    /// `toast::route_under_hold` classifies a `kind` string before any
    /// `MessageEntry` has been built to ask.
    #[must_use]
    pub fn is_native_kind(kind: &str) -> bool {
        matches!(kind, "native" | "native_sticky")
    }

    /// Whether this entry keeps its rows when the toast box overflows.
    /// An unanswered question ranks with the errors: a burst of info
    /// messages must not push it off screen while the editor is blocked
    /// waiting for it.
    #[must_use]
    fn outranks_transient(&self) -> bool {
        self.is_persistent() || self.is_prompt()
    }

    /// This entry's rank in [`keep_within`]: the raised condition above
    /// everything that outranks transient text, and that above the rest.
    fn eviction_rank(&self) -> u8 {
        if self.condition {
            2
        } else {
            u8::from(self.outranks_transient())
        }
    }
}

/// The message log built from `msg_show`/`msg_clear`. A log rather than a
/// single `Option`, since nvim can show several messages in sequence
/// (`:messages` history) before any are cleared.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Messages {
    pub entries: Vec<MessageEntry>,
    /// Foreign transient messages parked by the startup hold: recorded to
    /// scrollback like any other, but taking no toast slot and painting
    /// nothing until `resolve_startup_hold` decides their fate. See
    /// [`crate::native::toast::StartupHold`].
    held: Vec<MessageEntry>,
    /// Whether a message arriving now is parked. `Pending` from
    /// `Default::default`, which is what makes this mechanism win a race it
    /// would otherwise start after: the first redraw batch after attach can
    /// already carry a plugin's setup-time complaint.
    startup_hold: crate::native::toast::StartupHold,
    /// The next [`MessageId`] `push` stamps; bumped on every call, replace
    /// included, so every pushed entry -- even one that overwrites another
    /// in place -- gets an identity distinct from what stood there before.
    next_message_id: u64,
    /// The entry [`Self::arm_top_slot`] last handed a dismissal timer, so it
    /// can tell a top slot that has changed hands from one that has merely
    /// been asked about again. `None` both before the first toast and
    /// whenever the queue is empty.
    armed_slot: Option<MessageId>,
    /// The armed entry's lines, taken while it still stood.
    ///
    /// The model reaches its final state on the frame a notice leaves, so by
    /// the time anything can ask what to slide out to the right edge the
    /// entry is already gone from `entries` and this is the only copy left.
    /// Paid once per toast, when the slot changes hands, never per update.
    armed_lines: Vec<Vec<Span>>,
    /// Whether the pause key is holding the stack open. See
    /// [`Self::toggle_pause`].
    paused: bool,
    /// Whether the windowed notification stream's own pane currently holds
    /// the cursor -- a second, independent reason the stack is held open.
    /// Kept apart from `paused` so entering or leaving the stream never
    /// overwrites a standing manual pause: [`Self::paused`] answers the OR
    /// of the two, and only the edge each one takes on its own resets the
    /// armed timer (see [`Self::after_pause_change`]).
    pane_held: bool,
    /// Whether a float painted over the stack holds it, the third reason
    /// beside `paused` and `pane_held`. See [`Self::set_cover_held`].
    cover_held: bool,
    /// Whether this session left the messages surface with nvim, which is
    /// what `[native] notifications = false` asks for. See
    /// [`Self::hand_back`].
    handed_back: bool,
    /// Whether a notifier other than nvim's own echo stands at
    /// `vim.notify`. See [`Self::set_foreign_notifier`].
    foreign_notifier: bool,
    /// The clock every entry pushed from here on stamps itself with. See
    /// [`Self::set_now`].
    now: SystemTime,
    /// Seconds east of UTC, applied by [`format_at`] each time a stamp is
    /// rendered: a timestamp already on screen moves with a later DST flip
    /// the same way the clock in the corner of a real desktop does. See
    /// [`Self::set_utc_offset`].
    utc_offset_secs: i64,
}

impl Default for Messages {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            held: Vec::new(),
            startup_hold: crate::native::toast::StartupHold::default(),
            next_message_id: 0,
            armed_slot: None,
            armed_lines: Vec::new(),
            paused: false,
            pane_held: false,
            cover_held: false,
            handed_back: false,
            foreign_notifier: false,
            now: SystemTime::UNIX_EPOCH,
            utc_offset_secs: 0,
        }
    }
}

/// `at` shifted by `offset_secs` (seconds east of UTC, see
/// `Messages::set_utc_offset`) and rendered `YYYY-MM-DD HH:MM:SS` -- the
/// one format the history overlay and the windowed notification stream both
/// show beside an entry's text.
///
/// No timezone crate reaches `view-core` (it stays pure, per the crate
/// dependency direction), so the offset is a plain integer of seconds
/// handed in from `crates/view`, which is free to ask the platform for it;
/// the civil-date conversion here is Howard Hinnant's `civil_from_days`,
/// good over the whole range a `SystemTime` can represent on every
/// platform view runs on. A clock before the epoch (an unset hardware
/// clock) renders the epoch itself, with no panic.
#[must_use]
pub fn format_at(at: SystemTime, offset_secs: i64) -> String {
    let secs = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
        .saturating_add(offset_secs);
    let days = secs.div_euclid(86_400);
    let time_of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = time_of_day / 3600;
    let minute = (time_of_day % 3600) / 60;
    let second = time_of_day % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// The proleptic Gregorian civil date `days` days after 1970-01-01,
/// UTC. See [`format_at`]'s doc for provenance.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day)
}

/// Which of `items` fit in `budget`, given each one's cost and its rank:
/// `0` for transient text, `1` for text that outranks it, `2` for the
/// raised condition.
///
/// Eviction order is the toast stack's whole priority rule in one place:
/// transient items go first, oldest first, and only once every one of them
/// is gone does eviction reach into the persistent ones (again oldest
/// first), and the condition last of all, since it states what holds now.
/// Shared by the two budgets the stack is selected against. A box costs
/// its lines plus its frame, and a bare line costs one row. A stack sized by
/// one rule and painted by another is how a kept error line ends up behind a
/// frame that has no room for it.
fn keep_within(items: &[(u8, usize)], budget: usize) -> Vec<bool> {
    let mut keep = vec![true; items.len()];
    let mut total: usize = items.iter().map(|(_, cost)| *cost).sum();
    for target in [0, 1, 2] {
        for (i, (rank, cost)) in items.iter().enumerate() {
            if total <= budget {
                return keep;
            }
            if *rank == target {
                keep[i] = false;
                total = total.saturating_sub(*cost);
            }
        }
    }
    keep
}

impl Messages {
    /// The number the next message is stamped with.
    pub(crate) const fn next_number(&self) -> u64 {
        self.next_message_id
    }

    /// Whether an error came in stamped `from` or later.
    pub(crate) fn error_since(&self, from: u64) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.id.0 >= from && matches!(entry.level, NoticeLevel::Error))
    }

    /// Whether `other` holds the same stack, apart from the clock
    /// (`Self::set_now`) and the offset (`Self::set_utc_offset`) the
    /// runtime sets before every fold. Neither reaches a toast: the clock
    /// stamps the next entry pushed, which then differs in `entries`, and
    /// the offset is read only where a stamp is rendered, in the history
    /// views.
    #[must_use]
    pub fn same_stack(&self, other: &Self) -> bool {
        let Self {
            entries,
            held,
            startup_hold,
            next_message_id,
            armed_slot,
            armed_lines,
            paused,
            pane_held,
            cover_held,
            handed_back,
            foreign_notifier,
            now: _,
            utc_offset_secs: _,
        } = self;
        *entries == other.entries
            && *held == other.held
            && *startup_hold == other.startup_hold
            && *next_message_id == other.next_message_id
            && *armed_slot == other.armed_slot
            && *armed_lines == other.armed_lines
            && *paused == other.paused
            && *pane_held == other.pane_held
            && *cover_held == other.cover_held
            && *handed_back == other.handed_back
            && *foreign_notifier == other.foreign_notifier
    }

    /// Sets the clock every entry pushed from here on stamps itself with.
    /// Called only from [`crate::model::Model::set_now`], once per folded
    /// message, ahead of `update()`, so every entry a single fold produces
    /// -- push and replace alike -- shares that fold's own instant.
    pub(crate) fn set_now(&mut self, now: SystemTime) {
        self.now = now;
    }

    /// Sets the offset [`format_at`] renders every stamp with. Called only
    /// from [`crate::model::Model::set_utc_offset`], the sibling
    /// [`Self::set_now`] takes its clock from -- `crates/view` asks the
    /// platform for both ahead of the same fold.
    pub(crate) fn set_utc_offset(&mut self, secs: i64) {
        self.utc_offset_secs = secs;
    }

    /// The offset a display reads a stamp through. See
    /// [`Self::set_utc_offset`].
    #[must_use]
    pub(crate) fn utc_offset_secs(&self) -> i64 {
        self.utc_offset_secs
    }

    /// Stamps and appends one entry: `kind`/`content` as decoded off the
    /// wire or synthesized locally, no classification, no history record,
    /// no expiry. `replace_last` overwrites the most recent entry instead
    /// of appending, matching nvim's progress-indicator convention (e.g.
    /// successive search-match counts share one line); with no prior entry
    /// to replace, it appends instead.
    ///
    /// "Most recent" means the most recent entry nvim itself produced.
    /// Anything view synthesized locally is skipped over, whether it is a
    /// raised condition notice (see `set_native_condition`) or a one-shot
    /// one, because nvim's replace targets nvim's own previous line:
    /// overwriting a view notice would both drop something nvim never put
    /// there and leave the line nvim meant to replace standing as a
    /// duplicate. A one-shot notice reaches the tail as readily as a
    /// condition does; `clear` keeps it across an `msg_clear` that empties
    /// everything around it.
    ///
    /// Crate-private on purpose: this is the raw primitive
    /// [`EngineModel::record_message`] is built from, and carries no entry
    /// point of its own. `EngineModel::record_message`/`record_native_notice`
    /// and `Messages::push_native`/`set_native_condition` are the only
    /// callers, all inside this crate, so nothing outside it can reach a
    /// `MessageEntry` without also going through classification.
    ///
    /// [`EngineModel::record_message`]: crate::model::EngineModel::record_message
    pub(crate) fn push(
        &mut self,
        kind: String,
        content: Vec<(u64, String)>,
        replace_last: bool,
    ) -> MessageId {
        if MessageEntry::is_native_kind(&kind) {
            assert_notice(&content);
        }
        let id = MessageId(self.next_message_id);
        // saturating rather than wrapping: an id that stops advancing at
        // `u64::MAX` collides only with entries nothing is still waiting on,
        // while a wrap would hand a live entry the id of one a timer thread
        // is asleep holding
        self.next_message_id = self.next_message_id.saturating_add(1);
        let entry = MessageEntry {
            level: kind_level(&kind),
            kind,
            content,
            condition: false,
            id,
            family: None,
            stood_its_window: false,
            at: self.now,
            wrapped: WrapCache::default(),
        };
        if replace_last {
            if let Some(last) = self
                .entries
                .iter_mut()
                .rev()
                .find(|e| !e.condition && !e.is_native())
            {
                *last = entry;
                return id;
            }
        }
        self.entries.push(entry);
        id
    }

    /// One entry for the history ring alone: stamped with an id from the
    /// same counter every other entry gets one from, and never put on the
    /// stack or in the hold.
    ///
    /// The one shape [`Self::push`] cannot express. A startup message
    /// ([`crate::msg::Msg::StartupMessages`]) is a record of something the
    /// user has already been shown -- or would have been, under nvim's own
    /// UI -- so toasting it would replay a whole launch's messages at the
    /// moment the screen settles, and routing it through the startup hold
    /// would do the same one release later.
    pub(crate) fn history_only_entry(
        &mut self,
        kind: String,
        content: Vec<(u64, String)>,
    ) -> MessageEntry {
        let id = MessageId(self.next_message_id);
        self.next_message_id = self.next_message_id.saturating_add(1);
        MessageEntry {
            level: kind_level(&kind),
            kind,
            content,
            condition: false,
            id,
            family: None,
            stood_its_window: false,
            at: self.now,
            wrapped: WrapCache::default(),
        }
    }

    /// Records whether this session left the messages surface with nvim.
    ///
    /// Set from [`crate::model::Model::attach_surfaces`], off the same
    /// `ext_*` set `nvim_ui_attach` is given, so the stack can never
    /// disagree with the attach about who draws messages this session.
    pub(crate) fn hand_back(&mut self, handed_back: bool) {
        self.handed_back = handed_back;
    }

    /// Whether this session left the messages surface with nvim.
    pub(crate) fn handed_back(&self) -> bool {
        self.handed_back
    }

    /// Records whether a notifier other than nvim's own echo stands at
    /// `vim.notify`, as the takeover read it and as the channel reading
    /// re-reads it ([`crate::msg::Msg::NotifySinkRead`]), answering with
    /// the notices this reading takes off the toast stack.
    ///
    /// A reading that turns the session into a speaking one
    /// ([`Self::speaks_notices`]) stops painting every native notice
    /// already standing, and those lines were raised before any of this
    /// was knowable -- the user's notifier loads a whole config's sourcing
    /// after view's first notice can be raised. Dropping them silently
    /// would take a notice off the screen the user was reading, so they
    /// are handed to the notifier that is drawing now instead, in arrival
    /// order, and the caller sends each one. Only the crossing answers:
    /// a repeat reading of the same notifier says nothing, or the probe's
    /// re-read would tell the user everything a second time.
    #[must_use]
    pub(crate) fn set_foreign_notifier(&mut self, foreign: bool) -> Vec<String> {
        let spoke = self.speaks_notices();
        self.foreign_notifier = foreign;
        if spoke || !self.speaks_notices() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|entry| !self.paints(entry))
            .map(|entry| entry.content.iter().map(|(_, t)| t.as_str()).collect())
            .collect()
    }

    /// Whether view's own notices are spoken through the user's
    /// `vim.notify` rather than painted on the toast stack.
    ///
    /// Both halves are needed and neither is enough. A session that owns
    /// the messages surface draws every notice itself, whatever sits at
    /// `vim.notify`. A session that handed it back but has only nvim's own
    /// echo there has no float to collide with and a sink that turns a
    /// multi-line notice into a blocking hit-enter prompt at
    /// `cmdheight = 0`, so it keeps painting -- speaking is for the
    /// plugin notifier that is already drawing nvim's messages.
    #[must_use]
    pub fn speaks_notices(&self) -> bool {
        self.handed_back() && self.foreign_notifier
    }

    /// Whether `entry` reaches the toast stack at all.
    ///
    /// A session that speaks its notices ([`Self::speaks_notices`]) paints
    /// none of them: they went to the user's own `vim.notify`
    /// ([`crate::msg::RpcCall::Notify`]) and a toast beside that would be a
    /// second notifier on screen, drawn in the corner a notifier anchors
    /// its own float to. They stay in `entries` all the same -- that is the
    /// record `record_native_notice_once` reads to keep from telling the
    /// user's notifier the same thing twice, and nothing takes them off it,
    /// since a line view cannot retract from a notifier it does not own is
    /// worth saying once a session.
    ///
    /// A raised condition is the exception, and the reason the predicate is
    /// not simply "native": it says the engine is down or restarting, which
    /// is exactly when no `vim.notify` of view's can be delivered, so it is
    /// painted by view or it is not seen.
    fn paints(&self, entry: &MessageEntry) -> bool {
        !(self.speaks_notices() && entry.is_native() && !entry.is_condition())
    }

    /// Every entry the toast stack draws, in `entries` order.
    fn painted(&self) -> impl Iterator<Item = &MessageEntry> {
        self.entries.iter().filter(|e| self.paints(e))
    }

    /// The entry occupying the top slot of the toast stack -- the oldest
    /// entry still standing that takes a slot at all -- or `None` when
    /// nothing does.
    ///
    /// The dismissal timer belongs to this slot rather than to any particular
    /// notice, per the spec's motion rules and its `ext_messages` routing
    /// table: a notice that arrived behind others has not been read yet, and
    /// a timer started on arrival retires it before it was ever at the front.
    /// New toasts enter at the bottom, so the queue is arrival order and the
    /// head of it is what expires next.
    ///
    /// Three classes of entry are deliberately outside the queue. A
    /// persistent one (nvim's error/warning kinds, view's own
    /// `"native_sticky"`, a raised condition) is dismissed deliberately and
    /// never by a timer, so a sticky notice standing ahead of the stack
    /// would otherwise freeze every transient behind it for the rest of the
    /// session. An unanswered prompt's question is ended by its own answer.
    /// And a message the startup hold parked
    /// ([`crate::native::toast::Route::HistoryOnly`]) is not in `entries` at
    /// all, so it takes no slot by construction and takes one the moment the
    /// hold releases it onto the stack.
    #[must_use]
    pub fn top_slot(&self) -> Option<MessageId> {
        self.entries
            .iter()
            .filter(|e| self.paints(e))
            .find(|e| !e.outranks_transient())
            .map(MessageEntry::id)
    }

    /// Arms a dismissal timer for the top slot if it has changed hands since
    /// the last call, and reports the effect that does so.
    ///
    /// Idempotent, and meant to be called on every path that can add to or
    /// remove from the stack: an unchanged top slot answers `None`, so a
    /// second call after a message that touched no toast costs a comparison
    /// and arms nothing. At most one slot is *armed* at a time, which is what
    /// makes the promoted entry's timeout a full one rather than the
    /// remainder of a timer armed while it was still queued.
    ///
    /// Not the same as one timer being in flight. `Effect::ScheduleToastExpiry`
    /// has no cancellation, so when the armed entry leaves by any route other
    /// than its own expiry -- a keypress, an `msg_clear`, a sticky dismissal,
    /// a replace -- the successor is armed while the superseded thread is
    /// still sleeping. That is the condition the top-slot test in
    /// `Msg::ToastExpired` exists to survive: it is what makes the surviving
    /// timer's arrival a no-op instead of an unread notice retired early.
    pub(crate) fn arm_top_slot(&mut self) -> Option<crate::msg::Effect> {
        let top = self.top_slot();
        if top == self.armed_slot {
            return None;
        }
        self.armed_slot = top;
        self.armed_lines = top
            .and_then(|id| self.entries.iter().find(|e| e.id() == id))
            .map(|e| {
                let role = e.toast_role();
                e.lines()
                    .into_iter()
                    .map(|l| vec![Span::new(l, role)])
                    .collect()
            })
            .unwrap_or_default();
        let id = top?;
        // the bookkeeping above still runs while paused -- which entry holds
        // the slot keeps changing under a frozen stack, and `departed_toast`
        // and the unpause both read it -- but no timer is handed out
        if self.paused() {
            return None;
        }
        // the queue holds only entries `route` calls `Route::Transient`,
        // which is the one route that owns an idle timeout at all
        let after = crate::native::toast::timeout_for(crate::native::toast::Route::Transient)?;
        Some(crate::msg::Effect::ScheduleToastExpiry { id, after })
    }

    /// Whether the pause key, the windowed notification stream's own
    /// focus, an open picker, or any of them together are holding the toast
    /// stack open.
    ///
    /// Read by the painter as well as by the update loop: a freeze the user
    /// cannot see is indistinguishable from a stuck editor, so the top box
    /// carries a mark for as long as any is set.
    #[must_use]
    pub fn paused(&self) -> bool {
        self.paused || self.pane_held || self.cover_held
    }

    /// Flips the pause key.
    ///
    /// While [`Self::paused`] is on, `Self::arm_top_slot` hands out no
    /// dismissal timer and `Msg::ToastExpired` obeys none -- the one timer,
    /// held (spec 7.1, motion rule 5). The edge that takes `paused()` false
    /// forgets which slot was armed, which is what makes the next
    /// `Self::arm_top_slot` give the top slot a whole timeout, from the
    /// start: a notice paused mid-read has not been read yet.
    ///
    /// Only the timing is frozen. A motion already in flight plays to its
    /// end and new notices still arrive; nothing leaves on its own, since
    /// the slot timer is the only thing that retires a transient and this
    /// holds it. The deliberate exits -- an `msg_clear`, a sticky
    /// dismissal, a replace -- still apply.
    pub fn toggle_pause(&mut self) {
        let was_paused = self.paused();
        self.paused = !self.paused;
        self.after_pause_change(was_paused);
    }

    /// Sets whether the windowed notification stream's own pane holds the
    /// cursor, idempotent when the state already matches. Driven every fold
    /// from a focus comparison (`update::mod::update`) with no keypress
    /// behind it, so it is kept apart from the manual pause key's own
    /// `paused` field: entering the pane always holds the stack open and
    /// leaving it always drops that hold, but neither may stomp a standing
    /// manual pause the user set independently of where the cursor is.
    /// [`Self::paused`] answers the OR of the two.
    pub(crate) fn set_pane_held(&mut self, held: bool) {
        if self.pane_held == held {
            return;
        }
        let was_paused = self.paused();
        self.pane_held = held;
        self.after_pause_change(was_paused);
    }

    /// The armed-slot reset [`Self::toggle_pause`], [`Self::set_pane_held`]
    /// and [`Self::set_cover_held`] all owe [`Self::paused`]'s own falling
    /// edge: forgotten only when the OR of the reasons actually drops. An
    /// edge of one alone that another is still holding up forgets nothing.
    fn after_pause_change(&mut self, was_paused: bool) {
        if was_paused && !self.paused() {
            self.armed_slot = None;
        }
    }

    /// What the armed toast slot just lost, if it lost anything: the
    /// departing notice's lines and the box it vacated, or `None` when the
    /// stack ended this message the same size it started it.
    ///
    /// `entries_before` is the entry count taken ahead of the message, and
    /// it is what separates a departure from a replacement. nvim's
    /// progress-indicator convention overwrites the newest entry in place
    /// (`push`'s `replace_last`), which stamps a fresh id and so changes the
    /// top slot whenever that entry was the only one standing -- a search
    /// count updating itself would otherwise read as a dismissal and animate
    /// on every keystroke of the search. A departure shrinks the stack; a
    /// replacement does not.
    ///
    /// `slot_before` is [`Self::armed_visible_slot`] taken over the same
    /// pre-message stack, and it carries the other half of the answer: a
    /// notice the row budget was not showing has nothing to slide out of,
    /// and animating one would start the stack from a frame that was never
    /// on screen. The oldest transient is both the first the budget evicts
    /// and the first the slot queue arms, so the two meet on any stack
    /// taller than its terminal.
    ///
    /// Read before [`Self::arm_top_slot`] re-arms, which is what leaves the
    /// leaving entry's copy still in place to be read.
    #[must_use]
    pub(crate) fn departed_toast(
        &self,
        entries_before: usize,
        slot_before: Option<usize>,
    ) -> Option<(Vec<Vec<Span>>, usize)> {
        let armed = self.armed_slot?;
        let slot = slot_before?;
        if self.entries.len() >= entries_before || self.entries.iter().any(|e| e.id() == armed) {
            return None;
        }
        Some((self.armed_lines.clone(), slot))
    }

    /// Where the armed toast sits in the painted stack, counted over the
    /// boxes the row budget is actually showing, or `None` when it is
    /// showing none of it or nothing is armed.
    #[must_use]
    pub(crate) fn armed_visible_slot(&self, max_rows: usize, width: u16) -> Option<usize> {
        let armed = self.armed_slot?;
        let mut slot = 0;
        for (entry, shown) in self.painted().zip(self.keep_visible_in(max_rows, width)) {
            if entry.id() == armed {
                return shown.then_some(slot);
            }
            slot += usize::from(shown);
        }
        None
    }

    /// Whether the startup hold is still parking foreign transient
    /// messages. Read by [`EngineModel::record_message`] on every message,
    /// which is why it is a `Copy` enum read and nothing more.
    ///
    /// [`EngineModel::record_message`]: crate::model::EngineModel::record_message
    #[must_use]
    pub fn startup_hold(&self) -> crate::native::toast::StartupHold {
        self.startup_hold
    }

    /// The messages the startup hold is holding, oldest first. Never
    /// authoritative for anything painted -- `entries` is -- and here for
    /// the assertions that have to see the parking rather than infer it
    /// from an empty stack.
    #[must_use]
    pub fn held(&self) -> &[MessageEntry] {
        &self.held
    }

    /// Moves the entry `id` names out of the visible stack and into the
    /// held set: the second half of a `Route::HistoryOnly` record, run
    /// after [`EngineModel::record_message`] has already written it to
    /// scrollback, so no path through the hold can lose a message.
    ///
    /// Once the hold has collapsed nothing will ever release what it parks,
    /// so a message arriving then is dropped from the stack without being
    /// parked at all -- the scrollback record is the whole of what it gets,
    /// which is what the standing notice tells the user.
    ///
    /// `replace_last` is applied a second time, here, on the same terms
    /// [`Self::push`] applies it to the visible stack. It has to be: parking
    /// takes the entry off that stack, so the next line of a coalescing
    /// sequence finds nothing there to overwrite and appends instead, and a
    /// startup progress line that nvim coalesced into one toast would drain
    /// as one toast per step. The hold decides *when* a message is shown,
    /// never how many of it there are.
    ///
    /// [`EngineModel::record_message`]: crate::model::EngineModel::record_message
    pub(crate) fn hold(&mut self, id: MessageId, replace_last: bool) {
        let Some(index) = self.entries.iter().position(|e| e.id == id) else {
            return;
        };
        let entry = self.entries.remove(index);
        if self.startup_hold != crate::native::toast::StartupHold::Pending {
            return;
        }
        if replace_last {
            if let Some(last) = self
                .held
                .iter_mut()
                .rev()
                .find(|e| !e.condition && !e.is_native())
            {
                *last = entry;
                return;
            }
        }
        self.held.push(entry);
    }

    /// Resolves the startup hold, once, and reports whether anything the
    /// user can see changed.
    ///
    /// [`HoldOutcome::Release`](crate::native::toast::HoldOutcome::Release)
    /// drains the held set onto the stack in arrival order, where the top
    /// one is armed like any other arrival.
    ///
    /// [`HoldOutcome::Collapse`](crate::native::toast::HoldOutcome::Collapse)
    /// leaves the held set where it is -- in the history ring alone -- and
    /// keeps parking, so a late complaint from the same startup joins it
    /// rather than landing on top of the notice that explains it. The
    /// `Release` that later ends a collapsed hold discards the held set
    /// instead of draining it: the decision that it stays in the history was
    /// already taken, and re-raising it on the first keypress would restore
    /// the wall the notice replaced.
    ///
    /// A hold already `Off` answers `false` and changes nothing: the three
    /// triggers race each other by design and only the first is the
    /// decision.
    #[must_use]
    pub fn resolve_startup_hold(&mut self, outcome: crate::native::toast::HoldOutcome) -> bool {
        use crate::native::toast::{HoldOutcome, StartupHold};
        if self.startup_hold == StartupHold::Off {
            return false;
        }
        if outcome == HoldOutcome::Collapse {
            if self.startup_hold == StartupHold::Collapsed {
                return false;
            }
            self.startup_hold = StartupHold::Collapsed;
            return false;
        }
        let collapsed = self.startup_hold == StartupHold::Collapsed;
        self.startup_hold = StartupHold::Off;
        if collapsed {
            // a held channel was found and the notice on screen already says
            // where these went; releasing them onto the stack now would put
            // the wall of startup errors back up, one keypress late
            self.held.clear();
            return false;
        }
        if self.held.is_empty() {
            return false;
        }
        for entry in self.held.drain(..) {
            self.entries.push(entry);
        }
        true
    }

    /// Ends the hold the connection being replaced was parking under and
    /// opens a fresh one for its replacement, called from
    /// [`EngineModel::forget_overlays`] on the restart.
    ///
    /// A replacement is a launch: it sources the same config, and its
    /// plugins raise the same setup-time complaints in its first redraw
    /// batch, ahead of anything view could decide with -- so the hold has
    /// to be `Pending` again before that batch can arrive, and the restart
    /// is the one moment that is certain, with the dead engine torn down
    /// and the fresh one not yet spawned. The dead engine's hold ends the
    /// way its own deadline would have, since that deadline's expiry now
    /// carries a generation nothing answers to: what it parked under
    /// `Pending` is the last thing that connection said and drains onto
    /// the stack, and what it parked under `Collapsed` was already decided
    /// to stay in the history.
    ///
    /// | field | why |
    /// | --- | --- |
    /// | `startup_hold` | back to `Pending`: the replacement's first redraw batch is the one the hold exists to catch |
    /// | `held` | drained or discarded as the dead engine's deadline would have, never carried into a hold whose outcome a different engine's probe decides |
    /// | `entries`, `next_message_id`, `armed_slot`, `armed_lines`, `paused` | kept: the toast stack and the scrollback outlive the connection, and an id stamped once is never reissued |
    /// | `pane_held` | untouched here, but not stale: `update()`'s own focus comparison sets it fresh on the very next fold regardless of what a restart left standing |
    /// | `cover_held` | untouched here, and set fresh by `update()` from the overlay stack on the very next fold |
    /// | `handed_back` | kept: it is the session's `[native]` answer, and the replacement attaches with the same `ext_*` set |
    /// | `foreign_notifier` | cleared: it named a `vim.notify` inside a process that is gone, and a notice raised in the restart window would be spoken to it |
    /// | `now` (`Self::set_now`) | kept: it is the loop thread's wall clock and no fact about the dead connection, and the very next fold stamps it again regardless |
    /// | `utc_offset_secs` (`Self::set_utc_offset`) | kept: it is the host's own clock offset and no fact about the dead connection, and the very next fold sets it again regardless |
    ///
    /// [`EngineModel::forget_overlays`]: crate::model::EngineModel::forget_overlays
    pub(crate) fn forget_engine(&mut self) {
        // the restart marks the model dirty on either outcome of the attach
        // that follows, and `update()` arms the top slot on the next fold
        let _ = self.resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
        self.startup_hold = crate::native::toast::StartupHold::Pending;
        self.foreign_notifier = false;
    }

    /// Drops every message nvim showed, per `msg_clear`, and keeps every
    /// locally-synthesized one.
    ///
    /// `msg_clear` states that the messages *nvim* put up are over, which is
    /// a fact about nvim's own message state and says nothing about a line
    /// view raised itself. A native notice's lifetime belongs to the
    /// mechanism that raised it -- `Effect::ScheduleToastExpiry` for a
    /// one-shot notice, the condition itself for a raised condition -- and
    /// letting an unrelated engine redraw retract one is how a notice
    /// vanishes before it was ever read.
    ///
    /// The distinction is load-bearing for the notice a swap recovery shows:
    /// the redraw that takes nvim's recovery report off the buffer is
    /// answered with exactly this event, so a wholesale clear would erase the
    /// account of the recovery together with the report it was written to
    /// replace.
    pub fn clear(&mut self) {
        self.entries.retain(MessageEntry::is_native);
    }

    /// Appends a locally-originated notice -- never from nvim's own
    /// `msg_show` wire event -- through the same overlay `msg_show`
    /// populates, so a native warning (e.g. startup's pre-attach key ring
    /// dropping a keystroke) reaches the user through the one message
    /// surface that already exists rather than a parallel toast mechanism.
    /// `replace_last` behaves exactly as it does for `push`: pass `true` to
    /// update an in-place running count instead of stacking a new entry per
    /// occurrence.
    ///
    /// Crate-private on purpose: this only stamps and stores the entry, with
    /// none of `route`/`toast_history`/expiry-scheduling that every other
    /// native notice needs -- correct here solely because
    /// [`Self::set_native_condition`], the one remaining caller, decides
    /// persistence itself via the `condition` flag it sets right after this
    /// call, rather than through `route()`'s kind-based classification. A
    /// one-shot notice wants that classification, so it goes through
    /// [`crate::model::EngineModel::record_native_notice`] instead, which
    /// this method is not reachable around: there is no `pub` path to a
    /// `kind == "native"` entry from outside this module other than through
    /// it.
    pub(crate) fn push_native(&mut self, text: String, replace_last: bool) {
        self.push("native".to_string(), vec![(0, text)], replace_last);
    }

    /// Raises (`Some`) or retracts (`None`) the one locally-raised
    /// *condition* notice, through the same overlay as `push_native` and
    /// for the same reason: a native condition reaches the user over the
    /// message surface that already exists, never a second one built
    /// alongside it.
    ///
    /// A condition differs from `push_native`'s notice in lifetime, not in
    /// origin. `push_native` records that something happened, and the
    /// record stays true forever; a condition asserts that something *is
    /// true now* -- an engine that has stopped reading view's output, say --
    /// and must disappear by itself the moment it stops being true. At most
    /// one is ever shown, since a second simultaneous condition would need
    /// its own retraction and there is nothing to key one off. It is
    /// persistent while raised (see `MessageEntry::is_persistent`), so the
    /// keypresses that dismiss ordinary transient text leave it alone.
    ///
    /// It takes the stack's first slot, and `text` may hold several lines
    /// split on `\n`, each its own row of the one box.
    ///
    /// Idempotent, and cheap enough to call unconditionally on every loop
    /// pass: re-asserting the text already showing changes nothing and
    /// reports so. Returns whether the visible set changed, which is the
    /// caller's cue to repaint.
    #[must_use]
    pub fn set_native_condition(&mut self, text: Option<&str>) -> bool {
        let Some(text) = text else {
            let before = self.entries.len();
            self.entries.retain(|e| !e.condition);
            return self.entries.len() != before;
        };
        if let Some(raised) = self.entries.iter_mut().find(|e| e.condition) {
            let content = vec![(0, text.to_string())];
            assert_notice(&content);
            if raised.content == content {
                return false;
            }
            raised.set_content(content);
            return true;
        }
        // raised through `push_native` and marked afterwards: a condition
        // is a native notice in every respect but its lifetime, and one
        // construction site is what keeps it so
        self.push_native(text.to_string(), false);
        if let Some(mut raised) = self.entries.pop() {
            raised.condition = true;
            // the column's first slot, so the banner stands nearest the
            // corner whatever arrives behind it
            self.entries.insert(0, raised);
        }
        true
    }

    /// Drops the question an answered prompt was asking, so its box leaves
    /// with the prompt instead of lingering over the buffer as ordinary
    /// text.
    ///
    /// A question routes [`crate::native::toast::Route::Prompt`] and so owns
    /// no idle timer: this and an `msg_clear` are the only things that end
    /// one, which is why `route_key`'s fallback -- for a prompt nvim's own
    /// Lua answered without view forwarding the key -- calls it beside
    /// popping the overlay.
    #[must_use]
    pub fn dismiss_answered_prompt(&mut self) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| !e.is_prompt());
        self.entries.len() != before
    }

    /// Drops every standing error/warning entry -- the deliberate way out of
    /// a sticky toast. Returns whether anything was actually dropped, so the
    /// caller knows whether to mark the model dirty for a repaint.
    ///
    /// Deliberately a gesture of its own rather than anything incidental: an
    /// error dismissed by the next motion is an error the user never read.
    /// Stickiness is what makes an error legible; a way out is what keeps it
    /// from occluding the buffer forever once it has been.
    ///
    /// A raised condition (see [`Self::set_native_condition`]) survives: it
    /// asserts that something *is currently true*, so clearing it would
    /// state a falsehood until whoever raised it noticed and re-raised it.
    /// It is retracted by that raiser, when the condition ends.
    ///
    /// So does a notice carrying a family ([`MessageEntry::family`]): view
    /// raises those about a condition it went and observed, nothing
    /// re-raises one while the condition holds, and this gesture arrives
    /// while a launch's notice is still being read. Those answer to one
    /// rule of their own ([`Self::dismiss_read_sticky`]) -- any input at
    /// all, once the line has stood long enough to have been read -- so
    /// `<Esc>` does take them, a moment later than it takes an error and
    /// through the other door. The two populations partition the
    /// persistent entries with no overlap: nvim's wire errors carry no
    /// family.
    #[must_use]
    pub fn dismiss_sticky(&mut self) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|e| !e.is_persistent() || e.condition || e.family().is_some());
        self.entries.len() != before
    }

    /// `:View notifications dismiss`: takes down the newest entry on the
    /// stack, whatever its class -- transient toast, sticky notice, nvim's
    /// own wire message -- unlike [`Self::dismiss_sticky`], which only ever
    /// reaches the persistent ones. The transient slot goes down the same
    /// way when it is the newest, since it is an entry like any other here.
    ///
    /// A raised condition is excepted on [`Self::dismiss_sticky`]'s own
    /// terms: it states something that is still true, so a key that takes
    /// down the newest thing read cannot be the thing that un-states it.
    /// `update`'s own `arm_top_slot` call, run after every fold, re-arms the
    /// dismissal timer if the entry that left held the top slot.
    #[must_use]
    pub fn dismiss_newest(&mut self) -> bool {
        let Some(index) = self.entries.iter().rposition(|e| !e.condition) else {
            return false;
        };
        self.entries.remove(index);
        true
    }

    /// Drops every standing family notice that has already had its reading
    /// window -- the one way down those notices have, and the one every
    /// input takes.
    ///
    /// The window is what keeps this from being the bug it fixes: a notice
    /// wiped by whatever key the user happened to press next is a notice
    /// they never read, and view's own launch notice lands while they are
    /// still starting up. Any input arriving before the timer says
    /// otherwise -- `<Esc>` included, which is why that key is not a second
    /// rule here -- leaves it standing.
    ///
    /// nvim's wire errors are not this population. They carry no family,
    /// they are answered by `<Esc>` at once ([`Self::dismiss_sticky`]), and
    /// an error dismissed by the next motion is what that convention exists
    /// to prevent.
    #[must_use]
    pub fn dismiss_read_sticky(&mut self) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|e| !e.stood_its_window || e.family().is_none());
        self.entries.len() != before
    }

    /// Marks the sticky notice `id` as having stood its reading window,
    /// answering whether it named one that is still standing.
    ///
    /// Driven by the same idle timer a transient entry is retired on
    /// (`Msg::ToastExpired`), because it is the one clock a pure update
    /// loop has: this entry takes no toast slot, so nothing else would ever
    /// tell it how long it has been up.
    pub(crate) fn note_stood_its_window(&mut self, id: MessageId) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|e| e.id() == id) else {
            return false;
        };
        if !entry.is_persistent() || entry.condition || entry.family.is_none() {
            return false;
        }
        entry.stood_its_window = true;
        true
    }

    /// Every visible toast's lines in one flat list, box structure dropped:
    /// what the stack currently says, for a caller that asks that and not
    /// where any of it is drawn.
    ///
    /// `max_rows` is [`Self::visible_toasts_in`]' budget, frames included,
    /// with each notice on its own unwrapped lines. Nothing paints from
    /// this: `view-surface` builds its layers from `visible_toasts_in`
    /// directly, so the flattening reuses that selection and its eviction
    /// rule.
    ///
    /// Each returned line is one span in its entry's toast role: a toast
    /// has no per-segment structure to preserve, so one span is the whole
    /// row.
    #[must_use]
    pub fn visible_lines(&self, max_rows: usize) -> Vec<Vec<Span>> {
        self.visible_toasts_in(max_rows, u16::MAX)
            .into_iter()
            .flatten()
            .collect()
    }

    /// Which entries the row budget is showing in boxes `width` cells
    /// wide, in `entries` order, each entry costed at the rows its lines
    /// wrap to inside that width plus its frame.
    fn keep_visible_in(&self, max_rows: usize, width: u16) -> Vec<bool> {
        let costs: Vec<(u8, usize)> = self
            .painted()
            .map(|e| {
                let rows = e.wrapped(width).len();
                (e.eviction_rank(), rows.saturating_add(2))
            })
            .collect();
        Self::keep_costed(&costs, max_rows)
    }

    /// The eviction both budgets share.
    fn keep_costed(costs: &[(u8, usize)], max_rows: usize) -> Vec<bool> {
        let mut keep = keep_within(costs, max_rows);
        // a stack with no room for even one framed box shows the newest
        // notice of the highest rank clipped: a truncated line still says
        // something happened, an empty screen says the message was never
        // raised
        if !keep.iter().any(|k| *k) {
            let shown = costs
                .iter()
                .enumerate()
                .max_by_key(|(at, (rank, _))| (*rank, *at))
                .map(|(at, _)| at);
            if let Some(slot) = shown.and_then(|at| keep.get_mut(at)) {
                *slot = true;
            }
        }
        keep
    }

    /// The toast boxes visible in a column `max_rows` tall and `width`
    /// cells wide, oldest first: one box per entry, holding that entry's
    /// own physical lines (its content split on its own embedded newlines)
    /// wrapped to fit inside the box's frame, and costing the rows they
    /// wrap to plus the two rows of the frame drawn around them.
    ///
    /// One box per entry is what lets the top slot's notice leave to the
    /// side while the ones under it slide up: two boxes moving in different
    /// directions are two rects.
    ///
    /// Eviction is `keep_within`'s: an error, a warning or an unanswered
    /// question stays up however many messages arrive after it, and only
    /// when those alone overflow the stack does eviction reach them, oldest
    /// first. A single box too tall for the whole stack is still shown and
    /// the caller clips it, so a truncated notice is what the person sees.
    #[must_use]
    pub fn visible_toasts_in(&self, max_rows: usize, width: u16) -> Vec<Vec<Vec<Span>>> {
        self.painted()
            .zip(self.keep_visible_in(max_rows, width))
            .filter(|(_, shown)| *shown)
            .map(|(e, _)| {
                let role = e.toast_role();
                e.wrapped(width)
                    .iter()
                    .map(|l| vec![Span::new(l.clone(), role)])
                    .collect()
            })
            .collect()
    }

    /// The rows the boxes [`Self::visible_toasts_in`] shows take together,
    /// frames included.
    pub(crate) fn shown_rows(&self, max_rows: usize, width: u16) -> usize {
        self.painted()
            .zip(self.keep_visible_in(max_rows, width))
            .filter(|(_, shown)| *shown)
            .map(|(e, _)| e.wrapped(width).len().saturating_add(2))
            .sum()
    }

    /// Wraps every entry for a column `width` cells wide, once: an entry
    /// already wrapped at this width with this text keeps its rows.
    pub(crate) fn rewrap(&mut self, width: u16) {
        for entry in &mut self.entries {
            entry.rewrap(width);
        }
    }
}

/// `lines` wrapped to the inside of a toast box `width` cells wide: at the
/// last space that fits, and at the cell where a word is wider than the
/// box. A line keeps at least one row, so an empty line stays a row.
#[must_use]
pub fn wrap_toast(lines: &[String], width: u16) -> Vec<String> {
    let inside = usize::from(width.saturating_sub(2)).max(1);
    lines
        .iter()
        .flat_map(|line| crate::native::text::wrap_line(line, inside))
        .collect()
}

/// Whether `entry` is a standing one-shot native notice whose first line
/// starts with `prefix`. A raised condition never counts: its lifetime
/// belongs to [`Messages::set_native_condition`] rather than to whatever
/// raised the notice beside it.
pub(super) fn is_standing_native_notice(entry: &MessageEntry, prefix: &str) -> bool {
    entry.is_native()
        && !entry.is_condition()
        && entry
            .content()
            .first()
            .is_some_and(|(_, line)| line.starts_with(prefix))
}

mod cover_hold;

/// Holds view's own notice to the shape `view_core::voice::editor` grades,
/// in a debug build: the one place a notice enters what a person sees.
#[cfg_attr(not(debug_assertions), allow(unused_variables))]
fn assert_notice(content: &[(u64, String)]) {
    #[cfg(debug_assertions)]
    crate::voice::assert_editor(
        &content
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<String>(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(boxes: &[Vec<Vec<Span>>]) -> Vec<Vec<String>> {
        boxes
            .iter()
            .map(|lines| {
                lines
                    .iter()
                    .map(|spans| spans.iter().map(|s| s.text.as_str()).collect())
                    .collect()
            })
            .collect()
    }

    /// A native notice the user's own notifier speaks takes no box, so the
    /// armed toast standing behind it is counted from the first box the
    /// stack draws.
    #[test]
    fn the_armed_toast_is_found_behind_a_notice_the_stack_does_not_draw() {
        let mut messages = Messages {
            handed_back: true,
            ..Messages::default()
        };
        let _ = messages.set_foreign_notifier(true);
        messages.push_native("Spoken.".to_string(), false);
        messages.push("echomsg".to_string(), vec![(0, "shown".into())], false);
        let _ = messages.arm_top_slot();
        assert!(messages.armed_slot.is_some(), "the drawn toast is armed");
        assert_eq!(messages.armed_visible_slot(20, 40), Some(0));
    }

    /// A condition whose text is edited in place wraps its new text at the
    /// width its old text was already wrapped to.
    #[test]
    fn an_edited_condition_is_wrapped_from_its_new_text() {
        let mut messages = Messages::default();
        let _ = messages.set_native_condition(Some("Short."));
        messages.rewrap(14);
        let _ = messages.set_native_condition(Some("Written to the file you opened."));
        messages.rewrap(14);
        let condition = messages.entries.iter().find(|e| e.condition);
        assert_eq!(
            condition.map(|e| e.wrapped(14).into_owned()),
            Some(vec![
                "Written to".to_string(),
                "the file you".into(),
                "opened.".into()
            ])
        );
    }

    /// The wrap cache is emptied by `set_content` alone, so an entry's text
    /// stays private to this module and every other crate reads it through
    /// `content()`.
    #[test]
    fn an_entrys_text_is_written_only_through_set_content() {
        let fields = include_str!("messages.rs")
            .split("pub struct MessageEntry {")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .unwrap_or_default();
        assert!(
            fields
                .lines()
                .any(|line| line.trim() == "content: Vec<(u64, String)>,"),
            "`MessageEntry::content` is a private field: {fields}"
        );
    }

    /// A notice longer than the column breaks at the last space that fits,
    /// a word wider than the box breaks at the cell, every row fits inside
    /// the frame, and the budget pays for the rows the wrap produced: the
    /// 4-row wrapped box and the 3-row short one do not fit in 6 rows
    /// together, where their unwrapped lines would.
    #[test]
    fn a_notice_wider_than_the_column_wraps_and_is_budgeted_at_its_wrapped_height() {
        let mut messages = Messages::default();
        messages.push(
            "echomsg".to_string(),
            vec![(0, "written to the file you opened".into())],
            false,
        );
        messages.push("echomsg".to_string(), vec![(0, "ok".into())], false);
        let width = 14;
        let boxes = messages.visible_toasts_in(8, width);
        assert_eq!(
            texts(&boxes),
            vec![
                vec![
                    "written to".to_string(),
                    "the file you".into(),
                    "opened".into()
                ],
                vec!["ok".to_string()],
            ]
        );
        for line in boxes.iter().flatten() {
            let text: String = line.iter().map(|s| s.text.as_str()).collect();
            assert!(
                crate::native::text::text_width(&text) <= width - 2,
                "{text:?} does not fit inside a {width}-wide box"
            );
        }
        assert_eq!(
            texts(&messages.visible_toasts_in(7, width)),
            vec![vec!["ok".to_string()]],
            "the wrapped box costs its three rows plus the frame"
        );
        assert_eq!(messages.visible_toasts_in(7, u16::MAX).len(), 2);

        assert_eq!(
            wrap_toast(&["abcdefghijkl".to_string()], 7),
            vec!["abcde", "fghij", "kl"],
            "a word wider than the box breaks at the cell"
        );
        assert_eq!(wrap_toast(&[String::new()], 7), vec![""]);
    }

    /// Every toast's rows carry the level of the notice they belong to,
    /// read off nvim's message kind, and the text of every level but the
    /// raised condition's paints plain. The error and warn kinds are
    /// exactly the ones that stand until dismissed.
    #[test]
    fn a_toast_carries_the_level_of_its_message_kind() {
        let cases = [
            ("emsg", NoticeLevel::Error),
            ("echoerr", NoticeLevel::Error),
            ("lua_error", NoticeLevel::Error),
            ("rpc_error", NoticeLevel::Error),
            ("shell_err", NoticeLevel::Error),
            ("wmsg", NoticeLevel::Warn),
            ("native_sticky", NoticeLevel::Warn),
            ("echomsg", NoticeLevel::Info),
            ("native", NoticeLevel::Info),
            ("", NoticeLevel::Info),
            ("verbose", NoticeLevel::Hint),
        ];
        for (kind, level) in cases {
            let mut messages = Messages::default();
            messages.push(kind.to_string(), vec![(0, "X.".into())], false);
            let boxes = messages.visible_toasts_in(8, 40);
            let role = boxes[0][0][0].role;
            assert_eq!(role.notice_level(), level, "{kind:?}");
            assert_eq!(role.chrome_group(), None, "{kind:?} paints plain text");
            assert_eq!(
                MessageEntry::is_persistent_kind(kind),
                matches!(level, NoticeLevel::Error | NoticeLevel::Warn),
                "{kind:?} persistence"
            );
        }
        assert_eq!(StyleRole::Warning.notice_level(), NoticeLevel::Warn);
    }
}
