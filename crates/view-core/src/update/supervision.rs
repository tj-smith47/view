//! The transitions an engine-liveness reading drives: the sticky banner it
//! raises, the interrupt/restart modal that reading escalates to, and what a
//! replacement engine says about the work it recovered on the way up.

use crate::model::{Model, OverlayKind};
use crate::msg::{Effect, Msg, RpcCall};
use crate::native::geometry::OverlayBox;
use crate::native::submit_hold::replace;
use crate::native::supervision::{
    swap_error_outcome, swap_recovery_damage_notice, swap_recovery_failure_notice,
    swap_recovery_kept_notice, swap_recovery_notice, swap_recovery_warning_notice, EngineBusyState,
    ReconnectProgress, SinceStamp, SupervisionChoice, SwapOutcome, WedgeKind, RESTART_NOTATION,
};

/// Folds one supervision reading into the banner and, past the escalation
/// threshold, the interrupt/restart modal.
pub(super) fn note_engine_liveness(
    model: &mut Model,
    wedge: Option<WedgeKind>,
    observed_for: std::time::Duration,
) -> Vec<Effect> {
    model.supervision.note_wedge(wedge);
    let Some(kind) = wedge else {
        let retracted = model.engine.messages.set_native_condition(None);
        let closed = model.close_engine_busy();
        model.supervision.forget_episode();
        if retracted || closed {
            model.dirty = true;
        }
        return Vec::new();
    };
    // a closed connection the runtime is already reconnecting reports the
    // attempt it is on instead of the bare closure: the wording is the
    // reconnect's, the condition is the same one, and there is still only
    // the single condition notice
    let reconnect = model
        .supervision
        .reconnect()
        .filter(|_| kind == WedgeKind::Dead);
    let counted = reconnect.and_then(ReconnectProgress::notice);
    let since = SinceStamp::new(observed_for);
    let banner = counted
        .clone()
        .unwrap_or_else(|| kind.banner(since).join("\n"));
    // re-asserted on every reading rather than raised once on the way in:
    // `msg_clear` empties the log wholesale, and a notice raised only on the
    // transition would be gone for good while its condition is still true
    if model.engine.messages.set_native_condition(Some(&banner)) {
        model.dirty = true;
    }
    // an attempt is already owed and already waiting out its backoff:
    // asking for a second one here would spend the session's whole
    // unattended-recovery budget on one outage, and would do it at the
    // cadence the readout repaints on
    if counted.is_some() {
        return Vec::new();
    }
    // ahead of every escalation rule below, and answering none of them: a
    // connection that has closed has exactly one recovery, the user has
    // already said whether they want to be asked for it, and asking anyway
    // would leave a modal on screen while the engine it offers to replace
    // is already being replaced. A sequence that has run out of attempts is
    // past that: what it has evidence of is a recovery that is not working,
    // so the choice goes back to the user through the modal below
    if kind == WedgeKind::Dead && reconnect.is_none() && model.supervision.recovers_unattended() {
        model.supervision.note_unattended_recovery();
        if model.close_engine_busy() {
            model.dirty = true;
        }
        // a key sent and never answered died with the engine, so the keys
        // typed behind it are dropped (`submit_hold::hold_for_replacement`)
        let lost = replace::leave_lost_keys(model, replace::LeftBy::Death);
        return replace::hold_for_restart(model, lost);
    }
    match model.engine_busy_mut() {
        Some(open) if open.kind == kind => {
            if open.since.readout() != since.readout() {
                open.since = since;
                model.dirty = true;
            }
        }
        // a different failure with a different recovery: the open modal is
        // offering choices for a wedge that is no longer the one in front of
        // the user, so it is replaced rather than relabelled
        Some(_) => {
            model.close_engine_busy();
            model.dirty = true;
        }
        None => {}
    }
    // the one-offer rule belongs to the wedges a user can put away: it keeps
    // a dismissed annunciator dismissed. A dead connection has no dismissal,
    // so a modal that is off screen while the connection is still closed was
    // answered by a restart that did not bring an engine back, and the same
    // question is owed again rather than swallowed
    let answered_already = kind.dismissible() && model.supervision.already_offered(kind);
    if model.engine_busy().is_none()
        && !answered_already
        && (kind.escalates_immediately() || since.past_modal_threshold())
    {
        model.supervision.note_offered(kind);
        model.push_overlay(
            OverlayBox::new(60, 30),
            OverlayKind::EngineBusy(EngineBusyState::new(kind, since)),
        );
        model.dirty = true;
    }
    Vec::new()
}

