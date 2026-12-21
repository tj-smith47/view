//! The line a `<CR>` submits, and what nvim tells view about it after: the
//! report that the line has run, and a prompt the line stopped at. Both
//! are forgotten when the engine is replaced.

use super::{names_view, Armed, Line, State, SubmitHold, Typed, WordEnd};
use crate::events::UiEvent;
use crate::model::Model;
use crate::msg::Msg;

/// How many characters of a submitted line nvim's report carries and a
/// command hold compares. A line longer than this is matched on these
/// alone, and a pasted line of any length costs one bounded message.
pub const LINE_REPORT_CHARS: usize = 256;

/// How many lines whose hold ended unreported are kept, so that their
/// late reports are told apart from the line a hold waits for.
const TIMED_OUT_KEPT: usize = 4;

/// The modes nvim reads a `:` in as text, opening no command line.
pub(super) const TYPES_TEXT: [&str; 3] = ["insert", "replace", "terminal"];

/// The `msg_show` kinds nvim asks a question in that waits for a key: a
/// `confirm()` dialog, the swap file's ATTENTION dialog, an `:s///c`
/// question.
const PROMPT_KINDS: [&str; 2] = ["confirm", "confirm_sub"];

/// Whether nvim's report of `reported` is the report of `armed`, compared
/// on the characters the report carries.
pub(super) fn same_line(armed: &str, reported: &str) -> bool {
    armed
        .chars()
        .take(LINE_REPORT_CHARS)
        .eq(reported.chars().take(LINE_REPORT_CHARS))
}

/// Whether `event` shows a prompt nvim waits at for an answer: a command
/// line carrying a prompt (`input()`, a dialog's choices) or a question of
/// a `PROMPT_KINDS` kind.
#[must_use]
pub fn shows_a_prompt(event: &UiEvent) -> bool {
    match event {
        UiEvent::CmdlineShow { prompt, .. } => !prompt.is_empty(),
        UiEvent::MsgShow { kind, .. } => PROMPT_KINDS.contains(&kind.as_str()),
        _ => false,
    }
}

/// A line whose hold ended at its bound or a prompt before nvim reported
/// it.
#[derive(Debug, Clone)]
pub(super) struct Unreported {
    pub(super) line: String,
    /// The line's place among the lines a hold armed, counted from the
    /// session's first.
    seq: u64,
}

impl SubmitHold {
    /// Notes nvim's report of `line`, which is the report of the oldest
    /// timed-out line of its text, else of the armed line where it is that
    /// line's. nvim reports lines in the order they were submitted, so the
    /// timed-out lines armed before the line it reports are forgotten with
    /// it: their reports have come or never will.
    ///
    /// A report naming a view command that matches no line by its text,
    /// while a command hold stands and an older line is owed, is the
    /// oldest owed line's, whose text nvim expanded, and is spent alone.
    pub(crate) fn note_line_reported(&mut self, line: &str) {
        let reported = match self.timed_out.iter().find(|old| same_line(&old.line, line)) {
            Some(old) => old.seq,
            None if same_line(&self.armed_line, line) && !self.armed_line.is_empty() => {
                self.lines_armed
            }
            None if matches!(self.held, Some((Armed::Command, _))) && names_view(line) => {
                if self.evicted > 0 {
                    self.evicted = self.evicted.saturating_sub(1);
                    return;
                }
                match self.timed_out.pop_front() {
                    Some(_) => return,
                    None => self.lines_armed,
                }
            }
            None => return,
        };
        self.timed_out.retain(|old| old.seq > reported);
        self.evicted = 0;
    }

    /// Whether a line kept unreported is owed a report, which nvim sends
    /// ahead of any newer line's.
    pub(super) fn owes_unreported(&self) -> bool {
        self.evicted > 0 || !self.timed_out.is_empty()
    }

    /// Notes nvim's answer to the registration a bound sent once the lines
    /// up to the `armed`-th had armed: the report had been cleared, or no
    /// line was left waiting to report, so none of those lines is reported
    /// after it. A line kept for a report that was lost on the way is
    /// dropped here, one bound after it was kept, which no later line of
    /// its text has to wait out.
    pub(crate) fn note_report_restored(&mut self, armed: u64) {
        self.timed_out.retain(|old| old.seq > armed);
        self.evicted = 0;
    }

