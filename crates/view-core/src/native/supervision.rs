//! The busy/interrupt/restart affordance's own state.
//!
//! Pure and headless-testable: nothing here owns an RPC handle, reads a
//! clock, or knows that a connection exists. What reaches this module is a
//! verdict somebody else folded and a duration somebody else measured, and
//! what leaves it is the notice text, the modal's contents, and the choice
//! a keystroke resolved to.
//!
//! # What the affordance claims, and what it must not
//!
//! Two failures with two recoveries, never one blurred into the other. An
//! engine that has stopped answering may still be working through something
//! that finishes; a connection that has closed never will. The notices below
//! are worded to that distinction and to nothing beyond it: an engine that
//! has gone quiet is reported as quiet, not as crashed, because the verdict
//! behind it measures unresponsiveness as observed from the loop thread and
//! a loop that stalled for its own reasons reads the same way (see
//! `view_engine::heartbeat`'s "What a verdict measures").

use std::time::Duration;

use crate::msg::{EngineLeave, ExitInfo};
use crate::native::views::PromptView;

/// How long a wedge must persist before the sticky banner escalates into the
/// interrupt/restart modal.
///
/// The banner raises the moment a wedge is seen; this is the second, longer
/// patience the modal is worth. Thirty seconds is long enough that the
/// operations which legitimately hold an editor -- a large plugin's
/// synchronous startup hook, a `:%s/.../.../ge` over a huge buffer -- run to
/// completion without a modal interrupting a user for something that was
/// always going to finish, and short enough that a genuine hang is not
/// something to sit through. It buys patience for a condition that may
/// resolve itself, which is why [`WedgeKind::Dead`] does not spend it.
pub const ENGINE_BUSY_MODAL_THRESHOLD: Duration = Duration::from_secs(30);

/// How often a visible readout changes, and so how often a loop showing one
/// has something new to paint.
///
/// The whole point of an elapsed readout is that it moves: a user looking at
/// a frozen `(41s)` learns nothing about whether the wait is still going.
/// Nothing else wakes a loop while the engine is quiet -- that is what being
/// quiet means -- so this is the cadence a wedged session has to ask for,
/// and it is asked for only while a wedge is on screen.
pub const READOUT_RESOLUTION: Duration = Duration::from_secs(1);

/// How long after an interrupt the modal starts saying the engine has not
/// reacted to it.
///
/// Long enough that a working interrupt is never reported as a failed one:
/// an engine aborted by `<C-c>` is observed to be alive again by the next
/// liveness probe that gets an answer, and the probe cadence -- not the
/// abort, which is immediate -- is what bounds how soon that can happen.
/// Kept comfortably above that cadence rather than tied to it, since this
/// crate holds no engine constant (see this module's own doc on what
/// reaches it).
pub const INTERRUPT_REACTION_WINDOW: Duration = Duration::from_secs(5);

/// The keystroke [`SupervisionChoice::Interrupt`] sends, in nvim's own
/// notation, and equally the key that picks it: the modal names the key a
/// user would already have reached for at a frozen editor, and picking the
/// choice is that key arriving at nvim.
///
/// Live-verified against the pinned engine rather than assumed (see
/// `crates/view/tests/supervision_live.rs`): fed through `nvim_input`, this
/// aborts an engine stuck inside a Vimscript loop, whose break-check pumps
/// the event loop and so sees the queued input. It does not reach an engine
/// inside a synchronous Lua loop, which pumps nothing and answers neither
/// this nor the liveness probe -- that wedge's only recovery is
/// [`SupervisionChoice::Restart`], which is why the modal lists the two
/// side by side and why an interrupt that lands on the wedge it cannot
/// reach says so ([`EngineBusyState::note_interrupt`]) instead of leaving a
/// user pressing it again. A third live-verified fact: nvim discards its
/// unread typeahead when the interrupt lands, so keys still queued through
/// `nvim_input` at that moment are lost by nvim itself -- identically with
/// or without the modal on screen.
pub const INTERRUPT_NOTATION: &str = "<C-c>";

/// The key that picks [`SupervisionChoice::Restart`].
///
/// No key means "restart the editor" to nvim, so this one is chosen by the
/// other half of the rule [`SupervisionChoice::key`] states: a key nobody
/// types by reflex at an editor that is merely slow. Function keys are
/// unbound in a stock nvim and are not on the path of any editing gesture,
/// which the printable keys, `<CR>`, `<Tab>`, `<Space>`, `<BS>` and the
/// arrows all are.
pub const RESTART_NOTATION: &str = "<F5>";

/// The key that picks [`SupervisionChoice::Quit`], offered only for a
/// connection that has closed. Nothing this key could collide with is
/// reachable there: no keystroke arrives at an engine that is gone.
pub const QUIT_NOTATION: &str = "<C-q>";

/// How long the current wedge has been continuously observed.
///
/// Stamped by the runtime and carried in, never measured here: `view-core`
/// holds no clock, and a threshold compared against a duration the caller
/// supplies keeps the escalation rule provable without one. Two readings
/// that render the same are the same as far as a repaint is concerned, which
/// is what [`readout`](Self::readout) exists to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct SinceStamp(Duration);

impl SinceStamp {
    /// A stamp for a wedge observed for `elapsed`.
    #[must_use]
    pub const fn new(elapsed: Duration) -> Self {
        Self(elapsed)
    }

    /// The full duration this stamp carries.
    #[must_use]
    pub const fn elapsed(self) -> Duration {
        self.0
    }

    /// The whole seconds a readout shows. Coarser than
    /// [`elapsed`](Self::elapsed) on purpose: the modal prints seconds, so
    /// two stamps agreeing here would repaint the same frame.
    ///
    /// A loop that wants the readout to actually count must look again at
    /// least once per [`READOUT_RESOLUTION`], since a wedged engine sends
    /// nothing that would otherwise wake it.
    #[must_use]
    pub const fn readout(self) -> u64 {
        self.0.as_secs()
    }

    /// Whether the wedge has lasted long enough to escalate the banner into
    /// the modal.
    #[must_use]
    pub fn past_modal_threshold(self) -> bool {
        self.0 >= ENGINE_BUSY_MODAL_THRESHOLD
    }
}

/// Which half of the engine connection has stopped, as folded from the two
/// watches that read it.
///
/// Three verdicts rather than one "engine broken", because the recoveries
/// differ: two of them may resolve on their own and one never will.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WedgeKind {
    /// The connection is open and draining, and the engine has answered no
    /// liveness probe for longer than the threshold.
    ReadSide,
    /// The engine has stopped reading view's output, so keystrokes are
    /// queueing behind a write that cannot complete.
    WriteSide,
    /// The connection itself is closed. Nothing can be sent to this engine
    /// and nothing more will arrive from it.
    ///
    /// Raised only for an engine that died -- never for one that stopped
    /// because it was told to. What makes it reachable at all is that the
    /// loop now routes a stopped engine through supervision instead of
    /// straight to a quit, what makes that routing honest is the restart
    /// behind [`SupervisionChoice::Restart`], and what keeps it from
    /// respawning an editor its user just closed is
    /// [`SupervisionState::note_engine_leave`].
    Dead,
}