/// Folds a keypress into the open interrupt/restart modal's own bookkeeping
/// and returns only the effects that bookkeeping owes. With no modal open,
/// the restart key still picks a restart while the banner stands
/// ([`restarts_at_standing_wedge`]).
///
/// The caller goes on to route the very same key, and what that routing
/// delivers is decided by the flow this function's effects produce, not by
/// this function. Two shapes, and the difference is the whole contract:
///
/// - **The keys that only mean something to nvim keep meaning it.** The
///   interrupt is picked by the key it sends
///   ([`INTERRUPT_NOTATION`](crate::native::supervision::INTERRUPT_NOTATION)),
///   so the wire input is byte-identical to the no-modal path and this
///   function's whole contribution is leaving the modal up -- an interrupt
///   reaches an engine whose break check still runs and no other, so a user
///   who sees nothing change still has the modal in front of them rather
///   than having spent their one look at it. The dismissal closes the modal
///   and the `<Esc>` still lands wherever `<Esc>` was going, so nothing has
///   to be retyped. The banner stays: the condition it describes is exactly
///   as true after the dismissal as before it.
/// - **The keys that ask view for something are spent on it.**
///   [`Restart`](crate::native::supervision::SupervisionChoice::Restart) and
///   [`Quit`](crate::native::supervision::SupervisionChoice::Quit) return
///   effects the loop resolves as a non-`Continue` flow, which stops the
///   batch, so the routed key never reaches the wire. That is the correct
///   reading and not a leak: both keys are answered by replacing or ending
///   the very connection the routed copy would have been written to, and
///   both are bound to notations no user presses by reflex
///   (`no_offered_choice_binds_a_key_a_user_could_type_by_reflex`), so there
///   is no keystroke a user meant for the buffer to lose.
///
/// The modal is raised by view noticing a condition, never by the user
/// asking for it, and the condition it announces is very often a long
/// operation that is going to finish -- keystrokes typed at one have always
/// queued and been applied on catch-up, and an annunciator that ate them
/// would turn a slow save into lost work. Which is why the first shape above
/// covers every key a user could plausibly be typing at the editor, and the
/// second covers only the two that are a request to view itself.
pub(super) fn note_supervision_choice(model: &mut Model, notation: &str) -> Vec<Effect> {
    let Some(choice) = model
        .engine_busy()
        .and_then(|state| state.choose(notation))
        .or_else(|| {
            restarts_at_standing_wedge(model, notation).then_some(SupervisionChoice::Restart)
        })
    else {
        return Vec::new();
    };
    match choice {
        // the interrupt is already on its way as ordinary input; what is
        // recorded here is that it was, so a wedge outliving it can be
        // reported as one the interrupt did not reach
        SupervisionChoice::Interrupt => {
            if let Some(open) = model.engine_busy_mut() {
                let sent = open.since;
                open.note_interrupt(sent);
            }
            Vec::new()
        }
        SupervisionChoice::Restart => {
            model.close_engine_busy();
            model.dirty = true;
            replace::hold_for_restart(model, false)
        }
        SupervisionChoice::Dismiss => {
            model.close_engine_busy();
            model.dirty = true;
            Vec::new()
        }
        SupervisionChoice::Quit => {
            model.running = false;
            vec![Effect::Quit {
                exit_code: model.supervision.exit_code(),
            }]
        }
    }
}

/// Whether `notation` asks for a restart at a wedge the banner stands for,
/// with or without the modal open.
///
/// The banner names the key from the moment the wedge is seen, and the
/// modal waits thirty seconds, so the key answers the banner too.
pub(super) fn restarts_at_standing_wedge(model: &Model, notation: &str) -> bool {
    notation == RESTART_NOTATION && model.supervision.wedge().is_some()
}