    /// Forgets every line the replaced engine owed a report, since only
    /// that engine could send one.
    pub(crate) fn note_engine_replaced(&mut self) {
        self.timed_out.clear();
        self.evicted = 0;
        self.armed_line.clear();
        self.armed_unshown = false;
        self.entering = None;
        self.leaves_answered = self.leaves_sent;
        self.leaving = false;
    }

    /// Forgets what view read of the keys the replaced engine was sent,
    /// for an engine being replaced. A new editor starts with no command
    /// line, and one the session reattaches to shows the line it still
    /// holds in the first redraw after the attach, which
    /// `note_line_shown` reads as a line nvim holds.
    ///
    /// | field | how it is taken down |
    /// | --- | --- |
    /// | `typed`, `states`, `opened` | dropped here: no key the replacement reads was typed into that line |
    /// | `unhidden`, `end_unsent`, `ended_at` | dropped here: only the replaced engine owed those hides |
    /// | `flushed` | dropped here, so the replacement's first redraw is read as the one that shows a line it already holds |
    /// | `recent`, `argument_of`, `log` | dropped here ([`Self::forget_argument`]): the replacement never read the key that owed an argument or began a mapping |
    /// | `unsettled`, `doubt`, `sent`, `last_key`, `unanswered` | dropped here: no key sent to the replacement is in flight |
    /// | `sent_apart`, `key_alone` | kept: read only beside `sent` and `last_key`, and set again with them |
    /// | `answered`, `mode_reported`, `mode_answers` | kept: stamps older than any key the replacement is sent, so they answer none of its keys |
    /// | `held`, `deferred` | kept: the person's keys, released when [`Msg::EngineAttached`] ends the hold, or a replacement hold ends behind the replacement's `VimEnter` |
    /// | `armed_line`, `armed_unshown`, `timed_out`, `evicted`, `entering`, `leaves_answered`, `leaving` | dropped at the attach (`note_engine_replaced`): only the replaced engine owed those reports and answers |
    /// | `sequence` | dropped at teardown by `forget_native_windows`, the keys handed back to the focus |
    /// | `leave_unflushed` | cleared at the replacement's first flush |
    /// | `releasing` | kept: true only inside a release, which an engine replacement never runs within |
    /// | `generation`, `sequence_generation`, `lines_armed`, `leaves_sent`, `leave_owed`, `hand_off_leave` | kept: counters that outstanding timers, requests and answers are matched against, which only rise |
    /// | `invoke_keys`, `user_keys`, `user_longest`, `cmdline_maps`, `longest_lhs`, `timeoutlen`, `timeout_off` | kept: the user's config, until the replacement reports its own |
    pub fn forget_engine(&mut self) {
        self.set_typed(None);
        self.unhidden = 0;
        self.end_unsent = false;
        self.ended_at = None;
        self.flushed = false;
        self.forget_argument();
        self.unsettled = false;
        self.doubt = false;
        self.sent = None;
        self.last_key = None;
        self.unanswered = 0;
    }

    /// Notes a flush from the engine, after which a line it shows is one
    /// a key view saw opened.
    pub(crate) fn note_flush(&mut self) {
        self.flushed = true;
    }

    /// Whether `line` is the report of a timed-out line by its text.
    pub(super) fn reports_timed_out(&self, line: &str) -> bool {
        self.timed_out.iter().any(|old| same_line(&old.line, line))
    }
}