impl WedgeKind {
    /// The modal's account of this wedge, which its message opens with.
    ///
    /// Worded to the observation the verdict behind it is made of, never to
    /// a diagnosis of who is at fault. The read-side verdict in particular
    /// covers two failures that look identical from here -- an engine that
    /// has stopped answering, and a view loop too stalled to fold the
    /// answers it was given -- and the one thing true of both is that no
    /// reply has been seen. Only [`Dead`](Self::Dead) has observed anything
    /// about the engine itself, and it says only that the connection ended.
    #[must_use]
    pub const fn notice(self) -> &'static str {
        match self {
            Self::ReadSide => "This session has not seen a reply from the editor.",
            Self::WriteSide => "Keystrokes are queued, because the editor has stopped reading what this session sends.",
            Self::Dead => "The connection to the editor has closed, and no further input reaches it.",
        }
    }

    /// The words the banner's first line opens with, ahead of the elapsed
    /// seconds.
    #[must_use]
    pub const fn banner_lead(self) -> &'static str {
        match self {
            Self::ReadSide => "The editor is silent for",
            Self::WriteSide => "The editor has read no key for",
            Self::Dead => "The editor has been gone for",
        }
    }

    /// How long the engine had been quiet by the time this wedge was
    /// declared: the threshold the verdict waits out. A closed connection is
    /// declared the moment it closes.
    ///
    /// The engine's own thresholds are pinned equal to these by its tests.
    #[must_use]
    pub const fn quiet_before_verdict(self) -> Duration {
        match self {
            Self::ReadSide | Self::WriteSide => Duration::from_secs(10),
            Self::Dead => Duration::ZERO,
        }
    }

    /// The whole seconds the engine has been quiet, `since` being the time
    /// since the verdict: a lower bound on the wait the user has sat
    /// through, short by at most one probe interval.
    #[must_use]
    pub const fn quiet_readout(self, since: SinceStamp) -> u64 {
        self.quiet_before_verdict()
            .saturating_add(since.elapsed())
            .as_secs()
    }

    /// The banner's two lines: how long the engine has been quiet, then the
    /// keys that answer it.
    #[must_use]
    pub fn banner(self, since: SinceStamp) -> [String; 2] {
        [
            format!("{} {}s.", self.banner_lead(), self.quiet_readout(since)),
            self.banner_keys(),
        ]
    }

    /// The banner's second line, the keys that answer this wedge.
    ///
    /// Restart leads the keys because it is the one that answers every
    /// wedge. The rest are this wedge's own choices, less the dismissal,
    /// since the banner stands for as long as the wedge does.
    #[must_use]
    pub fn banner_keys(self) -> String {
        let keys: Vec<String> = std::iter::once(SupervisionChoice::Restart)
            .chain(self.choices().into_iter().filter(|choice| {
                !matches!(
                    choice,
                    SupervisionChoice::Restart | SupervisionChoice::Dismiss
                )
            }))
            .map(|choice| format!("{} {}", choice.key(), choice.verb()))
            .collect();
        keys.join("   ")
    }

    /// The modal's title for this wedge.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::ReadSide | Self::WriteSide => "Engine busy",
            Self::Dead => "Engine gone",
        }
    }

    /// Whether the banner escalates into the modal on the same observation
    /// that raised it, spending no patience first.
    ///
    /// True only for [`Dead`](Self::Dead). The threshold exists to give a
    /// possibly self-resolving condition room to resolve; a closed
    /// connection is never going to, so waiting would only delay the one
    /// recovery that exists.
    #[must_use]
    pub const fn escalates_immediately(self) -> bool {
        matches!(self, Self::Dead)
    }

    /// The choices the modal offers for this wedge, in the order it lists
    /// them.
    ///
    /// [`SupervisionChoice::Interrupt`] is absent for [`Dead`](Self::Dead):
    /// no input path survives a closed connection, so offering it would
    /// present a button that cannot do anything. It is the *first* choice
    /// for both open-connection wedges, because it is the recovery that
    /// keeps the session -- a restart costs whatever nvim's swap file did
    /// not hold, and an engine that is merely busy may well answer.
    ///
    /// [`SupervisionChoice::Dismiss`] is absent for [`Dead`](Self::Dead),
    /// and [`SupervisionChoice::Quit`] appears only there. Dismissing an
    /// annunciator leaves the condition it announced alone, which is a real
    /// choice for a wedge that may resolve itself and no choice at all for a
    /// connection that has closed: no keystroke reaches the engine
    /// afterwards, including the ones that would quit it, so a dismissed
    /// dead-engine modal would be an editor with no way out. The two things
    /// that genuinely remain are bringing an engine back and leaving.
    #[must_use]
    pub fn choices(self) -> Vec<SupervisionChoice> {
        match self {
            Self::ReadSide | Self::WriteSide => vec![
                SupervisionChoice::Interrupt,
                SupervisionChoice::Restart,
                SupervisionChoice::Dismiss,
            ],
            Self::Dead => vec![SupervisionChoice::Restart, SupervisionChoice::Quit],
        }
    }

    /// Whether the user can put this wedge's modal away and leave the
    /// condition running, which is what makes a modal offered once and never
    /// again the right behaviour for it.
    ///
    /// False for [`Dead`](Self::Dead), and that is the whole reason this
    /// exists. A dead-engine modal leaves the screen only by being answered:
    /// `Quit` ends the session and `Restart` asks for a replacement, so a
    /// modal that is gone while the connection is still closed means the
    /// replacement did not arrive. Suppressing the second offer there would
    /// leave a user holding a dead engine with nothing on screen to act on
    /// and no keystroke that reaches anything -- an editor with no way out.
    #[must_use]
    pub fn dismissible(self) -> bool {
        self.choices().contains(&SupervisionChoice::Dismiss)
    }
}

/// What the user chose on the interrupt/restart modal.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisionChoice {
    /// Send the engine an interrupt and leave it running.
    Interrupt,
    /// Tear the engine down and bring a fresh one up, recovering whatever
    /// nvim's own swap file held.
    Restart,
    /// Close the modal and leave the condition alone.
    Dismiss,
    /// End the session, for a connection nothing can be sent to any more.
    Quit,
}

impl SupervisionChoice {
    /// The key that picks this choice, in nvim's own notation.
    ///
    /// Constrained by the modal taking no focus: the key that picks a choice
    /// still reaches the engine as ordinary input, so a listed choice may
    /// only bind a key whose meaning to nvim is the thing the choice does,
    /// or one no user types by reflex. A bare printable key would fail both
    /// halves -- typing `i` at an editor that is merely slow means "insert",
    /// and answering it with an abort would destroy the operation the user
    /// was waiting out.
    ///
    /// The first half is what [`Interrupt`](Self::Interrupt) and
    /// [`Dismiss`](Self::Dismiss) satisfy: each sends nvim the very key that
    /// means what the choice does. The second is what
    /// [`Restart`](Self::Restart) has to satisfy instead, since no keystroke
    /// means "restart the editor" to nvim -- and being bracketed is not
    /// enough on its own, because `<CR>`, `<Tab>`, `<Space>`, `<BS>` and the
    /// arrows are all bracketed *and* reflexive (see
    /// [`RESTART_NOTATION`]).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Interrupt => INTERRUPT_NOTATION,
            Self::Restart => RESTART_NOTATION,
            Self::Dismiss => "<Esc>",
            Self::Quit => QUIT_NOTATION,
        }
    }

    /// This choice's row in the modal, key included, so the label a user
    /// reads and the key they press come from the same place.
    #[must_use]
    pub fn label(self) -> String {
        let name = match self {
            Self::Interrupt => "Interrupt",
            Self::Restart => "Restart",
            Self::Dismiss => "Dismiss",
            Self::Quit => "Quit view",
        };
        format!("[{}] {name}", self.key())
    }

    /// The word the banner prints beside this choice's key.
    #[must_use]
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::Restart => "restart",
            Self::Dismiss => "dismiss",
            Self::Quit => "quit",
        }
    }
}

/// The interrupt/restart modal's state: which wedge opened it and how long
/// that wedge had lasted when the runtime last stamped it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineBusyState {
    /// How long the wedge has been observed, refreshed as the runtime keeps
    /// reading it, for the modal's own readout -- never for a timing
    /// decision made here.
    pub since: SinceStamp,
    /// Which failure this modal is offering recovery from.
    pub kind: WedgeKind,
    /// How far into the wedge an interrupt was sent, if one was.
    ///
    /// The whole state behind [`interrupt_unanswered`](Self::interrupt_unanswered):
    /// this modal is closed the moment the wedge clears, so a modal still
    /// holding this stamp some time later is itself the evidence that the
    /// interrupt changed nothing.
    interrupted: Option<SinceStamp>,
}

impl EngineBusyState {
    /// The modal for `kind`, opened after `since` of it.
    #[must_use]
    pub const fn new(kind: WedgeKind, since: SinceStamp) -> Self {
        Self {
            since,
            kind,
            interrupted: None,
        }
    }

    /// Records that the user sent an interrupt `at` this point in the wedge.
    ///
    /// Keeps the first: a user pressing `<C-c>` three times has sent three
    /// interrupts to an engine that reacted to none of them, and the honest
    /// reading of how long that has been true anchors on the first one.
    pub fn note_interrupt(&mut self, at: SinceStamp) {
        self.interrupted.get_or_insert(at);
    }

    /// Whether an interrupt has now gone long enough without the wedge
    /// clearing that saying so is a statement about the engine rather than
    /// about a reply still in flight (see [`INTERRUPT_REACTION_WINDOW`]).
    #[must_use]
    pub fn interrupt_unanswered(&self) -> bool {
        self.interrupted.is_some_and(|sent| {
            self.since.elapsed().saturating_sub(sent.elapsed()) >= INTERRUPT_REACTION_WINDOW
        })
    }

    /// The choices this modal offers, which is [`WedgeKind::choices`] for
    /// the wedge that opened it.
    #[must_use]
    pub fn choices(&self) -> Vec<SupervisionChoice> {
        self.kind.choices()
    }

    /// Whether this modal offers `choice` at all. A choice the wedge does
    /// not offer is not merely unlabelled: its key resolves to nothing, so
    /// pressing it cannot act.
    #[must_use]
    pub fn offers(&self, choice: SupervisionChoice) -> bool {
        self.choices().contains(&choice)
    }

    /// The choice `notation` picks, or `None` for a key this modal does not
    /// answer to.
    #[must_use]
    pub fn choose(&self, notation: &str) -> Option<SupervisionChoice> {
        self.choices()
            .into_iter()
            .find(|choice| choice.key() == notation)
    }

    /// What this modal puts on screen.
    ///
    /// Rendered through [`PromptView`] rather than a shape of its own: a
    /// titled box with a message and a fixed list of answers is exactly what
    /// a confirm prompt already is, and a second view type carrying the same
    /// four fields would be two layouts free to drift apart.
    #[must_use]
    pub fn view(&self) -> PromptView {
        PromptView::new(self.kind.title(), self.message()).with_choices(
            self.choices()
                .into_iter()
                .map(SupervisionChoice::label)
                .collect(),
        )
    }

    /// The modal's message line: what is wrong, for how long it has been
    /// wrong, and -- once an interrupt has gone unanswered for longer than
    /// a reply could still be in flight -- that the interrupt did not
    /// reach it either.
    ///
    /// That last clause is the one thing this modal can say about a
    /// synchronous Lua wedge, which swallows `<C-c>` silently: without it a
    /// user presses the interrupt, sees the same frozen screen and the same
    /// readout, and has no way to tell a key that did nothing from a key
    /// that never arrived.
    #[must_use]
    pub fn message(&self) -> String {
        let notice = self.kind.notice();
        let base = format!(
            "{} ({}s).",
            notice.strip_suffix('.').unwrap_or(notice),
            self.kind.quiet_readout(self.since)
        );
        match self.interrupted {
            Some(sent) if self.interrupt_unanswered() => format!(
                "{base} Interrupt sent {}s ago; nothing has answered since.",
                self.since.readout().saturating_sub(sent.readout())
            ),
            _ => base,
        }
    }
}

/// Where a reconnect sequence has got to, as the runtime that schedules it
/// reports it: the attempt now owed, and the cap it is counted against.
///
/// Carried rather than computed here for the same reason [`SinceStamp`] is:
/// the waits between attempts are wall-clock, this module holds no clock,
/// and the transport that decides how long to wait is not this module's
/// business either. What is this module's business is what the banner says
/// while that is going on, and what happens when the attempts run out.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectProgress {
    /// The attempt now owed, counted from one. Past
    /// [`max_attempts`](Self::max_attempts) it names no attempt at all: the
    /// sequence is over (see [`exhausted`](Self::exhausted)).
    pub attempt: u32,
    /// How many attempts the sequence is allowed in total.
    pub max_attempts: u32,
}

