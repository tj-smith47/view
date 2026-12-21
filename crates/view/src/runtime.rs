//! The unified runtime loop: one blocking `recv()` wakes on damage, input,
//! or engine-request tokens. There is no fixed post-redraw silence timeout
//! and no input-drain budget: painting fires the instant `update()` marks
//! the model dirty, and a keystroke wakes the loop directly instead of
//! waiting for the next poll.
//!
//! The wait carries a deadline in exactly one state: output queued for the
//! engine and not yet delivered (see `wait_for_msg`) -- the one state in
//! which, were that output wedged, no wakeup would otherwise come. An idle
//! editor still sleeps until
//! something happens, and the cost of the exception is bounded by the stall
//! threshold rather than by a frame rate.
//!
//! # Ownership chain
//!
//! [`run`] takes ownership of [`Engine`] for the duration of the call: the
//! reader and writer threads spawned by `Engine::spawn` live for exactly as
//! long as `run` holds that engine. `Engine`'s `Drop` (a graceful `qa!`,
//! then a bounded wait, then `SIGKILL`) runs exactly once per engine --
//! when `run` returns (a clean quit via `Flow::Quit`, or a terminal I/O
//! error propagated with `?`), or, for an engine being replaced, inside the
//! restart that replaces it ([`crate::recovery::restart_engine`], which
//! never holds two at once). The caller in `main.rs` never touches `Engine`
//! again once it has been handed to `run`.

use crate::bridge::ThemeBridge;
use crate::clipboard::tmux_pictures;
use crate::dvr::Painted;
use crate::engine_ops::EngineOps;
use crate::native::NativeSession;
use crate::osc52::{drain_osc52, Osc52Job, Osc52Sink};
use crate::recovery::{
    reconnects, restart_engine, step, EngineSession, LoopChannels, LoopState, ReconnectSchedule,
};
use crate::speculate::{
    expire_speculation, note_engine_call, note_key_arrival, reconcile_speculation, SpeculationClock,
};
use std::sync::mpsc;
use std::time::{Instant, SystemTime};
use view_core::model::Model;
use view_core::msg::{Effect, ExitInfo, Msg, RpcCall};
use view_core::native::submit_hold::shared::owns_invocation;
use view_core::native::supervision::{StopVerdict, WedgeKind, READOUT_RESOLUTION};
use view_core::update::update;
use view_engine::handle::EngineHandle;
use view_engine::heartbeat::{wedge_kind, HeartbeatWatch};
use view_engine::process::Engine;
use view_engine::stall::OutboxStallWatch;
use view_tui::terminal::Term;

mod executor;
mod paint_gate;
mod replaced;
#[cfg(unix)]
mod wait;

use executor::reprobe_unscheduled;
pub use executor::{Executor, Flow};

/// One pass's handoffs: the work [`run`]'s loop owes other parties before
/// it can paint or sleep, in one step so a pass cannot perform half of it.
///
/// Both halves are queued by a dispatch this thread ran and can only be
/// carried out by this thread -- the terminal writes because only the loop
/// owns `Term`, the write outcomes because the message channel's consumer
/// is this loop itself. Performed at the top of the pass rather than right
/// after the dispatch that queued them: nothing blocks between here and the
/// bottom of the previous pass's own dispatch loop, so this is effectively
/// immediate, and one site covers every dispatch call the loop makes
/// (resize, supervision, and the main queue) instead of one per call site.
/// On the loop thread, same as `draw_surface` -- see [`run`]'s doc for the
/// latency that costs. While `lent`, the terminal writes stay queued.
fn drain_pass_handoffs<S: Osc52Sink, E: EngineOps>(
    osc52_rx: &mpsc::Receiver<Osc52Job>,
    sink: &mut S,
    executor: &Executor<E>,
    lent: bool,
) {
    // a lent terminal shows another program, so the writes wait in their
    // channel for the pass that takes it back
    if !lent {
        drain_osc52(osc52_rx, sink);
    }
    executor.flush_loop_msgs();
}

/// Spawns `f` on its own thread named `label`, logging rather than
/// panicking if the OS refuses to create one. `std::thread::spawn` panics on
/// that failure internally (it is `Builder::new().spawn(f).expect(...)`),
/// which would crash the whole editor over a resource-exhaustion condition
/// every caller below already treats as an ordinary, recoverable degrade
/// when the reply channel itself is unwired (see each `Effect` arm's own
/// doc). A panic inside `f` ends that thread alone and is logged under
/// `label`. Returns whether the thread was actually spawned, for the one
/// caller (`Effect::TreeGitScan`) whose reply, unlike every other one here,
/// clears a state machine flag with no other clearer.
pub(crate) fn spawn_or_log<F>(label: &'static str, f: F) -> bool
where
    F: FnOnce() + Send + 'static,
{
    spawn_or_log_with(label, f, |label, message| {
        crate::vlog::log_with(label, || {
            format!("the thread panicked and ended: {message}")
        });
    })
}

/// [`spawn_or_log`], answering a panic inside `f` with `on_panic`, handed
/// the thread's label and the panic's message.
pub(crate) fn spawn_or_log_with<F>(
    label: &'static str,
    f: F,
    on_panic: impl FnOnce(&'static str, &str) + Send + 'static,
) -> bool
where
    F: FnOnce() + Send + 'static,
{
    let worker = move || {
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            on_panic(label, &panic_message(payload.as_ref()));
        }
    };
    match view_proc::spawn_thread(label, worker) {
        Ok(_) => true,
        Err(err) => {
            crate::vlog::log_with(label, || format!("thread spawn failed: {err}"));
            false
        }
    }
}

/// The text a panic was raised with, or a placeholder for a payload that
/// carries none.
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".to_string())
}

/// The session-scoped reactors [`dispatch`] drives after `update()`'s own
/// effects have run: state that answers a message without being part of the
/// pure model, and that therefore cannot live in `Model`.
///
/// One parameter rather than one per reactor, because every path that
/// dispatches a message carries all of them: they are attached to a session,
/// not to a message, so splitting them across a signature only spreads the
/// same borrow over more call sites.
pub struct FollowUps<'a> {
    /// Native-feature takeover, key claim reporting and the first-run notice.
    pub native: &'a mut NativeSession,
    /// The cold-start theme cache's mid-session writer.
    pub theme: &'a mut ThemeBridge,
    /// The session's one speculation clock, carried here so the keystroke
    /// that makes a prediction and the loop pass that ages it out read the
    /// same origin. Travels with the reactors because it is attached to the
    /// session in exactly the way they are, and because a second origin
    /// taken anywhere else would produce stamps the first one's readings
    /// cannot be compared against.
    pub speculate: SpeculationClock,
}

/// Applies `msg` to `model` through the ordinary `update()` -> `Executor`
/// path, then whatever `native` owes the same message, stopping early on the
/// first non-`Continue` flow. A pub(crate) seam so `main.rs`'s pre-run replay
/// of the pre-attach buffer (see `startup::drain_pre_attach`) can drive the
/// same dispatch `run()`'s loop uses, instead of hand-rolling a second copy
/// of "call `update`, then run every effect through the executor."
/// Deliberately does not replicate `run()`'s loop machinery for `Quit`,
/// residue draining, or `EngineLost` requeueing: none of it is reachable from
/// the `Msg::Key`/`Msg::Resized` messages replay ever sends (see
/// `view_core::update::update`), so reproducing it here would be dead code,
/// not defensive coverage.
///
/// The native follow-up runs here rather than at either loop, because both
/// loops resolve the two messages it hangs off: nvim's `VimEnter` lands in
/// the pump's presink whenever it fires before the sink attaches, and in
/// `msg_rx` whenever it fires after. It runs after `update()`'s own effects
/// so the first-run notice reads claims `update()` has already recorded,
/// and the answer to nvim's blocking `VimEnter` request is held back until
/// behind that follow-up's takeover batch and ahead of its attach (see the
/// hold below).
///
/// The theme-cache follow-up sits at the same seam for the same reason, and
/// before the native one because it has nothing to do with the native
/// feature registry: it reads the highlight state `update()` just produced
/// and, at most once per colorscheme change, writes it out -- emitting a
/// native notice of its own only on a write failure.
#[must_use]
pub(crate) fn dispatch<E: EngineOps>(
    model: &mut Model,
    executor: &Executor<E>,
    follow_ups: &mut FollowUps<'_>,
    msg: Msg,
) -> Flow {
    crate::vlog::log_msg(&msg);
    // a server several views share sends each of them every invocation and
    // every picture or video nvim was asked to open
    let invoked = matches!(
        msg,
        Msg::FeatureInvoke {
            generation: Some(_),
            ..
        } | Msg::OpenHandedOver { .. }
    );
    if invoked && !owns_invocation(model, || follow_ups.speculate.now()) {
        return Flow::Continue;
    }
    // stamped ahead of every fold, never inside one: a message that pushes
    // several entries (a redraw batch carrying more than one msg_show) must
    // have them all read as the same instant, and the loop thread is the
    // only place that instant is ever taken -- the paint path never calls
    // `SystemTime::now()`.
    let now = SystemTime::now();
    model.set_now(now);
    model.set_utc_offset(crate::localtime::utc_offset_secs(now));
    // kept aside rather than logged here: a float's `layout` line carries
    // whether view is holding it off the screen, which is the fold below's
    // own answer. Empty, and so free, with no `VIEW_LOG` sink open
    let layout = crate::vlog::layout_events(&msg);
    let stage = crate::native::stage(&msg);
    tmux_pictures::note(&msg, &model.caps);
    let trigger = follow_ups.theme.classify(&msg);
    // the one call site that legitimately needs redraw content: what the
    // engine just said is the only thing a prediction can be judged against
    let withdrawn = if let Msg::Redraw(events) = &msg {
        follow_ups.native.note_redraw(events);
        reconcile_speculation(model, events, follow_ups.speculate)
    } else {
        Vec::new()
    };
    // the typed-ahead hold reads how long nvim has had to answer the keys
    // before this one, and the fold below cannot read a clock
    if matches!(msg.unmarked(), Msg::Key(_)) {
        note_key_arrival(model, follow_ups.speculate);
    }
    // a key that could begin one the takeover left unregistered waits for
    // nvim's reply to the registration that carries it: nvim puts
    // `nvim_input` into typeahead as it reads it and runs a registration
    // later from its main loop, so a chord written right behind its mapping
    // still runs as nvim's own keys. Whatever follows a held key waits
    // behind it, a resize included, so nvim sees the order the terminal
    // produced. Only what goes to nvim waits, so a modal answered while the
    // engine is down is still answered
    // the pass that ends a `:View` hold or an open's hold replays input,
    // which waits here like the input it is. An open's hold can end on the
    // batch that moves the cursor, read only once the batch is applied, so
    // any pass while a hold stands is asked
    let holding =
        follow_ups.native.holds_input() && (is_held_kind(&msg) || model.submit_hold.is_holding());
    follow_ups.native.note_vim_enter(&msg);
    let mut flow = Flow::Continue;
    // ahead of the fold's own effects: what a guess this batch took back
    // owes is a window somebody else's plugin is waiting to draw in again
    let mut effects = withdrawn;
    if let Msg::Resized { width, height } = &msg {
        view_engine::redraw_log::note(|| format!("resized width={width} height={height}"));
        // a font size change resizes the terminal in cells, so its cell
        // size in pixels is read again here, ahead of the fold that sizes
        // the media tile's frames from it
        let cell_px = view_tui::terminal::cell_pixels().or(model.caps.cell_px);
        model.caps = model.caps.with_cell_px(cell_px);
    }
    let held_before = view_engine::redraw_log::enabled().then(|| model.engine.holds_the_screen());
    effects.extend(update(model, msg));
    if let Some(held_before) = held_before {
        if held_before != model.engine.holds_the_screen() {
            view_engine::redraw_log::note(|| format!("held_screen={}", !held_before));
        }
    }
    // the answer to nvim's `VimEnter` request is kept aside here and
    // written below, between the takeover batch and the attach: the
    // takeover is in force before nvim reads the answer, so the settled
    // screen is still drawn once with the surfaces view's, and the attach
    // behind the answer is no longer a call nvim works through before it
    // can read that answer -- the hook's own wait for a UI applies it
    // either way (`view_engine::process`'s `late_attach_cmd`).
    let (held, effects): (Vec<Effect>, Vec<Effect>) =
        if matches!(stage, crate::native::Stage::VimEnter) {
            effects
                .into_iter()
                .partition(|eff| matches!(eff, Effect::Reply { .. }))
        } else {
            (Vec::new(), effects)
        };
    crate::vlog::log_layout(model, &layout);
    for eff in effects {
        // the session holds the record's path and the config it is keyed
        // on, which the executor has no reach to
        if let Effect::RecordAnnounced { keys } = &eff {
            follow_ups.native.record_announced(keys);
            continue;
        }
        if holding && follow_ups.native.holds(&eff) {
            follow_ups.native.hold_input(eff);
            continue;
        }
        // read off what is actually going to the engine rather than off the
        // message that produced it: a key a native overlay claimed never
        // reaches nvim at all, and a glyph predicted for one would stand
        // over a buffer nobody typed into
        if let Effect::Rpc(call) = &eff {
            note_engine_call(model, call, follow_ups.speculate);
        }
        // `Executor::run` cannot self-announce an unwired `toast_timer`
        // degrade the way its every other effect arm may: these are the
        // effects whose degrade means "tell `update()` its answer was
        // dropped," which needs a `Msg` folded back through `update()`
        // itself, and `run` has no `&mut Model` of its own to do that with
        // -- nor, with no channel wired, anything to send one on. `dispatch`
        // does, so the fold happens here instead of inside `run`'s own match
        // -- recursing into `dispatch` reuses its whole pipeline (follow-ups,
        // speculation, vlog) for the synthesized `Msg` rather than
        // hand-rolling a second copy of it. Never reached outside a bare test
        // `Executor`: every real executor wires `toast_timer` (see `run`'s own
        // comment on that), which is also why the spawn-failure half of the
        // same degrade lives in `run`, where the channel exists to carry it.
        let dropped = executor.toast_timer.is_none().then(|| match &eff {
            Effect::AiTrustSet { verb, .. } => Some(Msg::AiTrustResolved {
                trusted: false,
                verb: verb.clone(),
            }),
            Effect::ReprobeExternalWrite { path } => Some(Msg::ExternalWatchDegraded {
                reason: reprobe_unscheduled(path),
            }),
            Effect::ScheduleAnimTick { .. } => Some(Msg::AnimDropped),
            _ => None,
        });
        if let Some(Some(answer)) = dropped {
            let sub_flow = dispatch(model, executor, follow_ups, answer);
            if sub_flow != Flow::Continue {
                flow = sub_flow;
                break;
            }
            continue;
        }
        match executor.run(eff) {
            Flow::Continue => {}
            other => {
                flow = other;
                break;
            }
        }
    }
    if flow == Flow::Continue {
        for eff in follow_ups.theme.follow_up(model, trigger) {
            match executor.run(eff) {
                Flow::Continue => {}
                other => {
                    flow = other;
                    break;
                }
            }
        }
    }
    // the takeover and the reply behind it are written while nvim sits
    // blocked inside `VimEnter`, so each one's own place in that block is
    // what the `takeover` topic records
    let taking_over = matches!(stage, crate::native::Stage::VimEnter) && crate::vlog::capturing();
    let mut native = if flow == Flow::Continue {
        let native = follow_ups.native.follow_up(model, stage);
        if taking_over {
            crate::vlog::takeover_opened();
        }
        native
    } else {
        Vec::new()
    };
    // split at the first call the batch could not swallow, which is the
    // attach: the batch leads so it is in force before nvim reads the
    // answer, and the attach follows the answer so nvim is not working
    // through it, the tty claim and whatever they queue before it can read
    // that answer
    let attach_on = native
        .iter()
        .position(|eff| !matches!(eff, Effect::Rpc(RpcCall::Takeover { .. })))
        .unwrap_or(native.len());
    let attach = native.split_off(attach_on);
    if flow == Flow::Continue {
        flow = run_in_wire_order(executor, native, taking_over);
    }
    // whatever those passes decided: nvim is blocked inside the request
    // this answers, and a pass that stopped early still owes the answer --
    // an editor left waiting inside `VimEnter` has no way out but view's
    // own exit
    let answered = run_in_wire_order(executor, held, taking_over);
    // and the answer's own verdict is this pass's whenever the passes ahead
    // of it had none: a connection that died between the last effect and
    // the reply is a lost engine the loop has to hear about, where a
    // `Continue` returned over it sends the cutover on to replay the resize
    // and every buffered key into a corpse
    if flow == Flow::Continue {
        flow = answered;
    }
    if flow == Flow::Continue {
        flow = run_in_wire_order(executor, attach, taking_over);
    }
    if flow == Flow::Continue {
        for eff in follow_ups.native.release_input() {
            if let Effect::Rpc(call) = &eff {
                note_engine_call(model, call, follow_ups.speculate);
            }
            flow = executor.run(eff);
            if flow != Flow::Continue {
                break;
            }
        }
    }
    if flow != Flow::Continue {
        follow_ups.native.drop_held_input();
    }
    flow
}

/// Whether `msg` is input whose engine-bound effects the native session
/// may hold ([`crate::native::NativeSession::holds`] decides per effect).
fn is_held_kind(msg: &Msg) -> bool {
    matches!(
        msg.unmarked(),
        Msg::Key(_) | Msg::Mouse(_) | Msg::Paste(_) | Msg::Resized { .. }
    )
}

/// Runs `effects` in the order they go on the wire, stamping each on the
/// `takeover` topic while `stamping`, and stops at the first effect whose
/// flow is not `Continue`.
fn run_in_wire_order<E: EngineOps>(
    executor: &Executor<E>,
    effects: Vec<Effect>,
    stamping: bool,
) -> Flow {
    for eff in effects {
        let call = stamping.then(|| crate::vlog::takeover_call(&eff));
        let flow = executor.run(eff);
        if let Some(call) = call {
            crate::vlog::log_takeover(&call);
        }
        if flow != Flow::Continue {
            return flow;
        }
    }
    Flow::Continue
}

/// The loop's running fold of both sides of the engine connection into the
/// one supervision reading `update()` acts on.
///
/// One fold rather than a watch-shaped notice each, because at most one
/// condition notice is ever shown ([`view_core::model::Messages::set_native_condition`]):
/// two callers raising and retracting that single slot from opposite
/// verdicts would clear each other's text on alternate passes and repaint
/// the frame every time.
#[derive(Debug, Default)]
struct SupervisionFold {
    /// The wedge the previous pass saw, so a healthy pass that follows a
    /// healthy pass can be recognised without a clock read.
    wedge: Option<WedgeKind>,
    /// When the current *episode* was first observed -- the first pass that
    /// saw any wedge at all, not the first that saw this kind. `None` while
    /// there is none.
    since: Option<std::time::Instant>,
}

impl SupervisionFold {
    /// Folds this pass's verdict into the message the loop dispatches, or
    /// `None` when there is nothing new to say.
    ///
    /// The steady state -- no wedge now, none last pass, which is every pass
    /// of a healthy session -- costs two discriminant comparisons and returns
    /// before any clock is read, any message is built, or any dispatch
    /// happens. Everything past that early return is paid for only by a
    /// connection that has actually gone quiet.
    ///
    /// A wedged pass dispatches on every pass rather than only on the
    /// transition. What that buys is a banner whose wording tracks its own
    /// condition -- a reconnect counts attempts, and a wedge that changes
    /// kind re-words itself -- with no transition table to keep in step. The
    /// re-assert itself is idempotent: `Messages::clear` retains view's own
    /// notices, so an engine's `msg_clear` cannot take a live condition down.
    fn note(&mut self, observed: Option<WedgeKind>) -> Option<Msg> {
        if observed.is_none() && self.wedge.is_none() {
            return None;
        }
        let now = std::time::Instant::now();
        if observed != self.wedge {
            self.wedge = observed;
            // the clock belongs to the outage, not to its classification: a
            // write-side stall that later reads as a read-side one is the
            // same connection still quiet, and re-anchoring here would show
            // a user who has waited a minute a readout starting from zero
            self.since = match (observed, self.since) {
                (None, _) => None,
                (Some(_), opened @ Some(_)) => opened,
                (Some(_), None) => Some(now),
            };
        }
        let observed_for = self.since.map_or(std::time::Duration::ZERO, |opened| {
            now.saturating_duration_since(opened)
        });
        Some(Msg::EngineLiveness {
            wedge: observed,
            observed_for,
        })
    }

    /// How long the loop may wait before the visible readout would be
    /// wrong, or `None` while nothing is showing one.
    ///
    /// Costs nothing outside a wedge: the option is `None` and the caller's
    /// existing deadline is returned untouched. Inside one it is the whole
    /// reason the elapsed seconds move at all -- a quiet engine sends
    /// nothing to wake the loop with, so a loop that only woke on traffic
    /// would paint `(31s)` and hold it there until the wedge ended.
    fn readout_deadline(&self) -> Option<std::time::Duration> {
        self.wedge.map(|_| READOUT_RESOLUTION)
    }
}

/// Reads both sides of the engine connection once and folds them into the
/// supervision message the loop dispatches, or `None` when neither side has
/// anything new to say.
///
/// Costs five atomic loads on the steady-state pass: two relaxed loads for
/// the write side's queue reading ([`OutboxStallWatch::observe`], which never
/// takes the engine's writer lock -- a wedge is precisely the state in which
/// that lock is held by a thread parked inside a write), one acquire load of
/// the connection's closed flag ([`EngineHandle::is_closed`]), and the pair
/// [`HeartbeatWatch::observe`] reads to answer whether any probe is
/// outstanding at all. Four more follow in the same pass from
/// [`watch_deadline`], which asks the same watch for a deadline: that same
/// pair again, plus the paused flag and the cadence anchor the prospective
/// deadline is dated from.
///
/// The steady state named here is the exact one all four of those questions
/// short-circuit on: nothing queued for the writer and no probe owed an
/// answer. It costs no lock, no allocation, no walk of the message log and
/// no dispatch. The one reading it does pay for is the clock, once, in
/// [`HeartbeatWatch::poll_deadline`]: a session whose heartbeat cadence is
/// running is always owed another probe, and the deadline that catches an
/// engine wedging between two passes is an instant in the future whether or
/// not a probe happens to be outstanding at this one. The write side still
/// declines the clock on the same evidence its observation does
/// ([`OutboxStallWatch::poll_deadline`]), and pays one `Instant::now()` only
/// on a pass with output pending; a pass with a probe outstanding reads the
/// send-time log in addition to the cadence anchor and takes the same single
/// reading -- both bought by a connection that is demonstrably mid-something
/// rather than by every keystroke.
///
/// Nothing is sent from here at all: the send lives on the engine's own
/// prober thread, so this call cannot await RPC however wedged the engine
/// is, which is the only reason a paint loop can afford to ask on every
/// pass.
fn note_supervision(
    fold: &mut SupervisionFold,
    write: &mut OutboxStallWatch,
    read: &HeartbeatWatch,
    handle: &EngineHandle,
    lost: bool,
    write_lost: bool,
) -> Option<Msg> {
    // a failed write joins the backlog reading rather than replacing it:
    // both describe the same side of the same connection, and the failure
    // is the strongest evidence of it there is -- the outbox watch infers a
    // stall from output that has not moved, while this is the write saying
    // so. It never contributes to `lost`, which is the resolution of a
    // *stop*: a running child that cannot be written to is a wedge with more
    // than one recovery, and `WedgeKind::Dead`'s unattended budget would
    // tear it down with a `qa!` that deletes the swap files the restart is
    // supposed to rehydrate from (see `LoopState::write_lost`)
    let stalled = write.observe(handle) || write_lost;
    // `lost` short-circuits the closed-flag load rather than adding to it:
    // a connection the loop has already resolved as gone is not one this
    // pass has to ask about, and a pass that has not resolved one pays
    // exactly the single acquire load it always did
    let noted = fold.note(wedge_kind(
        stalled,
        read.observe(lost || handle.is_closed()),
        lost,
    ));
    // the cadence, not the transition: `note` re-asserts a live wedge on
    // every pass and `readout_deadline` wakes the loop once a
    // `READOUT_RESOLUTION`, so this writes a line a second for as long as
    // the wedge lasts. That is what a wedge hunt needs -- when it opened,
    // whether the kind changed under it, when it closed -- and it costs a
    // healthy session nothing: the steady state returns `None` above, and
    // the line is built only where `VIEW_LOG` names a file
    if let Some(msg) = &noted {
        crate::vlog::log_with("engine", || format!("supervision verdict {msg:?}"));
    }
    noted
}

/// The soonest either watch -- or the visible readout -- would have
/// something new to say, or `None` when none of them would.
///
/// `None` from one watch means "as long as you like" and never shortens the
/// other's answer; a caller that took the shorter of `None` and a duration
/// as "no wakeup" would sleep through the one condition that was actually
/// arming a deadline.
fn watch_deadline(wakeups: Wakeups<'_>) -> Option<std::time::Duration> {
    let watches = sooner(wakeups.write.poll_deadline(), wakeups.read.poll_deadline());
    let supervised = sooner(watches, wakeups.supervision.readout_deadline());
    let scheduled = sooner(sooner(supervised, wakeups.speculation), wakeups.reconnect);
    let animated = sooner(sooner(scheduled, wakeups.spinner), wakeups.attach_wait);
    sooner(sooner(animated, wakeups.pictures), wakeups.input)
}

/// The nearer of two deadlines, where `None` is "as long as you like" and
/// so never shortens the other.
fn sooner(
    a: Option<std::time::Duration>,
    b: Option<std::time::Duration>,
) -> Option<std::time::Duration> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (only, None) | (None, only) => only,
    }
}

/// Everything that can ask the loop to wake itself up rather than be woken
/// by traffic. All of them are read together on every pass, so they travel
/// together: a caller holding all but one gets a loop that sleeps through
/// the one condition it was arming for.
///
/// The three watches are borrowed and asked for their own deadlines here;
/// speculation's arrives already resolved because it is the one deadline
/// read off the model rather than off a watch, and the model is borrowed
/// mutably everywhere else on the pass.
#[derive(Clone, Copy)]
struct Wakeups<'a> {
    write: &'a OutboxStallWatch,
    read: &'a HeartbeatWatch,
    supervision: &'a SupervisionFold,
    speculation: Option<std::time::Duration>,
    /// When the next reconnect attempt comes due, resolved for the same
    /// reason speculation's is: it is read off a schedule the loop owns
    /// rather than off a watch, and a dead connection sends nothing that
    /// would otherwise wake the loop to take the attempt.
    reconnect: Option<std::time::Duration>,
    /// When the agent panel's spinner owes its next frame
    /// ([`spinner::expire`]) -- the one wakeup here that exists to move
    /// something on screen rather than to re-read something off the wire.
    ///
    /// [`spinner::expire`]: crate::spinner::expire
    spinner: Option<std::time::Duration>,
    /// What is left of [`ATTACH_DEADLINE`], for the one pass that has to
    /// happen without the engine sending anything: a child parked at a
    /// startup prompt never reaches `VimEnter`, and a loop woken only by
    /// traffic would never attach and so would hold its shell frame for the
    /// whole session.
    attach_wait: Option<std::time::Duration>,
    /// When the terminal is owed a render after the frame that gave it its
    /// first picture ([`view_tui::terminal::Term::pictures_due`]): kitty draws
    /// none on the render that places it, and a frame nothing follows would
    /// leave it blank.
    pictures: Option<std::time::Duration>,
    /// What is left of nvim's `ttimeoutlen` for a key code the terminal has
    /// only half delivered
    /// (`view_tui::input::InputSource::next_deadline`). The terminal
    /// sends nothing more until the user presses another key, so a loop
    /// woken only by traffic would hold the `<M-[>` a bare `ESC [` resolves
    /// to until the next keystroke -- and then deliver it behind that one.
    input: Option<std::time::Duration>,
}

/// Waits for the loop's next message, bounded by whichever watch has a
/// deadline. `None` means the wait expired with nothing delivered and the
/// caller should re-read both sides of the connection.
///
/// Unbounded whenever nothing asks for a wakeup, which is a session whose
/// heartbeat is paused with no prediction pending: with no probe coming and
/// none owed there is no silence either watch could report on, and with
/// nothing painted ahead of the engine there is no age bound to keep, so the
/// loop sleeps until a keystroke, a redraw or an engine request wakes it. A
/// prediction is what turns that same silence into a bounded wait: it is
/// painted over the authoritative grid on a promise about wall-clock time,
/// and the pass that keeps the promise has to be a pass the loop takes. A
/// session whose engine
/// connection is gone is not that case -- its prober retires on the first
/// tick the connection refuses, and the watch it leaves behind keeps asking
/// to be read again one threshold later, which is the cadence a recovery or
/// a resolution is noticed on rather than a wait to be slept through.
/// A live cadence always bounds the wait, and for the wedged case that
/// bound is the entire point: a wedged engine emits no redraws, so an
/// operator who stops typing -- or who never typed at all, since a wedge
/// can open while the session is idle -- would otherwise be told nothing at
/// all. The bound is not a periodic wakeup a healthy session pays: the
/// engine's own answer arrives first on every pass and the next wait is
/// recomputed from the tick that answer belongs to.
/// How many messages already waiting behind the one [`wait_for_msg`]
/// returned move into the loop's own queue in one pass.
///
/// The channel's own capacity, so the queue beside it never holds more than
/// the bound `sync_channel` already enforces and a producer faster than the
/// loop blocks on the channel exactly as it did. Bounded rather than
/// drained to empty because the drain runs ahead of the dispatch it feeds:
/// a producer refilling as fast as this reads would otherwise hold the pass
/// here with nothing dispatched.
#[cfg(any(not(unix), test))]
const DRAINED_BATCH: usize = crate::startup::MSG_CHANNEL_CAPACITY;

/// [`wait_for_msg`] with whatever had already arrived behind its own
/// message taken into `pending`, so the loop can tell a pass that holds
/// undispatched input from one that does not and defer its frame
/// accordingly.
///
/// The queue is popped before the channel is read, which keeps delivery
/// order, and refilled only once it has emptied, so a frame deferred
/// against it is owed for the length of one drained batch. A message
/// arriving on its own leaves the queue empty and the pass paints where it
/// always did: the cost is one `try_recv` that finds nothing.
///
/// The unix loop has no use for this -- its wait drains the terminal
/// itself, into the same queue -- but the pass that paints reads the queue
/// on both platforms, and an unbracketed paste is a flood of discrete keys
/// on both.
#[cfg(any(not(unix), test))]
fn wait_for_msg_drained(
    msg_rx: &mpsc::Receiver<Msg>,
    wakeups: Wakeups<'_>,
    pending: &mut std::collections::VecDeque<Msg>,
) -> Option<Result<Msg, mpsc::RecvError>> {
    if let Some(msg) = pending.pop_front() {
        return Some(Ok(msg));
    }
    let received = wait_for_msg(msg_rx, wakeups)?;
    if received.is_ok() {
        for _ in 0..DRAINED_BATCH {
            match msg_rx.try_recv() {
                Ok(msg) => pending.push_back(msg),
                // a disconnect is reported by the next wait, which returns
                // the error rather than dropping the messages ahead of it
                Err(_) => break,
            }
        }
    }
    Some(received)
}

#[cfg(any(not(unix), test))]
fn wait_for_msg(
    msg_rx: &mpsc::Receiver<Msg>,
    wakeups: Wakeups<'_>,
) -> Option<Result<Msg, mpsc::RecvError>> {
    let Some(deadline) = watch_deadline(wakeups) else {
        return Some(msg_rx.recv());
    };
    match msg_rx.recv_timeout(deadline) {
        Ok(msg) => Some(Ok(msg)),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(mpsc::RecvError)),
    }
}

/// Ends the session's agent when [`run`]'s frame is torn down, whichever
/// way it leaves.
///
/// A guard rather than a call before each `return`: `run` has five exits and
/// an error path through `?`, and a shutdown missing from any one of them is
/// an agent child that outlives the editor with no way for the user to see
/// it, let alone stop it.
struct AgentShutdown(crate::ai_worker::AiWorker);

impl Drop for AgentShutdown {
    fn drop(&mut self) {
        self.0.shutdown();
        crate::vlog::log("exit", "agent stopped");
    }
}