/// Notes what `msg` says of the lines owed a report, and returns how many
/// lines a command hold had armed when `msg` is the bound of a hold a
/// `:View` line armed, which nvim has not reported by then. An engine
/// replaced owes nothing, and nvim's answer that the report had been
/// cleared drops the lines it names.
///
/// The line is kept so its late report ends no newer hold, and so is a
/// line whose hold `msg` ends at a prompt, which nvim may report once the
/// prompt is answered. A line still running at its bound (`:make`,
/// `:!cmd`) reports later, and one whose report a config cleared
/// (`:autocmd! view_line_ran`) never does, so the bound puts the
/// registration back, which a running line does not notice. The count
/// rides the registration, which answers with it where the report had
/// been cleared or no line is left waiting to report
/// (`SubmitHold::note_report_restored`).
#[must_use]
pub fn note_line_msg(model: &mut Model, msg: &Msg) -> Option<u64> {
    super::replace::note_replacement(model, msg);
    let hold = &mut model.submit_hold;
    match msg {
        Msg::EngineAttached => hold.note_engine_replaced(),
        Msg::LineReportRestored { armed } => hold.note_report_restored(*armed),
        _ => {}
    }
    if super::replace::probes(hold, msg) {
        return Some(hold.lines_armed);
    }
    if !hold.waits_on_line() {
        return None;
    }
    let bounds =
        matches!(msg, Msg::SubmitHoldExpired { generation } if *generation == hold.generation);
    let prompted = matches!(msg, Msg::Redraw(events) if events.iter().any(shows_a_prompt));
    if bounds || prompted {
        hold.keep_unreported();
    }
    bounds.then_some(hold.lines_armed)
}

impl SubmitHold {
    /// Whether the standing hold waits for nvim's report of its line. A
    /// replacement waits on a line only where one was typed.
    fn waits_on_line(&self) -> bool {
        match self.held {
            Some((Armed::Command, _)) => true,
            Some((armed, _)) => armed.reports() && !self.armed_line.is_empty(),
            None => false,
        }
    }

    /// Keeps the line the standing hold waits for among the lines owed a
    /// report, for a hold ending before nvim reported it.
    fn keep_unreported(&mut self) {
        if self.timed_out.len() == TIMED_OUT_KEPT {
            self.timed_out.pop_front();
            self.evicted = self.evicted.saturating_add(1);
        }
        self.timed_out.push_back(Unreported {
            line: std::mem::take(&mut self.armed_line),
            seq: self.lines_armed,
        });
    }

    /// Ends the standing hold ahead of an answer to a question of view's
    /// own that a painted frame showed, handing back what it kept, which
    /// was typed before the box. A line it waits on is kept as owed a
    /// report, which may still come once the question is answered.
    pub(crate) fn end_for_painted_question(&mut self) -> Vec<Msg> {
        if self.waits_on_line() {
            self.keep_unreported();
        }
        self.take_held()
    }
}

/// Whether nvim showing `shown` is showing keys still in flight: a text
/// `states` records, or what the user's mappings made of one.
pub(super) fn in_flight(states: &[State], shown: &str) -> bool {
    states
        .iter()
        .any(|state| state.typed == shown || state.mapped.as_deref() == Some(shown))
}

/// The line a `<CR>` submits, read from the engine's last `cmdline_show`
/// of it, and from the keys view sent where the engine has shown none or
/// is showing a text those keys gave the line on the way (`states`), since
/// the keys after it are still in flight. `None` where view knows neither.
///
/// A `cnoremap` or a `cabbrev` can give a line a text its keys never
/// spelled. The engine's line shows a mapping's text once nvim has read
/// its keys, and the user's command-line mappings and abbreviations expand
/// the keys it has not read yet. An abbreviation that ends the line is
/// expanded by the `<CR>` itself, after nvim's last show of the line.
pub(super) fn submitted_line(
    model: &Model,
    opened: bool,
    typed: Option<&Typed>,
    states: &[State],
) -> Option<String> {
    let hold = &model.submit_hold;
    let shown = model
        .engine
        .cmdline
        .as_ref()
        .filter(|line| line.firstc == ":")
        .map(|line| {
            line.content
                .iter()
                .map(|(_, s)| s.as_str())
                .collect::<String>()
        });
    let from_shown = |shown: &str| {
        hold.expand_abbreviation(Line::typed(shown), WordEnd::Submit)
            .text
    };
    match (typed, shown) {
        (Some(Typed::Known(_)), Some(shown)) if opened && !in_flight(states, &shown) => {
            Some(from_shown(&shown))
        }
        (Some(Typed::Known(text)), _) => Some(hold.expand_typed(text, true).text),
        (_, shown) => shown.map(|shown| from_shown(&shown)),
    }
}