impl ReconnectProgress {
    /// A sequence on `attempt` of `max_attempts`.
    #[must_use]
    pub const fn new(attempt: u32, max_attempts: u32) -> Self {
        Self {
            attempt,
            max_attempts,
        }
    }

    /// Whether every allowed attempt has been spent, so nothing further is
    /// owed automatically and the failure belongs to the user.
    #[must_use]
    pub const fn exhausted(self) -> bool {
        self.attempt > self.max_attempts
    }

    /// The banner's two lines while attempts remain, the attempt it is on
    /// and then [`WedgeKind::Dead`]'s keys, and `None` once they do not. An
    /// exhausted sequence has nothing left to announce that the closed
    /// connection's own banner does not already say.
    ///
    /// Deliberately cause-neutral. A remote editor crashing and a network
    /// connection dropping reach view as the identical signal, ordinary
    /// read-side EOF, so naming either one would be a diagnosis nothing
    /// here observed; the recovery is the same sequence either way.
    #[must_use]
    pub fn notice(self) -> Option<String> {
        (!self.exhausted()).then(|| {
            format!(
                "The connection was lost. Reconnecting ({}/{}).\n{}",
                self.attempt,
                self.max_attempts,
                WedgeKind::Dead.banner_keys()
            )
        })
    }
}

/// The notice `:View session detach` raises in a session that is not
/// detachable.
pub const SESSION_NOT_DETACHABLE_NOTICE: &str =
    "This session is not detachable. Start it with view --detachable.";

/// The notice a typed `:detach` raises in a session that is not
/// detachable, once view has reattached to the same engine.
pub const NOT_DETACHABLE_NOTICE: &str =
    "This session is not detachable, so it stayed attached. Start it with view --detachable.";

/// The notice a typed `:detach` raises on a platform where view cannot
/// attach to a running engine, once the engine has been restarted.
pub const DETACH_UNAVAILABLE_NOTICE: &str =
    "Detaching is not available on Windows yet, so this session restarted the editor.";

/// The notice a typed `:connect` or `:connect!` raises on a platform where
/// view cannot attach to a running engine, once the engine has been
/// restarted.
pub const CONNECT_UNAVAILABLE_NOTICE: &str =
    "Connecting to another server is not available on Windows yet.";

/// The notice raised once the engine has been restarted where view could
/// not stop the server a `:restart` started: the stop outlived its bound,
/// or could not be run.
pub const RESTARTED_SERVER_LEFT_NOTICE: &str =
    "The restarted editor could not be stopped, and it may still be running.";

/// The notice a typed `:detach` raises in a session on another host that is
/// not detachable, once the engine has been restarted.
pub const FAR_DETACH_NOTICE: &str = "This session is not detachable, so it restarted the editor. \
     Start it with view --detachable.";

/// The notice a typed `:connect` or `:connect!` raises in a session on
/// another host that is not detachable, once the engine has been restarted.
pub const FAR_CONNECT_RESTARTED_NOTICE: &str =
    "The command :connect reaches a socket on this host, and this session runs on another, \
     so it restarted the editor.";

/// The notice raised once the engine has been restarted where view could
/// not stop the far server a `:detach` or a `:connect` left.
pub const LEFT_SERVER_RUNNING_NOTICE: &str =
    "The editor this session left could not be stopped, and it may still be running.";

/// The notice a `:connect` raises about the engine it left: still running
/// and stopped when view exits, or gone, with the names of the files whose
/// unsaved text went with it (`unsaved`, read before the switch).
#[must_use]
pub fn connect_notice(old_exited: bool, unsaved: &[String]) -> String {
    match (old_exited, unsaved) {
        (false, _) => "The previous editor stops when this session exits.".to_owned(),
        (true, []) => "The previous editor quit.".to_owned(),
        (true, names) => format!(
            "The previous editor quit and discarded the unsaved text of {}.",
            names.join(", ")
        ),
    }
}

/// The notice a `:connect` typed in the detachable session `name` raises
/// about the session's own engine, which keeps running.
#[must_use]
pub fn connect_session_notice(name: &str) -> String {
    format!("Session '{name}' keeps running. :detach brings you back to it.")
}

/// The notice a `:connect` raises when nothing answered at `addr` and view
/// went back to the engine it left.
#[must_use]
pub fn connect_unanswered_notice(addr: &str) -> String {
    format!("No editor answered at {addr}, so this session went back to the editor it left.")
}

/// The line view prints after the terminal is restored about an editor a
/// `:connect` left, which view stopped at `addr` holding unsaved text in
/// the files `unsaved`.
#[must_use]
pub fn left_engine_stopped_line(addr: &str, unsaved: &[String]) -> String {
    format!(
        "the editor this session left at {addr} was stopped, and its unsaved text is in swap files: {}",
        unsaved.join(", ")
    )
}

/// The opening every [`restart_unanswered_notice`] shares, which a later
/// attempt's notice replaces the earlier one by.
pub const RESTART_UNANSWERED_FAMILY: &str = "The restarted editor does not answer yet. ";

/// The notice a restart's reattach raises while the restarted editor does
/// not answer yet, before attempt `attempt` of `max`.
#[must_use]
pub fn restart_unanswered_notice(attempt: u32, max: u32) -> String {
    format!("{RESTART_UNANSWERED_FAMILY}Reconnecting ({attempt}/{max}).")
}

/// The notice a reattach that failed raises: why, and whether the session
/// restarts the engine from its swap files (`recovers`) or ends.
#[must_use]
pub fn reattach_failed_notice(why: &str, recovers: bool) -> String {
    if recovers {
        format!("Reattaching failed ({why}), so the editor restarts from its swap files.")
    } else {
        format!("Reattaching to the restarted editor failed ({why}).")
    }
}

/// What a session says once its replacement engine has replayed the swap
/// files of the buffers `names` on the user's behalf, naming each.
///
/// A recovery view performed silently is a recovery the user cannot trust:
/// the buffer comes back holding text the file on disk does not have, and
/// nothing on screen says where that text came from. The engine's own
/// multi-line report would have said it, but view answers the swap prompt
/// before nvim can ask (see `view-engine`'s `SWAP_RECOVERY_CHUNK`) and then
/// redraws that report away, so this line is the only account of it the user
/// ever gets.
///
/// Says what came back, not what nvim did to bring it back: "swap file" is
/// nvim's own vocabulary and belongs in the engine, while the fact the user
/// needs is that the buffer holds unsaved work again.
///
/// An empty `names` is not a recovery to announce, and this returns `None`
/// for it.
#[must_use]
pub fn swap_recovery_notice(names: &[String]) -> Option<String> {
    (!names.is_empty()).then(|| format!("Unsaved changes recovered for {}.", names.join(", ")))
}

/// What a session says for the files `names`, each of which has a swap file
/// with unsaved text that no save of the file removes.
///
/// `None` for an empty `names`.
#[must_use]
pub fn swap_recovery_kept_notice(names: &[String]) -> Option<String> {
    (!names.is_empty()).then(|| {
        format!(
            "Unsaved text of {} is still in a swap file. \
             To open it, save the buffer and see `:help recovery`.",
            names.join(", ")
        )
    })
}

/// What a session says when the recovery it asked its replacement engine for
/// did not happen, `error` being the engine's own account of why and
/// `buffer_empty` what the reading found in the buffer it was left with.
///
/// The user is owed this one more than they are owed the success line. A
/// failed `-r` can leave an empty buffer where their file's contents should
/// be, and that buffer looks like an ordinary empty file: writing it
/// truncates the file on disk. So the empty wording names the state rather
/// than the mechanism.
///
/// It is worded off the reading and never off the error, because the two
/// failures do not leave the same screen: a swap file that cannot be found
/// empties the buffer, while one that cannot be read leaves the contents
/// from disk sitting there. Telling a user their intact text is gone is a
/// worse lie than the one the notice exists to prevent, so the second wording
/// claims nothing about the buffer at all. Both carry the engine's error
/// verbatim rather than paraphrasing an error view did not raise.
#[must_use]
pub fn swap_recovery_failure_notice(error: &str, buffer_empty: bool) -> String {
    if buffer_empty {
        format!(
            "Swap recovery failed and this buffer is empty. {}",
            ended(error)
        )
    } else {
        format!("Swap recovery failed. {}", ended(error))
    }
}

/// What a session says when the recovery finished but the engine reported
/// errors along the way.
///
/// Not the failure wording, because it did not fail: `E312` means the buffer
/// holds recovered content with the lines the recovery could not read marked
/// `???`, and `E311` means the recovery stopped partway with what it had.
/// Calling either a failure sends a user looking for work that is in front of
/// them; saying nothing sends them away from damage they are looking at. The
/// engine's own error carries the detail -- `E312` names the `???` marker
/// itself -- so this says only that the buffer is not whole.
#[must_use]
pub fn swap_recovery_damage_notice(error: &str) -> String {
    format!(
        "Swap recovery finished with errors. {} Check the buffer.",
        ended(error)
    )
}

/// What a session says when the recovery worked and the engine warned about
/// it anyway, `names` being the buffers that came back with work in them.
///
/// One warning reaches this today and it is the ordinary crash: `E308` says
/// the file on disk changed after the swap was written, which is exactly what
/// a branch switch, a formatter or a second writer leaves behind while the
/// session was gone. The recovery itself went through, so this is the success
/// line rather than an alarm -- but it carries the warning, because the risk
/// it names is answered by the next write and not by reading the line: a user
/// who saves over a file that moved underneath their swap loses whatever
/// moved it.
#[must_use]
pub fn swap_recovery_warning_notice(names: &[String], error: &str) -> String {
    match swap_recovery_notice(names) {
        Some(recovered) => format!("{recovered} {}", ended(error)),
        None => format!("Swap recovery finished with a warning. {}", ended(error)),
    }
}

