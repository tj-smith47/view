//! The pure state transition: `Msg` in, `Model` mutated, `Effect`s out.

use crate::model::{Focus, Model, OverlayKind};
use crate::msg::{DeleteConfirmOutcome, Effect, EngineRequest, Key, Msg, RpcCall};
use crate::native::ai_event::AgentId;
use crate::native::diff::BufTextChangedEvent;
use crate::native::geometry::NativeSurface;
use crate::native::supervision::WedgeKind;

/// How long a session parks foreign startup messages before giving up on
/// hearing whether a channel it owns is held and letting them through.
///
/// The deadline rather than the schedule: the message area's own channel
/// is read in the first hundred milliseconds of an ordinary launch and the
/// hold resolves there. This bounds the launch where it is never read at
/// all -- a config that errors out before `VimEnter`, a plugin manager
/// that blocks on a network install -- so the hold cannot silently swallow
/// a message.
const STARTUP_HOLD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// When the last of a holder's startup complaints was sighted, measured
/// from launch on the heavy compat fixture (`unaccommodated`,
/// `VIEW_COMPAT_LOG`): the config re-runs its health check on a one-second
/// interval and raises the one about view holding `vim.notify` on the
/// fifth cycle, past any realistic first keystroke. The channel reading
/// that arms the grace landed within half a second of that same launch, so
/// nearly the whole grace was spent by the time the complaint arrived.
const COMPLAINT_RAISE_MEASURED: std::time::Duration = std::time::Duration::from_millis(4960);

/// The checker interval the measured config runs its health check on: the
/// unit a raise moves in when the launch it rides on stretches.
const HOLDER_CHECKER_CYCLE: std::time::Duration = std::time::Duration::from_secs(1);

/// How much later than measured a raise is allowed to land and still be
/// taken down. The two ends run on different clocks -- the grace is
/// anchored to view's own reading of the channel, the raise to how long
/// the config took to load and tick -- and config loading is what a slow
/// runner stretches, so the margin is a multiple of the raise rather than
/// a cycle or two added to it.
const COMPLAINT_RAISE_SLACK: u32 = 2;

/// How long after a held channel is found view still takes that holder's
/// complaints down, once the user has acted.
///
/// Derived from the measured raise rather than written down, so the margin
/// is on the record: twice [`COMPLAINT_RAISE_MEASURED`], which leaves about
/// five of the config's own checker cycles past the raise on the host it
/// was measured on. Long enough for a stretched launch, short enough that
/// a window the user opens minutes later is outside it; what bounds the
/// take-down inside it is the complaint signature, not the clock.
const COMPLAINT_GRACE: std::time::Duration =
    COMPLAINT_RAISE_MEASURED.saturating_mul(COMPLAINT_RAISE_SLACK);

// tied at compile time rather than by comment: a grace shrunk below the
// measured raise plus one checker cycle would leave the complaint standing
// on the host it was measured on, and fail as a remote-leg flake
const _: () = assert!(
    COMPLAINT_GRACE.as_millis()
        >= COMPLAINT_RAISE_MEASURED.as_millis() + HOLDER_CHECKER_CYCLE.as_millis(),
    "COMPLAINT_GRACE must outlast the measured raise by a checker cycle"
);

mod ai;
mod ai_fs;
mod bridge;
pub(crate) mod browser;
pub(crate) mod dvr;
pub(crate) mod fleet;
mod hand_off;
pub(crate) mod image;
mod invoke;
pub(crate) mod key_log;
pub(crate) mod list_keys;
pub(crate) mod look;
pub(crate) mod media;
mod mouse;
mod open;
mod paste;
mod picker_far;
pub(crate) mod picker_keys;
mod resize;
pub(super) mod review;
mod route;
mod supervision;
mod surface_conflict;
pub(crate) mod surfaces;
mod theme;
mod thread_ends;
mod tile_settle;
mod toast_exit;
mod tree_far;
pub(crate) mod tree_keys;
mod ui_event;
mod watch;
mod window_verbs;

#[cfg(test)]
use invoke::feature_invoke_notice;
use paste::{paste_into_agent_composer, paste_into_focused_surface};
use route::{ai_scroll_for, dismiss_top_prompt, reaches_past_a_panel_owner, scroll_ai_transcript};
use supervision::{note_engine_liveness, note_supervision_choice, restarts_at_standing_wedge};
pub use surface_conflict::FLOAT_SCAN_THROTTLE;
use surfaces::{message_history_key, notice_clipboard_unavailable, tree_git_refresh_effect};
use theme::{on_colorscheme_missing, on_vim_enter};
use toast_exit::start_toast_exit;
use ui_event::apply_ui_event;
use watch::{
    on_checktime_reply, on_confirm_external_removal, on_external_watch_degraded,
    on_external_writes_detected,
};