/// Folds one connection's swap-recovery reading into what the user is told
/// and what the screen is asked to do about it.
///
/// The reading arrives already attributed -- the engine records an error only
/// when the recovery it was watching raised it -- so what is decided here is
/// only what the user is owed and whether nvim's own account may be taken off
/// their screen.
///
/// - **Nothing recovered, nothing reported.** The ordinary session. Silent,
///   and no redraw: a full repaint issued for a startup that went perfectly
///   discards every reuse the grid's own damage tracking earns.
/// - **Recovered.** nvim's multi-line report is view's own overlay by now
///   (`ext_messages` puts no message in the grid), and only nvim can say it
///   is over -- the `msg_clear` [`RpcCall::Redraw`] answers with is what
///   takes it off the buffer, leaving the notice, which `Messages::clear`
///   keeps, as the account of it.
/// - A session that gave the messages surface back has no overlay to retract
///   and never reaches this decision holding one: the report went into the
///   grid, where it parks the engine on a hit-enter prompt that swallows the
///   very probe this reading comes from, so the engine clears it at `VimEnter`
///   and the reading arrives over a screen already repainted (see
///   `view_engine::process`'s swap-recovery command). The branches below still
///   hold there; what differs is only that the redraw they ask for lands on a
///   report nothing is showing any more.
/// - **Recovered, damaged, or not at all, with an error recorded.** The
///   engine's error is the only standing account of what happened to the
///   user's work, and view did not put it there: redrawing it away would
///   leave a buffer that is empty, quietly missing lines, or holding work
///   the file underneath it no longer matches, with nothing on screen to say
///   so. view's notice is a transient toast and the risk outlives it -- an
///   `E308` is answered by the *next* write, minutes later -- so the notice
///   names the state and carries the error, and nothing is redrawn.
///
/// The reading is deduplicated by the line it words rather than by the
/// generation, because a connection is asked twice and the failure branch is
/// the one reachable before that connection has finished starting: the same
/// error alongside a count it had not settled the first time is a truer line,
/// not a repeat.
///
/// - **A restart's unsaved buffer that did not come back.** The final reading
///   is compared with the files the dead engine held unsaved changes in
///   (`SupervisionState::note_restart_unsaved`), and each one missing from
///   what was recovered is named in [`lost_notice`], since the replacement
///   shows it as it is on disk. A failed recovery skips this: its own notice
///   already says the work did not come back.
/// - **A copy still in the swap folder.** [`swap_recovery_kept_notice`] names
///   each file that has one, whatever else the reading said. Only the final
///   reading carries any.
pub(super) fn note_swap_recovery(model: &mut Model, reading: Msg) -> Vec<Effect> {
    let Msg::SwapRecovered {
        generation,
        recovered,
        reported,
        failure,
        empty,
        swap_off,
        entered,
        kept,
    } = reading
    else {
        return Vec::new();
    };
    // a restart hands the replacement engine's pump the sink the dead one
    // wrote into, so a reading that crossed before the cutover can arrive
    // after it, speaking for an engine that is gone -- and one connection is
    // asked twice, so its earlier answer is superseded by the later question
    if generation != model.supervision.swap_probe_generation() {
        return Vec::new();
    }
    let unsaved = if entered {
        model.supervision.take_restart_unsaved()
    } else {
        Vec::new()
    };
    let names = file_names(&recovered);
    if let Some(error) = failure {
        let notice = match swap_error_outcome(&error) {
            SwapOutcome::Failed => swap_recovery_failure_notice(&error, empty),
            SwapOutcome::Damaged => swap_recovery_damage_notice(&error),
            SwapOutcome::Warned => swap_recovery_warning_notice(&names, &error),
        };
        if !model.supervision.note_swap_notice(&notice) {
            return note_kept(model, &kept);
        }
        model.dirty = true;
        let mut effects = model.engine.record_native_notice(notice, false);
        effects.extend(note_kept(model, &kept));
        return effects;
    }
    let lost: Vec<String> = unsaved
        .into_iter()
        .filter(|path| !recovered.contains(path))
        .collect();
    let mut effects = Vec::new();
    if !lost.is_empty() {
        model.dirty = true;
        effects.extend(
            model
                .engine
                .record_native_notice(lost_notice(&file_names(&lost), swap_off), false),
        );
    }
    if !reported {
        return effects;
    }
    effects.extend(match swap_recovery_notice(&names) {
        Some(notice) => {
            model.dirty = true;
            model.engine.record_native_notice(notice, false)
        }
        // a recovery that replayed a swap holding nothing the file on disk
        // did not already have took nothing back, so there is nothing to
        // tell the user -- but nvim reported it all the same, and that
        // report is still over their buffer
        None => Vec::new(),
    });
    effects.extend(note_kept(model, &kept));
    effects.push(Effect::Rpc(RpcCall::Redraw));
    effects
}

/// Tells the person which of their files still have unsaved text in the swap
/// folder. Nothing where there is none.
fn note_kept(model: &mut Model, kept: &[String]) -> Vec<Effect> {
    match swap_recovery_kept_notice(&file_names(kept)) {
        Some(notice) => {
            model.dirty = true;
            model.engine.record_native_notice(notice, false)
        }
        None => Vec::new(),
    }
}

/// The file name each of `paths` ends in, as a notice names a buffer.
fn file_names(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .map(|path| {
            std::path::Path::new(path)
                .file_name()
                .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned())
        })
        .collect()
}

/// What a restart says about the buffers `names` it reopened from disk with
/// their unsaved changes gone, and, when `swap_off`, the option that kept
/// them from a swap file and the config change that keeps them next time.
/// The remedy names the config: `'swapfile'` is buffer-local, and a
/// replacement re-sources the config that turned it off, so a `:set` in
/// this session recovers nothing at the next restart.
pub(super) fn lost_notice(names: &[String], swap_off: bool) -> String {
    let (its, files) = if names.len() > 1 {
        ("their", "swap files")
    } else {
        ("its", "swap file")
    };
    let mut notice = format!(
        "Reopened {} from disk; {its} unsaved changes had no {files}",
        names.join(", ")
    );
    if swap_off {
        notice.push_str(" (swapfile is off)");
    }
    notice.push('.');
    if swap_off {
        notice.push_str(&super::surface_conflict::keeps(
            &["swapfile on in your config"],
            "unsaved changes through a restart",
        ));
    }
    notice
}