/// `text` closed with a full stop when it does not end on one already.
fn ended(text: &str) -> String {
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// What one swap-family error says about the recovery that raised it.
///
/// The engine records an error only when the recovery itself raised it (see
/// `view-engine`'s `SWAP_RECOVERY_CHUNK`), so provenance is settled by the time
/// one arrives here and the only question left is what it means. That is a
/// property of the code alone, which is why it is decided here rather than in
/// the expression that reads it.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapOutcome {
    /// Nothing usable came back: the buffer holds the file from disk, or
    /// nothing at all.
    Failed,
    /// Content came back damaged -- recovered, with the parts that could not
    /// be read missing or marked.
    Damaged,
    /// The recovery went through and the engine warned about it.
    Warned,
}

/// Which [`SwapOutcome`] `error` describes, read off the engine's own error
/// code.
///
/// Enumerated against the pinned engine: `E308` is a warning printed by a
/// recovery that completed, `E311`/`E312` are the two half-successes
/// (interrupted, and completed with unreadable lines marked `???`), and every
/// other swap-file code in the family the engine records means the work did
/// not come back. An unrecognized code reads as a failure, which is the
/// direction that keeps nvim's own error on screen rather than redrawing it
/// away.
#[must_use]
pub fn swap_error_outcome(error: &str) -> SwapOutcome {
    match error.split(':').next() {
        Some("E308") => SwapOutcome::Warned,
        Some("E311" | "E312") => SwapOutcome::Damaged,
        _ => SwapOutcome::Failed,
    }
}

/// How many times one session recovers a dead engine without asking before
/// it starts asking.
///
/// Automatic recovery answers the failure it was built for -- an engine that
/// dies once -- and cannot answer an engine that dies every time it starts,
/// which is what a broken plugin or a corrupt swap file produces. A session
/// that has already spent this many silent recoveries has evidence the
/// automatic half is not working, so the next death raises the modal and
/// lets the user decide instead of restarting forever behind their back.
pub const AUTOMATIC_RECOVERY_ATTEMPTS: u32 = 3;

/// What a stopped engine's leave means for the session
/// ([`SupervisionState::note_engine_leave`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StopVerdict {
    /// A death: the restart and backoff path.
    Recover,
    /// The person quit: view exits.
    Quit,
    /// The engine detached from view and keeps running.
    Detached,
    /// view left a detachable session, whose server keeps running: view
    /// exits cleanly.
    Left,
    /// The engine restarted itself on a new server at this address.
    Restart(String),
    /// The engine named a server to continue on, at `addr`; `quit_announced`
    /// says the old server announced its own quit as well.
    Connect { addr: String, quit_announced: bool },
}

impl StopVerdict {
    /// Whether the session goes to the restart path: every stop but one
    /// that carries an announced quit.
    #[must_use]
    pub fn recovers(&self) -> bool {
        match self {
            Self::Recover | Self::Detached => true,
            Self::Connect { quit_announced, .. } => !quit_announced,
            Self::Quit | Self::Left | Self::Restart(_) => false,
        }
    }
}

/// Supervision's per-session settings and its memory of the current wedge
/// episode.
///
/// The episode memory is what keeps a dismissed modal dismissed: the banner
/// keeps re-asserting for as long as the condition holds, so an escalation
/// rule with no memory would re-open the modal on the very next observation
/// after a user closed it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisionState {
    /// Whether a connection observed dead is respawned without asking. When
    /// `false`, view surfaces the condition and waits for the modal's own
    /// [`SupervisionChoice::Restart`]; the manual choice works either way.
    pub auto_restart: bool,
    /// The wedge the user has already been offered a choice for, if any.
    offered: Option<WedgeKind>,
    /// How many times this session has already recovered without asking.
    /// Never reset: the count is evidence about the session, not about the
    /// episode (see [`AUTOMATIC_RECOVERY_ATTEMPTS`]).
    recovered: u32,
    /// What the engine's own exit reported, when anything did, so a user who
    /// answers a dead engine with [`SupervisionChoice::Quit`] leaves with
    /// the status nvim actually exited with rather than an invented one.
    exit_code: Option<i32>,
    /// The reconnect sequence the runtime currently has scheduled for this
    /// dead connection, or `None` when it has none.
    reconnect: Option<ReconnectProgress>,
    /// Which swap-recovery probe this session is still willing to hear back
    /// from. Bumped per probe, not per connection: a connection is asked
    /// twice and only the later answer is worth acting on.
    swap_probe: u64,
    /// The recovery notice the current connection has already put on screen,
    /// so being asked twice does not say the same thing twice.
    swap_notice: Option<String>,
    /// The wedge the banner stands for, or `None` while the engine answers.
    wedge: Option<WedgeKind>,
    /// The full paths of the files a restart's dead engine held unsaved
    /// changes in, kept until the replacement's final swap reading says which
    /// of them came back.
    unsaved: Vec<String>,
    /// What a detach leaves running, `None` for a default session.
    session: Option<DetachTarget>,
    /// The line printed on the shell once the terminal is restored.
    exit_note: Option<String>,
}

/// The server a detach leaves running, as the shell line names it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DetachTarget {
    /// A detachable session, by name.
    Session(String),
    /// An editor reached by its socket path.
    Socket(String),
}

impl DetachTarget {
    /// The line the shell is shown once view has left this server running.
    /// Its command is quoted for a POSIX shell: a detachable session and a
    /// socket connection exist on unix alone, so no Windows shell reads it.
    fn detached_note(&self) -> String {
        match self {
            Self::Session(name) => format!(
                "detached from session '{name}'; reattach with view --connect {}",
                crate::path::shell_word(name)
            ),
            Self::Socket(path) => format!(
                "detached from {path}; reattach with view --connect {}",
                crate::path::shell_word(path)
            ),
        }
    }

    /// The line the shell is shown once view has exited from a restarted
    /// editor it could not attach to, which still waits for one.
    fn waiting_note(&self) -> String {
        let (Self::Session(at) | Self::Socket(at)) = self;
        format!(
            "the restarted editor is still running; reattach with view --connect {}",
            crate::path::shell_word(at)
        )
    }
}

impl Default for SupervisionState {
    /// Automatic recovery on, no episode offered yet, nothing recovered and
    /// no exit observed.
    fn default() -> Self {
        Self {
            auto_restart: true,
            offered: None,
            recovered: 0,
            exit_code: None,
            reconnect: None,
            swap_probe: 0,
            swap_notice: None,
            wedge: None,
            unsaved: Vec::new(),
            session: None,
            exit_note: None,
        }
    }
}

impl SupervisionState {
    /// Marks this view as running the detachable session `name`, whose
    /// server keeps running when view detaches from it.
    pub fn mark_detachable(&mut self, name: String) {
        self.session = Some(DetachTarget::Session(name));
    }

    /// Marks this view as attached to the editor listening on `path`, a
    /// server it did not start, which keeps running when view detaches
    /// from it.
    pub fn mark_connected_socket(&mut self, path: String) {
        self.session = Some(DetachTarget::Socket(path));
    }

    /// Forgets the server a detach would leave running, once it has quit
    /// while view stays on another editor: a detach is then a default
    /// session's, and a restart starts no session.
    pub fn session_ended(&mut self) {
        self.session = None;
    }

    /// Owes the shell the line a detach prints, unless a line is owed
    /// already: view leaves the server running as it exits from another
    /// editor.
    pub fn note_left_running(&mut self) {
        if self.exit_note.is_none() {
            self.exit_note = self.session.as_ref().map(DetachTarget::detached_note);
        }
    }

    /// Owes the shell the line that says how to reattach to a restarted
    /// editor view could not attach to: by the session's name, else by
    /// `socket`, the path it listens on, when it is on this host.
    pub fn note_restart_waiting(&mut self, socket: Option<String>) {
        let target = self.session.clone().or(socket.map(DetachTarget::Socket));
        self.exit_note = target.as_ref().map(DetachTarget::waiting_note);
    }

    /// Owes the shell the line that says what became of a restarted editor
    /// on `host` that no attach reached and no name reaches: stopped, or
    /// still waiting at `waiting`, the path it listens on there.
    pub fn note_far_restart(&mut self, waiting: Option<&str>, host: &str) {
        self.exit_note = Some(match waiting {
            None => format!("the restarted editor on {host} was stopped before it opened a file"),
            Some(at) => format!(
                "the restarted editor still waits on {host} at {}",
                crate::path::shell_word(at)
            ),
        });
    }

    /// The name of the detachable session this view runs, or the socket
    /// path of the server it was attached to by path; `None` for a default
    /// session.
    #[must_use]
    pub fn detachable_session(&self) -> Option<&str> {
        match self.session.as_ref()? {
            DetachTarget::Session(name) => Some(name),
            DetachTarget::Socket(path) => Some(path),
        }
    }

    /// The line owed to the shell once the terminal is restored, clearing
    /// it.
    pub fn take_exit_note(&mut self) -> Option<String> {
        self.exit_note.take()
    }

    /// Records the files a restart's dead engine held unsaved changes in, read
    /// off the session's buffer list before the restart forgets it.
    pub fn note_restart_unsaved(&mut self, paths: Vec<String>) {
        self.unsaved = paths;
    }

    /// The files [`Self::note_restart_unsaved`] recorded, clearing the record.
    pub fn take_restart_unsaved(&mut self) -> Vec<String> {
        std::mem::take(&mut self.unsaved)
    }

    /// Claims a probe generation for a connection that has just attached,
    /// and forgets what the connection before it reported.
    pub fn begin_swap_probe(&mut self) -> u64 {
        self.swap_notice = None;
        self.renew_swap_probe()
    }

    /// Claims a probe generation for the connection already running, asked
    /// again now that it has finished starting.
    ///
    /// Keeps what it has already reported: this is the same engine being
    /// asked a second time, not a new one.
    pub fn renew_swap_probe(&mut self) -> u64 {
        self.swap_probe = self.swap_probe.wrapping_add(1);
        self.swap_probe
    }