/// Converts a filesystem path to the UTF-8 string an `RpcCall` path field
/// carries, substituting the replacement character for any byte sequence
/// that is not valid UTF-8 rather than failing: nvim's own path arguments
/// are untyped strings, so a lossy round-trip here matches the contract
/// every wire path already accepts.
fn path_to_wire(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Closes, in the model, every surface view had open in a window of the
/// engine being replaced, returning what each close owes the executor, and
/// leaves the resize mode, whose window the replacement does not have.
///
/// The replacement has none of those windows, so a surface left reading
/// open would hold `Focus::Pane`, its ring position and its open flag for a
/// window nobody can reach. Runs before the grids are forgotten, since the
/// claims are the only record of which surfaces were windowed. Each closed
/// surface opens again at the replacement's `VimEnter`, the way a floating
/// one stays open across the restart.
///
/// Every question nvim was asking goes too, with the input held for it:
/// the engine reading the answer is gone, and the replacement's first
/// `cmdline_show` would otherwise read that input as an answer of its own.
#[must_use]
pub fn forget_native_windows(model: &mut Model) -> Vec<Effect> {
    // runs outside `update`, so its focus comparison never sees the
    // surfaces this closes
    model.submit_hold.take_sequence();
    let relayed =
        model.take_overlays(|kind| matches!(kind, OverlayKind::Prompt(p) if p.relays_the_engine()));
    if !relayed.is_empty() {
        let _ = model.engine.messages.dismiss_answered_prompt();
    }
    if model.resize_mode().is_some() {
        model.set_resize_mode(None);
    }
    surfaces::forget_native_windows(model)
}

pub use review::on_engine_replaced as forget_engine_reviews;

/// Readies the model for a DVR branch, returning what it owes the
/// executor: the scrub and every surface view had open close, and none
/// reopens at the replacement's `VimEnter`, since the replayed input opens
/// what it opened.
#[must_use]
pub fn prepare_branch(model: &mut Model) -> Vec<Effect> {
    let _ = model.dvr.close_scrub();
    let mut effects = forget_native_windows(model);
    let _ = model.surfaces.take_reopen();
    effects.extend(dvr::close_view_surfaces(model));
    effects
}

/// Readies the model for an engine attached in place of the one that left
/// it by `leave`, returning what the closes owe the executor: the scrub,
/// the overlays and the surfaces view had open close, as for a branch, and
/// no glyph predicted for the engine that left is kept. The media tile and
/// the browser tile stay, floating or in a window of their own, with the
/// music and the page going on, in the order they stood. After a restart
/// every surface in a window of its own stays as well, as it does through
/// a crash. Each windowed surface kept opens its window again at the
/// attached engine's `VimEnter`, which a restarted server sends once its
/// startup ends and a running one sends when view attaches.
#[must_use]
pub fn prepare_reattach_after(model: &mut Model, leave: crate::msg::Reattached) -> Vec<Effect> {
    model.speculate.reset_epoch();
    let _ = model.dvr.close_scrub();
    let mut effects = forget_native_windows(model);
    for surface in model.surfaces.take_reopen() {
        if reopens_after(surface, leave) {
            model.surfaces.mark_reopen(surface);
        }
    }
    let viewer =
        model.surfaces.windowed(NativeSurface::Image) && reopens_after(NativeSurface::Image, leave);
    let kept = model.take_overlays(|kind| match kind {
        OverlayKind::Media(_) | OverlayKind::Browser(_) => true,
        OverlayKind::Image(_) => viewer,
        _ => false,
    });
    effects.extend(dvr::close_view_surfaces(model));
    for mut kind in kept {
        let surface = match &mut kind {
            OverlayKind::Browser(state) => {
                state.leave_hints();
                NativeSurface::Browser
            }
            OverlayKind::Image(_) => NativeSurface::Image,
            _ => NativeSurface::Media,
        };
        surfaces::place_tile(model, surface, kind);
    }
    effects
}

/// Whether `surface`, in a window of its own when its engine left by
/// `leave`, opens that window again on the engine attached after it: the
/// media tile and the browser always, and every other surface after a
/// restart alone. The palette opens with the next command line.
#[must_use]
fn reopens_after(surface: NativeSurface, leave: crate::msg::Reattached) -> bool {
    match surface {
        NativeSurface::Media | NativeSurface::Browser => true,
        NativeSurface::Palette => false,
        NativeSurface::Tree
        | NativeSurface::Agent
        | NativeSurface::Notifications
        | NativeSurface::Image => leave == crate::msg::Reattached::Restart,
    }
}

/// The attach the engine owes ([`Model::takes_attach`]), followed by the
/// settle the attached engine is asked for: the one a branch's staged
/// replay waits on, with the bound on that wait measured from here, or the
/// launch's own, which sizes that bound. Empty once the attach was taken.
#[must_use]
pub fn take_attach(model: &mut Model) -> Vec<Effect> {
    dvr::take_attach(model)
}

/// The messages a branch's replay folds now: none until the replacement's
/// `VimEnter` has attached it, since the takeover there holds each key it
/// maps until the mapping is in place, and none until it has settled:
/// every callback its startup queued has run and the language servers of
/// the shown buffers have initialized, as they had when the input was
/// recorded. Work started after that is not waited for. Before it has
/// settled, only the inputs that answer the prompt its startup stopped at
/// ([`crate::native::dvr::Dvr::take_answers`]). Then the replay and the
/// input held behind it, once, or the held input alone where no replay is
/// staged. The takeover's own hold on input is the runtime's to read, so
/// the runtime folds these only while its session holds no input.
#[must_use]
pub fn due_replay(model: &mut Model) -> Vec<Msg> {
    if !model.dvr.owes_input() || model.dvr.is_branching() || model.awaits_attach() {
        return Vec::new();
    }
    if model.dvr.has_replay() && !model.dvr.settled() {
        return model.dvr.take_answers();
    }
    let size = (model.term_width, model.term_height);
    model.dvr.take_replay(size)
}

/// Adds what a launch handed to view (the features it draws, the user keys
/// it maps) to the launch's one notice, returning what raising it owes the
/// executor.
///
/// Each item carries its first-run record key, and one the record already
/// holds for this config ([`Model::seed_announced`]) is left out. The
/// [`Effect::RecordAnnounced`] among the returned effects is the record the
/// caller writes; the executor drops it.
#[must_use]
pub fn tell_taken_over(
    model: &mut Model,
    taken: Vec<(String, crate::native::surfaces::Taken)>,
) -> Vec<Effect> {
    surface_conflict::on_taken_over(model, taken)
}

/// Applies one message to `model`, returning the effects the executor must
/// carry out. Never blocks and never performs I/O: every side effect crosses
/// the boundary as a returned [`Effect`] instead of being performed here.
#[must_use]
pub fn update(model: &mut Model, msg: Msg) -> Vec<Effect> {
    let front = fleet::front_mark(model);
    let mut effects = dvr::flush_behind(model, |model| update_input(model, msg));
    effects.extend(fleet::open_held(model));
    effects.extend(review::rebind_owed(model));
    fleet::note_front(model, front);
    hand_off::note_focus_hand_off(model, &mut effects);
    tile_settle::note_update(model, &mut effects);
    image::close_unheld_hover(model);
    effects.extend(media::resize(model));
    effects.extend(browser::resize(model));
    effects.extend(browser::follow_scheme(model));
    effects.extend(browser::settle_hints(model));
    // nvim answers a press typed on the command line after its redraw, so
    // a zoom can start or end on a message no flush follows
    if model.surfaces.zoom_changed() {
        model.dirty = true;
    }
    effects
}

fn update_input(model: &mut Model, msg: Msg) -> Vec<Effect> {
    let (msg, replayed) = match msg {
        Msg::Replayed(inner) => (*inner, true),
        msg => (msg, false),
    };
    // ahead of the hold, which would keep a scrub key as the start of a
    // mapping. A replayed answer to a startup prompt goes out while the
    // rest of the replay is still owed, so only a person's input is held
    if !replayed {
        if let Some(effects) = dvr::scrub_input(model, &msg) {
            return effects;
        }
    }
    let mut effects = Vec::new();
    // the keys held go out ahead of the input whose arrival ended the hold
    if matches!(msg, Msg::Key(_) | Msg::Mouse(_) | Msg::Paste(_))
        && crate::native::submit_hold::released_by_input(model)
    {
        effects.extend(release_held(model));
    }
    let Some(msg) = model.submit_hold.hold(msg, replayed) else {
        return effects;
    };
    // a prompt view raised itself answers in view, and a replay would type
    // its answer into the engine
    if !replayed && model.dvr.is_recording() && !route::answers_a_view_prompt(model, &msg) {
        effects.extend(dvr::record(model, &msg));
    }
    model.dvr.note_sent(&msg, replayed);
    let releases = crate::native::submit_hold::releases(model, &msg);
    if let Some(armed) = crate::native::submit_hold::note_line_msg(model, &msg) {
        effects.push(Effect::Rpc(RpcCall::RestoreLineReport { armed }));
    }
    effects.extend(dvr::fold_replayed(model, replayed, |model| {
        update_one(model, msg)
    }));
    // replayed after the command has run, so the focus it set routes them,
    // or once it stops at a prompt they answer. A replayed `:View` submit
    // arms a fresh hold, which the rest are then kept behind in order
    if releases || crate::native::submit_hold::released_by_open(model, cursor_in_messages) {
        effects.extend(release_held(model));
    } else {
        effects.extend(crate::native::submit_hold::hold_for_window(model));
    }
    model.dvr.note_sequence(model.submit_hold.holds_sequence());
    effects
}

/// Ends the standing hold and routes what it kept, behind a hold for a
/// window being entered or a leave nvim has not answered that the ended one
/// stood in the way of.
fn release_held(model: &mut Model) -> Vec<Effect> {
    let held = model.submit_hold.take_held();
    let mut effects = crate::native::submit_hold::hold_for_window(model);
    effects.extend(crate::native::submit_hold::hold_for_owed_leave(model));
    effects.extend(model.submit_hold.take_deferred());
    let outer = std::mem::replace(&mut model.submit_hold.releasing, true);
    effects.extend(held.into_iter().flat_map(|msg| update(model, msg)));
    model.submit_hold.releasing = outer;
    effects
}

/// Whether nvim's cursor is in its own message area, which no window holds.
fn cursor_in_messages(model: &Model) -> bool {
    let grids = model.engine.grids();
    grids
        .cursor_grid()
        .is_some_and(|grid| grids.draws_messages(grid))
}

fn update_one(model: &mut Model, msg: Msg) -> Vec<Effect> {
    // any input during an animation completes it on that frame (the spec's
    // interruptible rule): the model is already in the state the motion is
    // interpolating toward, so jumping to the last frame paints that state
    // and nothing waits on choreography the user has moved past. A key that
    // itself dismisses a notice still starts that notice's own motion at the
    // tail below -- that is the next motion, not this one continuing.
    if matches!(msg, Msg::Key(_) | Msg::Mouse(_) | Msg::Paste(_)) {
        if let Some(motion) = model.toast_motion.as_mut() {
            model.dirty |= motion.complete();
        }
        // one definition of "the user has acted": the same three messages
        // that finish a motion close the startup conflict window, so a
        // click before any key cannot leave view holding a licence to take
        // a window down
        model.surface_conflicts.note_user_acted();
        // and the conflict notice's own way down for a user who is typing
        // rather than reaching for `<Esc>`: only once it has stood the
        // window a transient one gets, so the key pressed while it is still
        // being read leaves it alone.
        //
        // Every input that reaches the editor, which is what excludes the
        // one the busy modal eats: a key answering that modal is not a
        // user reading past a notice behind it, and taking both with one
        // keystroke spends an answer they made on a dismissal they did not
        // (`route_key`'s own exclusion, for the same reason).
        if model.engine_busy().is_none() {
            model.dirty |= model.engine.messages.dismiss_read_sticky();
        }
    }
    // both taken ahead of the message: the count is what tells a notice
    // that left the stack from one nvim replaced in place, and the slot is
    // where the stack the user was looking at was actually drawing the
    // notice that is about to leave
    let entries_before = model.engine.messages.entries.len();
    let armed_before = model.armed_toast_slot();
    let chrome_before = model.chrome_rows();
    let focus_before = model.focus();
    let arming = fleet::arming(model, &msg);
    let mut effects = dispatch(model, msg);
    fleet::settle_arming(model, arming, &effects);
    // held keys, and a list's pending `g`, belong to the surface they were
    // typed on: a click, a `:View` command, an agent's review or a window
    // nvim closed can move the keyboard with no key of the user's, and a
    // sequence left standing would be completed by the next key typed
    // after focus comes back
    let focus_moved = model.focus() != focus_before;
    if focus_moved {
        model.submit_hold.take_sequence();
        list_keys::spend_pending_g(model);
    }
    // the resize mode belongs to what held the keyboard when it was entered,
    // and the busy modal answers keys the mode would otherwise take
    if model.resize_mode().is_some() && (focus_moved || model.engine_busy().is_some()) {
        model.set_resize_mode(None);
    }
    // the top row follows facts a dozen arms move (a tabpage, the buffer
    // list, the agent's state, `showtabline`), so the one comparison lives
    // here: a row that appears or leaves resizes the grid once, and a look
    // flip has already asked for that resize itself. The resize goes ahead
    // of the calls the message made: nvim then lays a window they open or
    // close out on the screen it keeps, where a resize behind them can land
    // in the same main-loop turn or the next, and a report from between
    // the two shows an evening the resize's refill of a zoom then undoes
    if model.chrome_rows() != chrome_before {
        model.dirty = true;
        let resized = effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::TryResize { .. })));
        if !resized {
            let (width, height) = model.grid_target();
            effects.insert(0, Effect::Rpc(RpcCall::TryResize { width, height }));
        }
    }
    // a docked float moves the part of each tile nvim's text is shown in,
    // so a tile it closes asks nvim to lay its text out there
    if model.follow_the_docks() {
        model.dirty = true;
        effects.append(&mut look::request_all(model));
    }
    let departed = model
        .engine
        .messages
        .departed_toast(entries_before, armed_before);
    // the windowed notification stream is a live view of the same ring the
    // floating stack reads (`Model::refresh_message_history`, below), so a
    // reader's attention already sitting in its pane is the one signal that
    // beats an idle timeout: entering it holds the stack open, leaving it
    // drops that hold, independent of any standing manual pause
    // (`Messages::set_pane_held`'s own doc). Idempotent, so this costs one
    // enum comparison on every fold that is not itself a focus transition.
    model.engine.messages.set_pane_held(matches!(
        model.focus(),
        Focus::Pane(NativeSurface::Notifications)
    ));
    // the picker and a floating picture viewer paint over the toast stack,
    // so a notice raised under one waits for it to close
    // (`Messages::set_cover_held`)
    let covered = model.overlays().iter().any(|open| match &open.kind {
        OverlayKind::Picker(_) => true,
        OverlayKind::Image(_) => model.draws_as_overlay(&open.kind),
        _ => false,
    });
    model.engine.messages.set_cover_held(covered);
    // the toast stack's dismissal timer belongs to its top slot, and the
    // ways an entry leaves that slot are spread across a dozen arms below
    // -- an expiry, a keypress, a deliberate sticky dismissal, an
    // `msg_clear`, a startup hold releasing what it parked. Arming here
    // instead of at each of them is what makes "the promoted entry's timer
    // starts now" true on every one of those paths rather than on the ones
    // somebody remembered; `arm_top_slot` answers `None` when the slot has
    // not changed hands, which is nearly every message.
    effects.extend(model.engine.messages.arm_top_slot());
    effects.extend(start_toast_exit(model, departed));
    // the history overlay draws under the toast stack, so a notice raised
    // while it is open is neither on screen nor in the list unless the list
    // follows the ring
    model.dirty |= model.refresh_message_history();
    model.dirty |= model.refresh_key_log();
    // the end the stack holds moves only here, and each notice is wrapped
    // here once for the column's width so a frame reads the wrap
    model.place_notices();
    effects
}