/// The terminal-input handle [`run`] polls and drains inline: the pollable
/// handle `view-tui` exposes on unix, and nothing at all elsewhere (the
/// non-unix loop still receives input from the dedicated thread through
/// the message channel). An alias rather than a `#[cfg]`-gated parameter
/// so `main.rs` has one call shape per function instead of a duplicated
/// call per platform.
#[cfg(unix)]
pub type TermInput<'a> = &'a mut view_tui::input::InputSource;
#[cfg(not(unix))]
pub type TermInput<'a> = &'a mut ();

/// What [`run`] takes from the input side alongside the message channel:
/// the resize cell every frame consults, the platform's terminal-input
/// handle, and the paths the command line named for view to open itself.
/// One parameter keeps `run`'s signature at the arity the caller can still
/// read.
pub struct InputHandles<'a> {
    pub term_size: view_tui::terminal::TermSizeCell,
    pub input: TermInput<'a>,
    /// The pictures and media the command line named, opened ahead of the
    /// first key.
    pub opens: Vec<std::path::PathBuf>,
}

/// The loop's first messages: the command line's own opens, when it named
/// any, so they fold before the first wait for input.
fn seeded_with(opens: Vec<std::path::PathBuf>) -> std::collections::VecDeque<Msg> {
    let mut pending = std::collections::VecDeque::new();
    if !opens.is_empty() {
        pending.push_back(Msg::OpenPaths { paths: opens });
    }
    pending
}

/// Turns one delivered wakeup into the `Msg` the loop dispatches, taking
/// the connection-level bookkeeping that has to happen exactly once per
/// message and cannot happen inside `update()`: the pure fold has no engine
/// to ask and no clock to read.
///
/// A function rather than a `match` inline in [`run`] so the bookkeeping is
/// reachable without a terminal, an executor or a loop -- every arm here is
/// a place a connection-level fact enters the model, and an arm nothing can
/// call is an arm nothing can prove.
///
/// `None` means the wakeup carried nothing this session should act on: a
/// terminal message belonging to a connection it has already replaced.
/// The whole stop, in the shape [`step`] resolves it from -- or `None` when
/// the child is still running and so there is no stop to resolve.
///
/// Observes the child rather than stopping it
/// ([`Engine::leave_report_if_exited`], never `leave_report`): the only caller
/// is the failed-write arm, which holds evidence about a pipe and none about
/// the process behind it.
///
/// A named function rather than a closure spelled out at each of `run`'s
/// dispatch sites: three copies of "what counts as a stop" is exactly the
/// drift `step` exists to prevent.
pub(crate) fn engine_stop(engine: &mut Engine) -> Option<crate::recovery::EngineStop> {
    let (exit, leave) = engine.leave_report_if_exited()?;
    Some(crate::recovery::EngineStop { exit, leave })
}

/// Whether `received` is the stop of the engine a branch stopped on
/// purpose, which the branch accounts for: the replacement takes over,
/// or the restart after a failed one does.
pub(crate) fn stopped_by_branch(
    received: &Result<Msg, mpsc::RecvError>,
    state: &LoopState,
) -> bool {
    let stopped = matches!(received, Ok(Msg::EngineStopped { generation, .. })
        if state.branch_stopped == Some(*generation));
    if stopped {
        crate::vlog::log("engine", "dropped the stop of the engine a branch replaced");
    }
    stopped
}

fn intake(
    received: Result<Msg, mpsc::RecvError>,
    engine: &mut Engine,
    pump: &view_engine::DamagePump,
    model: &mut Model,
) -> Option<Msg> {
    Some(match received {
        Ok(Msg::RedrawReady) => {
            // the census is written here rather than at the dispatch below,
            // because the reading of when the reader thread folded this batch
            // is only in hand at the drain
            let (events, folded_at) = pump.take_damage_folded();
            crate::vlog::log_redraw_census(&events, folded_at);
            Msg::Redraw(events)
        }
        Ok(Msg::HeartbeatReply { generation }) => {
            // recorded here rather than in `update()`: this is the runtime
            // loop's own thread, the same one that folds the verdict a pass
            // later, so the acknowledgement and the reading of it are
            // ordered by the loop itself rather than by the memory model
            engine.heartbeat.record_ack(generation);
            Msg::HeartbeatReply { generation }
        }
        // a stop belonging to a connection this session has already
        // replaced. One loop channel serves every engine a session opens,
        // and the reader of a replaced engine posts its stop only after the
        // replacement is live -- the restart's own teardown is what
        // produces it. Acted on, it would resolve against the engine now
        // running: `wait_exit` below would kill the healthy replacement,
        // and the session would report the death it had just recovered
        // from. There is nothing left to do about a connection that is
        // gone and already succeeded, so it is dropped outright.
        Ok(Msg::EngineStopped { generation, .. }) if generation != engine.generation() => {
            crate::vlog::log_with("engine", || {
                format!(
                    "dropped a stop from replaced engine generation {generation} (running {})",
                    engine.generation()
                )
            });
            return None;
        }
        // a registration reply from a replaced connection answers a
        // registration the replacement never sent, and counted against the
        // replacement's own it would release held input early
        Ok(Msg::MappingsClaimed { generation, .. }) if generation != engine.generation() => {
            crate::vlog::log_with("native", || {
                format!(
                    "dropped claims from replaced engine generation {generation} (running {})",
                    engine.generation()
                )
            });
            return None;
        }
        // a claim answer from a replaced connection would release input
        // held for the replacement's own claim, which has not run yet
        Ok(Msg::StdoutTtyClaimed { generation }) if generation != engine.generation() => {
            crate::vlog::log_with("native", || {
                format!(
                    "dropped a tty claim answer from replaced engine generation {generation} \
                     (running {})",
                    engine.generation()
                )
            });
            return None;
        }
        // an answer from a replaced connection names a window in an engine
        // that is gone, and read against the replacement's grids it could
        // give the keyboard back to a window the cursor never stayed in
        Ok(Msg::WindowLeft {
            generation: Some(generation),
            ..
        }) if generation != engine.generation() => {
            crate::vlog::log_with("native", || {
                format!(
                    "dropped a leave answer from replaced engine generation {generation} (running {})",
                    engine.generation()
                )
            });
            return None;
        }
        // a closed-window notice from a replaced connection names a handle
        // the replacement numbers afresh, and could close a surface whose
        // live window now carries it
        Ok(Msg::NativeWindowGone {
            generation: Some(generation),
            ..
        }) if generation != engine.generation() => {
            crate::vlog::log_with("native", || {
                format!(
                    "dropped a closed-window notice from replaced engine generation {generation} \
                     (running {})",
                    engine.generation()
                )
            });
            return None;
        }
        // a hand-off from a replaced connection names a window in an engine
        // that is gone, and would hold paint over one the replacement never
        // drew
        Ok(
            Msg::OpenHandedOver {
                generation: Some(generation),
                ..
            }
            | Msg::OpenSettled {
                generation: Some(generation),
            },
        ) if generation != engine.generation() => {
            crate::vlog::log_with("native", || {
                format!(
                    "dropped a hand-off from replaced engine generation {generation} (running {})",
                    engine.generation()
                )
            });
            return None;
        }
        Ok(ref msg) if replaced::dropped(msg, engine.generation()) => return None,
        Ok(Msg::EngineStopped { generation, reason }) => {
            // An editor that announced its exit is read with one
            // `try_wait` and left to end its jobs after the restore. Any
            // other gets the same bounded (up to `shutdown_timeout`) block
            // as the `Flow::EngineLost` arm in `run`, but the reader
            // thread's stream has already ended by the time this fires, so
            // the `qa!` send is a harmless no-op and the first `try_wait`
            // typically finds the child already exited.
            let exit = engine.wait_exit();
            let leave = engine.handle.leave();
            let verdict = model.supervision.note_engine_leave(exit, leave.clone());
            let recoverable = verdict.recovers();
            crate::vlog::log_with("engine", || {
                format!("stop from the reader leave={leave:?} verdict={verdict:?}")
            });
            // stashed on the model rather than reported here: this loop
            // runs behind the terminal's raw-mode alternate screen, so
            // `main` reports it only after `run` returns and the
            // terminal is restored (see Msg::EngineStopped's doc). A
            // recovery clears it again -- a session that came back has no
            // fatal reason left to print at exit.
            model.fatal_reason = reason.clone();
            if recoverable {
                // passed through rather than resolved into a quit: the
                // supervision fold owns this connection from here, and the
                // stop is a state to report and offer recovery from
                Msg::EngineStopped { generation, reason }
            } else if verdict == StopVerdict::Left {
                // a server view leaves running has no status to read
                Msg::EngineDown(ExitInfo {
                    code: Some(0),
                    by_signal: false,
                })
            } else {
                Msg::EngineDown(exit)
            }
        }
        Ok(m) => m,
        Err(_) => Msg::EngineDown(ExitInfo {
            code: None,
            by_signal: false,
        }),
    })
}

/// Runs the unified loop until `update()` produces `Effect::Quit` or a
/// terminal I/O error occurs, returning the final `Model` alongside the
/// process exit code on the former (the caller persists the model's
/// last-derived theme for the next startup's cold-start cache; see
/// `theme_cache` in `main.rs`).
///
/// The message channel's two halves, bundled into one parameter: `rx` is
/// `run()`'s own blocking receive end, while `tx` is cloned once more into
/// the toast-expiry timer thread the same way `start_pump`'s sink already
/// holds its own clone from before `run()` starts.
/// A bare tuple would satisfy the same arg-count constraint but loses the
/// field names at every call site; a struct keeps `tx`/`rx` self-labeling
/// where `run()`'s doc comment already talks about both by name.
pub struct MsgChannel {
    pub tx: crate::wake::LoopSender,
    pub rx: mpsc::Receiver<Msg>,
    /// The terminal-loan channel's send half, which the startup executor
    /// already holds a clone of, and the receive half the loop drains.
    pub loans: (
        mpsc::Sender<view_core::msg::TerminalLoan>,
        mpsc::Receiver<view_core::msg::TerminalLoan>,
    ),
}

/// Which of the three startup lines the loop's paint site has already
/// written, so each is written once for the frame it describes.
///
/// All three under the `"startup"` `VIEW_LOG` topic, whose line prefix is
/// the milliseconds since process start: a startup timeline is read off
/// those numbers against the shell frame's own line and nvim's
/// `--startuptime`. "Written" is the frame being handed to the terminal
/// writer: all three are logged just above the `draw_surface` call that
/// renders them, so each stamp is a fraction of a millisecond early and
/// all three are early by the same step, which is what a timeline read
/// across them needs.
#[derive(Default)]
struct StartupMilestones {
    /// A paint pass found something to draw for the first time.
    painted: bool,
    /// The first frame the engine's own flush produced was written: the
    /// tabline and the statusline, over whatever grid nvim has sized so
    /// far.
    chrome: bool,
    /// The first frame carrying a window's buffer text was written.
    content: bool,
}

/// How long a startup may go without nvim's `VimEnter` before view
/// attaches anyway ([`Msg::AttachDeadline`]).
///
/// Timed from the pass that finds the attach still owed rather than from
/// the spawn: the loop's first pass for the engine view starts with, the
/// pass after [`Model::rearm_attach`] for a replacement. Each engine gets
/// the whole cap, so a restart late in a session is bounded the same way
/// the start was.
///
/// The signal this waits for is `VimEnter`, which a healthy session reaches
/// in about a tenth of this on the configs measured; the cap is what a
/// session that does not reach it at all gets instead. A startup parked on
/// a `vim.fn.input()`, a `-- More --` prompt or a first-launch plugin
/// install never fires `VimEnter`, and until view attaches, nvim has
/// nowhere to draw that prompt and no way to be answered. Generous rather
/// than tight on purpose: a value near a normal startup would attach
/// mid-`init.lua` on any loaded host, which is the cost the late attach
/// exists to avoid.
pub(crate) const ATTACH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);

/// How long the loop may go on deferring a frame to input it has already
/// decoded.
///
/// One frame's worth of time at the rate a terminal is drawn, which is the
/// age at which a screen held back stops being a frame nobody could have
/// seen and starts being a screen that lags the keys. A paste long enough
/// to cross it pays a frame per frame's time rather than a frame per key,
/// and what is on screen stays within one frame of what view has taken in,
/// whatever the paste's length. A keystroke arriving on its own leaves the
/// queue empty and never reaches this bound.
const FRAME: std::time::Duration = std::time::Duration::from_millis(16);

/// Settles the model once the frame rendered from it reached the terminal:
/// nothing is owed until it changes again, and an open question may now
/// read keys.
pub(crate) fn frame_reached_terminal(model: &mut Model) {
    model.dirty = false;
    model.note_frame_painted();
}

/// What is left of [`ATTACH_DEADLINE`] at `now`, or `None` once view has
/// attached.
///
/// `Some(ZERO)` is the deadline itself and never means "no wakeup": the
/// caller attaches on that pass.
fn attach_wait_left(model: &Model, started: Instant, now: Instant) -> Option<std::time::Duration> {
    model
        .awaits_attach()
        .then(|| ATTACH_DEADLINE.saturating_sub(now.saturating_duration_since(started)))
}