    /// The generation a swap-recovery reading must carry to still be worth
    /// acting on.
    ///
    /// Two things go stale here. A restart hands the replacement engine's
    /// pump the same sink the dead engine wrote into, so a reading produced
    /// before the cutover can be folded after it; and one connection is
    /// asked twice, so its earlier answer is superseded the moment the later
    /// question is put.
    #[must_use]
    pub fn swap_probe_generation(&self) -> u64 {
        self.swap_probe
    }

    /// Records that the current connection's recovery raised `notice`, and
    /// answers whether that is news -- `false` once the same line has already
    /// been put on screen for this connection.
    ///
    /// Compared by the wording rather than by the error behind it, because a
    /// connection asked twice can answer the second time with more than it
    /// knew the first: the same error alongside a recovery count it had not
    /// finished when it was first asked words a different, truer line.
    pub fn note_swap_notice(&mut self, notice: &str) -> bool {
        if self.swap_notice.as_deref() == Some(notice) {
            return false;
        }
        self.swap_notice = Some(notice.to_string());
        true
    }

    /// Whether the modal has already been offered for `kind` in the current
    /// episode.
    #[must_use]
    pub fn already_offered(&self, kind: WedgeKind) -> bool {
        self.offered == Some(kind)
    }

    /// Records that the modal has been opened for `kind`.
    pub fn note_offered(&mut self, kind: WedgeKind) {
        self.offered = Some(kind);
    }

    /// The wedge standing now, the one the banner names.
    #[must_use]
    pub fn wedge(&self) -> Option<WedgeKind> {
        self.wedge
    }

    /// Records the wedge the latest reading saw, `None` for an engine that
    /// answered.
    pub fn note_wedge(&mut self, wedge: Option<WedgeKind>) {
        self.wedge = wedge;
    }

    /// Forgets the episode, so a later wedge escalates on its own terms.
    /// Leaves the recovery count alone, which is what makes it a bound on
    /// the session rather than on one outage.
    pub fn forget_episode(&mut self) {
        self.offered = None;
    }

    /// Whether a dead engine is recovered without asking, right now: the
    /// user's own switch, and the bound on how often this session may act
    /// on it.
    #[must_use]
    pub fn recovers_unattended(&self) -> bool {
        self.auto_restart && self.recovered < AUTOMATIC_RECOVERY_ATTEMPTS
    }

    /// Records one recovery this session performed without asking.
    pub fn note_unattended_recovery(&mut self) {
        self.recovered = self.recovered.saturating_add(1);
    }

    /// Records what the engine's stop reported, and turns how the engine
    /// left into what the session does next.
    ///
    /// nvim exiting on its own terms is the ordinary way a view session
    /// ends: `:q`, `:qa` and `:cq 3` all reach this seam looking exactly
    /// like the process stopping, because that is what they are. Recovering
    /// from one of those would respawn the editor the user had just closed,
    /// so the session ends only on a leave that carries an announced quit
    /// ([`StopVerdict::recovers`]): nvim's own `VimLeavePre`, relayed over
    /// the connection before it closed. Every ordinary exit path announces;
    /// nothing killed can.
    ///
    /// An exit *status* cannot carry this. A signal death is only reported
    /// as one on Unix, so a predicate resting on it leaves supervision inert
    /// on Windows, and nvim ending with `exit(1)` because its own config
    /// threw is announced and reads as the exit it is, where a status-based
    /// reading had to guess between that and `:cq 1`.
    ///
    /// The announcement outranks the signal. The one thing that sends a
    /// signal to an engine mid-exit is view's own shutdown backstop,
    /// expiring on a leave the config made slow, and reading view's own kill
    /// as the engine's death respawns the editor the user just closed, on
    /// top of a swap file the announced exit had already cleaned up. An
    /// engine a stranger's `kill` reached after `VimLeavePre` had already
    /// committed the exit reads as a session end for the same reason; the
    /// exit status still travels in [`ExitInfo`] to whoever prints it.
    #[must_use]
    pub fn note_engine_leave(&mut self, exit: ExitInfo, leave: EngineLeave) -> StopVerdict {
        self.exit_code = exit.code;
        match leave {
            EngineLeave::Unannounced => {
                // the editor at the path is gone, and the engine a recovery
                // spawns is view's own
                if matches!(self.session, Some(DetachTarget::Socket(_))) {
                    self.session = None;
                }
                StopVerdict::Recover
            }
            EngineLeave::Quit => StopVerdict::Quit,
            EngineLeave::Detached => match &self.session {
                Some(target) => {
                    self.exit_code = Some(0);
                    self.exit_note = Some(target.detached_note());
                    StopVerdict::Left
                }
                None => StopVerdict::Detached,
            },
            EngineLeave::Restarting { listen } => StopVerdict::Restart(listen),
            EngineLeave::Connecting {
                addr,
                quit_announced,
            } => StopVerdict::Connect {
                addr,
                quit_announced,
            },
        }
    }

    /// The reconnect sequence currently scheduled for this connection, if
    /// one is.
    #[must_use]
    pub fn reconnect(&self) -> Option<ReconnectProgress> {
        self.reconnect
    }

    /// Records where the runtime's reconnect sequence has got to, answering
    /// whether that changed anything a frame would show.
    ///
    /// The runtime owns the schedule and this owns what is said about it, so
    /// this is written on every pass that reads one rather than only on the
    /// transition -- the same shape the banner itself is re-asserted in.
    pub fn note_reconnect(&mut self, progress: Option<ReconnectProgress>) -> bool {
        let changed = self.reconnect != progress;
        self.reconnect = progress;
        changed
    }

    /// The status view leaves with when a user answers a dead engine by
    /// quitting: nvim's own, or failure when nvim never reported one -- the
    /// same reading `Msg::EngineDown` has always applied.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        self.exit_code.unwrap_or(1)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// Every swap-family error the engine can hand over, sorted by what it
    /// says happened to the user's work rather than by how alarming it looks.
    ///
    /// The two half-successes and the one warning are the whole reason this
    /// exists: a recovery that completed with `???` markers, or one that
    /// completed while the file on disk had changed underneath it, both leave
    /// work in the buffer, and calling either a failure sends a user looking
    /// for text that is in front of them.
    #[test]
    fn only_the_codes_that_lost_the_work_read_as_failures() {
        assert_eq!(
            swap_error_outcome("E308: Warning: Original file may have been changed"),
            SwapOutcome::Warned
        );
        assert_eq!(
            swap_error_outcome("E311: Recovery Interrupted"),
            SwapOutcome::Damaged
        );
        assert_eq!(
            swap_error_outcome(
                "E312: Errors detected while recovering; look for lines starting with ???"
            ),
            SwapOutcome::Damaged
        );
        for error in [
            "E295: Read error in swap file",
            "E305: No swap file found for notes.md",
            "E307: notes.md.swp does not look like a Nvim swap file",
            "E309: Unable to read block 1 from .notes.md.swp",
            "E310: Block 1 ID wrong (.notes.md.swp not a .swp file?)",
        ] {
            assert_eq!(swap_error_outcome(error), SwapOutcome::Failed, "{error}");
        }
    }

    /// A recovery names every buffer it brought back, in the order given, and
    /// says nothing for an empty list.
    #[test]
    fn a_recovery_names_every_buffer_it_brought_back() {
        let names = ["README.md".to_string(), "notes.md".to_string()];
        assert_eq!(
            swap_recovery_notice(&names).as_deref(),
            Some("Unsaved changes recovered for README.md, notes.md.")
        );
        assert_eq!(
            swap_recovery_notice(&names[1..]).as_deref(),
            Some("Unsaved changes recovered for notes.md.")
        );
        assert_eq!(swap_recovery_notice(&[]), None);
        assert_eq!(
            swap_recovery_kept_notice(&names).as_deref(),
            Some(
                "Unsaved text of README.md, notes.md is still in a swap file. \
                 To open it, save the buffer and see `:help recovery`."
            )
        );
        assert_eq!(swap_recovery_kept_notice(&[]), None);
    }

    /// A recovery that worked says so, and the warning rides along on the
    /// same line: the redraw that takes nvim's report off the buffer takes
    /// the warning with it, so a notice that dropped it would leave the user
    /// with no account of a file that changed under their swap.
    #[test]
    fn a_warned_recovery_says_what_came_back_and_what_the_engine_warned() {
        let notice = swap_recovery_warning_notice(
            &["notes.md".to_string()],
            "E308: Warning: Original file may have been changed",
        );
        assert!(
            notice.contains("Unsaved changes recovered for notes.md"),
            "{notice}"
        );
        assert!(notice.contains("E308"), "{notice}");
        assert!(!notice.contains("failed"), "{notice}");
        let nothing =
            swap_recovery_warning_notice(&[], "E308: Warning: Original file may have been changed");
        assert!(!nothing.contains("failed"), "{nothing}");
        assert!(nothing.contains("E308"), "{nothing}");
    }

    /// The banner a user reads while a dropped connection is being retried,
    /// asserted as the literal string it renders as: the count is the whole
    /// point of it, and a wording that stopped naming which attempt this is
    /// would leave the same unchanging sentence on screen for half a minute.
    #[test]
    fn a_scheduled_reconnect_names_the_attempt_it_is_on() {
        assert_eq!(
            ReconnectProgress::new(1, 5).notice().as_deref(),
            Some("The connection was lost. Reconnecting (1/5).\n<F5> restart   <C-q> quit")
        );
        assert_eq!(
            ReconnectProgress::new(5, 5).notice().as_deref(),
            Some("The connection was lost. Reconnecting (5/5).\n<F5> restart   <C-q> quit")
        );
        for attempt in 1..=5 {
            assert!(
                !ReconnectProgress::new(attempt, 5).exhausted(),
                "attempt {attempt} of 5 is one the sequence still owes"
            );
        }
    }