fn dispatch(model: &mut Model, msg: Msg) -> Vec<Effect> {
    // A chord prefix belongs to the sidebar it was armed in, and focus can
    // leave one with no key involved at all -- a review landing hands the
    // keyboard back to the buffer it is drawn in. Anything that reaches a
    // sidebar again is itself a message dispatched while focus is still
    // elsewhere, so dropping the prefix here is what keeps a `>` typed into
    // a prompt minutes later from spending itself on a width instead. The
    // `is_some` short-circuit keeps every keystroke that never armed one --
    // which is nearly all of them -- to a single null check.
    if model.pending_chord.is_some()
        && !matches!(
            model.focused_overlay().map(|overlay| &overlay.kind),
            Some(OverlayKind::Ai | OverlayKind::Tree(_))
        )
        // a windowed surface holds no overlay for the check above to find
        // (`focused_overlay` answers only `Focus::Native`), so a chord
        // armed inside a windowed tree, agent panel, stream or picture
        // viewer needs its own clause or `<C-w>>`/`<C-w><` could never
        // resolve there at all
        && !matches!(
            model.focus(),
            Focus::Pane(
                NativeSurface::Tree
                    | NativeSurface::Agent
                    | NativeSurface::Notifications
                    | NativeSurface::Image
                    | NativeSurface::Media
                    | NativeSurface::Browser
            )
        )
    {
        model.pending_chord = None;
    }
    match msg {
        Msg::Key(Key { notation }) => {
            if let Some(effects) = resize::key(model, &notation) {
                return effects;
            }
            // ahead of every other keypress rule: the busy modal is the
            // newest thing on screen, so a key naming one of its choices is
            // folded into the episode's bookkeeping here, and then routed
            // below exactly as it would have been with no modal open -- see
            // `note_supervision_choice` on which of those keys the routing
            // then reaches nvim with.
            //
            // While the engine owns the keyboard, which is the same
            // condition as "this key is about to reach nvim": an overlay
            // that takes focus is answering the key itself, and the
            // annunciator stacked over it must not read that answer as its
            // own -- one <Esc> at a picker under this modal would otherwise
            // close both, spending the episode's single offer on a
            // dismissal the user never made.
            //
            // Except for a connection that is gone, which is answered
            // wherever the stack sits. Its choices collide with nothing a
            // focused overlay answers (`a_focused_overlays_keys_never_collide_
            // with_a_dead_engines_choices`), and it offers no dismissal at
            // all, so there is no offer to spend by accident -- while a
            // modal painting keys it would refuse is an editor telling its
            // user the way out is a key that does nothing.
            // read before the fold below, which closes the modal on a
            // dismissal: asked afterwards, every key that answered a modal
            // reads as one that arrived with none open
            let busy = model.engine_busy();
            // the restart key at a standing wedge is a request to view, and
            // no overlay answers it
            let answers_anywhere = busy.is_some_and(|open| open.kind == WedgeKind::Dead)
                || restarts_at_standing_wedge(model, &notation);
            let modal_was_open = busy.is_some();
            let mut effects = if answers_anywhere || model.focus() == Focus::Engine {
                note_supervision_choice(model, &notation)
            } else {
                Vec::new()
            };
            effects.extend(route::route_unescaped(model, notation, modal_was_open));
            effects
        }
        // `update` takes the mark off before folding what it wraps
        Msg::Replayed(inner) => update(model, *inner),
        Msg::Paste(text) => match model.focus() {
            // never replayed as nvim_input keystrokes: one undo unit, no
            // mapping interference, matching nvim_paste's own contract.
            Focus::Engine => {
                vec![Effect::Rpc(RpcCall::Paste { text })]
            }
            // the windowed agent panel's overlay never claims focus (see
            // `Model::draws_as_overlay`'s doc), so `focused_overlay_mut`
            // would find nothing here -- the composer is reached directly
            // instead, the same text-delivery rule `paste_into_focused_surface`
            // applies to the floating panel
            Focus::Pane(NativeSurface::Agent) => paste_into_agent_composer(model, &text),
            // a surface answers a paste the same way in either placement.
            // The cursor a windowed surface leaves in nvim sits in the
            // scratch buffer its own window shows, so an `nvim_paste` here
            // reaches no buffer a person is editing.
            Focus::Pane(_) | Focus::Native(_) => paste_into_focused_surface(model, &text),
        },
        Msg::Mouse(input) => mouse::route(model, input),
        Msg::Redraw(events) => {
            let flushed = matches!(events.last(), Some(crate::events::UiEvent::Flush));
            let resized = review::resized_window_widths(model, &events);
            let mut effects = Vec::new();
            for ev in events {
                effects.extend(apply_ui_event(model, ev));
            }
            model.engine.note_batch(flushed);
            effects.extend(review::on_window_grids_resized(model, &resized));
            effects
        }
        // loop plumbing tokens: the loop resolves the damage behind
        // RedrawReady, and the exit status behind EngineStopped, before
        // update() ever sees them. EngineStopped still arrives here when the
        // loop judged the stop a death rather than the session's own ending
        // (`SupervisionState::note_engine_leave`) -- the fold that acts on it
        // is the liveness reading a later pass takes, never this arm.
        // EngineReady is consumed even earlier, by startup's pre-attach
        // draining loop, before the steady-state loop this match belongs to
        // ever starts, so that arm is unreachable in practice but kept for
        // the same defensive-totality reason
        Msg::RedrawReady | Msg::EngineStopped { .. } | Msg::EngineReady => Vec::new(),
        // the history alone, never a toast: these lines were raised before
        // this session had a UI, and the notice that promises them is the
        // history's own (`EngineModel::seed_startup_history`)
        Msg::StartupMessages { text } => {
            model.dirty |= model.engine.seed_startup_history(&text);
            Vec::new()
        }
        // the window-local hold's own report, raised on the session's
        // window events rather than on the redraw path
        Msg::ChannelHeld { channel, holder } => {
            surface_conflict::on_channel_held(model, &channel, &holder)
        }
        // marks dirty unconditionally: the reading decides which entries
        // the stack paints at all, so a frame drawn before it and one drawn
        // after are different frames whichever way it lands
        Msg::NotifySinkRead { foreign } => {
            let settled = model.engine.messages.set_foreign_notifier(foreign);
            model.dirty = true;
            let mut effects: Vec<Effect> = settled
                .into_iter()
                .map(|text| Effect::Rpc(RpcCall::Notify { text }))
                .collect();
            effects.extend(surface_conflict::on_notify_sink_read(model, foreign));
            effects
        }
        // whichever of the two attach paths arrives first performs it, and
        // the other finds it done (see `Model::takes_attach`)
        Msg::AttachDeadline => dvr::take_attach(model),
        // asked before this connection can say it has finished starting, and
        // deliberately: a startup error parks nvim ahead of its own
        // `VimEnter`, so a chain that waited for that event would never hear
        // about the recovery that failed. The reading is gated engine-side
        // and answers "nothing yet" until `VimEnter` has fired
        Msg::EngineAttached => {
            model.forget_probes();
            let mut effects = vec![
                Effect::Rpc(RpcCall::ProbeSwapRecovery {
                    generation: model.supervision.begin_swap_probe(),
                }),
                // armed from the attach rather than from the connection, which
                // exists a config's whole sourcing earlier: the hold is what
                // withholds a holder's startup messages from the screen, and
                // there is no screen to withhold them from until this arrives
                Effect::ScheduleStartupHold {
                    after: STARTUP_HOLD_DEADLINE,
                    generation: model.surface_conflicts.engine_generation(),
                },
            ];
            effects.extend(tree_far::reask(model));
            effects
        }
        Msg::EngineDown(exit) => {
            model.running = false;
            vec![Effect::Quit {
                exit_code: exit.code.unwrap_or(1),
            }]
        }
        // `128 + signal` is the status a shell reports for a process a
        // signal ended, and reporting anything else would make view the one
        // command in a pipeline whose death cannot be read the usual way
        Msg::Terminated { signal } => {
            model.running = false;
            vec![Effect::Quit {
                exit_code: 128 + signal,
            }]
        }
        Msg::EngineRequest(EngineRequest::VimEnter { token, .. }) => on_vim_enter(model, token),
        // delegated, not answered here: the worker owns the reply (see
        // Effect::ClipboardRead/ClipboardWrite's docs), so this loop never
        // blocks on the system clipboard the way a direct Effect::Reply
        // would require reading it inline to produce
        Msg::EngineRequest(EngineRequest::ClipboardGet { token, register }) => {
            vec![Effect::ClipboardRead { token, register }]
        }
        Msg::EngineRequest(EngineRequest::ClipboardSet {
            token,
            register,
            lines,
            regtype,
        }) => vec![
            Effect::ClipboardWrite {
                token: Some(token),
                register,
                lines: lines.clone(),
                regtype,
            },
            Effect::Osc52Copy {
                register,
                lines,
                regtype,
            },
        ],
        Msg::Resized { width, height } => {
            // an already-applied size is a no-op, not a repeat: the
            // frontend may fold a resize in ahead of this message to keep
            // the next frame's paint area current, and re-running the arm
            // would then dirty the model and re-issue TryResize for a
            // change that already happened
            if (model.term_width, model.term_height) == (width, height) {
                return Vec::new();
            }
            model.term_width = width;
            model.term_height = height;
            // the held slots fit the size the screen had
            model.engine.release_held_layout();
            // the paint area is sourced from these fields, so the frame that
            // renders them is this frontend's own concern: `grid_target`
            // clamps, so a resize that leaves the grid unchanged draws no
            // engine redraw at all and would otherwise never repaint
            model.dirty = true;
            let (grid_width, grid_height) = model.grid_target();
            vec![Effect::Rpc(RpcCall::TryResize {
                width: grid_width,
                height: grid_height,
            })]
        }
        Msg::EscapeTimeout(_) => {
            // the reader consumes this before the fold ever sees it; the arm
            // exists because a platform without a byte-level reader still
            // has to answer the variant, and the answer is a still frame
            Vec::new()
        }
        Msg::CapsAnsweredLate(caps) => {
            // sent only for capabilities that actually changed, in either
            // direction, and the frame already on screen was painted at the
            // ones it replaces -- borders, palette and the synchronized
            // bracket all read off these. The cell size is read where the
            // terminal's size is, after the probe the late answer finishes
            model.caps = caps
                .with_cell_px(model.caps.cell_px.or(caps.cell_px))
                .with_tmux_clients(model.caps.tmux.clients);
            model.dirty = true;
            Vec::new()
        }
        Msg::LiveRate(fps) => {
            // `update` tells the playing video and the page once the fold
            // returns, the way it tells them a new size
            model.live_fps = fps;
            Vec::new()
        }
        Msg::TerminalReturned(outcome) => open::returned(model, outcome),
        Msg::TmuxClients(clients) => {
            // read every second while pictures draw, so only a change repaints
            let caps = model.caps.with_tmux_clients(clients);
            model.dirty |= caps != model.caps;
            model.caps = caps;
            Vec::new()
        }
        Msg::FocusGained => {
            model.focus_gains = model.focus_gains.wrapping_add(1);
            model.focused = true;
            model.dirty = true;
            watch::on_focus_gained(model)
        }
        Msg::FocusLost => {
            model.focused = false;
            vec![Effect::Rpc(RpcCall::SetFocus { gained: false })]
        }
        Msg::HlProbeReply { generation, fg, bg } => {
            // guards the write, not just the read: without this, a
            // reordered stale reply (an older generation's probe answered
            // after a newer one) would overwrite the newer reply's already-
            // correct confirmed state, permanently losing it since only one
            // slot is kept -- see HlTable::confirmed's doc comment
            if generation == model.engine.hl().probe_generation() {
                model
                    .engine
                    .confirm_hl_defaults(crate::hl::ProbedDefaults { generation, fg, bg });
                // the paint loop's `if model.dirty` gate is the only thing
                // that triggers a repaint; without this, a probe reply that
                // arrives after the frame it corrects has already painted
                // (the paint loop never awaits RPC, so this is the common
                // case) would sit applied-but-unpainted until some other,
                // unrelated event happens to mark dirty next
                model.dirty = true;
            }
            Vec::new()
        }
        Msg::AccentProbeReply {
            generation,
            function_fg,
            statement_fg,
            levels,
            syntax,
        } => look::accent_reply(model, generation, function_fg, statement_fg, levels, syntax),
        Msg::HeartbeatReply { .. } => {
            // the acknowledgement itself is recorded by the runtime loop's
            // liveness watch on the way in, before this arm ever runs; the
            // model holds no read-side state for it to land in, and marking
            // the frame dirty for a reading that changed nothing visible
            // would repaint on every probe interval for the whole session
            Vec::new()
        }
        // the input it releases is held by the runtime loop's session state,
        // which this crate does not see
        Msg::StdoutTtyClaimed { .. } => Vec::new(),
        Msg::EngineLiveness {
            wedge,
            observed_for,
        } => note_engine_liveness(model, wedge, observed_for),
        Msg::DvrIo(reply) => dvr::on_io(model, &reply),
        Msg::ReplayFlushed { generation } => dvr::on_flushed(model, generation),
        Msg::ReplayRan { generation } => dvr::on_ran(model, generation),
        Msg::SettleStarted { generation } => dvr::on_settle_started(model, generation),
        Msg::StartupPrompt { generation, kind } => dvr::on_startup_prompt(model, generation, &kind),
        Msg::EngineSettled {
            after,
            capped,
            prompted,
        } => dvr::on_settled(model, after, capped, prompted),
        Msg::ReplayBlocking {
            generation,
            blocking,
        } => dvr::on_blocking(model, generation, blocking),
        Msg::ReplayUnanswered { generation } => dvr::on_unanswered(model, generation),
        Msg::FeatureInvoke { feature, verb, .. } => invoke::feature_invoke(model, feature, verb),
        reading @ Msg::SwapRecovered { .. } => supervision::note_swap_recovery(model, reading),
        Msg::MappingsClaimed {
            claimed,
            colon_mapped,
            ..
        } => {
            model.submit_hold.learn_invoke_keys(&claimed);
            model.record_claimed_keys(claimed);
            model.record_colon_mapped(colon_mapped);
            surface_conflict::on_keys_claimed(model)
        }
        Msg::ColonMappingRead { mapped } => {
            model.record_colon_mapped(mapped);
            Vec::new()
        }
        Msg::CommandLineRan { line } => {
            model.submit_hold.note_line_reported(&line);
            Vec::new()
        }
        Msg::ViewsAttached { count } => {
            model.engine.views_attached = count;
            Vec::new()
        }
        Msg::UserMappingsRead {
            keys,
            timeoutlen,
            cmdline,
        } => {
            model.submit_hold.learn_user_keys(&keys, timeoutlen);
            model.learn_user_spellings(&keys);
            model.submit_hold.learn_cmdline_maps(&cmdline);
            Vec::new()
        }
        Msg::UserMappingOwners { owners } => {
            model.learn_user_owners(&owners);
            Vec::new()
        }
        Msg::SequenceExpired { generation } => route::expire_sequence(model, generation),
        // no effect and no state of its own: the colors arrive through the
        // redraw stream and every frame re-derives its `Theme` from the
        // live highlight table regardless. Marking the model dirty is the
        // whole answer -- it guarantees the switch reaches the screen even
        // when nvim's own batch carries no cell damage the paint loop would
        // otherwise repaint for.
        Msg::ColorSchemeChanged { .. } => {
            model.dirty = true;
            Vec::new()
        }
        Msg::ColorSchemeMissing { name } => on_colorscheme_missing(model, &name),
        Msg::DiagnosticsChanged { errors, warnings } => {
            bridge::on_diagnostics(model, errors, warnings)
        }
        Msg::GitBranchChanged { branch } => bridge::on_git_branch(model, branch),
        Msg::BufferChanged {
            name,
            modified,
            filetype,
        } => bridge::on_buffer(model, name, modified, filetype),
        Msg::WindowStatus { win, status } => bridge::on_window_status(model, win, status),
        Msg::BufferList { buffers } => bridge::on_buffer_list(model, buffers),
        Msg::ShowTablineChanged { value } => bridge::on_showtabline(model, value),
        Msg::LayoutReported(report) => window_verbs::on_layout(model, &report),
        Msg::FloatObserved(float) => surface_conflict::observe_float(model, &float),
        Msg::FloatSweep => surface_conflict::sweep_floats(model),
        Msg::FloatRows { win, lines } => surface_conflict::on_float_rows(model, win, lines),
        Msg::ComplaintGraceExpired { generation } => {
            model.surface_conflicts.end_complaint_grace(generation);
            Vec::new()
        }
        Msg::StartupHoldExpired { generation } => {
            model.dirty |= model.expire_startup_hold(generation);
            Vec::new()
        }
        Msg::LayoutHoldExpired { generation } => {
            if generation == model.surface_conflicts.engine_generation() {
                model.engine.release_held_layout();
                model.dirty = true;
            }
            Vec::new()
        }
        // the input hold belongs to the binary's native session, which
        // reads this message at the same dispatch
        Msg::ChordHoldExpired { .. } => Vec::new(),
        Msg::TreeHoverDue { generation } => image::tree_hover_due(model, generation),
        Msg::ImageDecoded {
            generation,
            purpose,
            image,
        } => image::decoded(model, generation, purpose, image),
        Msg::MediaStatus { generation, status } => media::status(model, generation, status),
        Msg::MediaFrame { generation, frame } => media::frame(model, generation, frame),
        Msg::MediaEnded {
            generation,
            outcome,
        } => media::ended(model, generation, outcome),
        Msg::BrowserFrame { generation, frame } => browser::frame(model, generation, frame),
        Msg::BrowserPage {
            generation,
            url,
            title,
        } => browser::page(model, generation, url, title),
        Msg::BrowserHints {
            generation,
            request,
            hints,
        } => browser::hints(model, generation, request, hints),
        Msg::BrowserHintGone { generation } => browser::hint_gone(model, generation),
        Msg::BrowserVisible {
            generation,
            visible,
        } => browser::visible(model, generation, visible),
        Msg::BrowserEnded { generation, reason } => browser::ended(model, generation, reason),
        // `update` releases the hold, and notes the report's answer, around
        // this dispatch
        Msg::SubmitHoldExpired { .. }
        | Msg::SubmitHoldSettle { .. }
        | Msg::LineReportRestored { .. } => Vec::new(),
        Msg::PickedOpened { generation, window } => {
            // an answer naming no window is read as landing where view
            // reads the cursor now, which releases the keys at once
            let lands_in = match window {
                Some(win) => model
                    .engine
                    .grids()
                    .native_window_claims()
                    .into_iter()
                    .find_map(|(claimed, surface)| (claimed == win).then_some(surface)),
                None => match model.focus() {
                    Focus::Pane(surface) => Some(surface),
                    _ => None,
                },
            };
            model.submit_hold.note_open_answered(generation, lands_in);
            fleet::opened(model, generation, window);
            Vec::new()
        }
        // The key-dispatch-path arm: one event per keystroke in an attached
        // buffer, folded into the open review's hunks and nothing else. The
        // work is O(open hunks) and allocation-free for an edit outside
        // every anchor (see `native::diff::rebase`), so this holds the
        // O(edit size) contract `RpcCall::BufAttach` states rather than
        // adding a term in buffer size on top of it.
        Msg::BufTextChanged {
            buf,
            generation,
            firstline,
            lastline,
            linedata,
            changedtick,
            desynced,
        } => review::on_buf_text_changed(
            model,
            BufTextChangedEvent {
                buf,
                generation,
                firstline,
                lastline,
                linedata,
                changedtick,
                desynced,
            },
        ),
        Msg::BufDetached { buf, generation } => review::on_buf_detached(model, buf, generation),
        msg @ Msg::HiddenBufferLoaded { .. } => review::on_load_answer(model, msg),
        Msg::AiFsReadReply { request_id, result } => {
            ai_fs::on_read_reply(model, request_id, result)
        }
        Msg::AiFsWriteReply {
            request_id,
            result,
            applied,
        } => ai_fs::on_write_reply(model, request_id, result, applied),
        Msg::OpenPaths { paths } => open::open_paths(model, paths),
        Msg::OpenHandedOver { path, .. } => open::handed_over(model, path),
        Msg::OpenSettled { .. } => tile_settle::open_settled(model),
        Msg::TileSettleExpired { generation } => tile_settle::expired(model, generation),
        Msg::OpenPatternSkipped { .. } => Vec::new(),
        Msg::ExternalWritesDetected { paths } => on_external_writes_detected(model, paths),
        Msg::ConfirmExternalRemoval { path } => on_confirm_external_removal(model, path),
        Msg::ExternalWatchDegraded { reason } => on_external_watch_degraded(model, reason),
        Msg::ClipboardUnavailable => notice_clipboard_unavailable(model),
        Msg::TerminalCopyLost(bytes) => surfaces::notice_terminal_copy_lost(model, bytes),
        Msg::BackgroundTaskFailed { thread, log } => thread_ends::notice(model, &thread, log),
        Msg::InputLost => thread_ends::input_lost(model),
        Msg::TimerUnavailable => thread_ends::timer_unavailable(model),
        // Through the same notice channel `on_external_watch_degraded`
        // uses, and for the same reason it does rather than the panel's own
        // banner: the panel may not even be open when a session starts, and
        // this is the one thing the user needs told before a wait nothing
        // else on screen explains.
        Msg::AiProvisioning { detail } => {
            model.dirty = true;
            model.engine.record_native_notice(detail, false)
        }
        // `request_id` reaches the fold because one probe is not like the
        // others: the confirming second look at a vanished path
        // (`Msg::ConfirmExternalRemoval`) records the id it minted, and only
        // the reply wearing that id may announce the removal. Every other
        // disposition still comes out of `CheckTimeOutcome` alone
        Msg::CheckTimeReply {
            request_id,
            results,
        } => on_checktime_reply(model, request_id, results),
        msg @ (Msg::BufWriteRefused { .. }
        | Msg::BufWriteUnconfirmed { .. }
        | Msg::BufWriteApplied { .. }) => review::on_buf_write_answer(model, msg),
        Msg::PickerResults { generation, items } => {
            let Some(p) = model.picker_mut() else {
                return Vec::new();
            };
            p.apply_results(generation, items);
            model.dirty = true;
            image::picker_preview(model)
        }
        Msg::PickerFailed { generation } => {
            if let Some(p) = model.picker_mut() {
                p.apply_failure(generation);
                model.dirty = true;
            }
            Vec::new()
        }
        // not matched here: the engine's Lua reply lists every listed
        // buffer unconditionally, with no needle to filter by, so the
        // actual fuzzy match still has to happen in the matcher worker --
        Msg::NativeWindowOpened {
            generation,
            surface,
            win,
        } => surfaces::native_window_opened(model, generation, surface, win),
        Msg::NativeWindowOpenFailed {
            generation,
            surface,
        } => surfaces::native_window_open_failed(model, generation, surface),
        Msg::NativeWindowClosed { win } => tile_settle::close_ran(model, win),
        msg @ (Msg::NativeWindowTaken { .. } | Msg::NativeWindowGone { .. }) => {
            surfaces::native_window_notice(model, msg)
        }
        Msg::WindowLeft { win, seq, .. } => {
            model.submit_hold.note_leave_answered(seq);
            if model.submit_hold.settles_hand_off(seq) {
                model.engine.grids_mut().settle_hand_off(win);
            }
            Vec::new()
        }
        // this arm's whole job is turning the raw reply into a corpus and
        // handing it to the worker as `resolved`, gated on the generation
        // still being the picker's own (see `Effect::PickerQuery`'s doc for
        // why `Source::Buffers` alone needs `resolved` at all)
        Msg::PickerBuffers {
            generation,
            buffers,
        } => {
            let Some(p) = model.picker_mut() else {
                return Vec::new();
            };
            if p.generation() != generation {
                return Vec::new();
            }
            let needle = p.query().to_string();
            let items = buffers
                .into_iter()
                .map(|(handle, name)| {
                    crate::native::picker::PickerItem::listed_buffer(handle, name)
                })
                .collect();
            vec![Effect::PickerQuery {
                generation,
                needle,
                source: crate::native::picker::Source::Buffers,
                resolved: Some(items),
            }]
        }
        Msg::ToastExpired { id } => {
            // only the top slot is ever armed, so an expiry naming anything
            // else is a stale one: the entry it was armed for has since been
            // cleared, replaced (which stamps a fresh id), or dismissed by a
            // keypress, and the timer thread was already in flight when that
            // happened. Losing that race is "already handled", not an error
            // -- but obeying it would retire whatever now sits at that id,
            // an entry that has not had its own turn at the front yet
            //
            // `Effect::ScheduleToastExpiry` has no cancellation either, so
            // the timer armed before the pause key was pressed is still
            // asleep and still lands: obeying it would retire the exact
            // notice the user paused in order to read.
            if !model.engine.messages.paused() && model.engine.messages.top_slot() == Some(id) {
                model.engine.messages.entries.retain(|e| e.id() != id);
                model.dirty = true;
            }
            // a sticky notice holds no slot, so an expiry naming one is not
            // stale: it is the timer its own record armed, and what it says
            // is that the line has now stood long enough to have been read.
            // Nothing leaves the screen for it, so nothing repaints
            model.engine.messages.note_stood_its_window(id);
            Vec::new()
        }
        // one frame of the stack's exit motion, and the only place a
        // further tick is ever asked for: a tick arriving with no motion
        // live -- the interrupt rule dropped it, or this is the wakeup that
        // followed the last frame -- ends the chain instead of re-arming it,
        // which is what stops an idle editor from holding a timer thread
        Msg::AnimTick => {
            let Some(motion) = model.toast_motion.as_mut() else {
                return Vec::new();
            };
            if motion.advance() {
                model.dirty = true;
                return vec![Effect::ScheduleAnimTick {
                    after: crate::native::toast::MOTION_STEP,
                }];
            }
            // no repaint on the way out: the frame already on screen is the
            // settled stack, and every toast box compares unequal once the
            // motion stops renumbering the slots, so asking for this frame
            // recomposites the whole toast area into something nobody can
            // tell from what it replaced
            model.toast_motion = None;
            Vec::new()
        }
        // the chain died before its motion did, so this is the retirement
        // the last tick would have done: the model is already in its final
        // state, and dropping the interpolation paints that state rather
        // than leaving the stack held at whatever frame it reached
        Msg::AnimDropped => {
            model.dirty |= model.toast_motion.take().is_some();
            Vec::new()
        }
        // nvim owns all buffer text (see the crate's hard rule): a `loaded:
        // true` reply is applied straight to the preview pane, but `loaded:
        // false` means there is no buffer to read from at all, and the only
        // remaining source of truth is disk -- handed off to
        // `Effect::PickerPreviewFallbackWindow` rather than treated as
        // "nothing to preview", so a path with no open buffer still gets a
        // preview.
        Msg::PickerPreviewReply {
            generation,
            path,
            loaded,
            lines,
        } => {
            let Some(p) = model.picker_mut() else {
                return Vec::new();
            };
            if p.preview_generation() != generation {
                return Vec::new();
            }
            if loaded {
                p.apply_preview(generation, lines);
                model.dirty = true;
                Vec::new()
            } else {
                let first_line = p.preview_first_line();
                vec![picker_far::preview_fallback(
                    model,
                    generation,
                    path,
                    first_line,
                    crate::native::picker::PREVIEW_WINDOW_LINES,
                )]
            }
        }
        Msg::PickerPreviewFile { generation, lines } => {
            let Some(p) = model.picker_mut() else {
                return Vec::new();
            };
            if p.preview_generation() != generation {
                return Vec::new();
            }
            p.apply_preview(generation, lines.unwrap_or_default());
            model.dirty = true;
            Vec::new()
        }
        Msg::TreeScanResult {
            generation,
            entries,
        } => {
            let Some(t) = model.tree_mut() else {
                return Vec::new();
            };
            t.apply_scan(generation, entries);
            model.dirty = true;
            Vec::new()
        }
        Msg::FarTreeListing {
            generation,
            root,
            paths,
            truncated,
            missing,
        } => tree_far::on_listing(model, generation, root, paths, truncated, missing),
        Msg::FarPickerFiles {
            generation,
            root,
            items,
            truncated,
            missing,
        } => picker_far::on_files(model, generation, root, items, truncated, missing),
        Msg::FarGrepLines {
            generation,
            root,
            items,
            failure,
            done: _,
        } => picker_far::on_grep(model, generation, root, items, failure),
        Msg::FarTreeScanResult {
            generation,
            root,
            entries,
            truncated,
        } => tree_far::on_entries(model, generation, root, entries, truncated),
        Msg::TreeGitResult {
            generation,
            status,
            timed_out,
        } => {
            let Some(t) = model.tree_mut() else {
                return Vec::new();
            };
            let reissue = t.apply_git(generation, status);
            model.dirty = true;
            let mut effects = if reissue {
                tree_git_refresh_effect(model)
            } else {
                Vec::new()
            };
            // apply_git above already cleared TreeState's in-flight flag
            // unconditionally, so a wedged git that hit its own deadline
            // never permanently suppresses a later refresh -- this notice
            // is purely informational, telling the user the decorations
            // they see may be stale rather than leaving them to wonder why
            // nothing updated.
            if timed_out {
                effects.extend(model.engine.record_native_notice(
                    "Git status timed out; tree decorations may be stale.".to_string(),
                    false,
                ));
            }
            effects
        }
        // a refused rename (`ok: false`) has nothing else to try -- see
        // `RpcCall::RenameFile`'s doc -- so it surfaces as a notice and
        // leaves the tree exactly as it was before the rename was issued;
        // a successful one requires an explicit rescan since
        // `nvim_buf_set_name` fires no autocmd the bridge could pick up on
        // its own (see docs/tree-rename-wire-capture.md). `generation` here
        // is not compared against the tree's own counters: it names the
        // rename request itself (see `Waiter::Rename`), not a scan or a
        // git refresh, so a successful reply always rescans unconditionally.
        Msg::TreeRenameReply { generation: _, ok } => {
            model.dirty = true;
            if !ok {
                return model.engine.record_native_notice(
                    "Rename failed (destination exists?).".to_string(),
                    false,
                );
            }
            let Some(t) = model.tree_mut() else {
                return Vec::new();
            };
            let rescan_generation = t.request_rescan();
            vec![tree_far::scan(t, rescan_generation)]
        }
        // the reply is this prompt's definitive resolution, unlike the
        // ordinary confirm() dialogs `Msg::Key`'s lazy-dismiss guard exists
        // for (those have no reply channel of their own to hook into): this
        // pops the Prompt overlay itself rather than waiting for a keypress
        // that may never come before the tree needs to repaint the create.
        Msg::TreeCreatePromptReply { generation, name } => {
            dismiss_top_prompt(model);
            model.dirty = true;
            let Some(t) = model.tree_mut() else {
                return Vec::new();
            };
            if generation != t.generation() {
                return Vec::new();
            }
            let Some(name) = name.filter(|n| !n.is_empty()) else {
                return Vec::new();
            };
            // The typed answer is untrusted user input, not a path this
            // prompt's own UX ever offers a way to build safely: an
            // absolute answer (`/etc/passwd`) replaces `target_dir`
            // entirely under `Path::join`'s own semantics (the joined path
            // becomes whatever was typed, ignoring the base), and a `..`
            // component climbs out of the tree root the same way from a
            // relative one. This prompt's contract is "one leaf name beside
            // the selection" (the same contract a file manager's own
            // new-file action offers) -- nested creation was never a
            // feature it supports -- so a single `Component::Normal` is the
            // only shape accepted; anything else is refused with a visible
            // notice rather than silently normalized, since normalizing a
            // `..`-laden answer still risks landing somewhere the tree was
            // never rooted at.
            let is_single_plain_component = matches!(
                std::path::Path::new(&name).components().collect::<Vec<_>>()[..],
                [std::path::Component::Normal(_)]
            );
            if !is_single_plain_component {
                return model
                    .engine
                    .record_native_notice(format!("Invalid file name {name:?}."), false);
            }
            vec![tree_far::create(t, &name)]
        }
        Msg::TreeRenamePromptReply {
            generation,
            old_path,
            name,
        } => {
            dismiss_top_prompt(model);
            model.dirty = true;
            let Some(t) = model.tree_mut() else {
                return Vec::new();
            };
            if generation != t.generation() {
                return Vec::new();
            }
            let Some(new_name) = name.filter(|n| !n.is_empty()) else {
                return Vec::new();
            };
            // Same untrusted-typed-answer shape as `TreeCreatePromptReply`
            // above (see that arm's own comment) -- only more dangerous
            // here, since `RenameFile` goes over RPC straight to nvim
            // (`runtime.rs`'s effect executor), and unlike create's
            // `create_new(true)` a rename has no create-only guard: an
            // escaped destination that already exists is silently
            // overwritten rather than refused. The rename prompt's
            // contract is the same "one leaf name beside the original"
            // a file manager's own rename action offers, so it gets the
            // identical single-`Component::Normal` guard.
            let is_single_plain_component = matches!(
                std::path::Path::new(&new_name)
                    .components()
                    .collect::<Vec<_>>()[..],
                [std::path::Component::Normal(_)]
            );
            if !is_single_plain_component {
                return model
                    .engine
                    .record_native_notice(format!("Invalid file name {new_name:?}."), false);
            }
            let Some(new_path) = tree_far::renamed(t, &old_path, &new_name) else {
                return Vec::new();
            };
            vec![Effect::Rpc(RpcCall::RenameFile {
                old_path,
                new_path,
                generation: t.generation(),
            })]
        }
        Msg::TreeDeleteConfirmReply {
            generation,
            path,
            outcome,
        } => {
            dismiss_top_prompt(model);
            model.dirty = true;
            match outcome {
                DeleteConfirmOutcome::Declined => Vec::new(),
                DeleteConfirmOutcome::BufferOpen => model.engine.record_native_notice(
                    "That file is open in a buffer. Close it first.".to_string(),
                    false,
                ),
                DeleteConfirmOutcome::Confirmed => {
                    let Some(t) = model.tree_mut() else {
                        return Vec::new();
                    };
                    if generation != t.generation() {
                        return Vec::new();
                    }
                    vec![tree_far::delete(t, path)]
                }
            }
        }
        // mirrors `Msg::TreeRenameReply`'s own discard-generation, rescan-
        // on-success shape exactly: `generation` here names the create/
        // delete call itself, not a tree state to compare against, so a
        // successful reply always rescans unconditionally.
        Msg::TreeCreateFileResult { generation: _, ok } => {
            model.dirty = true;
            if !ok {
                return model
                    .engine
                    .record_native_notice("Create failed (already exists?).".to_string(), false);
            }
            let Some(t) = model.tree_mut() else {
                return Vec::new();
            };
            let rescan_generation = t.request_rescan();
            vec![tree_far::scan(t, rescan_generation)]
        }
        Msg::TreeDeleteFileResult { generation: _, ok } => {
            model.dirty = true;
            if !ok {
                return model
                    .engine
                    .record_native_notice("Delete failed.".to_string(), false);
            }
            let Some(t) = model.tree_mut() else {
                return Vec::new();
            };
            let rescan_generation = t.request_rescan();
            vec![tree_far::scan(t, rescan_generation)]
        }
        // The agent vocabulary crosses into the loop here; `ai::on_ai_event`
        // folds what the panel renders and no-ops the rest, unconditionally
        // into `Model::ai_panel` (session state, not overlay state -- see
        // that field's doc): a chunk streamed while the sidebar is closed
        // still folds, and reopening finds it there. Written as its own arm
        // rather than folded into a wildcard on purpose: this match has
        // none, which is what makes a later `AiEvent` arm impossible to add
        // without every consumer of it being recompiled against the
        // addition.
        Msg::Ai(event) => fleet::on_agent_event(model, AgentId::FIRST, event),
        Msg::AiFrom { agent, event } => fleet::on_agent_event(model, agent, event),
        // A write that failed after an affirmative answer folds back to
        // `trusted: false` on the same terms a declined answer does (see
        // `Effect::AiTrustSet`'s own doc): either way the durable fact is
        // "not trusted", and this arm cannot tell the two apart from the
        // bool alone, so one notice covers both -- it names the way back in
        // rather than claiming to know why the gate did not open. An
        // affirmative answer instead completes the intent the gate
        // interrupted: `verb` is the pending `Msg::FeatureInvoke` the prompt
        // carried through `Effect::AiTrustSet` (see that effect's own doc),
        // re-dispatched here now that `model.ai_trusted` reads true -- a
        // user who types `:View ai` and answers Yes must see the `ai`
        // feature proceed in one flow, not a closed prompt with nothing
        // behind it that needs a second, undiscoverable invocation.
        Msg::AiTrustResolved { trusted, verb } => {
            model.ai_trusted = trusted;
            if trusted {
                // the press that asked for trust is logged already
                model.skip_next_invocation_log();
                update(
                    model,
                    Msg::FeatureInvoke {
                        generation: None,
                        feature: "ai".to_string(),
                        verb,
                    },
                )
            } else {
                model.dirty = true;
                model.engine.record_native_notice(
                    "AI agent access is not enabled for this project. Run :View ai again to be asked.".to_string(),
                    false,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests;