/// `update()` marks `model.dirty`, and the loop blocks in
/// `wait_for_msg`, which a redraw, a keystroke, or an engine request
/// wakes directly.
///
/// The loop body runs no timer of its own, but an idle session is not a
/// silent one: the read side's heartbeat is answered on this same channel
/// every
/// [`HEARTBEAT_PROBE_INTERVAL`](view_engine::heartbeat::HEARTBEAT_PROBE_INTERVAL),
/// so a session with nobody typing wakes at that cadence, records the
/// acknowledgement in [`intake`], marks nothing dirty and paints nothing.
/// Those wakeups are what the read side's deadline is measured against
/// rather than something it sits beside: the block is bounded by whichever
/// watch asks for the sooner look -- engine-bound output pending on the
/// write side, a probe still unanswered on the read side, or, with neither
/// true, the instant the next probe could itself have gone unanswered for a
/// threshold (see [`watch_deadline`]). The last of those is the one an idle
/// user's session runs on, and an engine that keeps answering never reaches
/// it. A pending prediction adds a fourth and much shorter look, because
/// its age bound is a promise about wall-clock time that only a pass can
/// keep (see [`crate::speculate::next_expiry`]); it is armed only while
/// something is painted ahead of the engine, so an idle session's wait is
/// exactly the wait it always was.
///
/// # Latency
///
/// [`drain_osc52`] runs on this loop thread, once per pass, ahead of
/// `draw_surface` -- it is not off the hot path the way the clipboard
/// worker (`crate::clipboard::spawn`, a dedicated thread) is. Its cost is
/// bounded rather than eliminated: the common case (no `Osc52Copy` queued
/// this pass, the overwhelming majority of passes) is one non-blocking
/// `try_recv()` returning empty, no syscall and no allocation. The rare
/// case (a yank just happened) costs exactly one bounded write+flush --
/// [`view_core::msg::OSC52_MAX_PAYLOAD_BYTES`] caps the base64-encoded
/// payload at 100 KiB before it ever reaches the sink, so the worst case
/// this pass can add is one syscall pair on a fixed-size buffer, not an
/// unbounded one. A
/// transient write error or an over-cap payload is logged and skipped
/// rather than retried or escalated, so this never turns into a stall the
/// way an engine-bound write can (see `OutboxStallWatch`).
///
/// A restart is the one call this loop makes that blocks on the engine: it
/// tears the dead one down and brings its replacement up before the pass
/// continues. It runs at most once per engine death, on a transition the
/// user asked for or the auto-recovery rule took, and never on a
/// steady-state pass -- the same terms the bounded `wait_exit` teardown
/// already runs on (see [`crate::recovery::restart_engine`]).
///
/// The read-side liveness watch runs on this thread too, and costs this
/// loop seven atomic loads and one monotonic clock read per steady-state
/// pass: three in `note_engine_liveness` (the connection's closed flag,
/// plus the sent and acknowledged generations) and four more when
/// [`watch_deadline`] asks the same watch what deadline to arm -- that
/// generation pair again, the paused flag, and the cadence anchor the
/// reading is dated against. No lock and no send in that state -- it cannot
/// block on the very connection it is asking about. Its recurring cost is
/// the wakeup rather than the fold: one extra pass every probe interval,
/// ending in a dispatch that produces no effect and no paint.
///
/// Speculation's own deadline costs the steady-state pass one length read
/// on an empty list -- [`crate::speculate::next_expiry`] returns before any
/// clock is read, exactly as the per-pass expiry site does. Inside a typing
/// burst it costs one monotonic clock read and one saturating subtraction
/// per pending prediction, and the list is bounded by what a person can
/// type inside [`SPECULATION_MAX_AGE`]: single digits of cells, a walk far
/// shorter than the frame it precedes.
///
/// [`SPECULATION_MAX_AGE`]: view_core::native::speculate::SPECULATION_MAX_AGE
///
/// Returns the model, the exit code and the session recorder, whose clip in
/// flight is waited for once the terminal is restored. The engine, and the
/// branch replacing it, stay the caller's on every return, `Err` included,
/// so the caller restores the terminal and then ends them
/// ([`Engine::finish_exit`], [`crate::dvr::branch::end_unused`]).
///
/// # Errors
///
/// Returns the underlying `std::io::Error` if a terminal paint fails (the
/// `Model` is dropped on this path along with everything else on the
/// stack; an aborted session has no last-good theme worth persisting).
#[cfg_attr(not(unix), allow(unused_variables))]
pub fn run(
    mut model: Model,
    session: EngineSession<'_>,
    msg_channel: MsgChannel,
    inputs: InputHandles<'_>,
    follow_ups: &mut FollowUps<'_>,
    term: &mut Term,
    ai_agent: view_ai::AgentSpec,
) -> anyhow::Result<(Model, i32, Option<crate::dvr::DvrLoop>)> {
    let EngineSession {
        engine,
        mut pump,
        respawn,
        flight,
        reattach,
    } = session;
    let MsgChannel {
        tx: msg_tx,
        rx: msg_rx,
        loans: (loans_tx, loans_rx),
    } = msg_channel;
    let InputHandles {
        term_size,
        input,
        opens,
    } = inputs;
    // taken before `msg_tx` moves into the executor: the wait below rearms
    // this exact waker, and a loop polling fds with no waker wired would
    // sleep through every channel send
    #[cfg(unix)]
    let waker = msg_tx.waker().cloned().ok_or_else(|| {
        anyhow::anyhow!("the unix runtime loop requires a wake-wired message sender")
    })?;
    let mut pending = seeded_with(opens);
    // when the last frame reached the terminal, which is what bounds the
    // frames a drained batch defers (see `FRAME`)
    let mut last_paint = Instant::now();
    #[cfg(unix)]
    let mut wait_state = wait::WaitState::default();
    let (clipboard_tx, clipboard_rx) = mpsc::channel();
    let (osc52_tx, osc52_rx) = mpsc::channel();
    // the route, not the handle: the worker answers whichever engine this
    // session currently has, and a restart re-points it rather than
    // starting a second worker (see `ReplyRoute`)
    let clipboard_route = crate::clipboard::ReplyRoute::new(engine.handle.clone());
    // kept alive for the session's duration; the worker exits once every
    // `clipboard_tx` clone (held by `channels` and by `executor`) drops at
    // the end of this function, same lifetime as the engine's own
    // reader/writer threads
    let terminal_copies =
        crate::clipboard::TerminalCopies::for_this_session(osc52_tx.clone(), &msg_tx);
    let tmux_copies = terminal_copies.through_tmux();
    let _clipboard_worker = crate::clipboard::spawn(
        clipboard_route.clone(),
        clipboard_rx,
        msg_tx.clone(),
        terminal_copies,
    )?;
    let (picker_tx, picker_rx) = mpsc::channel();
    // kept alive for the process's duration, the same shape as
    // `_clipboard_worker` above: the matcher worker exits once `picker_tx`
    // drops at the end of this function
    let _picker_worker = view_native::picker::matcher::spawn(picker_rx, msg_tx.clone())?;
    // built from the model's own cwd, resolved once at startup
    // (`main.rs`'s `Model::with_cwd`) and never reassigned afterward, so an
    // engine restart's fresh `Executor` re-wiring this same worker (below)
    // still targets the one project this session was ever asked about
    model.ai_panel_mut().configured_agent = ai_agent.label();
    let ai = crate::ai_worker::AiWorker::new(ai_agent, model.cwd.clone(), msg_tx.clone())
        .with_home(model.ai_panel().home().map(std::path::Path::to_path_buf));
    // declared here so every way out of this function -- the quit returns
    // below and the `?` on a terminal write alike -- signals the agent
    // child, which no refcount can promise (see `AiWorker::shutdown`)
    let _ai_shutdown = AgentShutdown(ai.clone());
    let (ai_context_tx, ai_context_rx) = mpsc::channel();
    // the route, not the handle, for the same reason `clipboard_route` is:
    // a restart re-points this worker at the fresh engine rather than
    // starting a second one (see `ai_context_worker::OpsRoute`)
    let ai_context_route = crate::ai_context_worker::OpsRoute::new(engine.handle.clone());
    // kept alive for the session's duration, the same shape as
    // `_clipboard_worker`: the worker exits once every `ai_context_tx`
    // clone (held by `channels`) drops at the end of this function
    let _ai_context_worker =
        crate::ai_context_worker::spawn(ai_context_route.clone(), ai.clone(), ai_context_rx)?;
    let channels = LoopChannels {
        clipboard: clipboard_tx,
        osc52: osc52_tx,
        tmux_copies,
        picker: picker_tx,
        ai_context: ai_context_tx,
        loans: loans_tx,
        msg: msg_tx,
        ai,
    };
    let mut executor = channels.executor(engine.handle.clone(), clipboard_route.epoch());
    let mut write_stall = OutboxStallWatch::default();
    let mut swap_copies = crate::dvr::branch::SwapCopies::for_this_view();
    let mut supervision = SupervisionFold::default();
    let mut state = LoopState::default();
    let mut reconnect = ReconnectSchedule::default();
    let mut spinner_due: Option<Instant> = None;
    let mut milestones = StartupMilestones::default();
    // the three moments a user reports as lag, which no topic recorded:
    // the wait a keystroke spends, the palette's own open, and the colours
    // arriving on the file. Empty and free with no `VIEW_LOG` sink open
    let mut felt = crate::vlog::FeltLog::default();
    // re-armed below on every transition back into waiting, so a restart's
    // attach is bounded from its own arming rather than from the first one
    let mut attach_started = Instant::now();
    let mut was_waiting = model.awaits_attach();
    // frame-to-frame surface reuse; the paint site below is this loop's
    // only consumer, so the cache's previous-frame invariant holds by
    // construction (startup's pre-attach paints predate the loop and go
    // through their own full render)
    let mut surface_cache = view_surface::SurfaceCache::new();
    let mut dvr = crate::dvr::DvrLoop::start(&model, channels.msg.clone());
    // dropped on every way out of this function, ahead of the terminal's
    // restore, so a session ending mid-video stops the player first
    let mut playing: Option<crate::media::Playing> = None;
    // the tile's player plays inside this process, and is stopped on the
    // same ways out, a panic unwinding through here included
    let _tile_player = crate::media::pane::StopsThePlayer;
    // the browser tile's browser, ended and its profile removed on the same
    // ways out
    let _tile_browser = crate::browser::StopsTheBrowser;
    // the opens asked for while a player runs, played as one run after it
    let mut held: Option<view_core::msg::TerminalLoan> = None;

    loop {
        // ahead of everything else in the pass: every reading below, and
        // every dispatch, addresses the engine this session has now. A
        // replacement performed here rather than where it was asked for
        // happens once, with nothing borrowed from the engine it replaces.
        if state.restart_requested {
            state.restart_requested = false;
            if !reattach.restart_to_session(engine, &model, &channels.msg, &mut state) {
                // a dropped remote connection is the one replacement that
                // waits: the far side is often briefly unreachable, and an
                // immediate retry would spin the ssh client against a host
                // that is still coming back (see `ReconnectSchedule`)
                reconnect.request(
                    reconnects(engine, state.connection_lost),
                    std::time::Instant::now(),
                );
            }
        }
        if let Some(plan) = dvr.as_mut().and_then(crate::dvr::DvrLoop::take_branch) {
            state.branching = true;
            state.branch_stopped = Some(engine.generation());
            *flight = Some(crate::dvr::branch::begin(
                engine,
                plan,
                &mut swap_copies,
                &channels.msg,
            ));
        }
        let bound = (&clipboard_route, &ai_context_route, &executor);
        let landed = flight.as_mut().and_then(|flight| {
            crate::dvr::branch::advance(
                flight,
                engine,
                respawn,
                &mut model,
                &channels,
                bound,
                &mut swap_copies,
            )
        });
        let branching = landed.is_some();
        if branching {
            *flight = None;
            state.branching = false;
        }
        // the clock behind `armed`, never in front of it: a session with
        // nothing scheduled -- every pass of a healthy one -- costs the bool
        let outcome = landed
            .or_else(|| {
                let pending = &mut pending;
                let restarted =
                    reattach.advance(engine, &mut model, &channels, bound, &mut state, pending);
                restarted.map(Ok)
            })
            .or_else(|| {
                let due = flight.is_none()
                    && reconnect.armed()
                    && reconnect.take_due(std::time::Instant::now());
                due.then(|| restart_engine(engine, respawn, &mut model, &channels, bound))
            });
        if let Some(outcome) = outcome {
            match outcome {
                Ok(fresh) => {
                    reconnect.clear();
                    reattach.retire(std::mem::replace(engine, fresh.engine), &mut state);
                    if let Some(player) = playing.as_mut() {
                        crate::media::engine_replaced(player, &engine.heartbeat);
                    }
                    pump = fresh.pump;
                    executor = fresh.executor;
                    // the fresh connection answers on its own channel and
                    // carries none of the registrations the dead one was
                    // given; its own `VimEnter` performs the takeover again
                    follow_ups.native.rebind(engine.api_info.channel_id);
                    follow_ups.native.note_engine(&engine.api_info);
                    // both watches read the connection they were built for:
                    // the heartbeat comes fresh with the engine, and the
                    // write side is reset here for the same reason
                    write_stall = OutboxStallWatch::default();
                    state.connection_lost = false;
                    // the replacement's write path is new, so the failure
                    // that classified the old one describes nothing here
                    state.write_lost = false;
                    // answered, not reported: a session that came back has
                    // no fatal reason left to print at exit
                    model.fatal_reason = None;
                    if let crate::startup::CutoverOutcome::Quit(code) = crate::startup::run_cutover(
                        &mut model,
                        &executor,
                        follow_ups,
                        fresh.staged,
                        || engine.wait_exit(),
                    ) {
                        return Ok((model, code, dvr));
                    }
                }
                // a reconnect sequence absorbs its own failures: the next
                // attempt is scheduled, or the sequence has run out and the
                // choice goes back to the user through the dead-engine
                // modal, and either way the session keeps running against
                // the connection it still holds
                // the branch stopped the engine it replaced, so a failed
                // one is followed by the restart a dead engine gets
                // ahead of anything else this pass sends: the held input and
                // every write wait for the restarted engine
                Err(_) if branching => {
                    state.restart_requested = true;
                    continue;
                }
                Err(_) if reconnect.note_failure(std::time::Instant::now()) => {}
                // no second engine and no way to ask for one: the modal
                // that offered the restart is gone with the engine it
                // offered it for, so this ends the session with the reason
                // `main` prints once the terminal is restored
                Err(failure) => {
                    model.running = false;
                    model.fatal_reason = Some(match failure {
                        crate::startup::AttachFailure::Spawn(err) => {
                            format!("the editor could not be restarted: {err}")
                        }
                        crate::startup::AttachFailure::Attach(err) => {
                            format!("the restarted editor did not connect: {err}")
                        }
                    });
                    return Ok((model, 1, dvr));
                }
            }
        }
        // what the banner says about that schedule, folded before the
        // reading that raises it: the fold owns the text, this owns the
        // count, and a pass that changed neither writes nothing
        if model.supervision.note_reconnect(reconnect.progress()) {
            model.dirty = true;
        }
        // every pass, whatever the engine has or has not sent: an age bound
        // reachable only when a redraw arrives could never fire during the
        // total redraw stall it exists to bound
        expire_speculation(&mut model, follow_ups.speculate);
        // before the paint below rather than after it, so the frame this
        // pass draws is the one the deadline came due for
        crate::spinner::expire(&mut model, &mut spinner_due, Instant::now());
        // the clock the pure core cannot hold: `Model` decides *whether* an
        // attach is still owed, and this decides how long it may wait
        let waiting = model.awaits_attach();
        if waiting && !was_waiting {
            attach_started = Instant::now();
        }
        was_waiting = waiting;
        if attach_wait_left(&model, attach_started, Instant::now())
            .is_some_and(|left| left.is_zero())
        {
            crate::vlog::log("startup", "attach deadline reached before vim_enter");
            if let Some(code) = step(
                &mut model,
                &executor,
                follow_ups,
                &mut state,
                || engine_stop(engine),
                Msg::AttachDeadline,
            ) {
                return Ok((model, code, dvr));
            }
        }
        drain_pass_handoffs(&osc52_rx, term, &executor, view_tui::input::is_lent());
        // on this thread, the one that owns `Term`. One player at a time:
        // the opens asked for while one plays are held as one batch
        loop {
            if playing.is_some() {
                while let Ok(loan) = loans_rx.try_recv() {
                    crate::media::hold(&mut held, loan);
                }
                break;
            }
            let Some(loan) = held.take().or_else(|| loans_rx.try_recv().ok()) else {
                break;
            };
            let (msg, unobserved) =
                match crate::media::begin(loan, term, engine, input, &term_size, &channels.msg) {
                    crate::media::Began::Over(msg, unobserved) => (msg, unobserved),
                    crate::media::Began::Playing(player) => {
                        playing = Some(player);
                        continue;
                    }
                    crate::media::Began::Ignored => continue,
                };
            // a suspend stopped the loop, so the write side forgives that
            // time as the heartbeat does, and the episode on screen keeps
            // its clock
            write_stall.forgive(unobserved);
            let stop = || engine_stop(engine);
            if let Some(code) = step(&mut model, &executor, follow_ups, &mut state, stop, msg) {
                return Ok((model, code, dvr));
            }
        }
        // a resize the input reader has already seen describes the terminal
        // as it is now, whatever traffic is still queued ahead of its
        // Msg::Resized: folding it in here means no frame is ever painted
        // at a shape the terminal has left. Costs one relaxed load per pass
        // when nothing resized, which is the whole steady state.
        if let Some((width, height)) = term_size.take() {
            if let Some(code) = step(
                &mut model,
                &executor,
                follow_ups,
                &mut state,
                || engine_stop(engine),
                Msg::Resized { width, height },
            ) {
                return Ok((model, code, dvr));
            }
        }
        for msg in crate::dvr::branch::due_replay(&mut model, follow_ups.native) {
            let stop = || engine_stop(engine);
            if let Some(code) = step(&mut model, &executor, follow_ups, &mut state, stop, msg) {
                return Ok((model, code, dvr));
            }
        }
        // both sides read here, immediately before the paint that would show
        // what they found: an engine that has stopped reading view's output
        // -- or stopped answering it -- also sends no redraws, so nothing
        // else in this loop can notice
        // a branch stopped the engine on purpose and owns the replacement
        let supervised = if state.branching || state.reattaching {
            None
        } else {
            note_supervision(
                &mut supervision,
                &mut write_stall,
                &engine.heartbeat,
                &engine.handle,
                state.connection_lost,
                state.write_lost,
            )
        };
        if let Some(msg) = supervised {
            if let Some(code) = step(
                &mut model,
                &executor,
                follow_ups,
                &mut state,
                || engine_stop(engine),
                msg,
            ) {
                return Ok((model, code, dvr));
            }
            // straight back to the top rather than on through the wait
            // below, matching what the message path does after its own
            // batch: an engine that has stopped sending anything wakes this
            // loop only on the readout timer, so a restart the fold itself
            // asked for would otherwise sit unstarted for up to
            // `READOUT_RESOLUTION` behind a screen the user cannot use.
            if state.restart_requested {
                continue;
            }
        }
        // paint before blocking, not after processing: state mutated ahead
        // of the loop (the startup cutover replays staged messages straight
        // through dispatch) would otherwise sit unpainted until the next
        // message happens to arrive. Steady-state behavior is unchanged --
        // each processed wakeup paints here on the next pass, immediately,
        // with no post-redraw silence timeout and no input-drain budget.
        // whether the frame reached the terminal, not whether one was
        // owed: a pass that renders and finds nothing to write changed no
        // cell, so it answered no keystroke (see `FeltLog::note_pass`)
        // a pass holding input this loop has already decoded paints
        // nothing, up to `FRAME`. The frame it would write is replaced by
        // the next key's before a terminal could draw it, and the queue is
        // refilled only once it has emptied, so the frame is owed for the
        // length of one drained batch or one frame's time, whichever ends
        // first. A keystroke arriving on its own leaves the queue empty and
        // paints on the pass it always did: the cost here is one `is_empty`
        // and the single-key path is untouched. Without it an unbracketed
        // paste renders and writes a frame per key, and the surface render
        // plus the tty write is nearly all of what such a paste costs a
        // core.
        let backlog = !pending.is_empty() && last_paint.elapsed() < FRAME;
        let mut flushed = false;
        if let Some(dvr) = dvr.as_mut() {
            let refused = dvr.poll(&mut model);
            run_in_wire_order(&executor, refused, false);
        }
        let held = paint_gate::held(&model);
        paint_gate::pictures(term, &mut model, held);
        if let Some(msg) = paint_gate::live_rate(term, &mut *input, &model) {
            let stop = || engine_stop(engine);
            if let Some(code) = step(&mut model, &executor, follow_ups, &mut state, stop, msg) {
                return Ok((model, code, dvr));
            }
        }
        if model.dirty && !backlog && !held {
            let live = |term: &mut Term, model: &mut Model| {
                // the three startup milestones a timeline needs and only this
                // point holds: the first pass with anything to draw at all,
                // the first frame the engine's flush produced, and the first
                // one carrying a window's buffer text, which is the frame the
                // user calls the start. Under a late attach the first is
                // whatever marked the shell dirty before nvim had a UI to
                // draw on (a cached colorscheme lands ~14 ms in on the configs
                // measured), so the gap to the second is the child's own
                // `init.lua`, and the gap from the second to the third is
                // nvim's own first screen update: the window grid standing at
                // the chrome frame is one nvim has sized and not yet drawn
                // into.
                if !milestones.painted {
                    milestones.painted = true;
                    crate::vlog::log("startup", "first dirty pass painted");
                }
                if !milestones.chrome && model.chrome_painted {
                    milestones.chrome = true;
                    crate::vlog::log("startup", "chrome frame written");
                }
                if !milestones.content && model.engine.grids().window_text_painted() {
                    milestones.content = true;
                    // the census keeps the totals because the cutover drains
                    // the first batch of a launch before this loop exists, so
                    // a counter living in the loop reports one batch and 109
                    // events where the engine sent two and 676. Every batch
                    // drained up to and including this frame's is what tells
                    // a gap the engine spent silent from one view spent
                    // reading.
                    crate::vlog::log_with("startup", || {
                        let (redraws, events) = crate::vlog::redraws_drained();
                        format!("first content frame written redraws={redraws} events={events}")
                    });
                }
                let surface = surface_cache.render(model);
                let damage = model.take_paint_damage();
                // a frame's own terminal I/O error aborts; engine errors
                // never do, and neither does the OSC52 drain above
                // (fire-and-forget, see its own comment)
                term.draw_surface(model, surface, &damage)
            };
            let pass =
                crate::dvr::paint_pass(&mut model, dvr.as_mut(), term, live, Term::draw_recorded)?;
            flushed = pass.wrote();
            last_paint = Instant::now();
            if let Some(dvr) = dvr.as_mut().filter(|_| pass == Painted::Live(true)) {
                let owed = dvr.after_paint(term, &mut model);
                run_in_wire_order(&executor, owed, false);
            }
        }
        // read once per pass rather than inside the branch: an input the
        // fold answered with no frame has to be closed by the pass that
        // decided that, or the next frame -- about something else, seconds
        // later -- is written up as the wait it had. A pass that deferred
        // its frame decided nothing: the key is still owed the frame the
        // emptied queue paints, and closing it here would write every key
        // of a paste up as answered by no frame at all
        if !backlog && !held {
            felt.note_pass(&model, flushed);
            term.settle_pictures(Instant::now())?;
        }
        // resolved here rather than inside the wait because it is the one
        // deadline read off the model, which the wait does not hold
        let speculation = crate::speculate::next_expiry(&model, follow_ups.speculate);
        let due = reconnect
            .armed()
            .then(|| reconnect.poll_deadline(std::time::Instant::now()))
            .flatten();
        let spinner = crate::spinner::next_frame(spinner_due, Instant::now());
        let attach_wait = attach_wait_left(&model, attach_started, Instant::now());
        let pictures = tmux_pictures::poll(&model.caps, term.pictures_due(Instant::now()));
        #[cfg(unix)]
        let received = wait::wait_for_msg_unified(
            &msg_rx,
            Wakeups {
                write: &write_stall,
                read: &engine.heartbeat,
                supervision: &supervision,
                speculation,
                spinner,
                reconnect: due,
                attach_wait,
                pictures,
                input: None,
            },
            input,
            &waker,
            &term_size,
            &mut pending,
            &mut wait_state,
        )?;
        #[cfg(not(unix))]
        let received = wait_for_msg_drained(
            &msg_rx,
            Wakeups {
                write: &write_stall,
                read: &engine.heartbeat,
                supervision: &supervision,
                speculation,
                spinner,
                reconnect: due,
                attach_wait,
                pictures,
                input: None,
            },
            &mut pending,
        );
        let Some(received) = received else {
            // the wait expired against the stall watch's own deadline
            // rather than delivering anything: go around and re-read the
            // write side, which is the whole reason the deadline was armed
            continue;
        };
        #[cfg(all(unix, feature = "bench-taps"))]
        if received.is_ok() {
            view_tui::tap::tap(view_tui::tap::TAG_LOOP_WAKE);
        }
        if stopped_by_branch(&received, &state)
            || reattach.begin(&received, engine, &model, &channels.msg, &mut state)
        {
            continue;
        }
        let Some(msg) = intake(received, engine, &pump, &mut model).and_then(|m| reattach.hold(m))
        else {
            // nothing to dispatch: the intake dropped a message addressed
            // to a connection this session no longer runs, or held input
            // for an engine being attached
            continue;
        };
        // the engine's escape timing belongs to the reader, not to the
        // model: nothing downstream of here can act on it, and routing it
        // through the fold would cost a frame's worth of work per relay
        #[cfg(unix)]
        if let Msg::EscapeTimeout(within) = msg {
            input.set_escape_timeout(within);
            continue;
        }
        if let Msg::TerminalReturned(outcome) = &msg {
            crate::vlog::log_with("loan", || format!("returned {outcome:?}"));
            if let Some(player) = playing.take() {
                // the loop kept observing the engine while the player held
                // the terminal, so the write side forgives nothing
                crate::media::end(player, term, engine, input, &term_size);
            }
        }
        // the intake resolved a stop it judged a death rather than the
        // session ending: from here the supervision fold owns this
        // connection, and `WedgeKind::Dead` is a verdict it may reach
        state.connection_lost |= matches!(msg, Msg::EngineStopped { .. });
        let admitted = pump.admit(msg);
        if let Some((before, folded_at)) = &admitted.before {
            crate::vlog::log_redraw_census(before, *folded_at);
        }
        let mut queue = admitted.into_stack();
        let mut drained_residue = false;
        while let Some(msg) = queue.pop() {
            felt.note_input(&msg, &model, || pump.staged());
            // read before the fold takes the message: which of the three
            // things that dirty the screen this dispatch was is what
            // decides whether the next frame answered a pending key
            let dispatched = crate::vlog::Dispatch::of(&msg);
            #[cfg(all(unix, feature = "bench-taps"))]
            if matches!(&msg, Msg::Redraw(events) if !events.is_empty()) {
                view_tui::tap::tap_batch(view_tui::tap::TAG_REDRAW_APPLIED, pump.drained_batch());
            }
            if let Some(code) = step(
                &mut model,
                &executor,
                follow_ups,
                &mut state,
                || engine_stop(engine),
                msg,
            ) {
                return Ok((model, code, dvr));
            }
            felt.note_dispatched(dispatched, &model);
            #[cfg(unix)]
            if let Some(keys) = follow_ups.native.take_registered_keys() {
                input.set_registered_keys(keys);
            }
            // the rest of this batch was addressed to an engine that is
            // being replaced, and the replacement happens at the top of the
            // next pass; the residue drain below is what keeps the damage
            // it staged from being stranded
            if state.restart_requested {
                break;
            }
            // a RedrawReady is dropped when the shared channel is
            // momentarily full (the pump disarms pending so a later fold
            // retries); this drain makes a stranded batch impossible: a
            // full channel guarantees another queued wakeup, and every
            // wakeup runs this before the loop can sleep. Once per wakeup,
            // so a sustained storm still paints per batch instead of
            // starving the frame.
            if queue.is_empty() && !drained_residue {
                drained_residue = true;
                let (residue, folded_at) = pump.take_damage_folded();
                if !residue.is_empty() {
                    crate::vlog::log_redraw_census(&residue, folded_at);
                    queue.push(Msg::Redraw(residue));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::disallowed_methods
    )]
    use super::*;
    use crate::engine_ops::{FakeOps, SlowOps};
    use crate::osc52::FakeOsc52Sink;
    use view_core::msg::RpcCall;
    use view_core::msg::{
        BufferHandle, OptionValue, RegisterType, ReplyToken, ReplyValue, ReviewOpenTarget, TextEdit,
    };

    /// Every deadline [`Wakeups`] declares reaches the fold above.
    ///
    /// A field added to the struct and not to the fold compiles, runs, and
    /// sleeps through exactly the condition it was added to arm -- there is no
    /// exhaustive destructure to catch it, because the struct is read field by
    /// field. So the walk is over the source: each `Option<Duration>` the
    /// struct declares must be named in the fold's own body.
    #[test]
    fn every_wakeup_the_struct_declares_reaches_the_deadline_fold() {
        let source = include_str!("runtime.rs");
        let (_, rest) = source
            .split_once("struct Wakeups<'a> {")
            .expect("the struct this walk is about");
        let (declared, _) = rest.split_once("\n}").expect("the struct's own end");
        let (_, rest) = source
            .split_once("fn watch_deadline(")
            .expect("the fold this walk is about");
        let (fold, _) = rest.split_once("\n}").expect("the fold's own end");
        let fields: Vec<&str> = declared
            .lines()
            .filter_map(|line| line.trim().strip_suffix(": Option<std::time::Duration>,"))
            .collect();
        assert!(
            fields.len() >= 5,
            "the walk found {} deadline fields, which is fewer than the struct \
             has carried since it was written: it is reading the wrong span",
            fields.len()
        );
        for field in fields {
            assert!(
                fold.contains(&format!("wakeups.{field}")),
                "`{field}` is a deadline nothing folds in, so the loop sleeps \
                 through the one condition it was armed for"
            );
        }
    }

    /// The engine's relayed escape timing reaches the terminal reader, and
    /// reaches it instead of the fold: dispatched, it would cost a frame's
    /// worth of update per relay and still leave the reader waiting out
    /// view's own default rather than the user's `ttimeoutlen`.
    #[test]
    fn the_relayed_escape_timing_reaches_the_reader_rather_than_the_fold() {
        let source = include_str!("runtime.rs");
        let intercept = source
            .find("if let Msg::EscapeTimeout(within) = msg {")
            .expect("the loop must answer the relayed escape timing");
        let dispatch = source
            .find("let mut queue = vec![msg];")
            .expect("the dispatch this must run ahead of");
        assert!(
            intercept < dispatch,
            "the escape timing is dispatched before it is read, so the \
             reader hears the user's own wait a message too late"
        );
        assert!(
            source[intercept..dispatch].contains("input.set_escape_timeout(within);"),
            "the intercepted wait must reach the source that acts on it"
        );
    }

    /// The keys a registration holds reach the terminal reader behind the
    /// message that registered them, so the next read decodes against
    /// them. `run()` needs a real terminal, so the walk is over the source.
    #[test]
    fn a_registration_reaches_the_reader_behind_each_dispatch() {
        let source = include_str!("runtime.rs");
        let dispatched = source
            .find("felt.note_dispatched(dispatched, &model);")
            .expect("the dispatch this follows");
        let restart = source[dispatched..]
            .find("if state.restart_requested")
            .expect("the restart check behind the dispatch");
        let between = &source[dispatched..dispatched + restart];
        assert!(
            between.contains(
                "if let Some(keys) = follow_ups.native.take_registered_keys() {\n                input.set_registered_keys(keys);"
            ),
            "the registered keys never reach the reader: {between}"
        );
    }

    /// A branch whose replacement could not start goes straight to the
    /// restart, ahead of anything else the pass would send to the editor
    /// the branch stopped. `run()` needs a real terminal, so the walk is over
    /// the source.
    #[test]
    fn a_failed_branch_restarts_before_the_pass_goes_on() {
        let source = include_str!("runtime.rs");
        let (_, rest) = source
            .split_once("pub fn run(")
            .expect("the loop this walk is about");
        let (body, _) = rest.split_once("\n}").expect("the loop's own end");
        let arm = body
            .split_once("Err(_) if branching => {")
            .map(|(_, arm)| arm)
            .expect("the failed branch's arm");
        let (arm, _) = arm.split_once('}').expect("the arm's end");
        assert!(
            arm.contains("state.restart_requested = true;") && arm.contains("continue;"),
            "the pass goes on after a failed branch, sending the held keys \
             and its writes to the editor the branch stopped"
        );
    }

    /// The loop's per-pass age check reaches the loop. Deleting the call
    /// compiles and leaves every unit test green, because `run()` needs a real
    /// terminal, engine session and channels, so the walk is over the source.
    #[test]
    fn the_per_pass_backstop_reaches_the_loop() {
        let source = include_str!("runtime.rs");
        let (_, rest) = source
            .split_once("pub fn run(")
            .expect("the loop this walk is about");
        let (body, _) = rest.split_once("\n}").expect("the loop's own end");
        assert!(
            body.contains("expire_speculation(&mut model"),
            "the loop no longer takes back a guess nothing refuted, so a \
             palette nvim never opened stays on screen until the session ends"
        );
    }

    /// The loop paints and writes nothing while the terminal is lent, a
    /// branch's replay drains or a tile settles, carries
    /// out every loan it is handed, keeps consuming its channel while a
    /// player runs, and takes the terminal back when the player's exit
    /// arrives. `run()` needs a real terminal, so the walk is over the
    /// source.
    #[test]
    fn the_paint_gate_holds_while_lent() {
        let source = include_str!("runtime.rs");
        let (_, rest) = source
            .split_once("pub fn run(")
            .expect("the loop this walk is about");
        let (body, _) = rest.split_once("\n}").expect("the loop's own end");
        assert!(
            body.contains("let held = paint_gate::held(&model);")
                && body.contains("if model.dirty && !backlog && !held {"),
            "the loop paints whatever `paint_gate::held` says: over the screen \
             of the program the terminal is lent to, over a branch's replay \
             before nvim has run it, or over a frame nvim drew while a tile \
             settles"
        );
        assert!(
            body.contains("paint_gate::pictures(term, &mut model, held);")
                && include_str!("runtime/paint_gate.rs")
                    .contains("term.park_pictures(held, Instant::now());"),
            "a picture timer that comes due while paint is held is written \
             by no pass, so the loop wakes for it at once, every pass"
        );
        assert!(
            body.contains("if !backlog && !held {\n            felt.note_pass("),
            "a key typed while paint is held is closed by a pass that wrote \
             no frame for it"
        );
        assert!(
            body.contains(
                "drain_pass_handoffs(&osc52_rx, term, &executor, view_tui::input::is_lent());"
            ),
            "the loop writes to the terminal while another program has it"
        );
        let (before_loop, in_loop) = body.split_once("\n    loop {").expect("the loop");
        assert!(
            before_loop.contains("let mut playing: Option<crate::media::Playing> = None;"),
            "a player outlives the loop that started it, so a session ending \
             mid-video leaves it drawing over the restored terminal"
        );
        let (_, after_loan) = in_loop
            .split_once("if playing.is_some() {")
            .expect("one player at a time");
        assert!(
            after_loan.contains("crate::media::hold(&mut held, loan);")
                && after_loan.contains("held.take().or_else(|| loans_rx.try_recv().ok())"),
            "opens asked for during playback are not held for the player's exit"
        );
        let (loan, _) = after_loan
            .split_once("if let Some(code) = step(")
            .expect("the loan's message dispatched");
        assert!(
            loan.contains("crate::media::begin(")
                && loan.contains("crate::media::Began::Playing(player) => {"),
            "a loan the executor handed over is never carried out"
        );
        assert!(
            loan.contains("crate::media::Began::Over(msg, unobserved) => (msg, unobserved),")
                && loan.contains("write_stall.forgive(unobserved);"),
            "the time a suspend took reads as the engine's silence on the first pass after it"
        );
        // the loop's own fold in any spelling that reads or replaces it,
        // and never `model.supervision`, which is another object
        let touches_the_fold = |block: &str| {
            block.contains("SupervisionFold")
                || ["supervision.", "supervision =", "&mut supervision"]
                    .iter()
                    .any(|spelling| {
                        block
                            .match_indices(spelling)
                            .any(|(at, _)| !block[..at].ends_with('.'))
                    })
        };
        assert!(
            !touches_the_fold(loan),
            "a loan resets the supervision episode, which takes the busy screen down \
             under a wedge"
        );
        assert!(
            in_loop.contains(
                "reattach.retire(std::mem::replace(engine, fresh.engine), &mut state);\n                    if let Some(player) = playing.as_mut() {\n                        crate::media::engine_replaced(player, &engine.heartbeat);"
            ),
            "a restart during playback leaves the new engine's heartbeat to the old one's state"
        );
        let (_, returned) = in_loop
            .split_once("if let Msg::TerminalReturned(outcome) = &msg {")
            .expect("the player's exit taken back");
        let (returned, _) = returned
            .split_once("pump.admit(msg)")
            .expect("ahead of the dispatch");
        assert!(
            returned.contains("crate::media::end(player, term, engine, input, &term_size);"),
            "the player's exit leaves the terminal lent"
        );
        assert!(
            !returned.contains(".forgive(") && !touches_the_fold(returned),
            "the player's exit forgives a stall the loop watched through playback, or \
             resets the supervision episode"
        );
    }

    /// The bench build taps each redraw batch the loop applies, once, as the
    /// queue hands it over and before the fold takes it, and only for a
    /// batch that holds anything. The output rows pair a parsed redraw with
    /// the first frame after that tap, so a tap after the fold, outside the
    /// queue or on an empty batch pairs the wrong frame and nothing fails.
    /// `run()` needs a real terminal, so the walk is over the source.
    #[test]
    fn the_loop_taps_each_applied_redraw_batch_before_its_fold() {
        let source = include_str!("runtime.rs");
        let (_, rest) = source
            .split_once("pub fn run(")
            .expect("the loop this walk is about");
        let (body, _) = rest.split_once("\n}").expect("the loop's own end");
        let tap =
            "view_tui::tap::tap_batch(view_tui::tap::TAG_REDRAW_APPLIED, pump.drained_batch());";
        assert_eq!(
            body.matches("TAG_REDRAW_APPLIED").count(),
            1,
            "the applied-redraw tap is written once in the loop"
        );
        let (_, queued) = body
            .split_once("while let Some(msg) = queue.pop() {")
            .expect("the dispatch queue");
        let (before_step, _) = queued
            .split_once("if let Some(code) = step(")
            .expect("the fold");
        let guarded = format!(
            "#[cfg(all(unix, feature = \"bench-taps\"))]\n            \
             if matches!(&msg, Msg::Redraw(events) if !events.is_empty()) {{\n                \
             {tap}\n            }}"
        );
        assert!(
            before_step.contains(&guarded),
            "the applied-redraw tap stands outside the queue, after the fold, without \
             the non-empty guard, or outside the bench build"
        );
    }

    /// A key reaches the hold with the time it arrived, ahead of the fold
    /// that reads it. Deleting the call compiles and leaves every unit test
    /// green, because the hold it settles is crate-private to `view-core`,
    /// so the walk is over the source.
    #[test]
    fn a_key_reaches_the_hold_stamped_before_its_fold() {
        let source = include_str!("runtime.rs");
        let (_, rest) = source
            .split_once("pub(crate) fn dispatch<")
            .expect("the dispatch this walk is about");
        let (body, _) = rest.split_once("\n}").expect("the dispatch's own end");
        let find = |anchor: &str| {
            body.find(anchor)
                .unwrap_or_else(|| panic!("this walk lost its anchor `{anchor}` in `dispatch`"))
        };
        let arrival = find("note_key_arrival(model");
        let fold = find("effects.extend(update(model, msg))");
        assert!(
            arrival < fold,
            "a key no longer settles the typed-ahead hold as it arrives, so a \
             view key typed on a local link holds the query behind it"
        );
    }

    /// Serializes every test here that mutates `XDG_STATE_HOME`, the same
    /// reason `view-native::paths`' and `view-ai::trust`'s own suites each
    /// hold a module-local guard: the base directory `view_ai::TrustStore`
    /// resolves is process-global, and two tests racing their own
    /// plant/restore would interleave.
    static ENV_MUTATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_mutation_guard() -> std::sync::MutexGuard<'static, ()> {
        ENV_MUTATION_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `Messages::visible_lines` returns one span-row per line; these tests
    /// only assert on the text a stall notice carries, so this flattens
    /// each row back to a plain string.
    /// Drives one loop pass's worth of supervision: the same production fold
    /// [`run`] calls, with the message it produces folded through `update()`
    /// the way `dispatch` would. Answers whether that pass changed anything
    /// visible, which is the loop's own cue to repaint.
    ///
    /// Always reads the connection as one whose stop the loop has not
    /// resolved, because every test driving this helper drives a connection
    /// that is still open. The resolved-death path that flag opens is driven
    /// directly against [`note_supervision`] by the tests that own it.
    fn note_supervision_pass(
        model: &mut Model,
        fold: &mut SupervisionFold,
        write: &mut OutboxStallWatch,
        read: &HeartbeatWatch,
        handle: &EngineHandle,
    ) -> bool {
        let Some(msg) = note_supervision(fold, write, read, handle, false, false) else {
            return false;
        };
        model.dirty = false;
        let effects = update(model, msg);
        assert!(
            effects.is_empty(),
            "a liveness reading produced effects the loop would have to run: {effects:?}"
        );
        model.dirty
    }

    fn visible_texts(model: &Model) -> Vec<String> {
        model
            .engine
            .messages
            .visible_lines(40)
            .into_iter()
            .map(|spans| spans.into_iter().map(|s| s.text).collect::<String>())
            .collect()
    }

    /// The two banner lines `kind` raises, with the readout taken from what
    /// the model shows since the seconds a test waited are not exact. The
    /// readout still counts from the threshold the verdict waited out.
    fn banner_texts(model: &Model, kind: WedgeKind) -> Vec<String> {
        let [lead, keys] = kind.banner(view_core::native::supervision::SinceStamp::default());
        match visible_texts(model).first() {
            Some(shown) if shown.starts_with(kind.banner_lead()) => {
                let waited: u64 = shown[kind.banner_lead().len()..]
                    .trim()
                    .trim_end_matches("s.")
                    .parse()
                    .unwrap_or_else(|_| panic!("the banner reads no seconds: {shown:?}"));
                assert!(
                    waited >= kind.quiet_before_verdict().as_secs(),
                    "the banner counted the wait from the verdict: {shown:?}"
                );
                vec![shown.clone(), keys]
            }
            _ => vec![lead, keys],
        }
    }

    /// A path the engine refuses outright is a refusal of that path, never
    /// a lost connection: the loop keeps running, and the review that asked
    /// gets the same buffer-less resolve nvim's own refusal would have
    /// produced, so it reads as unbindable instead of waiting forever for a
    /// reply nothing sent.
    #[test]
    fn a_load_hidden_the_engine_refuses_answers_the_review_instead_of_losing_the_engine() {
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let ops = FakeOps::default();
        let executor =
            Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx.clone()));

        let flow = executor.run(Effect::Rpc(RpcCall::LoadHidden {
            path: String::new(),
            generation: 9,
            rows: Vec::new(),
        }));

        assert!(
            matches!(flow, Flow::Continue),
            "a refused path must not read as a lost engine: {flow:?}"
        );
        assert!(
            !ops.calls
                .borrow()
                .iter()
                .any(|c| c.starts_with("load_hidden")),
            "the refusal happens before the call reaches the wire"
        );
        let msg = msg_rx.try_recv().ok();
        assert!(
            matches!(
                msg,
                Some(Msg::HiddenBufferLoaded {
                    generation: 9,
                    buf: None,
                    created: false,
                    changedtick: 0,
                    ref rows,
                    ..
                }) if rows.is_empty()
            ),
            "the review that asked must be told it cannot bind, got {msg:?}"
        );
    }

    /// The agent's filesystem gate in `view-core` spells its own
    /// "absolute?" predicate, because `view-core` cannot name
    /// `view_engine::nvim_api::hidden_path_refusal` -- the authority on
    /// unusable path spellings -- without inverting the dependency
    /// direction. This bin crate can name both, so the seam is pinned here:
    /// whatever core refuses on its own, the engine's set must refuse too.
    ///
    /// The subset direction is the dangerous one. A core predicate that
    /// grew past the engine's would have this client refuse, in its own
    /// words, a path nvim would have opened -- an agent told a file it can
    /// see is unusable, with nothing in either crate's own suite noticing.
    #[test]
    fn the_cores_own_path_refusal_is_a_subset_of_the_engines() {
        let spellings = [
            "",
            "relative.rs",
            "./relative.rs",
            "nested/relative.rs",
            "/absolute/dir/",
            "/absolute/dir\\",
            "/absolute/file.rs",
            "/absolute/no-extension",
        ];

        for path in spellings {
            let mut model = view_core::model::Model::new();
            model.ai_trusted = true;
            let effects = view_core::update::update(
                &mut model,
                Msg::Ai(view_core::native::ai_event::AiEvent::FsReadRequested {
                    request_id: 1,
                    path: std::path::PathBuf::from(path),
                    line: None,
                    limit: None,
                }),
            );
            let core_refused = !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Rpc(RpcCall::LoadHidden { .. })));
            if core_refused {
                assert!(
                    view_engine::nvim_api::hidden_path_refusal(path).is_some(),
                    "core refuses {path:?} on its own, but the engine's \
                     refusal set would have opened it"
                );
            }
        }
    }

    /// The stand-in above is only for the refusal: a usable path still
    /// reaches the wire and answers nothing here, since the reply comes
    /// back through the engine's own pump.
    #[test]
    fn a_usable_load_hidden_path_still_reaches_the_engine_and_answers_nothing_locally() {
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let ops = FakeOps::default();
        let executor =
            Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx.clone()));

        let path = if cfg!(windows) {
            "C:\\work\\main.rs"
        } else {
            "/work/main.rs"
        };
        let flow = executor.run(Effect::Rpc(RpcCall::LoadHidden {
            path: path.to_owned(),
            generation: 9,
            rows: Vec::new(),
        }));

        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], format!("load_hidden({path},9)"));
        assert!(
            msg_rx.try_recv().is_err(),
            "a call that reached the wire must wait for nvim's own reply"
        );
    }

    /// And the hold that load took has to come back. The engine matches
    /// the two by count and deletes the buffer only when the last one is
    /// given back (`view-engine`'s own `hidden_buffer_live` suite proves
    /// that half against real nvim), so the release is asserted where both
    /// halves are observable at once: a whole agent read driven through
    /// `dispatch`, with the calls that reached the engine read back in
    /// order. An arm wired to anything but `release_hidden` leaks one
    /// buffer per read the agent makes, and leaves every effect-level
    /// assertion in this suite green while it does.
    #[test]
    fn an_agent_read_gives_back_the_hold_it_took_on_the_buffer_it_read() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        model.ai_trusted = true;
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let path = if cfg!(windows) {
            "C:\\work\\main.rs"
        } else {
            "/work/main.rs"
        };

        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Ai(view_core::native::ai_event::AiEvent::FsReadRequested {
                request_id: 3,
                path: std::path::PathBuf::from(path),
                line: None,
                limit: None,
            }),
        );
        // Read back rather than assumed: the generation is minted by the
        // fold, and a release that carried a different one would be a hold
        // given back for a request nobody made.
        let load = ops.calls.borrow().first().cloned().unwrap_or_default();
        let generation = load
            .strip_prefix(&format!("load_hidden({path},"))
            .and_then(|rest| rest.strip_suffix(')'))
            .and_then(|id| id.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("expected the read to resolve a path, got {load}"));

        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::HiddenBufferLoaded {
                generation,
                buf: Some(BufferHandle(7)),
                created: true,
                changedtick: 1,
                rows: Vec::new(),
                format: view_core::msg::BufFormat::default(),
            },
        );
        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::AiFsReadReply {
                request_id: generation,
                result: Ok("fn main() {}\n".to_string()),
            },
        );

        assert_eq!(
            ops.calls.borrow().as_slice(),
            [
                format!("load_hidden({path},{generation})"),
                format!("ai_fs_read({generation},7,None,None)"),
                format!("release_hidden({path})"),
            ]
        );
    }

    /// The stand-in above must cover the refused path and nothing else. A
    /// connection that died during a review's bind is a lost engine, and
    /// answering it with a fabricated buffer-less resolve instead would
    /// keep the loop running against a corpse: `Msg::EngineDown` would
    /// never fire, and the user would go on typing into an editor whose
    /// engine is gone.
    #[test]
    fn a_lost_engine_during_a_hidden_buffer_load_still_reads_as_a_lost_engine() {
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor =
            Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx.clone()));

        let path = if cfg!(windows) {
            "C:\\work\\main.rs"
        } else {
            "/work/main.rs"
        };
        let flow = executor.run(Effect::Rpc(RpcCall::LoadHidden {
            path: path.to_owned(),
            generation: 9,
            rows: Vec::new(),
        }));

        assert!(
            matches!(flow, Flow::EngineLost),
            "the path was usable, so this Err is the connection dying: {flow:?}"
        );
        let fabricated: Vec<_> = msg_rx
            .try_iter()
            .filter(|msg| matches!(msg, Msg::HiddenBufferLoaded { .. }))
            .collect();
        assert!(
            fabricated.is_empty(),
            "a dead engine must never be answered with a resolve nvim never sent: {fabricated:?}"
        );
    }

    #[test]
    fn input_effect_maps_to_engine_ops_input() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::Input {
            notation: "x".into(),
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "input(x)");
    }

    /// The answer nvim's `VimEnter` waits for is written between the
    /// takeover batch and the attach, never ahead of the batch and never
    /// behind the attach.
    ///
    /// nvim stops draining the channel the moment that answer reaches it
    /// and leaves whatever came with it parked, so the engine's startup
    /// chunk pumps the queue once the answer frees it
    /// (`view_engine::process`'s `late_attach_cmd`). The takeover is read
    /// ahead of the answer and so in force for the one redraw the startup
    /// does of the settled screen. The attach behind the answer is applied
    /// by that pump instead, rather than being one more call nvim works
    /// through -- with everything the call queues behind it -- before it
    /// can read the answer at all.
    #[test]
    fn the_vim_enter_answer_is_written_between_the_takeover_and_the_attach() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::all_enabled(7, None);
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter {
                token: ReplyToken { msgid: 3 },
                leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
            }),
        );
        assert_eq!(flow, Flow::Continue);
        let calls = ops.calls.borrow().clone();
        let at = |needle: &str| {
            calls
                .iter()
                .position(|call| call.starts_with(needle))
                .unwrap_or_else(|| panic!("{needle} never went out: {calls:?}"))
        };
        let reply = at("reply(3,");
        assert!(
            at("register_mappings(") < reply,
            "the takeover batch leads, so it is in force before the answer \
             frees nvim: {calls:?}"
        );
        assert!(
            reply < at("ui_attach("),
            "the answer must be written before the attach, or nvim executes \
             the attach inside its own `VimEnter` block: {calls:?}"
        );
        assert!(
            at("ui_attach(") < at("claim_stdout_tty()"),
            "the stdout claim closes the attach: {calls:?}"
        );
    }

    /// A restart's windowed tree opens ahead of the `VimEnter` answer, so the
    /// replacement's first frame, drawn once the attach lands behind that
    /// answer, already holds the tree's window.
    #[test]
    fn a_restarts_reopened_tree_is_in_the_replacements_first_frame() {
        use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};

        let (msg_tx, _msg_rx) = mpsc::sync_channel(16);
        let ops = FakeOps::default();
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx));
        let mut model = Model::with_term_size(80, 24);
        model.surfaces.set_layout(
            NativeSurface::Tree,
            SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
        );
        model.surfaces.mark_reopen(NativeSurface::Tree);
        let mut native = NativeSession::all_enabled(7, None);
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter {
                token: ReplyToken { msgid: 3 },
                leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
            }),
        );
        assert_eq!(flow, Flow::Continue);
        let calls = ops.calls.borrow().clone();
        let at = |needle: &str| {
            calls
                .iter()
                .position(|call| call.starts_with(needle))
                .unwrap_or_else(|| panic!("{needle} never went out: {calls:?}"))
        };
        assert!(
            at("open_native_window(tree,") < at("reply(3,"),
            "the tree opens after the answer frees nvim to draw: {calls:?}"
        );
        assert!(
            at("reply(3,") < at("ui_attach("),
            "the attach leads the answer: {calls:?}"
        );
    }

    /// A connection that dies on the answer alone is a lost engine, not a
    /// pass that went fine.
    ///
    /// The answer travels behind the takeover batch, so the engine can die
    /// after that batch and before it. Read as `Continue`, that verdict
    /// sends `run_cutover` on to replay the resize and every buffered key
    /// into a dead engine before anything notices it is gone.
    #[test]
    fn a_vim_enter_answer_that_cannot_be_written_is_a_lost_engine() {
        let ops = FakeOps::default();
        *ops.fail_reply.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::all_enabled(7, None);
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter {
                token: ReplyToken { msgid: 3 },
                leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
            }),
        );
        let calls = ops.calls.borrow().clone();
        assert!(
            calls
                .iter()
                .any(|call| call.starts_with("register_mappings(")),
            "the effects ahead of the answer must all have gone out, or this \
             pin is about a pass that failed somewhere else: {calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.starts_with("ui_attach(")),
            "an attach written into a connection the answer just found dead: \
             {calls:?}"
        );
        assert_eq!(
            flow,
            Flow::EngineLost,
            "the answer's own failure is the pass's verdict: {calls:?}"
        );
    }

    #[test]
    fn try_resize_effect_maps_to_engine_ops_try_resize() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::TryResize {
            width: 120,
            height: 40,
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "try_resize(120,40)");
    }

    #[test]
    fn paste_effect_maps_to_engine_ops_paste() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::Paste { text: "hi".into() }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "paste(hi)");
    }

    #[test]
    fn input_mouse_effect_maps_to_engine_ops_input_mouse() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::InputMouse {
            button: "left".into(),
            action: "press".into(),
            modifier: "C-".into(),
            grid: view_core::grid::registry::GridId(5),
            row: 3,
            col: 7,
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "input_mouse(left,press,C-,5,3,7)");
    }

    #[test]
    fn reply_effect_maps_to_engine_ops_reply() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Reply {
            token: ReplyToken { msgid: 9 },
            value: ReplyValue::Nil,
        });
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "reply(9,Nil)");
    }

    #[test]
    fn hold_option_effect_maps_to_engine_ops_hold_option() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::HoldOption {
            name: "laststatus".into(),
            value: OptionValue::Int(0),
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "hold_option(laststatus,Int(0))");
    }

    #[test]
    fn hold_notify_effect_maps_to_engine_ops_hold_notify() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::HoldNotify));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "hold_notify()");
    }

    #[test]
    fn notify_effect_maps_to_engine_ops_raise_notice() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::Notify {
            text: "Theme cache rebuilt.".into(),
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "raise_notice(Theme cache rebuilt.)");
    }

    #[test]
    fn a_focus_change_is_one_call_to_the_engine() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        for gained in [true, false] {
            let flow = executor.run(Effect::Rpc(RpcCall::SetFocus { gained }));
            assert!(matches!(flow, Flow::Continue));
        }
        assert_eq!(*ops.calls.borrow(), ["set_focus(true)", "set_focus(false)"]);
    }

    /// A focus change written to a connection that is gone is the same
    /// loss a key written there is, resolved by the same path.
    #[test]
    fn a_focus_change_the_connection_cannot_take_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::SetFocus { gained: true }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    #[test]
    fn hold_option_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::HoldOption {
            name: "laststatus".into(),
            value: OptionValue::Int(0),
        }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    /// Every entry a supersession plan produces has to reach the engine.
    /// An effect the executor does not recognize degrades to a silent
    /// no-op by design, which for a takeover means view believing it owns a
    /// surface nvim is still drawing.
    #[test]
    fn every_supersession_entry_reaches_an_engine_op() {
        let plan = view_native::supersede::plan(
            &view_native::config::NativeConfig::all_enabled(),
            view_core::native::registry::features(),
            view_core::model::Look::default(),
        );
        assert!(!plan.is_empty(), "the all-enabled plan must not be empty");
        let mut ran = 0;
        for entry in &plan {
            // an entry the attach performed carries no call to reach an op
            // with, and the plan carries it to be reported, not applied
            let Some(call) = entry.rpc.clone() else {
                continue;
            };
            ran += 1;
            let ops = FakeOps::default();
            let executor = Executor::new(&ops);
            let flow = executor.run(Effect::Rpc(call));
            assert!(matches!(flow, Flow::Continue));
            assert_eq!(
                ops.calls.borrow().len(),
                1,
                "{}'s takeover reached no engine op: {:?}",
                entry.feature,
                entry.rpc
            );
        }
        // the count, because the skip above makes the walk vacuous-able: a
        // table of nothing but attach rows would run no executor at all and
        // pass a test whose whole subject is that an unrecognized effect
        // degrades silently
        assert!(
            ran > 0,
            "no planned takeover carried a call to the executor"
        );
    }

    /// The entry-point plan reaches the engine, on the same terms as a
    /// supersession entry: an effect the executor does not recognize
    /// degrades to a silent no-op, which for a registration means keys the
    /// user is told about in a doctor listing and a `:View` command that
    /// never existed.
    #[test]
    fn register_mappings_effect_maps_to_engine_ops_register_mappings() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let call = view_native::mappings::register_plan(
            &view_native::config::NativeConfig::all_enabled(),
            7,
        );
        let flow = executor.run(Effect::Rpc(call));
        assert!(matches!(flow, Flow::Continue));
        let calls = ops.calls.borrow();
        assert_eq!(
            calls.len(),
            1,
            "the whole plan must ride one call: {calls:?}"
        );
        assert!(
            calls[0].starts_with("register_mappings(<leader>ff") && calls[0].ends_with(",7)"),
            "every enabled key and the channel they answer over must reach the engine, got {:?}",
            calls[0]
        );
    }

    #[test]
    fn register_mappings_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::RegisterMappings {
            specs: view_core::native::mappings::default_maps().to_vec(),
            channel_id: 1,
        }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    #[test]
    fn register_bridge_effect_maps_to_engine_ops_register_bridge() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::RegisterBridge { channel_id: 7 }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(*ops.calls.borrow(), vec!["register_bridge(7)".to_string()]);
    }

    #[test]
    fn register_open_handoff_effect_maps_to_engine_ops() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::RegisterOpenHandoff {
            image: true,
            media: false,
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(
            *ops.calls.borrow(),
            vec!["register_open_handoff(true,false)".to_string()]
        );
    }

    #[test]
    fn register_bridge_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::RegisterBridge { channel_id: 1 }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    #[test]
    fn get_default_hl_effect_maps_to_engine_ops_probe_default_hl() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::GetDefaultHl { generation: 4 }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "probe_default_hl(4)");
    }

    #[test]
    fn get_default_hl_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::GetDefaultHl { generation: 1 }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    #[test]
    fn open_picked_effect_maps_to_engine_ops_open_picked() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(open_main_rs()));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(
            ops.calls.borrow()[0],
            "open_picked(File { path: \"src/main.rs\", line: None },Current,\
             [WinHandle(1001)],7)"
        );
    }

    fn open_main_rs() -> RpcCall {
        RpcCall::OpenPicked {
            target: view_core::native::picker::Picked::File {
                path: "src/main.rs".into(),
                line: None,
            },
            how: view_core::msg::OpenIn::Current,
            claimed: vec![view_core::events::WinHandle(1001)],
            generation: 7,
        }
    }

    /// The question's file and line reach the engine whole, and a path the
    /// engine refuses is answered as an open that landed nowhere, so the
    /// keys held behind it go on and the loop keeps running.
    #[test]
    fn open_file_at_maps_to_engine_ops_and_a_refused_path_is_answered() {
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let ops = FakeOps::default();
        let executor =
            Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx.clone()));
        let open = |path: &str, generation| {
            Effect::Rpc(RpcCall::OpenFileAt {
                path: path.to_string(),
                line: Some(42),
                open_target: ReviewOpenTarget::Split,
                claimed: vec![view_core::events::WinHandle(1001)],
                generation,
            })
        };

        let main = if cfg!(windows) {
            r"C:\w\main.rs"
        } else {
            "/w/main.rs"
        };

        assert!(matches!(executor.run(open(main, 7)), Flow::Continue));
        assert!(matches!(executor.run(open("/w/", 8)), Flow::Continue));

        assert_eq!(
            ops.calls.borrow().as_slice(),
            [format!(
                "open_file_at({main},Some(42),Split,[WinHandle(1001)],7)"
            )]
        );
        let msg = msg_rx.try_recv().ok();
        assert!(
            matches!(
                msg,
                Some(Msg::PickedOpened {
                    generation: 8,
                    window: None
                })
            ),
            "{msg:?}"
        );
    }

    #[test]
    fn open_picked_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(open_main_rs()));
        assert!(matches!(flow, Flow::EngineLost));
    }

    /// The whole payload reaches the engine: the arm that dropped a field
    /// would leave the review drawn from a stale one, and the arm that was
    /// never written at all left `RpcCall`'s `#[non_exhaustive]` catch-all
    /// swallowing the draw entirely.
    #[test]
    fn review_show_effect_maps_to_engine_ops_review_show() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::ReviewShow {
            buf: BufferHandle(3),
            marks: vec![view_core::msg::HunkMark {
                row: 1,
                end_row: 2,
                anchor: 1,
                added: vec!["B".to_string()],
                stale: false,
                current: true,
                header: vec![view_core::msg::LegendFit {
                    width: 8,
                    rows: vec!["hunk 1/1".to_string()],
                }],
            }],
            cursor_row: 1,
            focus: true,
            open_target: view_core::msg::ReviewOpenTarget::Split,
            keys: view_core::native::mappings::default_review_lhs(),
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "review_show(3,1,1,true,Split)");
    }

    /// The report reaches the engine whole, where `RpcCall`'s
    /// `#[non_exhaustive]` catch-all would swallow it.
    #[test]
    fn show_report_effect_maps_to_engine_ops_show_report() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::ShowReport {
            lines: vec!["view doctor".to_owned(), String::new(), "Config".to_owned()],
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "show_report(3)");
    }

    #[test]
    fn review_clear_effect_maps_to_engine_ops_review_clear() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::ReviewClear {
            buf: BufferHandle(3),
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "review_clear(3)");
    }

    /// A decoration is not a write, but the connection carrying it is the
    /// same one every other call rides: a notify that cannot be sent is the
    /// engine being gone, and reads as such here too.
    #[test]
    fn review_show_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::ReviewShow {
            buf: BufferHandle(3),
            marks: Vec::new(),
            cursor_row: 0,
            focus: false,
            open_target: ReviewOpenTarget::Current,
            keys: view_core::native::mappings::default_review_lhs(),
        }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    #[test]
    fn preview_buffer_window_effect_maps_to_engine_ops_preview_buffer_window() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::PreviewBufferWindow {
            path: "src/main.rs".into(),
            first_line: 4500,
            line_count: 1000,
            generation: 7,
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(
            ops.calls.borrow()[0],
            "preview_buffer_window(src/main.rs,4500,1000,7)"
        );
    }

    /// The calls a float view takes off the screen costs, in the order the
    /// outbox carries them: nvim runs them in that order, which is what
    /// makes the reply that brings the rows back one the close has not
    /// happened yet for -- the window's own account of the conflict would
    /// go with it.
    #[test]
    fn taking_a_float_maps_to_read_then_close() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        for effect in [
            Effect::Rpc(RpcCall::ReadFloatRows { win: 1003 }),
            Effect::Rpc(RpcCall::CloseFloat { win: 1003 }),
        ] {
            assert!(matches!(executor.run(effect), Flow::Continue));
        }
        assert_eq!(
            *ops.calls.borrow(),
            vec![
                "read_float_rows(1003)".to_string(),
                "close_float(1003)".to_string()
            ]
        );
    }

    #[test]
    fn preview_buffer_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::PreviewBufferWindow {
            path: "src/main.rs".into(),
            first_line: 1,
            line_count: 1000,
            generation: 7,
        }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    #[test]
    fn rename_file_effect_maps_to_engine_ops_rename_file() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::RenameFile {
            old_path: "a.txt".into(),
            new_path: "b.txt".into(),
            generation: 3,
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "rename_file(a.txt,b.txt,3)");
    }

    /// `RpcCall::BufSetText` is matched explicitly in `Executor::run` rather
    /// than falling through the `#[non_exhaustive]` catch-all -- this pins
    /// that the dispatch actually reaches `EngineOps::set_buf_text` (and
    /// with which arguments), so a future refactor that accidentally
    /// deletes the explicit arm regresses back to the silent no-op every
    /// other unmatched call kind gets, instead of losing an accepted buffer
    /// edit unnoticed.
    #[test]
    fn buf_set_text_effect_maps_to_engine_ops_set_buf_text() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::BufSetText {
            buf: BufferHandle(3),
            edits: vec![TextEdit {
                start_row: 0,
                start_col: 0,
                end_row: 0,
                end_col: 1,
                lines: vec!["x".into()],
            }],
            undojoin: true,
            expected_changedtick: Some(12),
            generation: 4,
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "set_buf_text(3,1,true,Some(12))");
    }

    /// The two agent filesystem calls are matched explicitly for the same
    /// reason `RpcCall::BufSetText` above is, with a sharper consequence:
    /// a silently no-op'd read or write is not a lost edit, it is an agent
    /// blocked forever on a JSON-RPC request nothing else will ever settle.
    #[test]
    fn the_agent_filesystem_effects_map_to_their_engine_ops_calls() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);

        let read = executor.run(Effect::Rpc(RpcCall::AiFsRead {
            request_id: 7,
            buf: BufferHandle(3),
            line: Some(2),
            limit: None,
        }));
        let write = executor.run(Effect::Rpc(RpcCall::AiFsWrite {
            request_id: 8,
            buf: BufferHandle(3),
            lines: vec!["one".into(), "two".into()],
            eol: true,
            expected_changedtick: Some(12),
        }));

        assert!(matches!(read, Flow::Continue));
        assert!(matches!(write, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "ai_fs_read(7,3,Some(2),None)");
        assert_eq!(ops.calls.borrow()[1], "ai_fs_write(8,3,2,true,12)");
    }

    /// The `Checktime` arm is matched explicitly for the same reason the
    /// two above are: a silently no-op'd probe drops an external write the
    /// user never learns about, and a silently no-op'd forced call drops
    /// the reload-and-discard-the-local-edits answer they already gave.
    /// Driven through the real executor, not through `FakeOps` directly --
    /// deleting the arm and letting `RpcCall` fall into the
    /// `#[non_exhaustive]` catch-all is exactly the mutation this exists to
    /// fail on.
    #[test]
    fn the_checktime_effects_map_to_their_engine_ops_calls() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);

        let probe = executor.run(Effect::Rpc(RpcCall::Checktime {
            request_id: 5,
            paths: vec!["a.rs".to_string(), "b.rs".to_string()],
            force: false,
        }));
        let forced = executor.run(Effect::Rpc(RpcCall::Checktime {
            request_id: 6,
            paths: vec!["a.rs".to_string()],
            force: true,
        }));

        let shown = executor.run(Effect::Rpc(RpcCall::ChecktimeShown { request_id: 7 }));

        assert!(matches!(probe, Flow::Continue));
        assert!(matches!(forced, Flow::Continue));
        assert!(matches!(shown, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "checktime(5,a.rs|b.rs,false)");
        assert_eq!(ops.calls.borrow()[1], "checktime(6,a.rs,true)");
        assert_eq!(ops.calls.borrow()[2], "checktime_shown(7)");
    }

    /// A write nvim refuses because the buffer moved is not an engine
    /// failure: the loop carries on and the refusal reaches the review as
    /// `Msg::BufWriteRefused`, which is what puts the hunks it claimed back
    /// on screen as undecided. Reporting `EngineLost` here would tear down
    /// a healthy session over the user typing while a proposal was open.
    #[test]
    fn a_refused_buf_set_text_routes_a_message_and_keeps_the_session() {
        let ops = FakeOps::default();
        *ops.refuse_next_write.borrow_mut() = true;
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx));

        let flow = executor.run(Effect::Rpc(RpcCall::BufSetText {
            buf: BufferHandle(3),
            edits: vec![TextEdit {
                start_row: 0,
                start_col: 0,
                end_row: 0,
                end_col: 1,
                lines: vec!["x".into()],
            }],
            undojoin: true,
            expected_changedtick: Some(12),
            generation: 4,
        }));

        assert!(matches!(flow, Flow::Continue));
        let msg = msg_rx.try_recv().ok();
        assert!(
            matches!(
                msg,
                Some(Msg::BufWriteRefused {
                    buf: BufferHandle(3),
                    generation: 4,
                })
            ),
            "expected the refusal routed back to the review, got {msg:?}"
        );
    }

    /// A write whose answer timed out may have landed, so the review hears
    /// it as unconfirmed and reads the buffer again; one lost with the
    /// connection is left to the engine's replacement.
    #[test]
    fn a_timed_out_buf_set_text_is_routed_as_unconfirmed_and_a_closed_one_not_at_all() {
        let write = || {
            Effect::Rpc(RpcCall::BufSetText {
                buf: BufferHandle(3),
                edits: Vec::new(),
                undojoin: false,
                expected_changedtick: Some(12),
                generation: 4,
            })
        };
        let ops = FakeOps::default();
        *ops.time_out_next_write.borrow_mut() = true;
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx));
        let _ = executor.run(write());
        let msg = msg_rx.try_recv().ok();
        assert!(
            matches!(
                msg,
                Some(Msg::BufWriteUnconfirmed {
                    buf: BufferHandle(3),
                    generation: 4,
                })
            ),
            "a write that may have landed is read again, got {msg:?}"
        );

        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx));
        let _ = executor.run(write());
        let msg = msg_rx.try_recv().ok();
        assert!(
            msg.is_none(),
            "a closed connection leaves the review to the engine's replacement, got {msg:?}"
        );
    }

    /// Runs `f` on a thread of its own and answers what it produced, failing
    /// the test rather than hanging it if `f` does not return within five
    /// seconds.
    ///
    /// Every property below is about a send that must not wait for room, and
    /// a send that does wait never returns at all -- on the loop thread that
    /// is the editor frozen, and in a test run inline it would be the whole
    /// suite stopped with no failure to read. The receiver stays on this
    /// thread, so the panic that reports the timeout also drops it, which
    /// releases the stuck send instead of leaving a thread wedged behind the
    /// failure.
    fn without_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let out = f();
            done_tx.send(()).ok();
            out
        });
        done_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("a write outcome must never wait for room on the channel the loop drains");
        worker.join().unwrap()
    }

    /// The write outcome is produced on the loop thread, which is the
    /// message channel's only consumer: a send that waits for room waits for
    /// a drain only this thread can perform, and the editor is frozen for
    /// good. The channel is at its fullest exactly when this happens -- an
    /// open review holds a buffer subscription, so the keystroke that
    /// accepted a hunk is queueing text-change and redraw traffic of its own
    /// -- so the outcome parks instead, and is delivered once the loop
    /// drains. Bounded rather than merely "does not hang": a blocking send
    /// here never returns at all, so the wait below is what turns that
    /// freeze into a failed test.
    #[test]
    fn a_write_outcome_parks_instead_of_blocking_the_loop_thread() {
        let (msg_tx, msg_rx) = mpsc::sync_channel(1);
        let sender = crate::wake::LoopSender::new(msg_tx);
        sender.try_send(Msg::RedrawReady).unwrap();
        let executor =
            Executor::new(SlowOps::new(std::time::Duration::ZERO)).with_toast_timer(sender);

        let (executor, flow) = without_blocking(move || {
            let flow = executor.run(Effect::Rpc(RpcCall::BufSetText {
                buf: BufferHandle(3),
                edits: vec![TextEdit {
                    start_row: 0,
                    start_col: 0,
                    end_row: 0,
                    end_col: 1,
                    lines: vec!["x".into()],
                }],
                undojoin: true,
                expected_changedtick: Some(12),
                generation: 4,
            }));
            (executor, flow)
        });
        assert!(matches!(flow, Flow::Continue));

        // and it was parked, not dropped: leaving the review with a write
        // it believes is still in flight is what the parking exists to
        // prevent, so the outcome has to arrive once there is room for it
        assert!(matches!(msg_rx.try_recv(), Ok(Msg::RedrawReady)));
        executor.flush_loop_msgs();
        let msg = msg_rx.try_recv().ok();
        assert!(
            matches!(
                msg,
                Some(Msg::BufWriteApplied {
                    buf: BufferHandle(3),
                    generation: 4,
                    ..
                })
            ),
            "expected the parked outcome delivered once the channel drained, got {msg:?}"
        );
    }

    /// Ordering, not just delivery: a second outcome produced while the
    /// first is still parked queues behind it. Sending it straight through
    /// the moment room appears would report the later write to the review
    /// before the earlier one, which reads as a refusal of a write that had
    /// already applied.
    #[test]
    fn a_second_write_outcome_queues_behind_a_parked_one() {
        let (msg_tx, msg_rx) = mpsc::sync_channel(1);
        let sender = crate::wake::LoopSender::new(msg_tx);
        sender.try_send(Msg::RedrawReady).unwrap();
        let executor =
            Executor::new(SlowOps::new(std::time::Duration::ZERO)).with_toast_timer(sender);

        let executor = without_blocking(move || {
            executor.route_loop_msg(Msg::BufWriteApplied {
                buf: BufferHandle(3),
                generation: 4,
                changedtick: 9,
            });
            executor.route_loop_msg(Msg::BufWriteRefused {
                buf: BufferHandle(3),
                generation: 4,
            });
            executor
        });

        assert!(matches!(msg_rx.try_recv(), Ok(Msg::RedrawReady)));
        executor.flush_loop_msgs();
        assert!(matches!(
            msg_rx.try_recv(),
            Ok(Msg::BufWriteApplied {
                generation: 4,
                changedtick: 9,
                ..
            })
        ));
        executor.flush_loop_msgs();
        assert!(matches!(
            msg_rx.try_recv(),
            Ok(Msg::BufWriteRefused { generation: 4, .. })
        ));
    }

    /// Nothing reaches the terminal while it is lent: the clipboard and
    /// passthrough writes wait in their channel, and the first pass after
    /// the terminal comes back writes them in the order they were queued.
    #[test]
    fn a_lent_terminal_gets_no_write_until_it_is_back() {
        let executor = Executor::new(FakeOps::default());
        let (osc52_tx, osc52_rx) = mpsc::channel();
        osc52_tx
            .send(Osc52Job::Passthrough(b"\x1b]52;c;eA==\x07".to_vec()))
            .unwrap();
        osc52_tx
            .send(Osc52Job::Copy {
                register: '+',
                lines: vec!["y".into()],
                regtype: view_core::msg::RegisterType::Charwise,
            })
            .unwrap();
        let mut sink = FakeOsc52Sink::default();
        drain_pass_handoffs(&osc52_rx, &mut sink, &executor, true);
        assert!(sink.raw.is_empty() && sink.writes.is_empty());
        drain_pass_handoffs(&osc52_rx, &mut sink, &executor, false);
        assert_eq!(sink.raw, [b"\x1b]52;c;eA==\x07".to_vec()]);
        assert_eq!(sink.writes, [('+', "y".to_owned())]);
    }

    /// The delivery guarantee is the loop's, not the executor's: a parked
    /// outcome reaches the review only because every pass performs its
    /// handoffs before it can paint or sleep. Driven through that step --
    /// the one `run`'s loop calls -- rather than by flushing here, so a
    /// pass that stops carrying write outcomes is a failing test rather
    /// than a review whose every later accept is refused for a race that
    /// never happened.
    #[test]
    fn a_loop_pass_carries_through_a_parked_write_outcome() {
        let (msg_tx, msg_rx) = mpsc::sync_channel(1);
        let sender = crate::wake::LoopSender::new(msg_tx);
        sender.try_send(Msg::RedrawReady).unwrap();
        let executor =
            Executor::new(SlowOps::new(std::time::Duration::ZERO)).with_toast_timer(sender);

        // the write completes with the channel full, which is what an
        // accept does in a buffer whose review is subscribed: the same
        // keystroke has a text-change and a redraw queued ahead of it
        let (executor, flow) = without_blocking(move || {
            let flow = executor.run(Effect::Rpc(RpcCall::BufSetText {
                buf: BufferHandle(3),
                edits: vec![TextEdit {
                    start_row: 0,
                    start_col: 0,
                    end_row: 0,
                    end_col: 1,
                    lines: vec!["x".into()],
                }],
                undojoin: true,
                expected_changedtick: Some(12),
                generation: 4,
            }));
            (executor, flow)
        });
        assert!(matches!(flow, Flow::Continue));
        // and the loop consumes that traffic, as it does on every wakeup
        assert!(matches!(msg_rx.try_recv(), Ok(Msg::RedrawReady)));

        let (_osc52_tx, osc52_rx) = mpsc::channel();
        let mut sink = FakeOsc52Sink::default();
        drain_pass_handoffs(&osc52_rx, &mut sink, &executor, false);

        let msg = msg_rx.try_recv().ok();
        assert!(
            matches!(
                msg,
                Some(Msg::BufWriteApplied {
                    buf: BufferHandle(3),
                    generation: 4,
                    ..
                })
            ),
            "the pass must carry the parked outcome through, got {msg:?}"
        );
    }

    /// `RpcCall::BufAttach`/`BufDetach` are matched explicitly in
    /// `Executor::run` for the same reason `BufSetText` above is: falling to
    /// the `#[non_exhaustive]` catch-all would silently no-op the request
    /// rather than actually subscribing/unsubscribing, and a caller waiting
    /// on the resulting `Msg::BufTextChanged` stream would simply never see
    /// one, with no error to explain why.
    #[test]
    fn buf_attach_effect_maps_to_engine_ops_buf_attach() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::BufAttach {
            buf: BufferHandle(5),
            generation: 9,
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "buf_attach(5,9)");
    }

    #[test]
    fn buf_detach_effect_maps_to_engine_ops_buf_detach() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::BufDetach {
            buf: BufferHandle(5),
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "buf_detach(5)");
    }

    #[test]
    fn rename_file_write_failure_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::RenameFile {
            old_path: "a.txt".into(),
            new_path: "b.txt".into(),
            generation: 3,
        }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    /// A scratch root under `target/tmp`, unique per test process and
    /// nonce, for the tree-effect worker-thread tests below to scan or
    /// git-status for real.
    fn tree_effect_scratch(nonce: &str) -> std::path::PathBuf {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!(
                "runtime-tree-effect-{}-{nonce}",
                std::process::id()
            ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch root");
        root
    }

    /// Proves `Executor::run` actually spawns `view_native::tree::fs::scan`
    /// on a worker thread and reports back over the wired channel -- the
    /// production wiring `FakeOps`-only tests above cannot reach, since
    /// they never install a `toast_timer`.
    #[test]
    fn tree_scan_effect_replies_with_a_real_filesystem_listing() {
        let root = tree_effect_scratch("scan");
        std::fs::write(root.join("a.txt"), "").expect("write a.txt");

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::TreeScan {
            generation: 9,
            root: root.clone(),
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("TreeScanResult arrives from the worker thread");
        match msg {
            Msg::TreeScanResult {
                generation,
                entries,
            } => {
                assert_eq!(generation, 9);
                assert!(
                    entries
                        .iter()
                        .any(|e| e.path == std::path::Path::new("a.txt")),
                    "scan must report the file this test wrote: {entries:?}"
                );
            }
            other => panic!("expected TreeScanResult, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Spawns a real `ai_context_worker` behind `ai` so a runtime-level
    /// Ai-effect test exercises the whole pipeline `Effect::AiTo`/
    /// `Effect::AiSubmitTo` share: `Executor::run` -> the wired job
    /// channel -> this worker's own thread -> `AiWorker::dispatch_to`. `SlowOps`
    /// with `delay` stands in for the live engine a `Submit` job would
    /// otherwise read through; `Direct` jobs never touch it at all. Returns
    /// the job sender `Executor::with_ai_context` takes; the worker thread
    /// itself is never joined, the same lifetime the real session's own
    /// `_ai_context_worker` binding has (see `run`'s setup).
    fn spawn_test_ai_context_worker(
        ai: crate::ai_worker::AiWorker,
        delay: std::time::Duration,
    ) -> mpsc::Sender<crate::ai_context_worker::AiContextJob> {
        let route = crate::ai_context_worker::OpsRoute::new(SlowOps::new(delay));
        let (tx, rx) = mpsc::channel();
        let _handle =
            crate::ai_context_worker::spawn(route, ai, rx).expect("spawn ai context worker");
        tx
    }

    /// Proves `Executor::run`'s `Effect::AiTo` arm genuinely reaches a wired
    /// [`crate::ai_worker::AiWorker`] through the context worker's shared
    /// queue, not just that the worker itself behaves correctly in
    /// isolation (`ai_worker.rs`'s own suite already covers that): deleting
    /// `queue_ai_job`'s call for this arm, or the arm entirely, leaves
    /// `flow` unaffected (`Effect` is `#[non_exhaustive]` and degrades to a
    /// no-op `Flow::Continue`) but this assertion on `rx` would time out,
    /// since nothing would ever reach the worker to report a crash.
    #[test]
    fn ai_effect_forwards_to_the_wired_worker() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let ai = crate::ai_worker::AiWorker::new(
            view_ai::AgentSpec::Command(vec![
                "runtime-ai-effect-test-nonexistent-program-xyz".to_string()
            ]),
            std::path::PathBuf::from("."),
            crate::wake::LoopSender::new(tx),
        );
        let job_tx = spawn_test_ai_context_worker(ai, std::time::Duration::ZERO);
        let executor = Executor::new(&ops).with_ai_context(job_tx);

        let flow = executor.run(Effect::AiTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            command: view_core::native::ai_event::AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("SessionCrashed arrives from the worker the effect must have queued to");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom {
                    agent: view_core::native::ai_event::AgentId::FIRST,
                    event: view_core::native::ai_event::AiEvent::SessionCrashed { message },
                }
                    if !message.is_empty() && !message.contains("AI agent failed to start")
            ),
            "expected a spawn-failure SessionCrashed forwarded through the effect, got {msg:?}"
        );
    }

    /// `Effect::AiTo` reaches the session of the agent it names, and a
    /// `Cancel` with no session running there reports so against that
    /// agent.
    #[test]
    fn an_ai_to_effect_reaches_the_agent_it_names() {
        use view_core::native::ai_event::{AgentId, AiCommand, AiEvent};
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let ai = crate::ai_worker::AiWorker::new(
            view_ai::AgentSpec::Command(vec![
                "runtime-ai-to-effect-test-nonexistent-program-xyz".to_string()
            ]),
            std::path::PathBuf::from("."),
            crate::wake::LoopSender::new(tx),
        );
        let job_tx = spawn_test_ai_context_worker(ai, std::time::Duration::ZERO);
        let executor = Executor::new(&ops).with_ai_context(job_tx);

        let flow = executor.run(Effect::AiTo {
            agent: AgentId(3),
            command: AiCommand::Cancel,
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("agent 4's worker slot must answer the Cancel");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom { agent: AgentId(3), event: AiEvent::SessionCrashed { message } }
                    if message == "no agent is running to take this command"
            ),
            "expected agent 4's idle SessionCrashed, got {msg:?}"
        );
    }

    /// `Effect::AiSubmitTo` assembles the prompt and starts the session of
    /// the agent it names.
    #[test]
    fn an_ai_submit_to_effect_reaches_the_agent_it_names() {
        use view_core::native::ai_event::{AgentId, AiEvent};
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let ai = crate::ai_worker::AiWorker::new(
            view_ai::AgentSpec::Command(vec![
                "runtime-ai-submit-to-effect-test-nonexistent-program-xyz".to_string(),
            ]),
            std::path::PathBuf::from("."),
            crate::wake::LoopSender::new(tx),
        );
        let job_tx = spawn_test_ai_context_worker(ai, std::time::Duration::ZERO);
        let executor = Executor::new(&ops).with_ai_context(job_tx);

        let flow = executor.run(Effect::AiSubmitTo {
            agent: AgentId(2),
            text: "hello".to_string(),
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("agent 3's spawn must report its failure");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom { agent: AgentId(2), event: AiEvent::SessionCrashed { message } }
                    if !message.is_empty() && !message.contains("AI agent failed to start")
            ),
            "expected agent 3's spawn failure, got {msg:?}"
        );
    }

    /// With no context worker to queue on, an `Effect::AiTo` reports its
    /// local error against the agent it named.
    #[test]
    fn an_unqueued_ai_to_effect_reports_against_the_agent_it_names() {
        use view_core::native::ai_event::{AgentId, AiCommand, AiEvent};
        let ops = FakeOps::default();
        let (toast_tx, toast_rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(toast_tx));

        let flow = executor.run(Effect::AiTo {
            agent: AgentId(5),
            command: AiCommand::Cancel,
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = toast_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("an unwired context worker must still surface a local error");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom {
                    agent: AgentId(5),
                    event: AiEvent::SessionCrashed { .. }
                }
            ),
            "expected agent 6's synthesized SessionCrashed, got {msg:?}"
        );
    }

    /// A `Cancel` (`Effect::AiTo`) issued the instant after a `Submit`
    /// (`Effect::AiSubmitTo`) must never overtake it: both now funnel
    /// through the one FIFO queue `AiContextJob` describes, so the worker
    /// drains the prompt first regardless of how slow its context reads
    /// are. `SlowOps` delayed 200ms stands in for a live engine's reads,
    /// giving a reverted, direct-dispatch `Effect::AiTo` (bypassing the
    /// queue entirely, back on the calling thread) an unmissable head
    /// start -- the shape the mutation check below exercises.
    ///
    /// A direct-dispatch `Effect::AiTo` reaches the worker while its agent
    /// is still idle, before the queued Submit's reads resolve, reporting the
    /// spurious "no agent is running to take this command" crash and leaving
    /// the Submit to spawn a session for a turn already cancelled. Queued
    /// through the shared channel instead, the ONLY crash reported is the
    /// prompt's own genuine spawn failure (a nonexistent program), and the
    /// buffered Cancel is dropped harmlessly along with it (see
    /// `AiWorker::spawn_in_background`'s own doc on why a failed spawn
    /// drops what it buffered).
    #[test]
    fn a_cancel_right_after_a_prompt_submit_never_overtakes_it_as_a_spurious_crash() {
        let ops = FakeOps::default();
        let (msg_tx, msg_rx) = mpsc::sync_channel(4);
        let ai = crate::ai_worker::AiWorker::new(
            view_ai::AgentSpec::Command(vec![
                "runtime-ai-fifo-test-nonexistent-program-xyz".to_string()
            ]),
            std::path::PathBuf::from("."),
            crate::wake::LoopSender::new(msg_tx),
        );
        // wired alongside `ai_context`, matching production
        // (`LoopChannels::executor` wires both from the same clone): a
        // mutation reverting `Effect::AiTo` to dispatch straight to `self.ai`
        // must find a live worker here to race against the queued Submit,
        // not silently no-op on an unwired field.
        let job_tx =
            spawn_test_ai_context_worker(ai.clone(), std::time::Duration::from_millis(200));
        let executor = Executor::new(&ops).with_ai(ai).with_ai_context(job_tx);

        let flow1 = executor.run(Effect::AiSubmitTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            text: "hello".to_string(),
        });
        let flow2 = executor.run(Effect::AiTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            command: view_core::native::ai_event::AiCommand::Cancel,
        });
        assert!(matches!(flow1, Flow::Continue));
        assert!(matches!(flow2, Flow::Continue));

        let first = msg_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("the submitted prompt's spawn failure must still report a crash");
        assert!(
            matches!(
                &first,
                Msg::AiFrom {
                    agent: view_core::native::ai_event::AgentId::FIRST,
                    event: view_core::native::ai_event::AiEvent::SessionCrashed { message },
                }
                    if !message.is_empty() && !message.contains("AI agent failed to start")
            ),
            "the FIRST crash reported must be the prompt's own genuine spawn failure, \
             never the Cancel's spurious \"no active AI session\" -- got {first:?}"
        );
        assert!(
            msg_rx.try_recv().is_err(),
            "the buffered Cancel must be dropped along with the failed spawn's pending \
             commands, never report a second, spurious crash of its own"
        );
    }

    /// `Effect::AiEnd` reaches the wired worker through the context
    /// worker's queue and stops the live session it names.
    #[cfg(unix)]
    #[test]
    fn an_agent_end_stops_its_live_session() {
        let ops = FakeOps::default();
        let dir = view_test_support::ScratchDir::new("runtime-agent-end").unwrap();
        let (tx, _rx) = mpsc::sync_channel(8);
        // never answers the handshake and outlives every wait below, so the
        // session stays live until something ends it
        let ai = crate::ai_worker::AiWorker::new(
            view_ai::AgentSpec::Command(vec!["sleep".to_string(), "600".to_string()]),
            dir.to_path_buf(),
            crate::wake::LoopSender::new(tx),
        );
        // a failed assertion still kills the child
        struct ShutsDown(crate::ai_worker::AiWorker);
        impl Drop for ShutsDown {
            fn drop(&mut self) {
                self.0.shutdown();
            }
        }
        let _shuts_down = ShutsDown(ai.clone());
        let job_tx = spawn_test_ai_context_worker(ai.clone(), std::time::Duration::ZERO);
        let executor = Executor::new(&ops).with_ai_context(job_tx);
        let agent = view_core::native::ai_event::AgentId::FIRST;
        let _ = executor.run(Effect::AiTo {
            agent,
            command: view_core::native::ai_event::AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        });
        wait_until("the agent's session going live", || {
            ai.ready_pid_for_test().is_some()
        });

        let flow = executor.run(Effect::AiEnd { agent });

        assert!(matches!(flow, Flow::Continue));
        wait_until("the agent's session ending", || {
            ai.ready_pid_for_test().is_none()
        });
    }

    /// An agent's end is queued behind the commands sent to it before, so
    /// the `Cancel` ahead of it reaches the session first.
    #[test]
    fn an_agent_end_is_queued_behind_its_earlier_commands() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_ai_context(tx);
        let agent = view_core::native::ai_event::AgentId(3);

        let cancel = executor.run(Effect::AiTo {
            agent,
            command: view_core::native::ai_event::AiCommand::Cancel,
        });
        let end = executor.run(Effect::AiEnd { agent });

        assert!(matches!(cancel, Flow::Continue) && matches!(end, Flow::Continue));
        let jobs: Vec<_> = rx.try_iter().collect();
        assert!(
            matches!(
                jobs.as_slice(),
                [
                    crate::ai_context_worker::AiContextJob::Direct { .. },
                    crate::ai_context_worker::AiContextJob::End { agent: ended },
                ] if *ended == agent
            ),
            "{} jobs, expected the cancel then the end",
            jobs.len()
        );
    }

    /// Proves `Executor::run`'s `Effect::AiSubmitTo` arm genuinely
    /// forwards to the wired context worker's job channel, carrying the
    /// text through unchanged -- `update()`'s own `<CR>` arm never carries
    /// context itself (see `Effect::AiSubmitTo`'s doc for why that
    /// assembly cannot happen in `view-core`), so this is the one place
    /// that hand-off from the pure model to the executor is provable
    /// without a live engine.
    #[test]
    fn ai_prompt_submit_effect_forwards_to_the_wired_context_worker() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_ai_context(tx);

        let flow = executor.run(Effect::AiSubmitTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            text: "hello".to_string(),
        });
        assert!(matches!(flow, Flow::Continue));

        let job = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("the job must reach the wired context worker channel");
        match job {
            crate::ai_context_worker::AiContextJob::Submit { text, .. } => {
                assert_eq!(text, "hello");
            }
            crate::ai_context_worker::AiContextJob::Direct { .. }
            | crate::ai_context_worker::AiContextJob::End { .. } => {
                panic!("expected an AiContextJob::Submit, got another job instead")
            }
        }
    }

    /// `Effect::AiSubmitTo` must return well before the context
    /// worker's four reads resolve, since those reads run on the worker's
    /// own thread, never this one -- `SlowOps` blocked for 2s on every read
    /// is the falsifiable disconfirm, the same "slow resolver" shape
    /// `ai_worker.rs`'s own `dispatch_returns_before_a_genuinely_slow_resolver_finishes`
    /// uses to pin `AiWorker::dispatch_to`'s off-thread spawn. `SlowOps` with
    /// the same 2s delay backs both the executor's own `ops` (what an
    /// inlined mutation would read through) and the context worker's route
    /// (what the correct, queued path reads through), so a mutation that
    /// inlined the reads into this arm (calling `build_prompt` directly on
    /// the loop thread instead of queuing the job) hits the same 2s delay
    /// and fails this assertion -- reusing `FakeOps` for `ops` here would
    /// let such a mutation's inline read return instantly and pass anyway.
    #[test]
    fn ai_prompt_submit_effect_returns_well_before_the_context_workers_slow_reads_finish() {
        let ops = SlowOps::new(std::time::Duration::from_secs(2));
        let (msg_tx, _msg_rx) = mpsc::sync_channel(4);
        let ai = crate::ai_worker::AiWorker::new(
            view_ai::AgentSpec::Command(vec![
                "runtime-ai-latency-test-nonexistent-program-xyz".to_string()
            ]),
            std::path::PathBuf::from("."),
            crate::wake::LoopSender::new(msg_tx),
        );
        let job_tx = spawn_test_ai_context_worker(ai.clone(), std::time::Duration::from_secs(2));
        let executor = Executor::new(&ops).with_ai(ai).with_ai_context(job_tx);

        let started = std::time::Instant::now();
        let flow = executor.run(Effect::AiSubmitTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            text: "hello".to_string(),
        });
        let elapsed = started.elapsed();

        assert!(matches!(flow, Flow::Continue));
        assert!(
            elapsed < view_test_support::host_deadline(std::time::Duration::from_millis(50)),
            "Effect::AiSubmitTo must return well before the 2s-blocked reads finish, \
             took {elapsed:?}"
        );
    }

    /// With no context worker wired at all, `Effect::AiTo`'s
    /// failed queue attempt degrades through the same local-error path a
    /// genuine session crash reports through -- and that synthesized
    /// message, fed through `update()` exactly as the real loop would, must
    /// clear `turn_in_flight`, never leaving `<C-c>` as the only way out of
    /// a wedge nothing is actually running for.
    #[test]
    fn ai_effect_with_no_context_worker_wired_surfaces_a_local_error_that_clears_turn_in_flight() {
        let ops = FakeOps::default();
        let (toast_tx, toast_rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(toast_tx));

        let flow = executor.run(Effect::AiTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            command: view_core::native::ai_event::AiCommand::Cancel,
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = toast_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("an unwired context worker must still surface a local error");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom {
                    agent: view_core::native::ai_event::AgentId::FIRST,
                    event: view_core::native::ai_event::AiEvent::SessionCrashed { .. },
                }
            ),
            "expected a synthesized SessionCrashed, got {msg:?}"
        );

        let mut model = Model::with_term_size(80, 24);
        model.ai_panel_mut().turn_in_flight = true;
        let _ = update(&mut model, msg);
        assert!(
            !model.ai_panel().turn_in_flight,
            "the synthesized local error must clear turn_in_flight through update(), \
             the same as any other SessionCrashed"
        );
    }

    /// [`ai_effect_with_no_context_worker_wired_surfaces_a_local_error_that_clears_turn_in_flight`],
    /// for the case `ai_context` IS wired but the worker thread is already
    /// gone (its receiver dropped) -- a real, if rare, shutdown race. The
    /// send itself fails, and must degrade exactly the same way the unwired
    /// case above does.
    #[test]
    fn ai_prompt_submit_effect_with_a_dead_context_worker_surfaces_a_local_error_that_clears_turn_in_flight(
    ) {
        let ops = FakeOps::default();
        let (toast_tx, toast_rx) = mpsc::sync_channel(4);
        let (job_tx, job_rx) = mpsc::channel();
        drop(job_rx);
        let executor = Executor::new(&ops)
            .with_toast_timer(crate::wake::LoopSender::new(toast_tx))
            .with_ai_context(job_tx);

        let flow = executor.run(Effect::AiSubmitTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            text: "hello".to_string(),
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = toast_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("a dead context worker's failed send must still surface a local error");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom {
                    agent: view_core::native::ai_event::AgentId::FIRST,
                    event: view_core::native::ai_event::AiEvent::SessionCrashed { .. },
                }
            ),
            "expected a synthesized SessionCrashed, got {msg:?}"
        );

        let mut model = Model::with_term_size(80, 24);
        model.ai_panel_mut().turn_in_flight = true;
        let _ = update(&mut model, msg);
        assert!(
            !model.ai_panel().turn_in_flight,
            "the synthesized local error must clear turn_in_flight through update()"
        );
    }

    /// The unwired-channel degrade every other effect in this type
    /// documents for itself: with no context worker wired (every bare
    /// `FakeOps`-only `Executor::new`, the shape every test above this one
    /// uses), `Effect::AiSubmitTo` is a silent no-op rather than a
    /// panic -- there is nothing to forward the job to, and the loop
    /// must keep running regardless.
    #[test]
    fn ai_prompt_submit_effect_with_no_worker_wired_is_a_silent_no_op() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);

        let flow = executor.run(Effect::AiSubmitTo {
            agent: view_core::native::ai_event::AgentId::FIRST,
            text: "hello".to_string(),
        });

        assert!(matches!(flow, Flow::Continue));
    }

    /// Same proof as `tree_scan_effect_replies_with_a_real_filesystem_listing`,
    /// for `Effect::PickerPreviewFallbackWindow`'s worker:
    /// `Msg::PickerPreviewReply` already told the picker nvim has no buffer
    /// open for the path, so this is the plain `std::fs` read that fills in
    /// the preview pane instead -- the production wiring `FakeOps`-only
    /// tests above cannot reach, since they never install a `toast_timer`.
    /// It reads the lines its effect names, from its first line on, and no
    /// more.
    #[test]
    fn picker_preview_fallback_window_effect_replies_with_the_window_read() {
        let root = tree_effect_scratch("preview-fallback-window");
        let path = root.join("target.txt");
        let text: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, text).expect("write target.txt");

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::PickerPreviewFallbackWindow {
            generation: 4,
            path: path.to_string_lossy().into_owned(),
            first_line: 10,
            line_count: 3,
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("PickerPreviewFile arrives from the worker thread");
        match msg {
            Msg::PickerPreviewFile { generation, lines } => {
                assert_eq!(generation, 4);
                assert_eq!(
                    lines,
                    Some(vec![
                        "line 10".to_string(),
                        "line 11".to_string(),
                        "line 12".to_string()
                    ])
                );
            }
            other => panic!("expected PickerPreviewFile, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Starts a fallback read at generation 4, holds it at its first check
    /// for a newer request, runs `then`, lets it go on, and answers the
    /// lines it replied with. Fails when the read checked again after it
    /// was let go.
    fn fallback_read_after(
        nonce: &str,
        then: impl FnOnce(&Executor<&FakeOps>),
    ) -> Option<Vec<String>> {
        let _watchdog = view_test_support::watchdog();
        let root = tree_effect_scratch(nonce);
        let path = root.join("target.txt");
        // each line outgrows one buffer fill, so a read that ignored its stop
        // would consult the gate again while skipping to line 10
        let text: String = (1..=50)
            .map(|n| format!("line {n} {}\n", "x".repeat(16 * 1024)))
            .collect();
        std::fs::write(&path, text).expect("write target.txt");

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let (gate, pace) = view_test_support::ScanGate::new(1);
        let executor = Executor::new(&ops)
            .with_toast_timer(crate::wake::LoopSender::new(tx))
            .with_preview_pace(pace);
        let _ = executor.run(Effect::PickerPreviewFallbackWindow {
            generation: 4,
            path: path.to_string_lossy().into_owned(),
            first_line: 10,
            line_count: 3,
        });
        gate.wait_until_parked();
        then(&executor);
        gate.release();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("PickerPreviewFile arrives from the worker thread");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(gate.steps_after_release(), 0, "the read checked again");
        match msg {
            Msg::PickerPreviewFile { generation, lines } => {
                assert_eq!(generation, 4);
                lines
            }
            other => panic!("expected PickerPreviewFile, got {other:?}"),
        }
    }

    /// One `Msg::ImageDecoded`: its generation, its purpose and the decoded
    /// size, `None` for a decode that failed.
    type Decoded = (u64, view_core::msg::ImageUse, Option<(u32, u32)>);

    /// Decodes a picture for `first` at generation 1 and holds it at its
    /// first cancel check, then decodes a file that fails for `second` at
    /// generation 2: a missing one for the same purpose, a truncated one for
    /// another, since a file that cannot be opened has nothing to wait to
    /// decode. A decode of another purpose waits for the held one, so
    /// the first is let go once the second has reported that wait; one of the
    /// same purpose stops the held one, which is let go at once. Answers
    /// every `ImageDecoded` the executor sent, in arrival order, as the
    /// generation, the purpose and the decoded size, once both decode
    /// threads are gone, beside the cancel checks the decodes made after the
    /// first was let go and the number of waits reported.
    fn decodes_around(
        first: view_core::msg::ImageUse,
        second: view_core::msg::ImageUse,
    ) -> (Vec<Decoded>, usize, usize) {
        // the decode lock is the process's, so no two of these overlap
        let _serial = executor::DECODE_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _watchdog = view_test_support::watchdog();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../view-native/tests/fixtures/image");
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let (gate, pace) = view_test_support::ScanGate::new(1);
        let (waited_tx, waited) = mpsc::channel();
        let waited_tx = std::sync::Mutex::new(waited_tx);
        let executor = Executor::new(&ops)
            .with_toast_timer(crate::wake::LoopSender::new(tx))
            .with_image_pace(pace)
            .with_image_waited(std::sync::Arc::new(move || {
                let _ = waited_tx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(());
            }));
        let _ = executor.run(Effect::DecodeImage {
            generation: 1,
            path: fixtures.join("rgba.png"),
            purpose: first,
        });
        gate.wait_until_parked();
        // the same purpose supersedes the parked decode, which a missing
        // file shows without waiting on the decode lock; another purpose
        // has to wait on that lock, which a missing file never reaches,
        // since it fails at open, so that case decodes a truncated picture
        let failing = if first == second {
            "missing.png"
        } else {
            "truncated.png"
        };
        let _ = executor.run(Effect::DecodeImage {
            generation: 2,
            path: fixtures.join(failing),
            purpose: second,
        });
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(5));
        if first != second {
            waited
                .recv_timeout(deadline)
                .expect("the second decode waits for the first");
        }
        gate.release();
        // the loop's sender goes with the executor, so the channel closes
        // once both decode threads have ended
        drop(executor);
        let mut got = Vec::new();
        loop {
            match rx.recv_timeout(deadline) {
                Ok(msg) => got.push(msg),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("a decode thread never ended"),
            }
        }
        let mut decoded: Vec<_> = got
            .into_iter()
            .map(|msg| match msg {
                Msg::ImageDecoded {
                    generation,
                    purpose,
                    image,
                } => (
                    generation,
                    purpose,
                    image.ok().map(|image| (image.width, image.height)),
                ),
                other => panic!("expected ImageDecoded, got {other:?}"),
            })
            .collect();
        // results for different purposes arrive in either order
        decoded.sort_by_key(|(generation, _, _)| *generation);
        (
            decoded,
            gate.steps_after_release(),
            waited.try_iter().count() + usize::from(first != second),
        )
    }

    /// A newer decode for the same purpose stops the one in flight at its
    /// next cancel check, and the stopped one sends nothing at all.
    #[test]
    fn a_superseded_decode_never_reaches_the_model() {
        use view_core::msg::ImageUse;
        for purpose in [
            ImageUse::Viewer,
            ImageUse::PickerPreview,
            ImageUse::TreeHover,
        ] {
            let (decoded, steps, waits) = decodes_around(purpose, purpose);
            assert_eq!(decoded, [(2, purpose, None)]);
            assert_eq!(steps, 0, "the superseded decode checked again");
            assert_eq!(waits, 0, "a decode waited on its own purpose");
        }
    }

    /// A decode for one purpose waits for a decode of another to finish, so
    /// one decode holds memory at a time and neither is stopped.
    #[test]
    fn a_decode_for_another_purpose_waits_and_supersedes_nothing() {
        use view_core::msg::ImageUse;
        for (first, second) in [
            (ImageUse::Viewer, ImageUse::PickerPreview),
            (ImageUse::PickerPreview, ImageUse::TreeHover),
            (ImageUse::TreeHover, ImageUse::Viewer),
        ] {
            let (decoded, _, waits) = decodes_around(first, second);
            assert_eq!(decoded, [(1, first, Some((4, 3))), (2, second, None)]);
            assert_eq!(waits, 1, "the second decode never waited");
        }
    }

    /// A worker thread's panic ends that worker alone. The terminal stays
    /// with the loop, and the loop goes on spawning workers and hearing
    /// from them; a panic on the loop's own thread still restores it.
    #[test]
    fn a_worker_panic_neither_restores_the_terminal_nor_stops_the_loop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _watchdog = view_test_support::watchdog();
        let restored = std::sync::Arc::new(AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&restored);
        view_tui::terminal::restore_on_panic(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(5));

        let (named, name) = mpsc::channel();
        let (reported, report) = mpsc::channel();
        assert!(spawn_or_log_with(
            "test-panicking-worker",
            move || {
                let _ = named.send(std::thread::current().name().map(str::to_owned));
                panic!("a worker fails");
            },
            move |label, message| {
                let _ = reported.send((label, message.to_owned()));
            },
        ));
        assert_eq!(
            name.recv_timeout(deadline),
            Ok(Some("test-panicking-worker".to_owned()))
        );
        assert_eq!(
            report.recv_timeout(deadline),
            Ok(("test-panicking-worker", "a worker fails".to_owned()))
        );
        assert_eq!(
            restored.load(Ordering::SeqCst),
            0,
            "a worker restored the terminal"
        );

        let (reply, replies) = mpsc::channel();
        assert!(spawn_or_log("test-next-worker", move || {
            let _ = reply.send(7);
        }));
        assert_eq!(replies.recv_timeout(deadline), Ok(7));

        assert!(std::panic::catch_unwind(|| panic!("the loop fails")).is_err());
        assert_eq!(
            restored.load(Ordering::SeqCst),
            1,
            "the loop's panic left the terminal"
        );
    }

    /// A buffer read requested after a fallback read started stops that
    /// read while it skips to its window.
    #[test]
    fn a_buffer_preview_request_stops_an_earlier_fallback_read() {
        let lines = fallback_read_after("preview-superseded", |executor| {
            let _ = executor.run(Effect::Rpc(RpcCall::PreviewBufferWindow {
                path: "/loaded.rs".to_string(),
                first_line: 1,
                line_count: 3,
                generation: 5,
            }));
        });
        assert_eq!(lines, None, "the superseded read replies with nothing");
    }

    /// Closing the picker stops a fallback read still skipping to its
    /// window.
    #[test]
    fn closing_the_picker_stops_a_fallback_read() {
        let lines = fallback_read_after("preview-closed", |executor| {
            let _ = executor.run(Effect::PickerClose);
        });
        assert_eq!(lines, None, "the read stops once the picker closes");
    }

    /// Same proof as `tree_scan_effect_replies_with_a_real_filesystem_listing`,
    /// for the `git status --porcelain=v2` worker instead.
    #[test]
    fn tree_git_scan_effect_replies_with_a_real_git_status() {
        let root = tree_effect_scratch("git-scan");
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .status()
                .expect("git is on PATH for this test's own setup");
            assert!(status.success(), "git {args:?} failed in {root:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "test"]);
        std::fs::write(root.join("a.txt"), "one\n").expect("write a.txt");
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("a.txt"), "two\n").expect("modify a.txt");

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::TreeGitScan {
            generation: 5,
            root: root.clone(),
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("TreeGitResult arrives from the worker thread");
        match msg {
            Msg::TreeGitResult {
                generation,
                status,
                timed_out,
            } => {
                assert_eq!(generation, 5);
                assert!(
                    status
                        .iter()
                        .any(|e| e.path == std::path::Path::new("a.txt")),
                    "git status must report the file this test modified: {status:?}"
                );
                assert!(
                    !timed_out,
                    "a real, fast git status must not report a timeout"
                );
            }
            other => panic!("expected TreeGitResult, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A `toast_timer`-less `Executor` (every bare `FakeOps`-only test
    /// above it) dropping `TreeGitScan` cannot merely no-op the way
    /// `ScheduleToastExpiry`/`Osc52Copy` safely do: `TreeState::apply_git`
    /// is the only clearer of `git_refresh_in_flight`, already set `true`
    /// by the `request_git_refresh` call that produced this effect, so a
    /// dropped reply here is a permanent wedge for the rest of the tree's
    /// session, not a cosmetic delay. This pins that the debug-build guard
    /// actually fires rather than silently reintroducing the wedge.
    #[test]
    #[should_panic(expected = "git_refresh_in_flight can never clear")]
    fn a_tree_git_scan_without_a_toast_timer_fails_loud_in_debug_builds() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let _ = executor.run(Effect::TreeGitScan {
            generation: 1,
            root: std::path::PathBuf::from("."),
        });
    }

    /// Proves `Executor::run` actually spawns the create worker and reports
    /// `Msg::TreeCreateFileResult` back over the wired channel with `ok:
    /// true`, and that the file it created is genuinely empty.
    #[test]
    fn tree_create_file_effect_writes_an_empty_file_and_reports_ok() {
        let root = tree_effect_scratch("create");
        let path = root.join("new.txt");

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::TreeCreateFile {
            path: path.clone(),
            generation: 11,
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("TreeCreateFileResult arrives from the worker thread");
        assert!(
            matches!(
                msg,
                Msg::TreeCreateFileResult {
                    generation: 11,
                    ok: true
                }
            ),
            "expected TreeCreateFileResult{{generation: 11, ok: true}}, got {msg:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read the created file"),
            ""
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// `create_new` must refuse to overwrite a destination that already
    /// holds content, leaving that content untouched and reporting the
    /// refusal rather than truncating it the way a plain `std::fs::write`
    /// would. Dropping `create_new` back to a truncating write is what
    /// this test exists to catch -- the assertion on `existing.txt`'s
    /// content is what fails then, since the create would otherwise wipe
    /// it silently.
    #[test]
    fn tree_create_file_effect_refuses_to_overwrite_an_existing_file() {
        let root = tree_effect_scratch("create-refuse");
        let path = root.join("existing.txt");
        std::fs::write(&path, "keep me\n").expect("write existing.txt");

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::TreeCreateFile {
            path: path.clone(),
            generation: 12,
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("TreeCreateFileResult arrives from the worker thread");
        assert!(
            matches!(
                msg,
                Msg::TreeCreateFileResult {
                    generation: 12,
                    ok: false
                }
            ),
            "expected TreeCreateFileResult{{generation: 12, ok: false}}, got {msg:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read existing.txt"),
            "keep me\n",
            "a refused create must leave the existing file's content exactly as it was"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Symmetric to `tree_create_file_effect_writes_an_empty_file_and_reports_ok`.
    #[test]
    fn tree_delete_file_effect_removes_the_file_and_reports_ok() {
        let root = tree_effect_scratch("delete");
        let path = root.join("gone.txt");
        std::fs::write(&path, "bye\n").expect("write gone.txt");

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::TreeDeleteFile {
            path: path.clone(),
            generation: 13,
        });
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("TreeDeleteFileResult arrives from the worker thread");
        assert!(
            matches!(
                msg,
                Msg::TreeDeleteFileResult {
                    generation: 13,
                    ok: true
                }
            ),
            "expected TreeDeleteFileResult{{generation: 13, ok: true}}, got {msg:?}"
        );
        assert!(!path.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Restores `XDG_STATE_HOME` to whatever [`with_scratch_state_dir`]
    /// found before it redirected it, on every exit from that function's
    /// closure -- including a panicking assertion, the exact moment a
    /// RED-phase test fails. A straight-line restore after `f()` returns is
    /// skipped entirely by an unwind, leaving the redirection (and the
    /// released mutex, since its guard drops too) in place for every later
    /// test in the same process; a `Drop` impl runs regardless. The same
    /// panic-safety `view-ai::trust`'s own copy of this guard gives its
    /// suite, duplicated rather than shared: `view-core` cannot depend on
    /// `view-ai` and this is test-only code in the bin crate, not a fit for
    /// either crate's own public surface.
    struct EnvRestoreGuard {
        prev: Option<String>,
    }

    impl Drop for EnvRestoreGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("XDG_STATE_HOME", v),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
        }
    }

    /// Redirects `XDG_STATE_HOME` to a nonce-tagged scratch directory under
    /// the guarded lock for the duration of `f` -- the same isolation
    /// `view-ai::trust`'s own suite gives `TrustStore::load`, needed here so
    /// this test never touches the real user's trust store.
    fn with_scratch_state_dir<R>(nonce: &str, f: impl FnOnce() -> R) -> R {
        let _guard = env_mutation_guard();
        let _restore = EnvRestoreGuard {
            prev: std::env::var("XDG_STATE_HOME").ok(),
        };
        let dir = tree_effect_scratch(&format!("ai-trust-state-{nonce}"));
        std::env::set_var("XDG_STATE_HOME", &dir);
        let result = f();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Proves `Executor::run` is the one caller of
    /// `view_ai::TrustStore::set_trusted` in production: the write actually
    /// lands on disk (a freshly reloaded `TrustStore` sees it), and the
    /// affirmative answer round-trips back as `Msg::AiTrustResolved{trusted:
    /// true}` over the wired channel.
    #[test]
    fn ai_trust_set_effect_persists_and_reports_resolved() {
        with_scratch_state_dir("persist", || {
            let root = tree_effect_scratch("ai-trust-project");

            let ops = FakeOps::default();
            let (tx, rx) = mpsc::sync_channel(4);
            let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
            let flow = executor.run(Effect::AiTrustSet {
                project_root: root.clone(),
                trusted: true,
                verb: String::new(),
            });
            assert!(matches!(flow, Flow::Continue));

            let msg = rx
                .recv_timeout(view_test_support::host_deadline(
                    std::time::Duration::from_secs(5),
                ))
                .expect("AiTrustResolved arrives from the worker thread");
            assert!(
                matches!(msg, Msg::AiTrustResolved { trusted: true, .. }),
                "expected AiTrustResolved{{trusted: true}}, got {msg:?}"
            );

            let reloaded = view_ai::TrustStore::load().expect("reload the trust store");
            assert!(
                reloaded.is_trusted(&root),
                "the executor's write must be visible to a freshly reloaded store"
            );

            let _ = std::fs::remove_dir_all(&root);
        });
    }

    /// Symmetric to the affirmative case: a decline round-trips back as
    /// `Msg::AiTrustResolved{trusted: false}` and leaves the project
    /// unrecorded (see `TrustStore::set_trusted`'s own doc on why a decline
    /// is not durable).
    #[test]
    fn ai_trust_set_effect_declined_reports_resolved_false() {
        with_scratch_state_dir("decline", || {
            let root = tree_effect_scratch("ai-trust-project-declined");

            let ops = FakeOps::default();
            let (tx, rx) = mpsc::sync_channel(4);
            let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
            let flow = executor.run(Effect::AiTrustSet {
                project_root: root.clone(),
                trusted: false,
                verb: String::new(),
            });
            assert!(matches!(flow, Flow::Continue));

            let msg = rx
                .recv_timeout(view_test_support::host_deadline(
                    std::time::Duration::from_secs(5),
                ))
                .expect("AiTrustResolved arrives from the worker thread");
            assert!(
                matches!(msg, Msg::AiTrustResolved { trusted: false, .. }),
                "expected AiTrustResolved{{trusted: false}}, got {msg:?}"
            );

            let reloaded = view_ai::TrustStore::load().expect("reload the trust store");
            assert!(!reloaded.is_trusted(&root));

            let _ = std::fs::remove_dir_all(&root);
        });
    }

    /// The one timer whose loss cannot be shrugged off: every other
    /// `Effect` here withholds a *later* state when its wakeup never
    /// arrives, but the tick that retires a toast motion is the same one
    /// that advances it, so a motion nobody will ever tick holds the stack
    /// at the frame it reached -- the departed notice still drawn and the
    /// live boxes still a full box low, for the rest of the session, and
    /// with `toast_motion` staying `Some` no later dismissal animates
    /// either. Driven through `dispatch` with no `toast_timer` wired,
    /// which is the reachable half of the degrade.
    #[test]
    fn an_unarmed_motion_wakeup_settles_the_stack_instead_of_freezing_it() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        model.caps.tier = view_core::model::Tier::Full;
        let _ = model
            .engine
            .messages
            .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let mut msgs = vec![Msg::Redraw(vec![view_core::events::UiEvent::GridResize {
            grid: 1,
            width: 80,
            height: 24,
        }])];
        msgs.extend(["first", "second"].map(|text| {
            Msg::Redraw(vec![view_core::events::UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, text.to_string())],
                replace_last: false,
            }])
        }));
        for msg in msgs {
            let _ = dispatch(&mut model, &executor, &mut follow_ups, msg);
        }
        let first = model.engine.messages.entries[0].id();
        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::ToastExpired { id: first },
        );

        assert_eq!(
            model.toast_motion, None,
            "a wakeup that was never armed must settle the stack, not \
             strand it mid-slide"
        );
        assert_eq!(
            model
                .engine
                .messages
                .visible_toasts_in(
                    usize::from(model.notice_column().rect.3).max(3),
                    model.notice_column().rect.2
                )
                .len(),
            1,
            "the notice that left is gone from the stack it settled into"
        );
    }

    /// `dispatch` stamps `model.set_now` ahead of every fold -- proven here
    /// by pushing a real message through it and reading the entry's own
    /// clock back, since a `Model` built fresh (`Messages::default`) starts
    /// at `SystemTime::UNIX_EPOCH` and only a stamp taken before this
    /// `dispatch` call could move it forward.
    #[test]
    fn the_runtime_stamps_before_every_fold() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let _ = model
            .engine
            .messages
            .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let before = SystemTime::now();
        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Redraw(vec![view_core::events::UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, "stamped".to_string())],
                replace_last: false,
            }]),
        );
        let after = SystemTime::now();
        let at = model.engine.messages.entries[0].at();
        assert!(
            at >= before && at <= after,
            "entry stamped {at:?}, outside the fold's own [{before:?}, {after:?}]"
        );
    }

    /// `dispatch` hands every fold the offset standing at that fold, proven
    /// by swapping the injected reading between two folds and reading each
    /// stamp's own offset back off the model. How often the platform is
    /// read is `localtime`'s own pin.
    #[test]
    fn the_runtime_stamps_each_fold_with_the_offset_standing_then() {
        let _guard = crate::localtime::TestOffsetGuard::new(3600);
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let _ = model
            .engine
            .messages
            .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Redraw(vec![view_core::events::UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, "before the flip".to_string())],
                replace_last: false,
            }]),
        );
        assert_eq!(
            model.utc_offset_secs(),
            3600,
            "the fold before the flip must stamp the offset standing then"
        );

        crate::localtime::set_test_offset_secs(Some(7200));
        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Redraw(vec![view_core::events::UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, "after the flip".to_string())],
                replace_last: false,
            }]),
        );
        assert_eq!(
            model.utc_offset_secs(),
            7200,
            "a fold after the flip must stamp the new offset"
        );
    }

    /// The boundary proof this suite actually needs, driven through
    /// `dispatch` -- the real production entry point -- rather than
    /// `Executor::run` in isolation: an executor with no `toast_timer`
    /// wired (every bare `FakeOps`-only `Executor::new`, the shape every
    /// `view-core`-only test builds) neither persists the answer nor drops
    /// it silently.
    /// `dispatch` folds the degrade straight back through `update()` as
    /// `Msg::AiTrustResolved{trusted: false}`, the same notice an explicit
    /// decline produces, so the gate visibly reopens instead of going
    /// quiet. A version of this driving `Executor::run` alone only proves
    /// that code which never runs writes nothing, true of any code and
    /// equally true with the `AiTrustSet` arm deleted outright.
    #[test]
    fn an_unwired_toast_timer_self_announces_the_degrade_instead_of_persisting() {
        with_scratch_state_dir("unwired", || {
            let root = tree_effect_scratch("ai-trust-project-unwired");

            let ops = FakeOps::default();
            let executor = Executor::new(&ops);
            let mut model = Model::with_term_size(80, 24);
            model.cwd = root.clone();
            let mut native = NativeSession::inert();
            let mut bridge = ThemeBridge::new(None, None);
            let mut follow_ups = FollowUps {
                native: &mut native,
                theme: &mut bridge,
                speculate: crate::speculate::SpeculationClock::default(),
            };

            // the loop's own paint step is what lets the question read keys
            let frame = painted(
                &mut model,
                &executor,
                &mut follow_ups,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "ai".to_string(),
                    verb: String::new(),
                },
            );
            assert!(frame.is_some(), "opening the trust question paints it");
            let flow = dispatch(
                &mut model,
                &executor,
                &mut follow_ups,
                Msg::Key(view_core::msg::Key {
                    notation: "y".to_string(),
                }),
            );
            assert!(matches!(flow, Flow::Continue));

            assert!(
                !model.ai_trusted,
                "an unwired executor must never leave the model believing trust was granted"
            );
            let entry = model
                .engine
                .messages
                .entries
                .last()
                .expect("the degrade must self-announce a notice");
            let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
            assert!(
                text.contains(":View ai"),
                "the notice must name the way back in, got {text:?}"
            );

            let reloaded = view_ai::TrustStore::load().expect("reload the trust store");
            assert!(
                !reloaded.is_trusted(&root),
                "an unwired executor must not have persisted anything"
            );

            let _ = std::fs::remove_dir_all(&root);
        });
    }

    /// Closing the tree while a scan of a huge directory is still
    /// walking must flip the cancel flag `Effect::TreeScan` installed,
    /// stopping the walk short of the full tree -- the same proof
    /// `tree::fs::scan`'s own `a_cancelled_scan_stops_short_of_the_full_tree`
    /// makes at the walk layer, but exercised here through the executor's
    /// actual `Effect` wiring rather than a bare `AtomicBool` the walk is
    /// handed directly.
    #[test]
    fn tree_close_cancels_an_in_flight_scan_before_it_finishes() {
        let root = tree_effect_scratch("scan-cancel");
        let dirs = 200;
        let files_per_dir = 100;
        for d in 0..dirs {
            let dir = root.join(format!("d{d}"));
            std::fs::create_dir_all(&dir).expect("mkdir");
            for f in 0..files_per_dir {
                std::fs::write(dir.join(format!("f{f}.txt")), "").expect("write file");
            }
        }
        let total = dirs * (files_per_dir + 1);

        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::TreeScan {
            generation: 21,
            root: root.clone(),
        });
        assert!(matches!(flow, Flow::Continue));
        // no sleep, on the same deterministic terms
        // `a_cancelled_scan_stops_short_of_the_full_tree` documents: the
        // walk's very next per-entry check observes whichever of the spawn
        // or this close ran first
        let flow = executor.run(Effect::TreeClose);
        assert!(matches!(flow, Flow::Continue));

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("TreeScanResult arrives from the worker thread");
        match msg {
            Msg::TreeScanResult {
                generation,
                entries,
            } => {
                assert_eq!(generation, 21);
                assert!(
                    entries.len() < total,
                    "a scan cancelled by TreeClose must stop short of the full tree \
                     ({} of {total} entries)",
                    entries.len()
                );
            }
            other => panic!("expected TreeScanResult, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quit_effect_returns_flow_quit_with_exit_code_and_touches_no_engine_op() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Quit { exit_code: 5 });
        assert!(matches!(flow, Flow::Quit(5)));
        assert!(ops.calls.borrow().is_empty());
    }

    #[test]
    fn engine_write_failure_returns_engine_lost_never_an_err() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::Input {
            notation: "x".into(),
        }));
        assert!(matches!(flow, Flow::EngineLost));
    }

    #[test]
    fn reply_write_failure_also_returns_engine_lost() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Reply {
            token: ReplyToken { msgid: 1 },
            value: ReplyValue::Nil,
        });
        assert!(matches!(flow, Flow::EngineLost));
    }

    /// The no-worker-wired shape (every bare `Executor::new`, per its own
    /// doc): with no clipboard worker to own the reply, the executor must
    /// still answer the token itself, exactly once, rather than silently
    /// dropping it -- a charwise-empty read, the safest default for a
    /// clipboard this build cannot reach.
    #[test]
    fn clipboard_read_with_no_worker_wired_replies_directly_and_charwise_empty() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::ClipboardRead {
            token: ReplyToken { msgid: 3 },
            register: '+',
        });
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(
            ops.calls.borrow()[0],
            format!(
                "reply(3,{:?})",
                ReplyValue::ClipboardLines {
                    lines: Vec::new(),
                    regtype: RegisterType::Charwise,
                }
            )
        );
    }

    /// The worker-delegated shape: with a clipboard channel wired, the
    /// executor must forward the job (token, register) rather than answer
    /// it itself -- answering here too would violate the one-reply-per-
    /// token contract once the worker also replies.
    #[test]
    fn clipboard_read_with_a_worker_wired_forwards_the_job_and_does_not_reply_itself() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_clipboard(tx);
        let flow = executor.run(Effect::ClipboardRead {
            token: ReplyToken { msgid: 4 },
            register: '*',
        });
        assert!(matches!(flow, Flow::Continue));
        assert!(
            ops.calls.borrow().is_empty(),
            "a worker-wired read must not self-reply"
        );
        let job = rx.try_recv().expect("the read job must be forwarded");
        assert!(matches!(
            job.kind,
            crate::clipboard::ClipboardJobKind::Read {
                token: ReplyToken { msgid: 4 },
                register: '*'
            }
        ));
    }

    /// A clipboard channel wired but whose receiver has already been
    /// dropped (the worker thread exited) must still answer the token
    /// exactly once, directly -- the same degrade the no-worker-wired case
    /// takes, reached through a different path.
    #[test]
    fn clipboard_read_with_a_dropped_receiver_still_replies_exactly_once() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let executor = Executor::new(&ops).with_clipboard(tx);
        let flow = executor.run(Effect::ClipboardRead {
            token: ReplyToken { msgid: 5 },
            register: '+',
        });
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow().len(), 1, "must reply exactly once");
        assert_eq!(
            ops.calls.borrow()[0],
            format!(
                "reply(5,{:?})",
                ReplyValue::ClipboardLines {
                    lines: Vec::new(),
                    regtype: RegisterType::Charwise,
                }
            )
        );
    }

    #[test]
    fn clipboard_write_with_no_worker_wired_replies_directly_with_nil() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::ClipboardWrite {
            token: Some(ReplyToken { msgid: 6 }),
            register: '+',
            lines: vec!["a".to_owned()],
            regtype: RegisterType::Linewise,
        });
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "reply(6,Nil)");
    }

    #[test]
    fn clipboard_write_with_a_worker_wired_forwards_the_job_including_regtype() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_clipboard(tx);
        let flow = executor.run(Effect::ClipboardWrite {
            token: Some(ReplyToken { msgid: 7 }),
            register: '*',
            lines: vec!["x".to_owned(), "y".to_owned()],
            regtype: RegisterType::Linewise,
        });
        assert!(matches!(flow, Flow::Continue));
        assert!(
            ops.calls.borrow().is_empty(),
            "a worker-wired write must not self-reply"
        );
        let job = rx.try_recv().expect("the write job must be forwarded");
        let crate::clipboard::ClipboardJobKind::Write {
            token,
            register,
            lines,
            regtype,
        } = job.kind
        else {
            unreachable!("expected a Write job kind");
        };
        assert_eq!(
            token
                .expect("an engine-initiated write carries its token")
                .msgid,
            7
        );
        assert_eq!(register, '*');
        assert_eq!(lines, vec!["x", "y"]);
        assert_eq!(regtype, RegisterType::Linewise);
    }

    #[test]
    fn clipboard_write_with_a_dropped_receiver_still_replies_exactly_once() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let executor = Executor::new(&ops).with_clipboard(tx);
        let flow = executor.run(Effect::ClipboardWrite {
            token: Some(ReplyToken { msgid: 8 }),
            register: '+',
            lines: vec!["a".to_owned()],
            regtype: RegisterType::Charwise,
        });
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow().len(), 1, "must reply exactly once");
        assert_eq!(ops.calls.borrow()[0], "reply(8,Nil)");
    }

    /// The one effect with no token and no permission to stay silent: nvim
    /// is inside `vim.wait` for this answer and nothing else will ever
    /// unblock it, so an executor with no worker to ask must answer the
    /// empty payload itself rather than degrade the way `Osc52Copy` does.
    #[test]
    fn a_clipboard_query_with_no_worker_wired_answers_empty_inline() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::ClipboardQuery { register: '+' });
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(
            ops.calls.borrow()[0],
            format!("ui_term_event({:?})", "\x1b]52;c;\x1b\\")
        );
    }

    /// The same obligation reached through the other failure: the worker
    /// thread has exited, so the send fails after the channel accepted the
    /// wiring.
    #[test]
    fn a_clipboard_query_with_a_dead_worker_still_answers_exactly_once() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let executor = Executor::new(&ops).with_clipboard(tx);
        let flow = executor.run(Effect::ClipboardQuery { register: '*' });
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow().len(), 1, "must answer exactly once");
        assert_eq!(
            ops.calls.borrow()[0],
            format!("ui_term_event({:?})", "\x1b]52;p;\x1b\\")
        );
    }

    #[test]
    fn a_clipboard_query_with_a_worker_wired_forwards_the_job_and_answers_nothing_itself() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_clipboard(tx);
        let flow = executor.run(Effect::ClipboardQuery { register: '+' });
        assert!(matches!(flow, Flow::Continue));
        assert!(
            ops.calls.borrow().is_empty(),
            "a worker-wired query must not answer twice"
        );
        let job = rx.try_recv().expect("the query job must be forwarded");
        assert!(matches!(
            job.kind,
            crate::clipboard::ClipboardJobKind::Query { register: '+' }
        ));
    }

    /// The mirror of a copy nvim's own provider performed. Nothing waits on
    /// it, so an unwired worker is a silent no-op -- the cost lands on the
    /// next `ClipboardQuery`, not here.
    #[test]
    fn a_clipboard_store_forwards_its_text_and_degrades_silently_unwired() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_clipboard(tx);
        let flow = executor.run(Effect::ClipboardStore {
            register: '+',
            text: "yanked\n".to_owned(),
        });
        assert!(matches!(flow, Flow::Continue));
        let job = rx.try_recv().expect("the store job must be forwarded");
        let crate::clipboard::ClipboardJobKind::Store { register, text } = job.kind else {
            unreachable!("expected a Store job kind");
        };
        assert_eq!(register, '+');
        assert_eq!(text, "yanked\n");

        let bare = Executor::new(&ops);
        let flow = bare.run(Effect::ClipboardStore {
            register: '+',
            text: "yanked\n".to_owned(),
        });
        assert!(matches!(flow, Flow::Continue));
        assert!(ops.calls.borrow().is_empty());
    }

    /// `Osc52Copy` carries no `ReplyToken` (see the effect's own doc): an
    /// unwired channel is an ordinary fire-and-forget no-op, unlike three
    /// of the four clipboard effects above, which owe an answer regardless
    /// (`ClipboardStore` is the one that degrades the same way this does).
    #[test]
    fn osc52_copy_with_no_channel_wired_is_a_silent_no_op() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Osc52Copy {
            register: '+',
            lines: vec!["a".to_owned()],
            regtype: RegisterType::Charwise,
        });
        assert!(matches!(flow, Flow::Continue));
        assert!(ops.calls.borrow().is_empty());
    }

    #[test]
    fn osc52_copy_with_a_channel_wired_forwards_the_job_including_regtype() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_osc52(tx);
        let flow = executor.run(Effect::Osc52Copy {
            register: '*',
            lines: vec!["a".to_owned(), "b".to_owned()],
            regtype: RegisterType::Linewise,
        });
        assert!(matches!(flow, Flow::Continue));
        let job = rx.try_recv().expect("the osc52 job must be forwarded");
        let Osc52Job::Copy {
            register,
            lines,
            regtype,
        } = job
        else {
            panic!("an Osc52Copy effect must queue an encoding job, not a passthrough one");
        };
        assert_eq!(register, '*');
        assert_eq!(lines, vec!["a", "b"]);
        assert_eq!(regtype, RegisterType::Linewise);
    }

    /// The passthrough twin of the job forwarding above: nvim's own escape
    /// must reach the same channel, unaltered, or the clipboard write a
    /// user's `g:clipboard` provider performs never reaches the terminal.
    #[test]
    fn term_write_forwards_the_bytes_verbatim_on_the_osc52_channel() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(&ops).with_osc52(tx);
        const ESCAPE: &[u8] = b"\x1b]52;c;aGk=\x1b\\";
        let flow = executor.run(Effect::TermWrite {
            bytes: ESCAPE.to_vec(),
        });
        assert!(matches!(flow, Flow::Continue));
        let job = rx
            .try_recv()
            .expect("the passthrough job must be forwarded");
        let Osc52Job::Passthrough(bytes) = job else {
            panic!("a TermWrite effect must queue a passthrough job");
        };
        assert_eq!(bytes, ESCAPE);
    }

    /// Inside tmux both kinds of terminal copy go to the clipboard worker,
    /// in order, and the loop writes no escape for them.
    #[test]
    fn inside_tmux_a_terminal_copy_goes_to_the_clipboard_worker_and_not_the_loop() {
        let ops = FakeOps::default();
        let (osc52_tx, osc52_rx) = mpsc::channel();
        let (jobs_tx, jobs_rx) = mpsc::channel();
        let executor = Executor::new(&ops)
            .with_osc52(osc52_tx)
            .with_clipboard(jobs_tx)
            .with_tmux_copies(true);
        let _ = executor.run(Effect::Osc52Copy {
            register: '+',
            lines: vec!["a".to_owned()],
            regtype: RegisterType::Charwise,
        });
        let _ = executor.run(Effect::TermWrite {
            bytes: b"\x1b]52;c;aGk=\x1b\\".to_vec(),
        });
        assert!(
            osc52_rx.try_recv().is_err(),
            "the loop must write no escape"
        );
        let kinds: Vec<_> = jobs_rx.try_iter().map(|job| job.kind).collect();
        assert!(
            matches!(
                kinds.as_slice(),
                [
                    crate::clipboard::ClipboardJobKind::Terminal(Osc52Job::Copy { .. }),
                    crate::clipboard::ClipboardJobKind::Terminal(Osc52Job::Passthrough(_)),
                ]
            ),
            "{} jobs",
            kinds.len()
        );
    }

    /// A terminal copy no worker takes is written by the loop as before.
    #[test]
    fn inside_tmux_with_no_worker_the_loop_writes_the_escape() {
        let ops = FakeOps::default();
        let (osc52_tx, osc52_rx) = mpsc::channel();
        let executor = Executor::new(&ops)
            .with_osc52(osc52_tx)
            .with_tmux_copies(true);
        let _ = executor.run(Effect::Osc52Copy {
            register: '+',
            lines: vec!["a".to_owned()],
            regtype: RegisterType::Charwise,
        });
        assert!(osc52_rx.try_recv().is_ok(), "the copy must reach the loop");
    }

    #[test]
    fn dispatch_a_key_forwards_input_and_returns_continue() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Key(view_core::msg::Key {
                notation: "x".into(),
            }),
        );
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(ops.calls.borrow()[0], "input(x)");
    }

    /// A channel told once is written to the first-run record through
    /// `dispatch`, and a session seeded from that record files the next
    /// report to the history with no box.
    #[test]
    fn a_told_channel_is_recorded_and_the_next_launch_stays_quiet() {
        let dir = view_test_support::ScratchDir::new("runtime-told-channel").unwrap();
        let record = dir.join("first-run.toml");
        let held = || Msg::ChannelHeld {
            channel: "vim.notify".to_string(),
            holder: "@/lazy/a.renderer/init.lua".to_string(),
        };
        let boxes = |model: &Model| {
            model
                .engine
                .messages
                .entries
                .iter()
                .filter(|entry| entry.is_native())
                .count()
        };
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut bridge = ThemeBridge::new(None, None);

        let mut first = Model::with_term_size(80, 24);
        let mut native = NativeSession::all_enabled(1, Some(record.clone()));
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let _ = dispatch(&mut first, &executor, &mut follow_ups, held());
        assert_eq!(boxes(&first), 1);
        follow_ups.native.finish_record();
        let told = view_native::toast::announced_keys(None, &record).unwrap();
        assert_eq!(told, vec!["held:vim.notify".to_string()]);

        let mut next = Model::with_term_size(80, 24);
        next.seed_announced(told);
        let _ = dispatch(&mut next, &executor, &mut follow_ups, held());
        assert_eq!(boxes(&next), 0);
        follow_ups.native.finish_record();
        assert_eq!(
            view_native::toast::announced_keys(None, &record).unwrap(),
            vec!["held:vim.notify".to_string()]
        );
    }

    /// One `Msg::CheckTimeReply` naming `path` as unreadable.
    fn gone(request_id: u64, path: &str) -> Msg {
        Msg::CheckTimeReply {
            request_id,
            results: vec![(
                std::path::PathBuf::from(path),
                view_core::msg::CheckTimeOutcome::FileGone { modified: false },
            )],
        }
    }

    /// The frame `run` would put on the terminal for `msg`, or `None` when
    /// nothing asked for one.
    ///
    /// The gate is the loop's own (`run`'s `if model.dirty`), and the
    /// distinction it draws is the whole point: a reply off the RPC pump
    /// has no keystroke behind it, so a change the fold made without asking
    /// for a repaint sits in the model, unseen, until unrelated input
    /// happens along.
    fn painted(
        model: &mut Model,
        executor: &Executor<&FakeOps>,
        follow_ups: &mut FollowUps<'_>,
        msg: Msg,
    ) -> Option<view_surface::Surface> {
        model.dirty = false;
        let _ = dispatch(model, executor, follow_ups, msg);
        let surface = model.dirty.then(|| view_surface::render(model));
        if surface.is_some() {
            frame_reached_terminal(model);
        }
        surface
    }

    /// The shell's own half of the confirmation, driven without waiting out
    /// the real grace: the second look is asked for, and the reply that look
    /// -- and no other -- is allowed to announce is handed back. Its
    /// `request_id` is read off the engine call the fold actually made,
    /// since that is what the fold recorded as the one answer it will
    /// believe.
    fn second_look(
        model: &mut Model,
        executor: &Executor<&FakeOps>,
        follow_ups: &mut FollowUps<'_>,
        ops: &FakeOps,
        path: &str,
    ) -> Msg {
        let _ = dispatch(
            model,
            executor,
            follow_ups,
            Msg::ConfirmExternalRemoval {
                path: std::path::PathBuf::from(path),
            },
        );
        let call = ops
            .calls
            .borrow()
            .last()
            .cloned()
            .expect("the second look has to reach the engine");
        let id = call
            .strip_prefix("checktime(")
            .and_then(|rest| rest.split(',').next())
            .and_then(|id| id.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("expected a checktime call, got {call}"));
        gone(id, path)
    }

    /// The confirming re-probe has to actually be carried out, and not
    /// before the save it exists to wait out could have finished. The fold
    /// stays silent on a first `gone` answer, so an effect that reaches no
    /// arm here (they degrade to no-ops by design, see `run`'s tail) turns
    /// a file an agent deleted into permanent silence rather than a notice
    /// a fraction of a second late -- and one carried out at once answers
    /// from inside an ordinary unlink-then-rewrite save, which is the flash
    /// the whole confirmation exists to remove.
    ///
    /// The floor is an absolute duration, deliberately not a fraction of
    /// the constant under test: an assertion written against
    /// `FILE_GONE_GRACE` itself holds for every value that constant can
    /// take, zero included, and zero is exactly the regression. 60ms is one
    /// coalesce window and change -- above the window a save's two halves
    /// can straddle, below the real grace.
    ///
    /// It is timed from the dispatch and not from the start of a wait: a
    /// loaded host can leave this thread off-CPU for longer than the grace
    /// between the two, and a window opened after that stall reads a reply
    /// sent on time as one sent at once. What the reply cost is measured
    /// against the instant the effect was handed over, so a host that
    /// stalls moves both ends of the measurement together.
    ///
    /// A stall lands inside that span as readily, though, and there it
    /// makes an arm that stopped sleeping read as punctual -- so a sample
    /// this thread slept through is discarded and the dispatch repeated,
    /// rather than concluded from. The grace itself shrinking to nothing
    /// is caught without any clock at all, on the constants, by view-ai's
    /// `the_grace_outlasts_the_absence_a_save_can_leave`; what is left for
    /// a measurement to cover is the arm no longer spending it.
    #[test]
    fn the_re_probe_waits_out_the_save_before_looking_again() {
        let ops = FakeOps::default();
        let (msg_tx, msg_rx) = std::sync::mpsc::sync_channel(8);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx));
        let path = std::path::PathBuf::from("/proj/src/lib.rs");
        // five and not three because a host quiet enough to measure on
        // needs only one round, and not ten because every round costs a
        // whole grace plus, in the worst case, the receive's own host
        // deadline -- the ceiling this puts on the test is
        // REPROBE_MEASURE_ATTEMPTS x host_deadline(5s)
        const REPROBE_MEASURE_ATTEMPTS: u32 = 5;
        let mut discarded = None;

        for _ in 0..REPROBE_MEASURE_ATTEMPTS {
            let dispatched = std::time::Instant::now();
            let flow = executor.run(Effect::ReprobeExternalWrite { path: path.clone() });
            let entered = std::time::Instant::now();

            assert!(matches!(flow, Flow::Continue));
            let answer = msg_rx
                .recv_timeout(view_test_support::host_deadline(
                    std::time::Duration::from_secs(5),
                ))
                .expect("the grace has to end in a second look, not in silence");
            if entered.duration_since(dispatched) >= std::time::Duration::from_millis(60) {
                discarded = Some(answer);
                continue;
            }
            let elapsed = dispatched.elapsed();
            assert!(
                elapsed >= std::time::Duration::from_millis(60),
                "answered {elapsed:?} after the effect with {answer:?}: nothing \
                 may reach the loop before the save the second look waits out \
                 could have finished"
            );
            match answer {
                Msg::ConfirmExternalRemoval { path: looked } => assert_eq!(
                    looked, path,
                    "the path looked at again is the one that answered gone"
                ),
                other => panic!("expected the path to be looked at again, got {other:?}"),
            }
            return;
        }
        panic!(
            "the host never left this thread awake across a dispatch in \
             {REPROBE_MEASURE_ATTEMPTS} tries; the last round it slept \
             through answered {discarded:?}"
        );
    }

    /// A second look that could not be scheduled is a removal that is never
    /// announced, so it says so rather than going quiet -- the same degrade
    /// `Effect::AiTrustSet` takes for the same unwired channel, through the
    /// notice `Msg::ExternalWatchDegraded` already exists to raise.
    #[test]
    fn a_second_look_that_cannot_be_scheduled_is_reported_rather_than_swallowed() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };

        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            gone(1, "/proj/src/lib.rs"),
        );
        assert!(matches!(flow, Flow::Continue));
        let entry = model
            .engine
            .messages
            .entries
            .last()
            .expect("an unwired executor must not drop the confirmation in silence");
        let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            text,
            "Changes made to files outside this session may go unnoticed: /proj/src/lib.rs \
             could not be re-checked after it stopped being readable."
        );
    }

    /// A file an agent removed under an open buffer has to reach the
    /// screen by itself. Nothing else will bring it there: the reply that
    /// raises it arrives off the RPC pump, and the frame that would show it
    /// is painted only for a fold that said something changed.
    #[test]
    fn a_confirmed_vanished_file_reaches_the_frame_that_shows_it() {
        let ops = FakeOps::default();
        let (msg_tx, _msg_rx) = std::sync::mpsc::sync_channel(8);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx));
        let mut model = Model::with_term_size(80, 24);
        model.engine.apply_grid(view_core::grid::GridOp::Resize {
            width: 80,
            height: 24,
        });
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };

        let before = view_surface::render(&model);
        assert!(
            painted(
                &mut model,
                &executor,
                &mut follow_ups,
                gone(1, "/proj/src/lib.rs")
            )
            .is_none(),
            "the first answer is still being confirmed, so nothing is owed a frame"
        );
        let confirming = second_look(
            &mut model,
            &executor,
            &mut follow_ups,
            &ops,
            "/proj/src/lib.rs",
        );
        let frame = painted(&mut model, &executor, &mut follow_ups, confirming)
            .expect("a notice nobody was told to paint never reaches the terminal");
        assert_ne!(
            frame, before,
            "and the frame it asked for is the one carrying it"
        );
    }

    /// The other screen change the same reply can owe: the conflict prompt
    /// being withdrawn. A user reading "reload and discard the local edits?"
    /// against a path that has stopped being readable has to see the
    /// question go, and the reply that takes it away arrives off the RPC
    /// pump with no keystroke behind it.
    #[test]
    fn a_withdrawn_conflict_prompt_reaches_the_frame_without_it() {
        let ops = FakeOps::default();
        let (msg_tx, _msg_rx) = std::sync::mpsc::sync_channel(8);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(msg_tx));
        let mut model = Model::with_term_size(80, 24);
        model.engine.apply_grid(view_core::grid::GridOp::Resize {
            width: 80,
            height: 24,
        });
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };

        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::CheckTimeReply {
                request_id: 1,
                results: vec![(
                    std::path::PathBuf::from("/proj/src/lib.rs"),
                    view_core::msg::CheckTimeOutcome::Conflict,
                )],
            },
        );
        assert_eq!(model.overlays().len(), 1, "the prompt is standing");
        let asking = view_surface::render(&model);

        assert!(
            painted(
                &mut model,
                &executor,
                &mut follow_ups,
                gone(2, "/proj/src/lib.rs")
            )
            .is_none(),
            "an unconfirmed answer must not tear down a live question"
        );
        assert_eq!(model.overlays().len(), 1, "the question is still standing");
        let confirming = second_look(
            &mut model,
            &executor,
            &mut follow_ups,
            &ops,
            "/proj/src/lib.rs",
        );
        let frame = painted(&mut model, &executor, &mut follow_ups, confirming)
            .expect("a question leaving the screen has to take the screen with it");
        assert_eq!(model.overlays().len(), 0, "the prompt was withdrawn");
        assert_ne!(
            frame, asking,
            "and the frame painted for it no longer asks the question"
        );
    }

    /// The keystroke path that makes speculation reach the screen at all: a
    /// plain character typed in insert mode is predicted at the cursor the
    /// engine last reported, and the frame is marked so the glyph paints
    /// without waiting for the redraw that confirms it.
    #[cfg(not(feature = "bench-no-speculate"))]
    #[test]
    fn dispatch_predicts_the_glyph_for_the_key_it_sent_to_the_engine() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        model.engine.apply_grid(view_core::grid::GridOp::Resize {
            width: 80,
            height: 24,
        });
        model
            .engine
            .apply_grid(view_core::grid::GridOp::CursorGoto { row: 3, col: 5 });
        model.engine.mode.current = "insert".to_string();
        model.dirty = false;
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };

        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Key(view_core::msg::Key {
                notation: "x".into(),
            }),
        );

        assert!(matches!(flow, Flow::Continue));
        assert_eq!(
            ops.calls.borrow()[0],
            "input(x)",
            "the keystroke still reaches nvim by the path it always did"
        );
        let pending: Vec<(u16, u16, char)> = model
            .speculate
            .pending()
            .iter()
            .map(|cell| (cell.row, cell.col, cell.glyph))
            .collect();
        assert_eq!(pending, vec![(3, 5, 'x')]);
        assert!(
            model.dirty,
            "a prediction nobody paints accelerates nothing"
        );
    }

    /// The other half of the same path: the engine's own answer retires the
    /// prediction it confirms, so nothing keeps painting over a cell the
    /// authoritative grid has already filled.
    #[cfg(not(feature = "bench-no-speculate"))]
    #[test]
    fn dispatch_reconciles_predictions_against_the_redraw_it_folds() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        model.engine.apply_grid(view_core::grid::GridOp::Resize {
            width: 80,
            height: 24,
        });
        model
            .engine
            .apply_grid(view_core::grid::GridOp::CursorGoto { row: 3, col: 5 });
        model.engine.mode.current = "insert".to_string();
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Key(view_core::msg::Key {
                notation: "x".into(),
            }),
        );
        assert_eq!(model.speculate.pending().len(), 1);

        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Redraw(vec![view_core::events::UiEvent::GridLine {
                grid: 1,
                row: 3,
                col_start: 5,
                cells: vec![view_core::events::GridCell {
                    text: "x".to_string(),
                    hl_id: 0,
                    repeat: 1,
                }],
            }]),
        );

        assert!(model.speculate.pending().is_empty());
    }

    /// A session under a speculated `:`, on the terms the fold requires:
    /// the palette on, the engine holding the keyboard, and nvim's own
    /// command line closed.
    #[cfg(not(feature = "bench-no-speculate"))]
    fn under_a_guess<E: EngineOps>(
        executor: &Executor<E>,
        follow_ups: &mut FollowUps<'_>,
    ) -> Model {
        let mut model = Model::with_term_size(100, 30);
        model.palette_enabled = true;
        model.engine.mode.current = "normal".to_string();
        let _ = dispatch(
            &mut model,
            executor,
            follow_ups,
            Msg::Redraw(vec![view_core::events::UiEvent::GridResize {
                grid: 1,
                width: 100,
                height: 29,
            }]),
        );
        let _ = dispatch(
            &mut model,
            executor,
            follow_ups,
            Msg::Key(view_core::msg::Key {
                notation: ":".into(),
            }),
        );
        assert!(
            model.engine.cmdline_speculated.is_some(),
            "the gate refused a `:` these cases are about"
        );
        model
    }

    /// The evidence path's own wiring. A cursor move on the grid the `:`
    /// was typed on withdraws the guess inside the fold of the redraw,
    /// which is before `update()` is even called.
    #[cfg(not(feature = "bench-no-speculate"))]
    #[test]
    fn a_cursor_move_withdraws_the_guess_inside_the_redraw_fold() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let mut model = under_a_guess(&executor, &mut follow_ups);

        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Redraw(vec![view_core::events::UiEvent::GridCursorGoto {
                grid: 1,
                row: 4,
                col: 2,
            }]),
        );

        assert!(
            model.engine.cmdline_speculated.is_none(),
            "the `:` went somewhere other than a command line"
        );
    }

    /// The backstop's own wiring. A guess nothing refutes comes off on a
    /// pass no message dispatched, so the loop's per-pass check is the only
    /// place it can be withdrawn from.
    #[cfg(not(feature = "bench-no-speculate"))]
    #[test]
    fn the_backstop_withdraws_the_guess_on_the_loops_own_pass() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let mut model = under_a_guess(&executor, &mut follow_ups);

        // the bound modelled by an origin moved back past it rather than by
        // sleeping through it
        let past = crate::speculate::SpeculationClock::started_at(
            std::time::Instant::now()
                - view_core::native::speculate::SPECULATION_MAX_AGE
                - std::time::Duration::from_millis(50),
        );
        expire_speculation(&mut model, past);

        assert!(model.engine.cmdline_speculated.is_none());
    }

    /// The third site. A mode change out of the gate's modes withdraws the
    /// guess inside `update()` rather than through either path above.
    #[cfg(not(feature = "bench-no-speculate"))]
    #[test]
    fn a_mode_change_withdraws_the_guess_inside_update() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let mut model = under_a_guess(&executor, &mut follow_ups);

        let _ = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Redraw(vec![view_core::events::UiEvent::ModeChange {
                mode: "insert".to_string(),
                mode_idx: 0,
            }]),
        );

        assert!(
            model.engine.cmdline_speculated.is_none(),
            "the `:` was typed into something instead of opening a command line"
        );
    }

    #[test]
    fn dispatch_reports_engine_lost_without_a_second_send_when_the_write_fails() {
        let ops = FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Key(view_core::msg::Key {
                notation: "x".into(),
            }),
        );
        assert!(matches!(flow, Flow::EngineLost));
        assert_eq!(ops.calls.borrow().len(), 1);
    }

    #[test]
    fn dispatch_a_resize_forwards_try_resize() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let flow = dispatch(
            &mut model,
            &executor,
            &mut follow_ups,
            Msg::Resized {
                width: 100,
                height: 50,
            },
        );
        assert!(matches!(flow, Flow::Continue));
        assert!(ops.calls.borrow()[0].starts_with("try_resize("));
    }

    #[test]
    fn a_resize_already_folded_in_costs_nothing_when_its_message_arrives() {
        // the loop folds a published size in ahead of the paint gate, so
        // the Msg::Resized for that same size reaches dispatch afterwards.
        // Re-running the arm would dirty the model and send nvim a second
        // TryResize for a change that already happened.
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let resize = Msg::Resized {
            width: 100,
            height: 50,
        };
        assert!(matches!(
            dispatch(&mut model, &executor, &mut follow_ups, resize.clone()),
            Flow::Continue
        ));
        model.dirty = false;
        assert!(matches!(
            dispatch(&mut model, &executor, &mut follow_ups, resize),
            Flow::Continue
        ));
        assert_eq!(
            ops.calls.borrow().len(),
            1,
            "the repeated resize must not reach the engine again: {:?}",
            ops.calls.borrow()
        );
        assert!(
            !model.dirty,
            "a resize to the size already applied must not force a repaint"
        );
    }

    /// Recreates re-enqueueing buffered keys onto the same bounded
    /// `sync_channel` `main.rs`'s `msg_tx` is (capacity
    /// `startup::MSG_CHANNEL_CAPACITY`, tied by definition to
    /// `startup::KEY_RING_CAPACITY`) while nothing is consuming it yet
    /// (`runtime::run`'s loop starts only after cutover). 2 keys already
    /// resting in the
    /// channel stand in for whatever other producers queued in the narrow
    /// gap between attach completing and cutover actually running; 64 more
    /// (the ring's full capacity) is what a maximally-full pre-attach buffer
    /// replays. 66 sends against a capacity-64 channel with zero consumer
    /// must block on the 65th.
    ///
    /// Proven with the literal channel primitive rather than by calling
    /// production code directly (`main.rs`'s cutover no longer re-enqueues
    /// onto `msg_tx` at all, so there is nothing left in that shape to
    /// call): the hazard is a pure channel-capacity/no-consumer property,
    /// independent of which code happens to perform the sends, so
    /// recreating the same capacity and send pattern is a faithful,
    /// deterministic, environment-independent reproduction -- unlike a
    /// live pty race, whose window this crate's own
    /// `view-oracle` pty test found unreliable to hit even at full ring
    /// occupancy (see that test's doc comment).
    #[test]
    fn re_enqueueing_replayed_keys_onto_a_full_bounded_channel_with_no_consumer_blocks_forever() {
        let (tx, rx) = mpsc::sync_channel::<Msg>(crate::startup::MSG_CHANNEL_CAPACITY);
        for _ in 0..2 {
            tx.send(Msg::Key(view_core::msg::Key {
                notation: "leftover".into(),
            }))
            .unwrap();
        }
        let buffered: Vec<Msg> = (0..crate::startup::MSG_CHANNEL_CAPACITY)
            .map(|_| {
                Msg::Key(view_core::msg::Key {
                    notation: "x".into(),
                })
            })
            .collect();

        let handle = std::thread::spawn(move || {
            for msg in buffered {
                // the re-enqueue shape a channel-based replay would use:
                // `msg_tx.send(Msg::Key(key))`
                tx.send(msg).unwrap();
            }
        });

        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !handle.is_finished(),
            "replay finished instead of blocking -- 2 leftover + 64 \
             buffered is 66 sends against a channel of capacity 64 with \
             zero consumer; if this now finishes on its own, the channel's \
             capacity or this test's premise has changed and the hazard \
             model this test's evidence relies on needs revisiting"
        );
        // unblocks the deliberately-leaked sender thread so it can exit
        // cleanly rather than being abandoned mid-block
        drop(rx);
        let _ = handle.join();
    }

    /// Paired with the blocking test above: `dispatch`-based replay
    /// delivers a flood far larger than `KEY_RING_CAPACITY` (64) directly
    /// through `update()`/`Executor`, touching no channel at all, so there
    /// is no capacity to exceed regardless of flood size. `dispatch` itself
    /// (see its definition above) never references `mpsc` -- this is a
    /// structural guarantee, not a probabilistic one -- and this test backs
    /// that reading with an observed bound: 1000 dispatches (15x
    /// `KEY_RING_CAPACITY`) complete near-instantly rather than blocking.
    #[test]
    fn dispatching_a_flood_of_keys_directly_never_touches_any_channel_and_completes_immediately() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::inert();
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let start = std::time::Instant::now();
        for i in 0..1000 {
            let flow = dispatch(
                &mut model,
                &executor,
                &mut follow_ups,
                Msg::Key(view_core::msg::Key {
                    notation: i.to_string(),
                }),
            );
            assert!(matches!(flow, Flow::Continue));
        }
        assert!(
            start.elapsed()
                < view_test_support::host_deadline(std::time::Duration::from_millis(500)),
            "1000 direct dispatches took {:?}, unexpectedly slow for a \
             channel-free path",
            start.elapsed()
        );
        assert_eq!(ops.calls.borrow().len(), 1000);
    }

    /// The stall threshold the tests below run against, in place of the
    /// shipping ten seconds.
    ///
    /// The predicate is the same one either way -- it compares an elapsed
    /// duration against whatever threshold the watch was built with -- so
    /// the only thing a real-length run would add to these assertions is
    /// ten seconds of suite time per test.
    const TEST_STALL_THRESHOLD: std::time::Duration = std::time::Duration::from_millis(50);

    /// How long a watchdog waits before feeding a message to a wait that
    /// should have expired on its own.
    ///
    /// Two orders of magnitude past the test threshold, so it separates
    /// outcomes rather than grading one: a wait bounded by the stall
    /// deadline returns in tens of milliseconds, and an unbounded one
    /// returns never. The watchdog exists so "never" fails the test with a
    /// verdict instead of hanging the suite.
    const WAIT_WATCHDOG_SECS: u64 = 5;

    /// Waits for `probe` to hold, failing the test rather than hanging if
    /// it never does.
    fn wait_until(what: &str, mut probe: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(30));
        while !probe() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// A live connection whose peer parks inside every write until
    /// released, exactly as a wedged nvim parks the writer thread.
    ///
    /// Every end whose drop would free a parked thread is held here rather
    /// than by the test body, so an assertion that fails mid-wedge still
    /// unparks both threads: the body owns this, and unwinding drops it.
    /// Neither the notification receiver nor the reader's block may be
    /// dropped early, since either would retire the connection for a reason
    /// that has nothing to do with the peer.
    struct WedgedPeer {
        handle: EngineHandle,
        entered: mpsc::Receiver<()>,
        release: Option<mpsc::Sender<()>>,
        _reader: mpsc::Sender<()>,
        _notifications: mpsc::Receiver<view_engine::EngineNotification>,
    }

    impl WedgedPeer {
        fn new() -> Self {
            let (sink, entered, release) = view_engine::test_peer::ParkedSink::new();
            let (source, reader) = view_engine::test_peer::IdleSource::new();
            let (handle, notifications) = EngineHandle::start(source, sink);
            Self {
                handle,
                entered,
                release: Some(release),
                _reader: reader,
                _notifications: notifications,
            }
        }

        /// Blocks until the writer thread is provably inside a write that
        /// cannot finish, so the stall is a fact before anything is timed.
        fn await_parked_write(&self) {
            self.entered
                .recv_timeout(std::time::Duration::from_secs(
                    view_engine::test_peer::PARKED_WRITE_ARM_SECS,
                ))
                .expect("the writer thread reached the sink");
        }

        /// Lets the peer accept writes again, from the one in progress on.
        fn release(&mut self) {
            self.release = None;
        }
    }

    /// A write that failed outright against a child that is still running
    /// reads as the write side, and must never read as a dead connection.
    ///
    /// The distinction is not cosmetic and it is not about the banner's
    /// wording. `WedgeKind::Dead` is inside the unattended-restart budget,
    /// so on the shipped `auto_restart` default this same pass would return
    /// `Effect::RestartEngine`; the restart tears the old child down, and a
    /// teardown that asks a *live* nvim to quit unloads its buffers normally
    /// and deletes the swap files the restart is supposed to bring the
    /// user's unsaved work back from. `WriteSide` offers the interrupt
    /// first, then a modal, and takes nothing down on its own.
    #[test]
    fn a_failed_write_to_a_live_child_reads_as_the_write_side_and_restarts_nothing() {
        let peer = WedgedPeer::new();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        // paused, and nothing written: neither watch has anything of its own
        // to report, so the verdict below can only have come from the failed
        // write the loop is reporting
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);

        let msg = note_supervision(&mut fold, &mut watch, &heartbeat, &peer.handle, false, true)
            .expect("a failed write is a condition the fold has something to say about");
        assert_eq!(
            fold.wedge,
            Some(WedgeKind::WriteSide),
            "a running child whose write path broke is a wedge with more than one recovery"
        );

        assert!(
            model.supervision.recovers_unattended(),
            "the shipped default recovers without asking, which is what makes the Dead \
             classification destructive here rather than merely mislabelled"
        );
        assert!(
            update(&mut model, msg).is_empty(),
            "the write side must ask for no unattended restart: the teardown one performs \
             sends `qa!` to the live child and takes its swap files with it"
        );
    }

    /// The combination production actually produces, and the one every
    /// other write-side test here deliberately excludes by leaving the
    /// heartbeat paused: probes leave through the same outbox as everything
    /// else, so a writer parked inside a write stops the read side too and
    /// both verdicts are true at once. The notice must name the writer --
    /// the one of the two that can be the cause rather than the effect --
    /// and a moving writer is what rules it out.
    #[test]
    fn a_connection_wedged_on_both_sides_names_the_writer() {
        let peer = WedgedPeer::new();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        let mut heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        heartbeat.resume(std::time::Duration::ZERO);
        let prober = heartbeat.prober();

        peer.handle.input("a").unwrap();
        peer.await_parked_write();
        peer.handle.input("b").unwrap();
        // queued behind the parked write like any other message, which is
        // exactly why a stalled writer wedges the read side as well
        prober.tick(&peer.handle).unwrap();

        // the write side's window opens at the observation that first finds
        // the backlog unmoved, never at the first one -- see
        // `OutboxStallWatch`'s own doc on why it is timed between two
        assert!(!watch.observe(&peer.handle));
        std::thread::sleep(TEST_STALL_THRESHOLD * 3);
        assert_eq!(
            heartbeat.observe(peer.handle.is_closed()),
            view_engine::heartbeat::Liveness::Wedged,
            "the read side must be genuinely wedged or this test pins nothing"
        );
        assert!(
            watch.observe(&peer.handle),
            "the write side must be genuinely stalled or this test pins nothing"
        );

        assert!(note_supervision_pass(
            &mut model,
            &mut fold,
            &mut watch,
            &heartbeat,
            &peer.handle
        ));
        assert_eq!(
            fold.wedge,
            Some(WedgeKind::WriteSide),
            "both sides wedged must read as the write side"
        );
        assert_eq!(
            visible_texts(&model),
            banner_texts(&model, WedgeKind::WriteSide),
            "the notice named the consequence instead of the cause"
        );
    }

    /// An outage that changes classification is one outage: the readout a
    /// user has been watching count up must not restart because the fold
    /// changed its mind about which half is at fault.
    #[test]
    fn a_wedge_changing_kind_keeps_the_episodes_own_clock() {
        let mut fold = SupervisionFold::default();
        let Some(Msg::EngineLiveness { observed_for, .. }) = fold.note(Some(WedgeKind::WriteSide))
        else {
            panic!("the first wedge must be reported");
        };
        assert_eq!(observed_for, std::time::Duration::ZERO);
        let opened = fold.since.expect("the episode opened its clock");

        std::thread::sleep(std::time::Duration::from_millis(20));
        let Some(Msg::EngineLiveness {
            wedge,
            observed_for,
        }) = fold.note(Some(WedgeKind::ReadSide))
        else {
            panic!("the reclassified wedge must be reported");
        };
        assert_eq!(wedge, Some(WedgeKind::ReadSide));
        assert_eq!(
            fold.since,
            Some(opened),
            "the reclassification restarted the episode's clock"
        );
        assert!(
            observed_for >= std::time::Duration::from_millis(20),
            "the readout went backwards across the flip: {observed_for:?}"
        );

        // and the clock is released only when the outage itself ends
        assert!(fold.note(None).is_some());
        assert_eq!(fold.since, None);
    }

    /// The readout is the only thing on screen that changes while an engine
    /// is quiet, and nothing quiet wakes the loop, so the fold has to ask.
    #[test]
    fn a_visible_episode_asks_for_the_wakeup_its_readout_needs() {
        let mut fold = SupervisionFold::default();
        assert_eq!(
            fold.readout_deadline(),
            None,
            "a healthy session must not pay for a wakeup it has nothing to paint at"
        );
        let _ = fold.note(Some(WedgeKind::ReadSide));
        assert_eq!(fold.readout_deadline(), Some(READOUT_RESOLUTION));
        let _ = fold.note(None);
        assert_eq!(fold.readout_deadline(), None);
    }

    /// A loan taken under the busy modal, through the same `lend` and
    /// `finish` the suspend runs and the same forgive the loop applies
    /// after it, leaves the wedge, its clock and the modal up while the
    /// engine stays wedged. The engine's answer takes them down on the next
    /// pass.
    #[test]
    fn a_loan_under_the_busy_modal_keeps_it_up_while_the_engine_stays_wedged() {
        use view_core::native::supervision::ENGINE_BUSY_MODAL_THRESHOLD;
        let (source, _reader) = view_engine::test_peer::IdleSource::new();
        let (handle, _notifications) = EngineHandle::start(source, std::io::sink());
        let mut model = Model::with_term_size(80, 24);
        let mut write = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        let mut heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        heartbeat.resume(std::time::Duration::ZERO);
        heartbeat.prober().tick(&handle).unwrap();
        std::thread::sleep(TEST_STALL_THRESHOLD * 2);
        assert!(note_supervision_pass(
            &mut model, &mut fold, &mut write, &heartbeat, &handle
        ));
        assert_eq!(fold.wedge, Some(WedgeKind::ReadSide));
        let opened = std::time::Instant::now()
            .checked_sub(ENGINE_BUSY_MODAL_THRESHOLD)
            .unwrap();
        fold.since = Some(opened);
        let _ = note_supervision_pass(&mut model, &mut fold, &mut write, &heartbeat, &handle);
        assert!(model.engine_busy().is_some(), "the modal was not raised");

        let lent = crate::media::lend_stopped(&heartbeat);
        std::thread::sleep(TEST_STALL_THRESHOLD * 4);
        write.forgive(crate::media::finish(
            &mut heartbeat,
            lent,
            &view_tui::terminal::TermSizeCell::default(),
        ));

        let Some(msg) = note_supervision(&mut fold, &mut write, &heartbeat, &handle, false, false)
        else {
            panic!("the pass after the loan said nothing about the wedge");
        };
        let Msg::EngineLiveness { wedge, .. } = msg else {
            panic!("expected EngineLiveness, got {msg:?}");
        };
        assert_eq!(
            wedge,
            Some(WedgeKind::ReadSide),
            "the loan forgave the wedge it began under"
        );
        assert_eq!(
            fold.since,
            Some(opened),
            "the loan restarted the episode's clock"
        );
        let _ = update(&mut model, msg);
        assert!(
            model.engine_busy().is_some(),
            "the modal went down with the engine still wedged"
        );

        heartbeat.record_ack(1);
        assert!(note_supervision_pass(
            &mut model, &mut fold, &mut write, &heartbeat, &handle
        ));
        assert_eq!(fold.since, None);
        assert!(
            model.engine_busy().is_none(),
            "the modal outlived the wedge"
        );
        assert!(
            visible_texts(&model).is_empty(),
            "the banner outlived the wedge: {:?}",
            visible_texts(&model)
        );
    }

    /// A player's loan forgives nothing, since the loop keeps observing the
    /// engine through playback: a write stall and a heartbeat wedge, each
    /// seen during playback, both stand when the player returns.
    #[test]
    fn a_players_loan_forgives_nothing_the_loop_watched() {
        use view_engine::heartbeat::Liveness;
        let size = view_tui::terminal::TermSizeCell::default();

        let peer = WedgedPeer::new();
        let mut write = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut paused = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        peer.handle.input("a").unwrap();
        peer.await_parked_write();
        peer.handle.input("b").unwrap();
        assert!(!write.observe(&peer.handle));
        let lent = crate::media::lend(&paused);
        std::thread::sleep(TEST_STALL_THRESHOLD * 3);
        assert!(
            write.observe(&peer.handle),
            "the stall was never observed during playback"
        );
        write.forgive(crate::media::finish(&mut paused, lent, &size));
        assert!(
            write.observe(&peer.handle),
            "the player's loan forgave a stall the loop observed"
        );

        let (source, _reader) = view_engine::test_peer::IdleSource::new();
        let (handle, _notifications) = EngineHandle::start(source, std::io::sink());
        let mut heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        heartbeat.resume(std::time::Duration::ZERO);
        heartbeat.prober().tick(&handle).unwrap();
        let lent = crate::media::lend(&heartbeat);
        std::thread::sleep(TEST_STALL_THRESHOLD * 2);
        assert_eq!(heartbeat.observe(false), Liveness::Wedged);
        let _ = crate::media::finish(&mut heartbeat, lent, &size);
        assert_eq!(
            heartbeat.observe(false),
            Liveness::Wedged,
            "the wedge raised during playback was forgiven at the player's exit"
        );
    }

    #[test]
    fn a_wedged_engine_raises_the_notice_and_retracts_it_when_the_writer_moves_again() {
        let mut peer = WedgedPeer::new();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        // paused, so the read side reports Alive and this test's subject
        // stays the write side alone
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);

        peer.handle.input("a").unwrap();
        peer.await_parked_write();
        // queued behind a write that cannot finish, so the backlog outlives
        // the message the writer is holding
        peer.handle.input("b").unwrap();

        // the stall is measured from an observation, never asserted by the
        // first one: nothing has yet been seen to stop moving
        assert!(
            !note_supervision_pass(&mut model, &mut fold, &mut watch, &heartbeat, &peer.handle),
            "the notice was raised by the observation that first saw the backlog, \
             before any time had passed for the writer to be stalled through"
        );
        assert!(model.engine.messages.entries.is_empty());

        std::thread::sleep(TEST_STALL_THRESHOLD * 3);
        assert!(
            note_supervision_pass(&mut model, &mut fold, &mut watch, &heartbeat, &peer.handle),
            "a writer parked inside a write, with a second message queued behind it \
             and the threshold long past, raised no notice"
        );
        assert_eq!(
            visible_texts(&model),
            banner_texts(&model, WedgeKind::WriteSide)
        );

        assert!(
            !note_supervision_pass(&mut model, &mut fold, &mut watch, &heartbeat, &peer.handle),
            "re-asserting an unchanged notice reported a change, which repaints \
             the toast on every loop pass for as long as the stall lasts"
        );

        // the deliberate sticky gesture leaves it too: this line describes a
        // condition that is still true, and only its raiser retracts one
        assert!(!model.engine.messages.dismiss_sticky());
        assert_eq!(
            visible_texts(&model),
            banner_texts(&model, WedgeKind::WriteSide)
        );

        peer.release();
        wait_until("the writer drains its backlog", || {
            peer.handle.write_progress().0 == 0
        });
        assert!(
            note_supervision_pass(&mut model, &mut fold, &mut watch, &heartbeat, &peer.handle),
            "the backlog drained and the notice was not retracted"
        );
        assert!(model.engine.messages.entries.is_empty());
    }

    #[test]
    fn a_wedge_surfaces_without_any_further_input() {
        let mut peer = WedgedPeer::new();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        // nothing else will ever arrive: a wedged engine sends no redraws,
        // and this operator typed once and then stopped. The watchdog is
        // not a wakeup the loop may rely on -- it exists so a wait that
        // never expires ends this test with a verdict
        let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(WAIT_WATCHDOG_SECS));
            let _ = msg_tx.send(Msg::RedrawReady);
        });

        peer.handle.input("a").unwrap();
        peer.await_parked_write();
        peer.handle.input("b").unwrap();

        // the loop's own shape: read the write side, wait, repeat
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        let start = std::time::Instant::now();
        while !note_supervision_pass(&mut model, &mut fold, &mut watch, &heartbeat, &peer.handle) {
            assert!(
                wait_for_msg(
                    &msg_rx,
                    Wakeups {
                        write: &watch,
                        read: &heartbeat,
                        supervision: &fold,
                        speculation: None,
                        spinner: None,
                        attach_wait: None,
                        pictures: None,
                        input: None,
                        reconnect: None,
                    },
                )
                .is_none(),
                "the wait outlasted the stall deadline and returned the watchdog's \
                 message: a wedge nobody types at would never be surfaced"
            );
            assert!(
                start.elapsed() < std::time::Duration::from_secs(WAIT_WATCHDOG_SECS),
                "the deadline kept expiring without the stall ever being reported"
            );
        }
        assert_eq!(
            visible_texts(&model),
            banner_texts(&model, WedgeKind::WriteSide)
        );
        peer.release();
    }

    /// An idle session's only armed wakeup is the read side's prospective
    /// one -- the instant a probe not yet sent could have gone unanswered
    /// for a threshold -- and nothing shortens it: the write side, with its
    /// backlog drained, asks for nothing at all, and the wait itself
    /// delivers only what is sent to it.
    /// A session that has not attached yet on `view.toml`'s `[native]`
    /// defaults, the state `ATTACH_DEADLINE` bounds.
    fn holding_model() -> Model {
        let mut model = Model::new();
        model.attach_surfaces(vec![
            view_core::native::ext::Ext::LineGrid,
            view_core::native::ext::Ext::Cmdline,
            view_core::native::ext::Ext::Messages,
        ]);
        model.chrome_painted = false;
        model
    }

    /// The attach condition for a startup that never reaches `VimEnter`:
    /// the wait has an end, and the loop reads it as one.
    #[test]
    fn the_attach_wait_counts_down_and_comes_due_at_its_deadline() {
        let model = holding_model();
        let started = Instant::now();
        assert_eq!(
            attach_wait_left(&model, started, started),
            Some(ATTACH_DEADLINE),
            "a session that has not attached is armed for the whole deadline"
        );
        let due = attach_wait_left(&model, started, started + ATTACH_DEADLINE)
            .expect("the expiry is a wakeup, never the absence of one");
        assert!(
            due.is_zero(),
            "the deadline itself is the pass that attaches"
        );
        assert!(
            attach_wait_left(&model, started, started + ATTACH_DEADLINE * 2)
                .is_some_and(|left| left.is_zero()),
            "and it stays due until the attach happens"
        );
    }

    /// A session that has attached arms nothing, so the deadline costs an
    /// idle loop no wakeup it did not already have.
    #[test]
    fn an_attached_session_arms_no_attach_wakeup() {
        let mut model = holding_model();
        let _ = model.takes_attach();
        let now = Instant::now();
        assert_eq!(attach_wait_left(&model, now, now), None);
    }

    /// The wakeup a startup that stops flushing depends on: with every
    /// other watch quiet, the hold's own deadline is what the loop sleeps
    /// against, or it would hold a blank screen for the session.
    #[test]
    fn the_hold_alone_shortens_the_idle_wait_to_its_own_deadline() {
        let watch = OutboxStallWatch::default();
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        let fold = SupervisionFold::default();
        let hold = std::time::Duration::from_millis(7);
        let armed = watch_deadline(Wakeups {
            write: &watch,
            read: &heartbeat,
            supervision: &fold,
            speculation: None,
            spinner: None,
            attach_wait: Some(hold),
            pictures: None,
            input: None,
            reconnect: None,
        })
        .expect("a hold in flight always arms a wakeup");
        assert_eq!(armed, hold);
    }

    #[test]
    fn an_idle_session_arms_only_the_wedge_deadline_and_is_never_woken_early() {
        let mut peer = WedgedPeer::new();
        // a peer that reads normally, expressed through the same sink as
        // the wedged one: healthy and wedged differ by this one call
        peer.release();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        // armed, and nothing has probed it: the state a session sits in
        // between one answered probe and the next tick, which is where a
        // wedge that nobody is typing at begins
        let mut heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        heartbeat.resume(std::time::Duration::ZERO);

        peer.handle.input("a").unwrap();
        wait_until("the writer drains its backlog", || {
            peer.handle.write_progress().0 == 0
        });
        assert!(!note_supervision_pass(
            &mut model,
            &mut fold,
            &mut watch,
            &heartbeat,
            &peer.handle
        ));
        assert_eq!(
            watch.poll_deadline(),
            None,
            "the write side armed a deadline, so nothing below is about the read side"
        );
        let armed = watch_deadline(Wakeups {
            write: &watch,
            read: &heartbeat,
            supervision: &fold,
            speculation: None,
            spinner: None,
            attach_wait: None,
            pictures: None,
            input: None,
            reconnect: None,
        })
        .expect("an idle session must still arm the wakeup a silent engine needs");
        assert!(
            armed > TEST_STALL_THRESHOLD,
            "the idle wait was cut to {armed:?}, which is sooner than the silence it \
             would take to prove anything"
        );

        // and the wait itself delivers only what is sent, when it is sent
        let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
        let quiet = TEST_STALL_THRESHOLD * 3;
        std::thread::spawn(move || {
            std::thread::sleep(quiet);
            let _ = msg_tx.send(Msg::RedrawReady);
        });
        let start = std::time::Instant::now();
        let received = wait_for_msg(
            &msg_rx,
            Wakeups {
                write: &watch,
                read: &heartbeat,
                supervision: &fold,
                speculation: None,
                spinner: None,
                attach_wait: None,
                pictures: None,
                input: None,
                reconnect: None,
            },
        );
        assert!(
            matches!(received, Some(Ok(Msg::RedrawReady))),
            "an idle wait returned something other than the one message sent to it"
        );
        assert!(
            start.elapsed() >= quiet,
            "the idle wait returned before its only message was sent: the loop was \
             woken by a deadline shorter than the silence that would justify one"
        );
    }

    /// The queue the non-unix loop reads its own backlog from. A wait that
    /// finds three messages behind its own returns the first and leaves the
    /// rest in hand, so the pass after it knows it is holding input nothing
    /// has dispatched and defers its frame. With the channel holding them
    /// instead, every pass reads an empty queue and paints between two keys
    /// it already had -- what the unix loop stopped paying and the windows
    /// loop went on paying.
    #[test]
    fn a_wait_leaves_the_messages_queued_behind_its_own_in_the_loops_queue() {
        let watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let fold = SupervisionFold::default();
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        let wakeups = || Wakeups {
            write: &watch,
            read: &heartbeat,
            supervision: &fold,
            speculation: None,
            spinner: None,
            attach_wait: None,
            pictures: None,
            input: None,
            reconnect: None,
        };
        let (msg_tx, msg_rx) = mpsc::sync_channel::<Msg>(crate::startup::MSG_CHANNEL_CAPACITY);
        for _ in 0..3 {
            msg_tx.send(Msg::RedrawReady).unwrap();
        }

        let mut pending = std::collections::VecDeque::new();
        let first = wait_for_msg_drained(&msg_rx, wakeups(), &mut pending);
        assert!(
            matches!(first, Some(Ok(Msg::RedrawReady))),
            "the wait returned something other than the first message sent to it"
        );
        assert_eq!(
            pending.len(),
            2,
            "the messages already queued behind the first were left on the \
             channel, where the pass that paints cannot see them"
        );

        for expected in [1, 0] {
            let next = wait_for_msg_drained(&msg_rx, wakeups(), &mut pending);
            assert!(
                matches!(next, Some(Ok(Msg::RedrawReady))),
                "a queued message came back as something else"
            );
            assert_eq!(
                pending.len(),
                expected,
                "the queue is refilled before it has emptied, so a frame deferred \
                 against it is owed for longer than one drained batch"
            );
        }
    }

    /// The command line's opens are in the loop's queue before it first
    /// waits, so they fold ahead of anything already on the channel, and a
    /// command line that named none seeds nothing.
    #[test]
    fn cli_opens_are_seeded_before_the_first_wait() {
        assert!(seeded_with(Vec::new()).is_empty());
        let watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let fold = SupervisionFold::default();
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        let wakeups = Wakeups {
            write: &watch,
            read: &heartbeat,
            supervision: &fold,
            speculation: None,
            spinner: None,
            attach_wait: None,
            pictures: None,
            input: None,
            reconnect: None,
        };
        let (msg_tx, msg_rx) = mpsc::sync_channel::<Msg>(crate::startup::MSG_CHANNEL_CAPACITY);
        msg_tx.send(Msg::RedrawReady).unwrap();
        let mut pending = seeded_with(vec![std::path::PathBuf::from("a.mp4")]);
        let first = wait_for_msg_drained(&msg_rx, wakeups, &mut pending);
        assert!(
            matches!(&first, Some(Ok(Msg::OpenPaths { paths })) if paths == &[std::path::PathBuf::from("a.mp4")]),
            "the first message folded was not the command line's opens: {first:?}"
        );
        let source = include_str!("runtime.rs");
        let body = &source[source.find("pub fn run(").unwrap()..];
        let seeded = body.find("seeded_with(opens)").unwrap();
        let waited = body.find("wait_for_msg").unwrap();
        assert!(seeded < waited, "`run` waits before it seeds the opens");
    }

    /// The same silent session, with one prediction painted over the grid:
    /// the wait that was unbounded a line earlier is now bounded by the age
    /// bound itself, and the pass it returns for retires the prediction and
    /// marks the frame that takes the glyph off the terminal.
    ///
    /// This is the reachability the per-pass expiry site cannot supply on
    /// its own. Every other wakeup this loop arms is an order of magnitude
    /// coarser than one second -- and a paused heartbeat arms none -- so
    /// without the speculation deadline in this fold a glyph painted on a
    /// one-second promise would stand until something unrelated happened to
    /// wake the loop.
    /// An ask through tmux that comes due while the terminal is lent is
    /// written by no pass, so it is no wakeup either: reported due, it has
    /// the loop wait zero and pass again for as long as the loan lasts.
    #[test]
    fn an_ask_overdue_while_the_terminal_is_lent_does_not_wake_the_loop() {
        let watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let fold = SupervisionFold::default();
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        let wait = |pictures| {
            watch_deadline(Wakeups {
                write: &watch,
                read: &heartbeat,
                supervision: &fold,
                speculation: None,
                spinner: None,
                attach_wait: None,
                pictures,
                input: None,
                reconnect: None,
            })
        };
        let start = Instant::now();
        let mut term = Term::frame_probe(view_core::model::TermCaps::default());
        term.ask_through_tmux_from(start);
        let late = start + std::time::Duration::from_secs(10);
        assert_eq!(
            wait(term.pictures_due(late)),
            Some(std::time::Duration::ZERO),
            "the ask this test is about is overdue"
        );
        term.park_pictures(true, late);
        assert_eq!(
            wait(term.pictures_due(late)),
            None,
            "the loop spins on a timer no pass writes"
        );
        term.park_pictures(false, late);
        let back = wait(term.pictures_due(late));
        assert!(
            back.is_some_and(|wait| !wait.is_zero()),
            "the asks left are counted from the end of the loan: {back:?}"
        );
    }

    #[cfg(not(feature = "bench-no-speculate"))]
    #[test]
    fn a_silent_session_with_a_prediction_pending_cannot_sleep_past_the_age_bound() {
        use view_core::native::speculate::SPECULATION_MAX_AGE;

        let mut model = Model::with_term_size(80, 24);
        model.engine.apply_grid(view_core::grid::GridOp::Resize {
            width: 80,
            height: 24,
        });
        model.engine.mode.current = "insert".to_string();
        // the silent session in full: nothing queued for the writer, a
        // heartbeat that has never been resumed, and no wedge to report on
        let watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let fold = SupervisionFold::default();
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        assert_eq!(
            watch_deadline(Wakeups {
                write: &watch,
                read: &heartbeat,
                supervision: &fold,
                speculation: None,
                spinner: None,
                attach_wait: None,
                pictures: None,
                input: None,
                reconnect: None,
            }),
            None,
            "the session this test is about must be one nothing else wakes"
        );

        let origin = std::time::Instant::now();
        crate::speculate::note_engine_call(
            &mut model,
            &view_core::msg::RpcCall::Input {
                notation: "x".to_string(),
            },
            crate::speculate::SpeculationClock::started_at(origin),
        );
        assert_eq!(model.speculate.pending().len(), 1);
        model.dirty = false;

        // and the input path's own: a key code the terminal half
        // delivered is bounded by nvim's `ttimeoutlen` and by nothing
        // else, since the terminal sends no further byte until the user
        // presses another key
        let armed = watch_deadline(Wakeups {
            write: &watch,
            read: &heartbeat,
            supervision: &fold,
            speculation: None,
            spinner: None,
            attach_wait: None,
            pictures: None,
            input: Some(std::time::Duration::from_millis(7)),
            reconnect: None,
        })
        .expect("a half-arrived key code must bound a wait nothing else bounds");
        assert_eq!(
            armed,
            std::time::Duration::from_millis(7),
            "the loop slept past the flush, so the `<Esc>` a bare `ESC [` \
             resolves to waits for the next keystroke and arrives behind it"
        );

        // the same session a hair before the bound, modelled by moving the
        // clock's origin back rather than by sleeping out most of a second
        let grace = std::time::Duration::from_millis(50);
        let nearly_due = crate::speculate::SpeculationClock::started_at(
            origin
                .checked_sub(SPECULATION_MAX_AGE.saturating_sub(grace))
                .unwrap_or(origin),
        );
        let speculation = crate::speculate::next_expiry(&model, nearly_due);
        let armed = watch_deadline(Wakeups {
            write: &watch,
            read: &heartbeat,
            supervision: &fold,
            speculation,
            spinner: None,
            attach_wait: None,
            pictures: None,
            input: None,
            reconnect: None,
        })
        .expect("a pending prediction must bound a wait nothing else bounds");
        assert!(
            armed <= grace,
            "the armed wait was {armed:?}, which is past the bound the glyph was \
             painted on"
        );

        let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(WAIT_WATCHDOG_SECS));
            let _ = msg_tx.send(Msg::RedrawReady);
        });
        let start = std::time::Instant::now();
        assert!(
            wait_for_msg(
                &msg_rx,
                Wakeups {
                    write: &watch,
                    read: &heartbeat,
                    supervision: &fold,
                    speculation,
                    spinner: None,
                    attach_wait: None,
                    pictures: None,
                    input: None,
                    reconnect: None,
                },
            )
            .is_none(),
            "the wait outlasted the age bound and returned the watchdog's message: \
             a prediction made just before the engine went silent would stand"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(WAIT_WATCHDOG_SECS),
            "the wait ran to the watchdog rather than to the prediction's own deadline"
        );

        // and the pass that wait returns for is the one that retires it
        crate::speculate::expire_speculation(
            &mut model,
            crate::speculate::SpeculationClock::started_at(
                origin
                    .checked_sub(SPECULATION_MAX_AGE + grace)
                    .unwrap_or(origin),
            ),
        );
        assert!(
            model.speculate.pending().is_empty(),
            "the pass the deadline bought retired nothing"
        );
        assert!(
            model.dirty,
            "the retirement marked no frame, so the glyph stays on the terminal"
        );
    }

    /// The read side's own version of the wedge nobody types at: the write
    /// side is draining perfectly, so it arms no deadline at all, and the
    /// only thing that could ever wake the loop is the answer that is not
    /// coming. Without the read side's deadline in the same wait, an
    /// operator who typed once and stopped would be told nothing.
    #[test]
    fn an_unanswered_probe_arms_the_deadline_a_silent_read_side_leaves_unarmed() {
        let mut peer = WedgedPeer::new();
        peer.release();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        let mut heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        heartbeat.resume(std::time::Duration::ZERO);

        heartbeat.prober().tick(&peer.handle).unwrap();
        wait_until("the writer drains the probe", || {
            peer.handle.write_progress().0 == 0
        });
        assert!(!note_supervision_pass(
            &mut model,
            &mut fold,
            &mut watch,
            &heartbeat,
            &peer.handle
        ));
        assert_eq!(
            watch.poll_deadline(),
            None,
            "the write side armed a deadline, so this proves nothing about the read side"
        );

        let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(WAIT_WATCHDOG_SECS));
            let _ = msg_tx.send(Msg::RedrawReady);
        });
        let start = std::time::Instant::now();
        assert!(
            wait_for_msg(
                &msg_rx,
                Wakeups {
                    write: &watch,
                    read: &heartbeat,
                    supervision: &fold,
                    speculation: None,
                    spinner: None,
                    attach_wait: None,
                    pictures: None,
                    input: None,
                    reconnect: None,
                },
            )
            .is_none(),
            "the wait outlasted the unanswered probe's deadline and returned the \
             watchdog's message: a read-side wedge nobody types at would never surface"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(WAIT_WATCHDOG_SECS),
            "the wait ran to the watchdog rather than to the probe's own deadline"
        );
        // and the fold the loop runs turns that into the read-side wedge,
        // with the write side draining perfectly throughout
        wait_until("the unanswered probe reads as a wedge", || {
            note_supervision(
                &mut fold,
                &mut watch,
                &heartbeat,
                &peer.handle,
                false,
                false,
            );
            fold.wedge == Some(WedgeKind::ReadSide)
        });
    }

    /// The wiring rather than the fold: a real engine, its own prober
    /// thread, the real reader thread, the real sink and the real
    /// [`intake`] arm, with nothing between them stubbed. All three seams
    /// the feature hangs on are load-bearing here -- the prober
    /// `Engine::spawn` starts, the arming `Engine::start_pump` does, and
    /// the acknowledgement `intake` records -- and removing any one of them
    /// leaves this test with nothing to observe: no reply arrives at all,
    /// or replies arrive and the window never closes.
    #[test]
    fn a_live_engine_answers_the_probe_and_the_loops_intake_records_it() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);

        // generous, and hang-safe: the first tick is one interval out, and
        // this budget only ever has to outlast a scheduler, never a wedge
        let deadline =
            std::time::Instant::now() + view_engine::heartbeat::HEARTBEAT_PROBE_INTERVAL * 4;
        let mut replies = 0u32;
        let mut answered_in_full = false;
        while !answered_in_full {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(msg) = rx.recv_timeout(left) else {
                break;
            };
            if matches!(msg, Msg::HeartbeatReply { .. }) {
                replies += 1;
            }
            let _ = intake(Ok(msg), &mut engine, &pump, &mut model);
            // read a whole wedge threshold into the future: `Alive` there
            // is only possible with nothing outstanding, so it says every
            // probe this engine has been sent was answered *and* folded in
            // through the loop's own intake
            answered_in_full = replies > 0
                && engine.heartbeat.observe_at(
                    false,
                    std::time::Instant::now() + view_engine::heartbeat::HEARTBEAT_WEDGE_THRESHOLD,
                ) == view_engine::heartbeat::Liveness::Alive;
        }
        assert!(
            replies > 0,
            "a live engine answered no heartbeat inside {:?}: nothing is probing it",
            view_engine::heartbeat::HEARTBEAT_PROBE_INTERVAL * 4
        );
        assert!(
            answered_in_full,
            "{replies} heartbeat replies reached the sink and the watch still reads a \
             probe as outstanding: the acknowledgement never made it out of the loop's \
             intake"
        );
        let _ = engine.wait_exit();
    }

    /// Waits for the reader thread's own terminal signal, which is the
    /// message the loop's [`intake`] classifies. Nothing else in the channel
    /// answers the question these tests ask, and a fixed pause would race a
    /// process that is still exiting. The bound is the caller's to pick
    /// because for some callers it is the assertion itself: a quit whose
    /// announcement went unanswered never produces an `EngineStopped` at
    /// all, so arriving inside a short bound is what proves the answer
    /// happened.
    fn await_engine_stopped(rx: &mpsc::Receiver<Msg>, within: std::time::Duration) -> Msg {
        let deadline = std::time::Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let msg = rx.recv_timeout(left).unwrap_or_else(|_| {
                panic!("a stopped engine must signal EngineStopped within {within:?}")
            });
            if matches!(msg, Msg::EngineStopped { .. }) {
                return msg;
            }
        }
    }

    /// The most destructive thing supervision could do, guarded at the seam
    /// that decides it: `:qa!` reaches this loop looking exactly like a
    /// crash -- the process stopped and the connection closed -- and reading
    /// it as one would respawn the editor its user had just closed.
    #[test]
    fn a_detach_from_a_detachable_session_ends_view_cleanly() {
        if !cfg!(unix) {
            view_test_support::announce_skip(
                "a_detach_from_a_detachable_session_ends_view_cleanly",
                "an engine listens on a socket on unix alone, and Windows starts no detachable \
                 session",
            );
            return;
        }
        let cfg = view_engine::process::EngineConfig::isolated();
        let server = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let addr = server.addr().cloned().expect("a spawned engine listens");
        let target = view_engine::process::AttachTarget::new(addr, true);
        let mut engine = Engine::attach(&target, &cfg).unwrap();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        model.supervision.mark_detachable("notes".into());
        engine.handle.detach().unwrap();
        let stopped = Msg::EngineStopped {
            generation: engine.generation(),
            reason: None,
        };
        let resolved = intake(Ok(stopped), &mut engine, &pump, &mut model)
            .expect("a stop from the engine this session runs is never dropped");
        let Msg::EngineDown(exit) = resolved else {
            unreachable!("a detach must resolve to EngineDown, got {resolved:?}");
        };
        assert_eq!(exit.code, Some(0), "leaving a session is a clean exit");
    }

    #[test]
    fn an_engine_a_user_quit_ends_the_session_rather_than_being_supervised() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        // the same registration, in the same order, `startup` performs on
        // every real session: it is what installs the `VimLeavePre` relay
        // this seam's answer rests on, so a test that skipped it would be
        // asserting against an engine no user ever runs
        engine
            .handle
            .register_bridge(engine.api_info.channel_id)
            .unwrap();
        // `--embed` holds nvim's startup until a UI attaches, so an engine
        // nobody attached to would never read the quit typed below
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .unwrap();
        engine.handle.input(":qa!<CR>").unwrap();

        // the announcement is a blocking round trip inside nvim's
        // `VimLeavePre`: answered off the reader thread it costs one pipe
        // hop, but answered by nothing at all it holds the editor open with
        // no `EngineStopped` ever produced -- dropping the reply write
        // wedges this wait to its full bound -- so the short bound IS the
        // discriminator: a stop that arrives at all arrived because the
        // announcement was answered
        let stopped = await_engine_stopped(
            &rx,
            view_test_support::host_deadline(std::time::Duration::from_secs(5)),
        );
        let resolved = intake(Ok(stopped), &mut engine, &pump, &mut model)
            .expect("a stop from the engine this session runs is never dropped");
        let Msg::EngineDown(exit) = resolved else {
            unreachable!("a quit engine must resolve to EngineDown, got {resolved:?}");
        };
        // an editor still running at the stop is ending its jobs, and its
        // status is read once they have ended, as `main` reads it
        let exit = engine.finish_exit().unwrap_or(exit);
        assert_eq!(
            exit.code,
            Some(0),
            "the session must end with nvim's own status"
        );
        assert!(
            !exit.by_signal,
            "an engine that exited on its own instruction died of no signal"
        );
    }

    /// The loop applies what nvim drew before an invocation ahead of the
    /// invocation itself.
    #[test]
    fn the_loop_applies_an_invocations_earlier_redraw_first() {
        use view_core::events::UiEvent;
        let (tx, rx) = mpsc::sync_channel::<Msg>(8);
        let pump = view_engine::DamagePump::attached_for_test(tx);
        let drawn = vec![UiEvent::GridClear { grid: 1 }, UiEvent::Flush];
        pump.fold_redraw_for_test(drawn.clone());
        pump.route_invocation_for_test("picker", "grep");
        assert!(matches!(rx.try_recv(), Ok(Msg::RedrawReady)));
        let invocation = rx.try_recv().expect("the invocation is queued");
        assert!(
            matches!(invocation, Msg::FeatureInvoke { .. }),
            "{invocation:?}"
        );

        let mut queue = pump.admit(invocation).into_stack();
        assert!(
            matches!(queue.pop(), Some(Msg::Redraw(ref events)) if *events == drawn),
            "the earlier redraw must be applied first"
        );
        assert!(matches!(queue.pop(), Some(Msg::FeatureInvoke { .. })));
        assert!(queue.is_empty());
    }

    /// A loop that reaches its drain only once nvim has drawn the frame
    /// before a picture's hand-off, the window with the edited buffer and
    /// the frame after the callback's word paints the first, holds paint
    /// over the second and ends the hold on the third.
    #[test]
    fn a_late_loop_holds_paint_over_the_frame_between_a_hand_off_and_its_word() {
        use view_core::events::UiEvent;
        use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
        use view_core::native::open::{MediaMode, OpenConfig};
        const CODE_GRID: u64 = 2;
        let mut model = Model::with_term_size(80, 24);
        model.open = OpenConfig {
            image: true,
            media: true,
            media_mode: MediaMode::Pane,
            ..OpenConfig::default()
        };
        model.media_pane_available = true;
        model.surfaces.set_layout(
            NativeSurface::Image,
            SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::Right, 50),
        );
        let _ = update(
            &mut model,
            Msg::Redraw(vec![
                UiEvent::GridResize {
                    grid: CODE_GRID,
                    width: 80,
                    height: 24,
                },
                UiEvent::WinPos {
                    grid: CODE_GRID,
                    win: view_core::events::WinHandle(1000),
                    startrow: 0,
                    startcol: 0,
                    width: 80,
                    height: 24,
                },
                UiEvent::GridCursorGoto {
                    grid: CODE_GRID,
                    row: 0,
                    col: 0,
                },
                UiEvent::Flush,
            ]),
        );
        let frame = |row| {
            vec![
                UiEvent::GridLine {
                    grid: CODE_GRID,
                    row,
                    col_start: 0,
                    cells: Vec::new(),
                },
                UiEvent::Flush,
            ]
        };
        let (tx, rx) = mpsc::sync_channel::<Msg>(8);
        let pump = view_engine::DamagePump::attached_for_test(tx);
        pump.fold_redraw_for_test(frame(0));
        pump.route_bridge_for_test(Msg::OpenHandedOver {
            generation: None,
            path: std::path::PathBuf::from("/w/a.png"),
        });
        pump.fold_redraw_for_test(frame(1));
        pump.route_bridge_for_test(Msg::OpenSettled { generation: None });
        pump.fold_redraw_for_test(frame(2));

        let mut held = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            let msg = match msg {
                Msg::RedrawReady => Msg::Redraw(pump.take_damage_folded().0),
                msg => msg,
            };
            let mut queue = pump.admit(msg).into_stack();
            let mut drained_residue = false;
            while let Some(msg) = queue.pop() {
                let rows: Vec<u64> = match &msg {
                    Msg::Redraw(events) => events
                        .iter()
                        .filter_map(|event| match event {
                            UiEvent::GridLine { row, .. } => Some(*row),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let _ = update(&mut model, msg);
                held.extend(rows.into_iter().map(|row| (row, model.holds_tile_paint())));
                if queue.is_empty() && !drained_residue {
                    drained_residue = true;
                    let (residue, _) = pump.take_damage_folded();
                    if !residue.is_empty() {
                        queue.push(Msg::Redraw(residue));
                    }
                }
            }
        }
        assert_eq!(held, [(0, false), (1, true), (2, false)]);
        assert!(!model.holds_tile_paint(), "the hold stands to its bound");
    }

    /// A key held behind an open goes out on nvim's answer, a message that
    /// is no input, and still waits behind the input the launch hold holds,
    /// so nvim reads the keys in the order they were typed.
    #[test]
    fn keys_an_answer_replays_wait_behind_input_the_launch_hold_holds() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = NativeSession::desktop(7, None);
        let _ = native.follow_up(&mut model, crate::native::Stage::VimEnter);
        let _ = native.follow_up(&mut model, crate::native::Stage::TtyClaimed);
        assert!(native.holds_input());
        let mut bridge = ThemeBridge::new(None, None);
        let mut follow_ups = FollowUps {
            native: &mut native,
            theme: &mut bridge,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let key = |notation: &str| {
            Msg::Key(view_core::msg::Key {
                notation: notation.to_string(),
            })
        };
        let send = |model: &mut Model, follow_ups: &mut FollowUps<'_>, msg| {
            let _ = dispatch(model, &executor, follow_ups, msg);
        };
        send(
            &mut model,
            &mut follow_ups,
            Msg::FeatureInvoke {
                generation: None,
                feature: "picker".to_string(),
                verb: "files".to_string(),
            },
        );
        let generation = model.picker_mut().expect("the picker opens").generation();
        send(
            &mut model,
            &mut follow_ups,
            Msg::PickerResults {
                generation,
                items: vec![view_core::native::picker::PickerItem::new("a.rs")],
            },
        );
        send(&mut model, &mut follow_ups, key("<CR>"));
        let open = ops
            .calls
            .borrow()
            .iter()
            .find_map(|call| {
                call.strip_prefix("open_picked(")?
                    .trim_end_matches(')')
                    .rsplit(',')
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .expect("the open reaches nvim");
        follow_ups.native.hold_input(Effect::Rpc(RpcCall::Input {
            notation: "\\".to_string(),
        }));
        send(&mut model, &mut follow_ups, key("x"));
        send(
            &mut model,
            &mut follow_ups,
            Msg::PickedOpened {
                generation: open,
                window: None,
            },
        );
        assert!(
            !ops.calls.borrow().iter().any(|call| call == "input(x)"),
            "the replayed key overtook the held one: {:?}",
            ops.calls.borrow()
        );
        for _ in 0..2 {
            let _ = follow_ups
                .native
                .follow_up(&mut model, crate::native::Stage::Claims);
        }
        let released: Vec<String> = follow_ups
            .native
            .release_input()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Rpc(RpcCall::Input { notation }) => Some(notation),
                _ => None,
            })
            .collect();
        assert_eq!(released, ["\\", "x"]);
    }

    /// A registration reply stamped by a replaced connection never reaches
    /// the dispatch, where it would count against the replacement's own
    /// registrations and release held input early. One stamped by the
    /// running connection passes through.
    #[test]
    fn claims_from_a_replaced_engine_are_dropped_at_intake() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        let claims = |generation| Msg::MappingsClaimed {
            claimed: Vec::new(),
            colon_mapped: false,
            generation,
        };
        let live = engine.generation();
        let stale = intake(Ok(claims(live + 1)), &mut engine, &pump, &mut model);
        assert!(
            stale.is_none(),
            "claims from another connection reached the dispatch: {stale:?}"
        );
        let current = intake(Ok(claims(live)), &mut engine, &pump, &mut model);
        assert!(
            matches!(current, Some(Msg::MappingsClaimed { generation, .. }) if generation == live),
            "claims from the running connection must pass, got {current:?}"
        );
    }

    /// A `stdout_tty` claim answer stamped by a replaced connection never
    /// reaches the dispatch, where it would release input held for the
    /// replacement's own claim. One stamped by the running connection
    /// passes through.
    #[test]
    fn tty_claim_answers_from_a_replaced_engine_are_dropped_at_intake() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        let claimed = |generation| Msg::StdoutTtyClaimed { generation };
        let live = engine.generation();
        let stale = intake(Ok(claimed(live + 1)), &mut engine, &pump, &mut model);
        assert!(
            stale.is_none(),
            "a claim answer from another connection reached the dispatch: {stale:?}"
        );
        let current = intake(Ok(claimed(live)), &mut engine, &pump, &mut model);
        assert!(
            matches!(current, Some(Msg::StdoutTtyClaimed { generation }) if generation == live),
            "a claim answer from the running connection must pass, got {current:?}"
        );
    }

    /// A grid refusal stamped by a replaced connection never reaches the
    /// dispatch, where it would ask the replacement again for a window that
    /// never refused. One stamped by the running connection passes through.
    #[test]
    fn grid_refusals_from_a_replaced_engine_are_dropped_at_intake() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        let refused = |generation| Msg::GridRequestRefused {
            generation,
            grid: view_core::grid::registry::GridId(2),
            width: 38,
            height: 18,
        };
        let live = engine.generation();
        let stale = intake(Ok(refused(live + 1)), &mut engine, &pump, &mut model);
        assert!(
            stale.is_none(),
            "a refusal from another connection reached the dispatch: {stale:?}"
        );
        let current = intake(Ok(refused(live)), &mut engine, &pump, &mut model);
        assert!(
            matches!(current, Some(Msg::GridRequestRefused { generation, .. }) if generation == live),
            "a refusal from the running connection must pass, got {current:?}"
        );
    }

    /// A leave answer stamped by a replaced connection never reaches the
    /// dispatch, where it would be read against the replacement's windows.
    /// One stamped by the running connection, or by no connection, passes.
    #[test]
    fn leave_answers_from_a_replaced_engine_are_dropped_at_intake() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        let answer = |generation| Msg::WindowLeft {
            win: None,
            seq: 1,
            generation,
        };
        let live = engine.generation();
        let stale = intake(Ok(answer(Some(live + 1))), &mut engine, &pump, &mut model);
        assert!(
            stale.is_none(),
            "an answer from another connection reached the dispatch: {stale:?}"
        );
        for generation in [Some(live), None] {
            let current = intake(Ok(answer(generation)), &mut engine, &pump, &mut model);
            assert!(
                matches!(current, Some(Msg::WindowLeft { .. })),
                "{generation:?}: the answer must pass, got {current:?}"
            );
        }
    }

    /// A closed-window notice stamped by a replaced connection never
    /// reaches the dispatch, where its handle could name a live window of
    /// the replacement. One stamped by the running connection, or by no
    /// connection, passes.
    #[test]
    fn closed_window_notices_from_a_replaced_engine_are_dropped_at_intake() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        let notice = |generation| Msg::NativeWindowGone {
            win: view_core::events::WinHandle(1001),
            generation,
        };
        let live = engine.generation();
        let stale = intake(Ok(notice(Some(live + 1))), &mut engine, &pump, &mut model);
        assert!(
            stale.is_none(),
            "a notice from another connection reached the dispatch: {stale:?}"
        );
        for generation in [Some(live), None] {
            let current = intake(Ok(notice(generation)), &mut engine, &pump, &mut model);
            assert!(
                matches!(current, Some(Msg::NativeWindowGone { .. })),
                "{generation:?}: the notice must pass, got {current:?}"
            );
        }
    }

    /// A picture's hand-off or its callback's word stamped by a replaced
    /// connection never reaches the dispatch, where it would hold paint
    /// over a window the replacement never drew. One stamped by the running
    /// connection, or by no connection, passes.
    #[test]
    fn hand_offs_from_a_replaced_engine_are_dropped_at_intake() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        let handed = |generation| Msg::OpenHandedOver {
            generation,
            path: std::path::PathBuf::from("/w/a.png"),
        };
        let settled = |generation| Msg::OpenSettled { generation };
        let live = engine.generation();
        for stale in [handed(Some(live + 1)), settled(Some(live + 1))] {
            let stale = intake(Ok(stale), &mut engine, &pump, &mut model);
            assert!(
                stale.is_none(),
                "a hand-off from another connection reached the dispatch: {stale:?}"
            );
        }
        for generation in [Some(live), None] {
            for msg in [handed(generation), settled(generation)] {
                let current = intake(Ok(msg), &mut engine, &pump, &mut model);
                assert!(
                    matches!(
                        current,
                        Some(Msg::OpenHandedOver { .. } | Msg::OpenSettled { .. })
                    ),
                    "{generation:?}: the hand-off must pass, got {current:?}"
                );
            }
        }
    }

    /// The counterpart, and the reason `Dead` is reachable at all: an engine
    /// nobody told to stop is a state to report and recover from, not an
    /// exit to take.
    #[cfg(unix)]
    #[test]
    fn an_engine_killed_out_of_band_is_handed_to_supervision_rather_than_quit() {
        let mut engine = Engine::spawn(view_engine::process::EngineConfig::isolated()).unwrap();
        let (tx, rx) = mpsc::sync_channel::<Msg>(64);
        let (pump, _cutover) = engine.start_pump(tx);
        let mut model = Model::with_term_size(80, 24);
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &engine.pid().to_string()])
            .status()
            .expect("kill must run for an out-of-band crash to be simulable");
        assert!(killed.success(), "kill -KILL failed: {killed:?}");

        let stopped = await_engine_stopped(
            &rx,
            view_test_support::host_deadline(std::time::Duration::from_secs(30)),
        );
        let resolved = intake(Ok(stopped), &mut engine, &pump, &mut model)
            .expect("a stop from the engine this session runs is never dropped");
        assert!(
            matches!(resolved, Msg::EngineStopped { .. }),
            "a killed engine must reach supervision rather than resolve to a \
             quit, got {resolved:?}"
        );
        assert_eq!(
            model.supervision.exit_code(),
            137,
            "the status a user answering with Quit would leave with must be \
             the one nvim's death reported"
        );
        // and the verdict the loop's own fold reaches once that resolution
        // is in hand, which is the whole point of passing the stop through
        assert_eq!(
            wedge_kind(false, view_engine::heartbeat::Liveness::Dead, true),
            Some(WedgeKind::Dead)
        );
    }

    #[test]
    fn an_engine_that_keeps_writing_never_raises_the_notice() {
        let mut peer = WedgedPeer::new();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        // paused, so the read side reports Alive and this test's subject
        // stays the write side alone
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        peer.release();

        for i in 0..20 {
            peer.handle.input("a").unwrap();
            peer.await_parked_write();
            assert!(
                !note_supervision_pass(&mut model, &mut fold, &mut watch, &heartbeat, &peer.handle),
                "a delivering writer read as stalled on write {i}"
            );
            std::thread::sleep(TEST_STALL_THRESHOLD / 2);
        }
        assert!(model.engine.messages.entries.is_empty());
    }

    #[test]
    fn an_idle_engine_with_nothing_queued_never_raises_the_notice() {
        let mut peer = WedgedPeer::new();
        let mut model = Model::with_term_size(80, 24);
        let mut watch = OutboxStallWatch::new(TEST_STALL_THRESHOLD);
        let mut fold = SupervisionFold::default();
        // paused, so the read side reports Alive and this test's subject
        // stays the write side alone
        let heartbeat = HeartbeatWatch::new(TEST_STALL_THRESHOLD);
        peer.release();

        peer.handle.input("a").unwrap();
        wait_until("the writer drains its backlog", || {
            peer.handle.write_progress().0 == 0
        });
        assert!(!note_supervision_pass(
            &mut model,
            &mut fold,
            &mut watch,
            &heartbeat,
            &peer.handle
        ));
        std::thread::sleep(TEST_STALL_THRESHOLD * 3);
        assert!(
            !note_supervision_pass(&mut model, &mut fold, &mut watch, &heartbeat, &peer.handle),
            "an engine with an empty queue read as stalled after three thresholds \
             of doing nothing, which is an idle editor rather than a wedged one"
        );
        assert!(model.engine.messages.entries.is_empty());
    }
}