    /// Past the last attempt the sequence has nothing of its own left to
    /// say, and what stays on screen is the dead engine's own notice: a
    /// banner still counting attempts nobody is going to make would be
    /// announcing a recovery that is not running.
    #[test]
    fn a_spent_reconnect_hands_the_banner_back_to_the_dead_connection() {
        let spent = ReconnectProgress::new(6, 5);
        assert!(spent.exhausted());
        assert_eq!(spent.notice(), None);
    }

    #[test]
    fn a_dead_connection_escalates_at_once_and_a_wedge_waits() {
        assert!(WedgeKind::Dead.escalates_immediately());
        assert!(!WedgeKind::ReadSide.escalates_immediately());
        assert!(!WedgeKind::WriteSide.escalates_immediately());
    }

    #[test]
    fn a_dead_connection_offers_no_interrupt() {
        let dead = EngineBusyState::new(WedgeKind::Dead, SinceStamp::default());
        assert!(!dead.offers(SupervisionChoice::Interrupt));
        assert_eq!(dead.choose(SupervisionChoice::Interrupt.key()), None);
    }

    /// A connection that has closed takes no more keystrokes, including the
    /// ones that would end the session, so an annunciator a user could
    /// close over it would leave an editor with no way out.
    #[test]
    fn a_dead_connection_offers_recovery_or_the_exit_and_nothing_else() {
        let dead = EngineBusyState::new(WedgeKind::Dead, SinceStamp::default());
        assert_eq!(
            dead.choices(),
            vec![SupervisionChoice::Restart, SupervisionChoice::Quit]
        );
        assert!(!dead.offers(SupervisionChoice::Dismiss));
        assert_eq!(
            dead.choose("<Esc>"),
            None,
            "dismissing a dead engine is not a choice a user can make"
        );
        assert_eq!(
            dead.choose(RESTART_NOTATION),
            Some(SupervisionChoice::Restart)
        );
        assert_eq!(dead.choose(QUIT_NOTATION), Some(SupervisionChoice::Quit));
    }

    #[test]
    fn an_open_connection_offers_the_interrupt() {
        for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide] {
            let busy = EngineBusyState::new(kind, SinceStamp::default());
            assert!(busy.offers(SupervisionChoice::Interrupt), "{kind:?}");
            assert_eq!(
                busy.choose(INTERRUPT_NOTATION),
                Some(SupervisionChoice::Interrupt),
                "{kind:?}"
            );
            assert_eq!(
                busy.choose("<Esc>"),
                Some(SupervisionChoice::Dismiss),
                "{kind:?}"
            );
            assert_eq!(busy.choose("q"), None, "{kind:?}");
        }
    }

    /// Every wedge has a recovery that replaces the engine, because every
    /// wedge can be the one an interrupt cannot reach: a synchronous Lua
    /// loop answers neither the liveness probe nor `<C-c>`, and the model
    /// has no way to tell that wedge from the Vimscript one the interrupt
    /// does abort.
    #[test]
    fn every_wedge_offers_the_restart_and_names_it_on_screen() {
        for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide, WedgeKind::Dead] {
            let busy = EngineBusyState::new(kind, SinceStamp::default());
            assert!(busy.offers(SupervisionChoice::Restart), "{kind:?}");
            assert_eq!(
                busy.choose(RESTART_NOTATION),
                Some(SupervisionChoice::Restart),
                "{kind:?} does not resolve the restart key"
            );
            assert!(
                busy.view()
                    .choices
                    .iter()
                    .any(|row| row.contains("Restart")),
                "{kind:?} paints no Restart row: {:?}",
                busy.view().choices
            );
        }
    }

    /// An interrupt that changed nothing is the one thing this modal can
    /// say about a wedge `<C-c>` never reaches, and it may only say it once
    /// a reply could no longer be in flight.
    #[test]
    fn an_interrupt_nothing_answered_is_reported_once_a_reply_is_no_longer_pending() {
        let mut busy = EngineBusyState::new(WedgeKind::ReadSide, SinceStamp::new(Duration::ZERO));
        busy.note_interrupt(SinceStamp::new(Duration::from_secs(31)));
        assert!(!busy.message().contains("Interrupt sent"));

        busy.since = SinceStamp::new(
            Duration::from_secs(31) + INTERRUPT_REACTION_WINDOW - Duration::from_millis(1),
        );
        assert!(
            !busy.interrupt_unanswered(),
            "a reply could still be in flight: {}",
            busy.message()
        );

        busy.since = SinceStamp::new(Duration::from_secs(31) + INTERRUPT_REACTION_WINDOW);
        assert!(busy.interrupt_unanswered());
        assert!(
            busy.message()
                .ends_with("s). Interrupt sent 5s ago; nothing has answered since."),
            "{}",
            busy.message()
        );

        // a user pressing it again has not restarted the clock on the first
        busy.note_interrupt(SinceStamp::new(busy.since.elapsed()));
        assert!(busy.interrupt_unanswered(), "{}", busy.message());
    }

    /// The switch is a switch, and the bound behind it is not: a session
    /// whose engine dies every time it starts stops recovering silently and
    /// starts asking.
    #[test]
    fn unattended_recovery_follows_the_switch_and_stops_after_the_bound() {
        let mut state = SupervisionState::default();
        assert!(state.auto_restart, "the absent config recovers on its own");
        for spent in 0..AUTOMATIC_RECOVERY_ATTEMPTS {
            assert!(state.recovers_unattended(), "recovery {spent} refused");
            state.note_unattended_recovery();
        }
        assert!(
            !state.recovers_unattended(),
            "a session that has spent {AUTOMATIC_RECOVERY_ATTEMPTS} silent \
             recoveries must start asking"
        );
        state.forget_episode();
        assert!(
            !state.recovers_unattended(),
            "the bound is on the session, not on one outage"
        );

        let off = SupervisionState {
            auto_restart: false,
            ..SupervisionState::default()
        };
        assert!(!off.recovers_unattended());
    }

    fn stop(code: Option<i32>, by_signal: bool) -> ExitInfo {
        ExitInfo { code, by_signal }
    }

    /// nvim announced it was leaving before the connection went, which is
    /// what every ordinary exit path does.
    const ANNOUNCED: EngineLeave = EngineLeave::Quit;
    /// The connection went with nothing said, which is what a death is.
    const SILENT: EngineLeave = EngineLeave::Unannounced;

    #[test]
    fn quitting_a_dead_engine_leaves_with_the_status_nvim_reported() {
        let mut state = SupervisionState::default();
        assert_eq!(state.exit_code(), 1, "an unreported exit is a failed one");
        let _ = state.note_engine_leave(stop(Some(0), false), ANNOUNCED);
        assert_eq!(state.exit_code(), 0);
        let _ = state.note_engine_leave(stop(Some(137), true), SILENT);
        assert_eq!(state.exit_code(), 137);
    }

    /// The single most destructive thing supervision could do is bring back
    /// an editor its user just closed: `:q` reaches the loop looking exactly
    /// like a crash, because in both cases the process stopped.
    #[test]
    fn an_engine_told_to_stop_is_never_one_to_bring_back() {
        let mut state = SupervisionState::default();
        assert!(
            state.note_engine_leave(stop(Some(0), false), ANNOUNCED) == StopVerdict::Quit,
            ":q must end the session, not restart the engine"
        );
        assert!(
            state.note_engine_leave(stop(Some(3), false), ANNOUNCED) == StopVerdict::Quit,
            ":cq 3 chose that status deliberately and must be honoured"
        );
        assert_eq!(state.exit_code(), 3);
        // the case an exit status alone cannot answer: nvim's own config
        // threw and it left with 1, which `:cq 1` also produces. The
        // announcement is what separates them, and it is present here
        assert!(
            state.note_engine_leave(stop(Some(1), false), ANNOUNCED) == StopVerdict::Quit,
            "an engine that said it was leaving ended the session, whatever \
             status it chose"
        );
    }

    /// The stop view's own shutdown backstop produces: nvim said it was
    /// leaving, spent longer than the backstop allows finishing the leave,
    /// and was killed for it. The signal is view's, not the engine's, and
    /// restarting on it brings back the editor the user closed -- on top of
    /// a swap file the announced exit had already removed.
    #[test]
    fn an_announced_exit_that_view_had_to_kill_is_still_the_session_ending() {
        let mut state = SupervisionState::default();
        assert!(
            state.note_engine_leave(stop(Some(137), true), ANNOUNCED) == StopVerdict::Quit,
            "an exit nvim announced is never a fault, whatever ended the \
             process afterwards"
        );
    }

    #[test]
    fn an_engine_nobody_asked_to_stop_is_one_to_bring_back() {
        let mut state = SupervisionState::default();
        assert!(
            state.note_engine_leave(stop(Some(139), true), SILENT) == StopVerdict::Recover,
            "a signal death is nobody's instruction"
        );
        assert!(
            state.note_engine_leave(stop(None, false), SILENT) == StopVerdict::Recover,
            "an engine that vanished without a word ended no session"
        );
        // the platform half of the same rule: nothing off Unix reports a
        // signal death as one, so a predicate that needed `by_signal` would
        // make supervision unreachable there. The announcement's absence
        // carries it on every platform
        assert!(
            state.note_engine_leave(stop(Some(1), false), SILENT) == StopVerdict::Recover,
            "a death that could not be reported as a signal is still a death"
        );
    }

    #[test]
    fn a_quit_is_never_recovered() {
        let mut state = SupervisionState::default();
        for exit in [
            stop(Some(0), false),
            stop(Some(137), true),
            stop(None, false),
        ] {
            assert_eq!(
                state.note_engine_leave(exit, EngineLeave::Quit),
                StopVerdict::Quit
            );
        }
    }

    #[test]
    fn an_unannounced_leave_recovers() {
        let mut state = SupervisionState::default();
        assert_eq!(
            state.note_engine_leave(stop(Some(0), false), EngineLeave::Unannounced),
            StopVerdict::Recover
        );
    }

    fn connect(quit_announced: bool) -> EngineLeave {
        EngineLeave::Connecting {
            addr: "/s/other.sock".to_string(),
            quit_announced,
        }
    }

    fn verdict(leave: EngineLeave) -> StopVerdict {
        SupervisionState::default().note_engine_leave(stop(Some(0), false), leave)
    }

    #[test]
    fn a_detach_is_recovered_from() {
        assert_eq!(verdict(EngineLeave::Detached), StopVerdict::Detached);
        assert!(StopVerdict::Detached.recovers());
    }

    #[test]
    fn a_restart_ends_the_session() {
        let restart = EngineLeave::Restarting {
            listen: "/s/nvim.sock".to_string(),
        };
        let v = verdict(restart);
        assert_eq!(v, StopVerdict::Restart("/s/nvim.sock".to_string()));
        assert!(!v.recovers());
    }

    #[test]
    fn a_connect_without_a_quit_is_recovered_from() {
        let v = verdict(connect(false));
        assert_eq!(
            v,
            StopVerdict::Connect {
                addr: "/s/other.sock".to_string(),
                quit_announced: false
            }
        );
        assert!(v.recovers());
    }

    #[test]
    fn a_connect_with_a_quit_ends_the_session() {
        let v = verdict(connect(true));
        assert_eq!(
            v,
            StopVerdict::Connect {
                addr: "/s/other.sock".to_string(),
                quit_announced: true
            }
        );
        assert!(!v.recovers());
    }

    #[test]
    fn a_quit_and_a_death_keep_their_verdicts() {
        assert!(!verdict(EngineLeave::Quit).recovers());
        assert!(verdict(EngineLeave::Unannounced).recovers());
    }

    /// The verdict and the engine's own wait read one fact: a stop is
    /// recovered from exactly when its leave carries no announced quit.
    #[test]
    fn every_leave_is_recovered_from_exactly_when_it_announces_no_quit() {
        for leave in [
            EngineLeave::Unannounced,
            EngineLeave::Quit,
            EngineLeave::Detached,
            EngineLeave::Restarting {
                listen: "/s/nvim.sock".to_string(),
            },
            connect(false),
            connect(true),
        ] {
            assert_eq!(
                verdict(leave.clone()).recovers(),
                !leave.announces_quit(),
                "{leave:?}"
            );
        }
    }

    #[test]
    fn the_threshold_is_crossed_only_once_it_is_reached() {
        assert!(
            !SinceStamp::new(ENGINE_BUSY_MODAL_THRESHOLD - Duration::from_millis(1))
                .past_modal_threshold()
        );
        assert!(SinceStamp::new(ENGINE_BUSY_MODAL_THRESHOLD).past_modal_threshold());
    }

    /// The banner is the only thing on screen for the first thirty seconds
    /// of a wedge, so it carries the keys that answer it and a readout that
    /// counts.
    #[test]
    fn every_banner_names_its_keys_and_its_elapsed_seconds() {
        for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide, WedgeKind::Dead] {
            for secs in [0_u64, 14, 29, 61] {
                let [first, keys] = kind.banner(SinceStamp::new(Duration::from_secs(secs)));
                // counted from the engine's last answer, which the verdict
                // trails by its own threshold
                let quiet = secs + kind.quiet_before_verdict().as_secs();
                assert_eq!(first, format!("{} {quiet}s.", kind.banner_lead()));
                assert!(
                    keys.starts_with("<F5> restart"),
                    "{kind:?} leads with anything but restart: {keys}"
                );
                for choice in kind.choices() {
                    let named = keys.contains(&format!("{} {}", choice.key(), choice.verb()));
                    assert_eq!(
                        named,
                        choice != SupervisionChoice::Dismiss,
                        "{kind:?}'s banner and {choice:?}: {keys}"
                    );
                }
            }
        }
        assert_eq!(
            WedgeKind::ReadSide.banner(SinceStamp::new(Duration::from_millis(4_900))),
            [
                "The editor is silent for 14s.".to_string(),
                "<F5> restart   <C-c> interrupt".to_string()
            ]
        );
        assert_eq!(
            WedgeKind::Dead.banner(SinceStamp::default())[1],
            "<F5> restart   <C-q> quit"
        );
    }

    /// A notice may report what the fold observed and nothing else. The
    /// read-side verdict is the one that tempts an author into a diagnosis:
    /// it is raised identically by an engine that stopped answering and by
    /// a view loop too stalled to fold the answers it received, so any
    /// sentence naming a culprit is false half the time it is shown.
    #[test]
    fn no_notice_claims_more_than_the_verdict_observed() {
        /// Phrases that assert a state nothing measured: a crash, a death,
        /// or an affirmative attribution of blame to one side.
        const OVERCLAIMS: [&str; 8] = [
            "crash",
            "died",
            "is dead",
            "hung",
            "frozen",
            "nvim has stopped answering",
            "nvim is not responding",
            "view is still running",
        ];
        for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide] {
            let notice = kind.notice();
            for claim in OVERCLAIMS {
                assert!(
                    !notice.contains(claim),
                    "{kind:?} overclaims {claim:?}: {notice}"
                );
            }
        }
        assert!(
            WedgeKind::ReadSide
                .notice()
                .starts_with("This session has not seen"),
            "the read-side notice must report the observation, not its cause: {}",
            WedgeKind::ReadSide.notice()
        );
    }

    #[test]
    fn the_modal_labels_carry_the_keys_that_pick_them() {
        let busy = EngineBusyState::new(WedgeKind::ReadSide, SinceStamp::new(Duration::ZERO));
        let view = busy.view();
        assert_eq!(view.title, "Engine busy");
        assert_eq!(
            view.choices,
            vec![
                "[<C-c>] Interrupt".to_string(),
                "[<F5>] Restart".to_string(),
                "[<Esc>] Dismiss".to_string()
            ]
        );

        let dead = EngineBusyState::new(WedgeKind::Dead, SinceStamp::new(Duration::ZERO)).view();
        assert_eq!(dead.title, "Engine gone");
        assert_eq!(
            dead.choices,
            vec![
                "[<F5>] Restart".to_string(),
                "[<C-q>] Quit view".to_string()
            ]
        );
    }

    #[test]
    fn no_offered_choice_binds_a_key_a_user_could_type_by_reflex() {
        /// Bracketed and reflexive both: being spelled `<...>` says a key is
        /// not a printable character, and says nothing at all about whether
        /// a user waiting out a slow editor would press it. These are the
        /// ones they would.
        const REFLEXIVE: [&str; 14] = [
            "<CR>",
            "<NL>",
            "<Tab>",
            "<S-Tab>",
            "<Space>",
            "<BS>",
            "<Del>",
            "<Esc>",
            "<Up>",
            "<Down>",
            "<Left>",
            "<Right>",
            "<PageUp>",
            "<PageDown>",
        ];
        for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide, WedgeKind::Dead] {
            for choice in kind.choices() {
                let key = choice.key();
                assert!(
                    key.starts_with('<') && key.ends_with('>'),
                    "{kind:?} offers {choice:?} on the bare key {key:?}: the modal \
                     takes no focus, so that key still reaches nvim, and a user \
                     typing it at a merely-slow editor would get the choice by \
                     accident"
                );
                // the other half of the rule the key's own doc states: a
                // reflexive key is allowed only where pressing it by
                // reflex and picking the choice are the same act
                if key_means_to_nvim_what_the_choice_does(choice) {
                    continue;
                }
                assert!(
                    !REFLEXIVE.contains(&key),
                    "{kind:?} offers {choice:?} on {key:?}, which a user waiting \
                     out a slow editor presses without meaning to pick anything, \
                     and which does not itself do what {choice:?} does"
                );
            }
        }
    }

    /// Whether pressing this choice's key at nvim, with no modal on screen
    /// at all, already does what the choice does -- which is what lets
    /// [`SupervisionChoice::Interrupt`] and [`SupervisionChoice::Dismiss`]
    /// bind keys a user does press by reflex.
    fn key_means_to_nvim_what_the_choice_does(choice: SupervisionChoice) -> bool {
        match choice {
            // `<C-c>` interrupts, `<Esc>` cancels: a user who pressed either
            // by reflex asked for exactly what picking it performs
            SupervisionChoice::Interrupt | SupervisionChoice::Dismiss => true,
            SupervisionChoice::Restart | SupervisionChoice::Quit => false,
        }
    }

    #[test]
    fn the_interrupt_choice_is_picked_by_the_very_key_it_sends() {
        assert_eq!(SupervisionChoice::Interrupt.key(), INTERRUPT_NOTATION);
        let busy = EngineBusyState::new(WedgeKind::ReadSide, SinceStamp::new(Duration::ZERO));
        assert_eq!(
            busy.choose(INTERRUPT_NOTATION),
            Some(SupervisionChoice::Interrupt)
        );
    }

    /// Every wording of the busy dialog, with and without an interrupt
    /// nothing answered, reads as an editor notice.
    #[test]
    fn every_busy_message_reads_in_the_editor_voice() {
        for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide, WedgeKind::Dead] {
            let mut busy = EngineBusyState::new(kind, SinceStamp::new(Duration::from_secs(42)));
            let quiet = busy.message();
            assert_eq!(crate::voice::editor(&quiet), None, "{quiet}");
            busy.note_interrupt(SinceStamp::new(Duration::from_secs(50)));
            busy.since = SinceStamp::new(Duration::from_secs(50) + INTERRUPT_REACTION_WINDOW);
            assert!(busy.interrupt_unanswered(), "{kind:?}");
            let unanswered = busy.message();
            assert_eq!(crate::voice::editor(&unanswered), None, "{unanswered}");
        }
    }

    #[test]
    fn the_message_reports_how_long_the_wedge_has_lasted() {
        let busy = EngineBusyState::new(
            WedgeKind::ReadSide,
            SinceStamp::new(Duration::from_secs(42)),
        );
        assert_eq!(
            busy.message(),
            "This session has not seen a reply from the editor (52s)."
        );
        let gone = EngineBusyState::new(WedgeKind::Dead, SinceStamp::new(Duration::from_secs(42)));
        assert!(
            gone.message().ends_with("reaches it (42s)."),
            "{}",
            gone.message()
        );
    }

    #[test]
    fn an_episode_is_offered_once_and_forgotten_on_demand() {
        let mut state = SupervisionState::default();
        assert!(!state.already_offered(WedgeKind::ReadSide));
        state.note_offered(WedgeKind::ReadSide);
        assert!(state.already_offered(WedgeKind::ReadSide));
        assert!(!state.already_offered(WedgeKind::Dead));
        state.forget_episode();
        assert!(!state.already_offered(WedgeKind::ReadSide));
    }

    #[test]
    fn the_leave_notices_say_what_happened_to_the_engine_left_behind() {
        assert_eq!(
            NOT_DETACHABLE_NOTICE,
            "This session is not detachable, so it stayed attached. Start it with view --detachable."
        );
        assert_eq!(
            connect_notice(false, &["a.txt".to_owned()]),
            "The previous editor stops when this session exits."
        );
        assert_eq!(connect_notice(true, &[]), "The previous editor quit.");
        assert_eq!(
            connect_session_notice("notes"),
            "Session 'notes' keeps running. :detach brings you back to it."
        );
        assert_eq!(
            connect_notice(true, &["a.txt".to_owned(), "b.rs".to_owned()]),
            "The previous editor quit and discarded the unsaved text of a.txt, b.rs."
        );
    }

    #[test]
    fn the_left_editor_line_names_its_address_and_files() {
        assert_eq!(
            left_engine_stopped_line("/s/nvim.sock", &["a.md".to_owned(), "b.md".to_owned()]),
            "the editor this session left at /s/nvim.sock was stopped, and its unsaved text is in swap files: a.md, b.md"
        );
    }

    #[test]
    fn the_restart_notices_name_what_is_not_available_yet() {
        assert_eq!(
            DETACH_UNAVAILABLE_NOTICE,
            "Detaching is not available on Windows yet, so this session restarted the editor."
        );
        assert_eq!(
            CONNECT_UNAVAILABLE_NOTICE,
            "Connecting to another server is not available on Windows yet."
        );
    }

    #[test]
    fn a_restarted_server_left_running_is_named() {
        assert_eq!(
            RESTARTED_SERVER_LEFT_NOTICE,
            "The restarted editor could not be stopped, and it may still be running."
        );
    }

    #[test]
    fn a_connect_nothing_answered_names_the_address() {
        assert_eq!(
            connect_unanswered_notice("/s/other.sock"),
            "No editor answered at /s/other.sock, so this session went back to the editor it left."
        );
    }

    #[test]
    fn a_failed_reattach_says_why_and_what_happens_next() {
        assert_eq!(
            reattach_failed_notice("refused", true),
            "Reattaching failed (refused), so the editor restarts from its swap files."
        );
        assert_eq!(
            reattach_failed_notice("refused", false),
            "Reattaching to the restarted editor failed (refused)."
        );
    }

    #[test]
    fn a_detach_from_a_detachable_session_leaves_and_never_recovers() {
        let mut state = SupervisionState::default();
        state.mark_detachable("notes".into());
        let verdict = state.note_engine_leave(stop(None, false), EngineLeave::Detached);
        assert_eq!(verdict, StopVerdict::Left);
        assert!(!verdict.recovers(), "a detach is never a death to recover");
        assert_eq!(state.exit_code(), 0, "leaving a session is a clean exit");
        assert!(
            state.recovers_unattended(),
            "a detach spent the restart budget"
        );
        assert_eq!(
            state.take_exit_note().as_deref(),
            Some("detached from session 'notes'; reattach with view --connect notes")
        );
        assert_eq!(state.take_exit_note(), None, "the note is printed once");
    }

    #[test]
    fn a_detach_from_a_server_reached_by_path_names_its_socket() {
        let mut state = SupervisionState::default();
        state.mark_connected_socket("/run/g.sock".into());
        let verdict = state.note_engine_leave(stop(None, false), EngineLeave::Detached);
        assert_eq!(verdict, StopVerdict::Left);
        assert_eq!(state.exit_code(), 0);
        assert_eq!(
            state.take_exit_note().as_deref(),
            Some("detached from /run/g.sock; reattach with view --connect /run/g.sock")
        );
    }

    #[test]
    fn a_restart_left_waiting_names_the_command_that_reaches_it() {
        let mut session = SupervisionState::default();
        session.mark_detachable("devbox:my work".into());
        session.note_restart_waiting(Some("/run/w.sock".into()));
        assert_eq!(
            session.take_exit_note().as_deref(),
            Some(
                "the restarted editor is still running; reattach with view --connect \
                 'devbox:my work'"
            )
        );
        let mut default = SupervisionState::default();
        default.note_restart_waiting(Some("/run/my w.sock".into()));
        assert_eq!(
            default.take_exit_note().as_deref(),
            Some(
                "the restarted editor is still running; reattach with view --connect \
                 '/run/my w.sock'"
            )
        );
        let mut far = SupervisionState::default();
        far.note_restart_waiting(None);
        assert_eq!(far.take_exit_note(), None, "no path this host can reach");
    }

    /// A far restarted editor no name reaches is stopped, or named where
    /// it still waits, its path quoted for the shell.
    #[test]
    fn a_far_restart_no_name_reaches_says_what_became_of_it() {
        let mut stopped = SupervisionState::default();
        stopped.note_far_restart(None, "devbox");
        assert_eq!(
            stopped.take_exit_note().as_deref(),
            Some("the restarted editor on devbox was stopped before it opened a file")
        );
        let mut waiting = SupervisionState::default();
        waiting.note_far_restart(Some("/run/my w.sock"), "devbox");
        assert_eq!(
            waiting.take_exit_note().as_deref(),
            Some("the restarted editor still waits on devbox at '/run/my w.sock'")
        );
    }

    /// The reattach command is one a shell reads back as written, whatever
    /// the socket path or the host of a far session holds.
    #[test]
    fn the_reattach_command_quotes_what_a_shell_would_read() {
        let mut state = SupervisionState::default();
        state.mark_connected_socket("/run/my g.sock".into());
        let _ = state.note_engine_leave(stop(None, false), EngineLeave::Detached);
        assert_eq!(
            state.take_exit_note().as_deref(),
            Some("detached from /run/my g.sock; reattach with view --connect '/run/my g.sock'")
        );
        let mut far = SupervisionState::default();
        far.mark_detachable("[::1]:work".into());
        let _ = far.note_engine_leave(stop(None, false), EngineLeave::Detached);
        assert_eq!(
            far.take_exit_note().as_deref(),
            Some("detached from session '[::1]:work'; reattach with view --connect '[::1]:work'")
        );
    }

    #[test]
    fn a_recovery_from_a_server_reached_by_path_is_a_default_session() {
        let mut state = SupervisionState::default();
        state.mark_connected_socket("/run/g.sock".into());
        let verdict = state.note_engine_leave(stop(None, true), EngineLeave::Unannounced);
        assert_eq!(verdict, StopVerdict::Recover);
        assert_eq!(state.detachable_session(), None);
        let mut named = SupervisionState::default();
        named.mark_detachable("notes".into());
        let _ = named.note_engine_leave(stop(None, true), EngineLeave::Unannounced);
        assert_eq!(named.detachable_session(), Some("notes"));
    }

    #[test]
    fn a_detach_from_a_default_session_is_unchanged() {
        let mut state = SupervisionState::default();
        assert_eq!(state.detachable_session(), None);
        let verdict = state.note_engine_leave(stop(None, false), EngineLeave::Detached);
        assert_eq!(verdict, StopVerdict::Detached);
        assert_eq!(state.take_exit_note(), None);
    }

    #[test]
    fn a_death_or_a_quit_in_a_detachable_session_reads_as_it_always_has() {
        let mut state = SupervisionState::default();
        state.mark_detachable("notes".into());
        assert_eq!(state.detachable_session(), Some("notes"));
        assert_eq!(
            state.note_engine_leave(stop(None, true), EngineLeave::Unannounced),
            StopVerdict::Recover
        );
        assert_eq!(
            state.note_engine_leave(stop(Some(0), false), EngineLeave::Quit),
            StopVerdict::Quit
        );
        assert_eq!(state.take_exit_note(), None);
    }

    /// The session a quit leaves running behind a guest is named on the
    /// shell as a detach names it, once, and never over a note a detach
    /// already owes.
    #[test]
    fn a_session_left_running_owes_the_detach_note_once() {
        let mut state = SupervisionState::default();
        state.note_left_running();
        assert_eq!(
            state.take_exit_note(),
            None,
            "a default session leaves nothing"
        );
        state.mark_detachable("notes".into());
        state.note_left_running();
        assert_eq!(
            state.take_exit_note().as_deref(),
            Some("detached from session 'notes'; reattach with view --connect notes")
        );
        let _ = state.note_engine_leave(stop(None, false), EngineLeave::Detached);
        state.mark_connected_socket("/run/g.sock".into());
        state.note_left_running();
        assert_eq!(
            state.take_exit_note().as_deref(),
            Some("detached from session 'notes'; reattach with view --connect notes"),
            "the note a detach owes was replaced"
        );
        assert_eq!(state.take_exit_note(), None, "the note is printed once");
    }

    /// A session whose server quit is no longer one: nothing is left to
    /// detach from, and a detach reads as a default session's.
    #[test]
    fn an_ended_session_is_a_default_one() {
        let mut state = SupervisionState::default();
        state.mark_detachable("notes".into());
        state.session_ended();
        assert_eq!(state.detachable_session(), None);
        assert_eq!(
            state.note_engine_leave(stop(None, false), EngineLeave::Detached),
            StopVerdict::Detached
        );
    }
}
