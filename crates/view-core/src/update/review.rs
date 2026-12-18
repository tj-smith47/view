//! The diff review's own dispatch: the buffer-subscription messages its
//! hunks rebase against, and the verbs that decide them.
//!
//! The verbs arrive as `Msg::FeatureInvoke { feature: "review", .. }` --
//! from the buffer-local mappings `RpcCall::ReviewShow` installs, or from
//! `:View review <verb>` typed by hand. No key reaches here as a key: the
//! review is read and decided in the file itself, so its vocabulary lives
//! in nvim's key stream on that buffer and never in the panel's.

use crate::events::UiEvent;
use crate::grid::registry::{GridId, GLOBAL_GRID};
use crate::model::Model;
use crate::msg::{BufFormat, BufferHandle, Effect, Msg, RpcCall};
use crate::native::ai_event::{AiCommand, PermissionOptionKind, PermissionOutcome};
use crate::native::ai_panel::{DiffReviewState, Refusal, ReviewSync};
use crate::native::diff::{BufTextChangedEvent, HunkStatus};

/// Folds one reported buffer change into the open review's hunks, and
/// nothing else. Work is O(open hunks) and allocation-free for an edit
/// outside every anchor (see [`crate::native::diff::rebase`]), so this
/// holds the O(edit size) contract `RpcCall::BufAttach` states rather than
/// adding a term in buffer size on top of it.
///
/// [`crate::native::diff::rebase`]: fn@crate::native::diff::rebase
pub(super) fn on_buf_text_changed(model: &mut Model, change: BufTextChangedEvent) -> Vec<Effect> {
    let target = model.ai_review_open_target;
    model.dirty = true;
    let Some(review) = model.ai_panel_mut().pending_diff.as_mut() else {
        return Vec::new();
    };
    // The repaint gate. Re-issuing the decoration on every reported edit
    // would put one notify on the wire per keystroke in the reviewed
    // buffer, for a screen that in the common case did not change: an
    // extmark shifts with the edit natively, so only a hunk whose *status*
    // moved (or a review that just lost its buffer) has anything new to
    // say. See `DiffReviewState::presentation_stamp`.
    let before = review.presentation_stamp();
    review.apply_change(&change);
    if review.moved_unseen() {
        let generation = model.next_hidden_generation();
        return model
            .ai_panel_mut()
            .pending_diff
            .as_mut()
            .map(|review| review.rebind_here(generation))
            .unwrap_or_default();
    }
    if review.presentation_stamp() == before {
        return Vec::new();
    }
    review.show_effect(false, target).into_iter().collect()
}

/// The width every window grid `events` resizes has before the batch
/// applies, empty with no review open: what
/// [`on_window_grids_resized`] compares against once it has.
pub(super) fn resized_window_widths(
    model: &Model,
    events: &[UiEvent],
) -> Vec<(GridId, Option<u16>)> {
    if model.ai_panel().pending_diff.is_none() {
        return Vec::new();
    }
    let grids = model.engine.grids();
    events
        .iter()
        .filter_map(|event| match event {
            UiEvent::GridResize { grid, .. } if GridId(*grid) != GLOBAL_GRID => {
                let grid = GridId(*grid);
                Some((grid, grids.grid(grid).map(|cells| cells.size().0)))
            }
            _ => None,
        })
        .collect()
}

/// After a redraw batch: one [`RpcCall::ReviewRefit`] when a window grid
/// it resized shows the review's buffer at a width other than the one
/// `before` holds for it, and nothing otherwise. A grid view sizes inside
/// its layout slot (the agent panel opening or closing beside the code)
/// changes no window's layout width, so nvim raises no `WinResized` for it
/// and only view knows the legend has a new width to fit. Floats, height
/// changes and other buffers' windows send nothing, and a batch sends one
/// call however many grids it resizes.
pub(super) fn on_window_grids_resized(
    model: &Model,
    before: &[(GridId, Option<u16>)],
) -> Vec<Effect> {
    let Some(buf) = model
        .ai_panel()
        .pending_diff
        .as_ref()
        .and_then(|review| review.buffer)
    else {
        return Vec::new();
    };
    let grids = model.engine.grids();
    let shows_review = |grid| {
        grids
            .window_handle(grid)
            .and_then(|win| model.painted_status(win))
            .is_some_and(|status| status.buf == buf.0)
    };
    let refit = before.iter().any(|&(grid, width)| {
        grids.grid(grid).map(|cells| cells.size().0) != width && shows_review(grid)
    });
    if refit {
        vec![Effect::Rpc(RpcCall::ReviewRefit { buf })]
    } else {
        Vec::new()
    }
}

/// nvim ended the subscription on its own initiative, so no further edit
/// will ever be reported: the review says so rather than going on offering
/// accepts it can no longer honour.
pub(super) fn on_buf_detached(
    model: &mut Model,
    buf: BufferHandle,
    generation: u64,
) -> Vec<Effect> {
    let target = model.ai_review_open_target;
    model.dirty = true;
    let Some(review) = model.ai_panel_mut().pending_diff.as_mut() else {
        return Vec::new();
    };
    let before = review.presentation_stamp();
    review.note_detached(buf, generation);
    if review.presentation_stamp() == before {
        return Vec::new();
    }
    // Repainted rather than left as it was: every header on screen still
    // offers keys that now answer with a refusal, and the one thing this
    // review can still say is why.
    review.show_effect(false, target).into_iter().collect()
}

/// nvim answered which buffer the proposal's path names (creating a hidden
/// one when none existed); a successful bind answers the attach that
/// follows it. `created` is diagnostic only (see [`crate::msg::RpcCall::LoadHidden`]'s
/// own doc) and plays no part in this fold.
fn on_hidden_buffer_loaded(
    model: &mut Model,
    generation: u64,
    buf: Option<BufferHandle>,
    changedtick: u64,
    (rows, format): (&[Vec<String>], BufFormat),
) -> Vec<Effect> {
    let target = model.ai_review_open_target;
    model.dirty = true;
    let Some(review) = model.ai_panel_mut().pending_diff.as_mut() else {
        return Vec::new();
    };
    let was_binding = review.sync == ReviewSync::Binding && review.generation == generation;
    let read_back = was_binding && review.has_unconfirmed_write();
    let mut effects = review.bind_with_format(generation, buf, changedtick, rows, format);
    if was_binding && !review.lost().is_empty() {
        return super::fleet::closing_reviews(model, lost_changes);
    }
    // a bind that found an unconfirmed last write in the buffer leaves
    // nothing to decide; a review that bound with nothing to decide is
    // shown, and ends on the person's next key
    if read_back && review.sync == ReviewSync::Live && review.is_finished() {
        return super::fleet::closing_reviews(model, finish);
    }
    if review.sync == ReviewSync::Unbindable {
        // The one case inline review cannot serve: nvim gave the path no
        // buffer, so there is nowhere to draw the diff and nothing to
        // write it into. Said once in the transcript and discarded --
        // holding a review that can never be acted on open would leave the
        // user a decision with no way to make it.
        return super::fleet::closing_reviews(model, unbindable);
    }
    // The review comes to the user: the buffer is bound, so this is the
    // moment the file, the decision and the keys that answer it are all in
    // one place.
    effects.extend(review.show_effect(true, target));
    let stale = (was_binding && review.all_stale()).then(|| (review.path.clone(), review.outside));
    take_panel_focus_off(model);
    if let Some((path, outside)) = stale {
        let shown = model.ai_panel().display_proposed(&path, outside);
        effects.extend(model.engine.record_native_notice(
            format!(
                "{shown} changed since the agent proposed this, so none of its changes can be \
                 applied. Reject them (<leader>hx) or leave the review (<leader>hq)"
            ),
            false,
        ));
    }
    effects
}

/// The bind the open review owes, once the engine has started and no
/// replay is running. Every bind goes through here: a review that has just
/// opened, and one whose engine was replaced.
pub(super) fn rebind_owed(model: &mut Model) -> Vec<Effect> {
    // a replay's keys may still be reaching the window a review would show
    // its file in, so the review binds once the replay is done
    if model.reviews_wait_for_engine || model.dvr.has_replay() || model.dvr.draining() {
        return Vec::new();
    }
    model
        .ai_panel_mut()
        .pending_diff
        .as_mut()
        .and_then(DiffReviewState::take_rebind)
        .into_iter()
        .collect()
}

/// Readies the agent reviews and file requests for an engine about to be
/// replaced, returning what that owes the executor, which runs it on the
/// engine being replaced: the open review's decoration, subscription and
/// hold are let go there, and every file request it left unanswered is
/// answered with an error. The open review binds again once the
/// replacement has started and any branch replay is done; a queued or held
/// one has bound nothing yet and binds when it opens.
#[must_use]
pub fn on_engine_replaced(model: &mut Model) -> Vec<Effect> {
    let generation = model.next_hidden_generation();
    model.reviews_wait_for_engine = true;
    let mut effects = Vec::new();
    if let Some(review) = model.ai_panel_mut().pending_diff.as_mut() {
        effects.extend(review.close_effects());
        review.unbind(generation);
        model.dirty = true;
    }
    effects.extend(super::ai_fs::on_engine_replaced(model));
    effects
}

/// Lets a review bind again now that the replacement engine has started.
pub(super) fn note_engine_started(model: &mut Model) {
    model.reviews_wait_for_engine = false;
}

/// A write whose answer was lost: the review says so and binds again, which
/// reads from the buffer whether the write landed.
fn on_buf_write_unconfirmed(model: &mut Model, buf: BufferHandle, generation: u64) -> Vec<Effect> {
    let owns = model
        .ai_panel()
        .pending_diff
        .as_ref()
        .is_some_and(|review| review.write_unconfirmed(buf, generation));
    if !owns {
        return Vec::new();
    }
    let generation = model.next_hidden_generation();
    model.dirty = true;
    let panel = model.ai_panel_mut();
    let Some(review) = panel.pending_diff.as_mut() else {
        return Vec::new();
    };
    let mut effects = review.rebind_here(generation);
    let (path, outside) = (review.path.clone(), review.outside);
    let shown = panel.display_proposed(&path, outside);
    effects.extend(model.engine.record_native_notice(
        format!(
            "The editor did not confirm a change written to {shown}, so the review is reading \
             the file again"
        ),
        false,
    ));
    effects
}

/// Closes a review whose bind found accepted hunks gone from the buffer:
/// an engine that came back without the text they wrote. The hunks left
/// open would sit on rows those hunks shifted.
fn lost_changes(model: &mut Model) -> Vec<Effect> {
    let panel = model.ai_panel_mut();
    let Some(review) = panel.pending_diff.take() else {
        return Vec::new();
    };
    let numbers: Vec<String> = review
        .lost()
        .iter()
        .map(|index| (index + 1).to_string())
        .collect();
    let notice = format!(
        "{} no longer holds the changes accepted from this review (hunk {} of {}), so the \
         review closed. Nothing more was written",
        panel.display_proposed(&review.path, review.outside),
        numbers.join(", "),
        review.hunks.len()
    );
    super::fleet::record_review(model, review.agent(), notice);
    note_accepted(model, &review);
    let mut effects = review.close_effects();
    if review.is_open() {
        effects.push(super::ai::discard(review.agent(), review.request_id));
    }
    effects.extend(super::ai_fs::release_held_writes(model, &review.resolved));
    effects.extend(promote_queued(model));
    effects
}

/// Announces a review nvim could give no buffer for, discards it, and
/// opens whatever was queued behind it.
fn unbindable(model: &mut Model) -> Vec<Effect> {
    let panel = model.ai_panel_mut();
    let Some(review) = panel.pending_diff.take() else {
        return Vec::new();
    };
    let written = if review
        .hunks
        .iter()
        .any(|hunk| hunk.status == HunkStatus::Accepted)
    {
        "Nothing more was written"
    } else {
        "Nothing was written"
    };
    let notice = format!(
        "{} could not be opened: {}. {written}",
        panel.display_proposed(&review.path, review.outside),
        ReviewSync::Unbindable.notice().unwrap_or_default()
    );
    super::fleet::record_review(model, review.agent(), notice);
    note_accepted(model, &review);
    let mut effects: Vec<Effect> = review
        .close_effects()
        .into_iter()
        .chain(Some(super::ai::discard(review.agent(), review.request_id)))
        .collect();
    effects.extend(super::ai_fs::release_held_writes(model, &review.resolved));
    effects.extend(promote_queued(model));
    effects
}

/// Ends the open review: its subscription and hold go, its outcome is
/// recorded, a proposal left undecided is dropped at its agent, and the
/// last review of a tool call's proposals answers that call's open
/// permission request when none had a hunk accepted (see
/// [`reject_permission`]). Writes the agent made to the path meanwhile are
/// then let through, and the queued review opens.
fn finish(model: &mut Model) -> Vec<Effect> {
    let panel = model.ai_panel_mut();
    let Some(review) = panel.pending_diff.take() else {
        return Vec::new();
    };
    let outcome = review.outcome(&panel.cwd, panel.home.as_deref());
    let mut effects = review.close_effects();
    // Abandoned with decisions still owed, so the session forgets the
    // proposal was ever raised: an agent restating the same diff later
    // must reach the person again, and so is not deduplicated against it.
    if review.is_open() {
        effects.push(super::ai::discard(review.agent(), review.request_id));
    }
    super::fleet::record_review(model, review.agent(), outcome);
    model.dirty = true;
    effects.extend(reject_permission(model, &review));
    effects.extend(super::ai_fs::release_held_writes(model, &review.resolved));
    effects.extend(promote_queued(model));
    effects
}

/// Remembers that `review` had a hunk accepted, for the permission answer
/// its tool call's last review gives.
fn note_accepted(model: &mut Model, review: &DiffReviewState) {
    let accepted = review
        .hunks
        .iter()
        .any(|hunk| hunk.status == HunkStatus::Accepted);
    if accepted && !review.tool_call_id.is_empty() {
        model
            .fleet_mut()
            .note_call_accepted(review.agent(), &review.tool_call_id);
    }
}

/// The answer to the open permission request of the tool call `review`
/// came on, once the last review of that call's proposals has closed and
/// none of them had a hunk accepted: the request's reject-once option, or a
/// cancel when it offered none. An accepted hunk answers nothing, since the
/// agent's own write still asks.
fn reject_permission(model: &mut Model, review: &DiffReviewState) -> Vec<Effect> {
    if review.tool_call_id.is_empty() {
        return Vec::new();
    }
    let agent = review.agent();
    note_accepted(model, review);
    if model.reviews_tool_call(agent, &review.tool_call_id) {
        return Vec::new();
    }
    if model
        .fleet_mut()
        .take_call_accepted(agent, &review.tool_call_id)
    {
        return Vec::new();
    }
    let Model {
        fleet, ai_panel, ..
    } = model;
    let Some(prompt) = fleet.conversation_mut(agent, ai_panel).and_then(|panel| {
        panel
            .pending_permission
            .take_if(|prompt| prompt.tool_call_id == review.tool_call_id)
    }) else {
        return Vec::new();
    };
    let outcome = prompt
        .options
        .iter()
        .find(|option| option.kind == PermissionOptionKind::RejectOnce)
        .map_or(PermissionOutcome::Cancelled, |option| {
            PermissionOutcome::Selected {
                option_id: option.option_id.clone(),
            }
        });
    model.dirty = true;
    vec![Effect::AiTo {
        agent,
        command: AiCommand::AnswerPermission {
            request_id: prompt.request_id,
            outcome,
        },
    }]
}

/// Hands the keyboard back to the buffer the review is now drawn in. A
/// panel still holding focus would swallow the very keys the review just
/// installed there.
///
/// Refused while something else in the panel is still holding those keys:
/// an unanswered permission request has an agent's turn blocked behind it,
/// and a review the user can come back to at any time does not outrank a
/// question that is stopping work. The answer path calls this again the
/// moment the question is settled.
pub(super) fn take_panel_focus_off(model: &mut Model) {
    if model.ai_panel().focused && !model.ai_panel().an_owner_holds_the_keys() {
        model.ai_panel_mut().focused = false;
        model.dirty = true;
    }
}

/// nvim applied a write. The tick it produced is what the next write
/// names, so the accept after this one is not a race with the edit event
/// still on its way here.
fn on_buf_write_applied(
    model: &mut Model,
    buf: BufferHandle,
    generation: u64,
    changedtick: u64,
) -> Vec<Effect> {
    let Some(review) = model.ai_panel_mut().pending_diff.as_mut() else {
        return Vec::new();
    };
    review.note_write_applied(buf, generation, changedtick);
    if review.is_finished() {
        return super::fleet::closing_reviews(model, finish);
    }
    Vec::new()
}

/// Folds one hidden-buffer resolve's answer. One counter numbers every
/// resolve this crate issues (see `Model::next_hidden_generation`), so
/// exactly one of the two owners ever claims a given reply: the agent's
/// filesystem requests answer first and hand the message on untouched
/// when the generation is not one of theirs.
pub(super) fn on_load_answer(model: &mut Model, msg: Msg) -> Vec<Effect> {
    let Msg::HiddenBufferLoaded {
        generation,
        buf,
        changedtick,
        rows,
        format,
        ..
    } = msg
    else {
        return Vec::new();
    };
    super::ai_fs::on_hidden_buffer_loaded(model, generation, buf, changedtick).unwrap_or_else(
        || on_hidden_buffer_loaded(model, generation, buf, changedtick, (&rows, format)),
    )
}

/// Folds nvim's answer to a review's write: applied, refused, or lost.
pub(super) fn on_buf_write_answer(model: &mut Model, msg: Msg) -> Vec<Effect> {
    match msg {
        Msg::BufWriteRefused { buf, generation } => on_buf_write_refused(model, buf, generation),
        Msg::BufWriteUnconfirmed { buf, generation } => {
            on_buf_write_unconfirmed(model, buf, generation)
        }
        Msg::BufWriteApplied {
            buf,
            generation,
            changedtick,
        } => on_buf_write_applied(model, buf, generation, changedtick),
        _ => Vec::new(),
    }
}

/// nvim refused a write because the buffer had moved past the tick the
/// review named. Nothing was written, so the hunks that write claimed go
/// back to being decisions the user owes.
fn on_buf_write_refused(model: &mut Model, buf: BufferHandle, generation: u64) -> Vec<Effect> {
    let target = model.ai_review_open_target;
    model.dirty = true;
    let Some(review) = model.ai_panel_mut().pending_diff.as_mut() else {
        return Vec::new();
    };
    let before = review.presentation_stamp();
    review.note_write_refused(buf, generation);
    if review.is_finished() {
        return super::fleet::closing_reviews(model, finish);
    }
    if review.presentation_stamp() == before {
        return Vec::new();
    }
    // Hunks that were painted as decided are decisions the user owes
    // again, so the buffer has to show them again.
    review.show_effect(false, target).into_iter().collect()
}

/// One `Msg::FeatureInvoke { feature: "review", verb }`.
///
/// A refusal is answered here, through the same dispatch every verb goes
/// through, rather than by the verb simply not being offered: the state is
/// what refuses, and a future affordance that wanted an "accept anyway"
/// would have to change that refusal rather than route around this arm.
/// Every verb that can refuse says so out loud -- a verb the user reached
/// for through a key the header was offering, answered with an identical
/// screen and nothing else, reads as view having dropped the keystroke.
///
/// A verb naming no review is inert: every key that produces one is
/// installed on the reviewed buffer and removed with it, so the only way to
/// reach that case is `:View review accept` typed with nothing under
/// review, where nothing happening is the honest answer.
///
/// A verb the review does not know is different, and is answered: `:View
/// review <Tab>` offers these words, so a typo in one of them is a user
/// asking for something view advertised. The notice costs the repaint that
/// puts it on screen -- a line recorded without one waits for an unrelated
/// event to show it -- and changes nothing else: no review state, no
/// status, no cursor, because there is nothing about the review it could
/// have changed.
pub(super) fn review_verb(model: &mut Model, verb: &str) -> Vec<Effect> {
    super::fleet::closing_reviews(model, |model| decide(model, verb))
}

/// [`review_verb`] for a review that may end on it.
fn decide(model: &mut Model, verb: &str) -> Vec<Effect> {
    if !VERBS.contains(&verb) {
        model.dirty = true;
        return model
            .engine
            .record_native_notice(crate::native::mappings::feature_usage("review"), false);
    }
    let target = model.ai_review_open_target;
    if model.ai_panel().pending_diff.is_none() {
        model.dirty = true;
        return model
            .engine
            .record_native_notice("No review is open.".to_owned(), false);
    }
    let panel = model.ai_panel_mut();
    let Some(review) = panel.pending_diff.as_mut() else {
        return Vec::new();
    };
    let index = review.cursor;
    // True for the verbs that move the user rather than change a status:
    // the cursor goes where the review says, so the show that follows has
    // to take the cursor with it.
    let mut navigated = false;
    let decided = match verb {
        ACCEPT => review.accept(index),
        ACCEPT_ALL => review.accept_all(),
        REJECT => review.reject(index).map(|()| Vec::new()),
        REJECT_ALL => review.reject_all().map(|()| Vec::new()),
        REDIFF => review.re_diff(index).map(|()| Vec::new()),
        NEXT => {
            review.next_hunk();
            navigated = true;
            Ok(Vec::new())
        }
        PREV => {
            review.prev_hunk();
            navigated = true;
            Ok(Vec::new())
        }
        LEAVE => {
            review.leaving = true;
            let finished = review.is_finished();
            model.dirty = true;
            // a write still on the wire is answered first, so the outcome
            // line says what reached the buffer
            if finished {
                return finish(model);
            }
            return Vec::new();
        }
        // unreachable: `VERBS` is checked above, and this match answers
        // every word in it
        _ => return Vec::new(),
    };
    // Every verb answers, one way or the other: a refusal is carried out
    // of the match rather than dropped, because the key that produced it
    // was on screen a moment ago and an identical repaint is not an answer
    // to it.
    let (mut effects, refusal) = match decided {
        Ok(effects) => (effects, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    model.dirty = true;
    // The cursor follows the work: once the hunk it names is decided,
    // there is nothing left to act on there and the next decision should
    // already be on screen.
    if let Some(review) = model.ai_panel_mut().pending_diff.as_mut() {
        if review
            .hunks
            .get(review.cursor)
            .is_some_and(|hunk| !hunk.status.is_open())
        {
            review.next_hunk();
        }
    }
    // A review with nothing left to decide ends itself, subscription and
    // all: every further edit in that buffer would otherwise be reported
    // to a review that has no hunk left to rebase, one message per
    // keystroke for no decision.
    if model
        .ai_panel()
        .pending_diff
        .as_ref()
        .is_some_and(DiffReviewState::is_finished)
    {
        effects.extend(finish(model));
    } else if let Some(review) = model.ai_panel().pending_diff.as_ref() {
        // Still open, so what is drawn in the buffer no longer matches
        // what the review holds. `focus` follows the gesture: a jump is
        // the user asking to be taken to the next decision, a decision is
        // not, and repainting under a reader who has scrolled elsewhere
        // must not move them.
        effects.extend(review.show_effect(navigated, target));
        if navigated {
            take_panel_focus_off(model);
        }
    }
    // The notice joins the effects rather than replacing them: the block
    // above can have produced the detach that ends a review with nothing
    // left to decide, and dropping it here would leave nvim reporting
    // every keystroke in that buffer to a review that is gone.
    if let Some(why) = refusal {
        let notice =
            crate::native::ai_panel::respell_review_keys(&refusal_notice(why), &model.review_keys);
        effects.extend(model.engine.record_native_notice(notice, false));
    }
    effects
}

/// Accept the hunk the review's cursor is on.
pub(super) const ACCEPT: &str = "accept";
/// Accept every hunk still fresh, as one write.
pub(super) const ACCEPT_ALL: &str = "accept_all";
/// Decline the hunk the review's cursor is on.
pub(super) const REJECT: &str = "reject";
/// Decline every hunk still open.
pub(super) const REJECT_ALL: &str = "reject_all";
/// Re-anchor the cursor's hunk against the text the buffer now holds.
pub(super) const REDIFF: &str = "rediff";
/// Move to the next hunk still awaiting a decision.
pub(super) const NEXT: &str = "next";
/// Move to the previous one.
pub(super) const PREV: &str = "prev";
/// Close the review, deciding nothing further.
pub(super) const LEAVE: &str = "leave";

/// Every verb this dispatch answers, in the order `:View review <Tab>`
/// offers them. The list a word is checked against before any state is
/// touched, so an unknown one is told so rather than silently doing
/// nothing.
pub(super) const VERBS: [&str; 8] = [
    ACCEPT, ACCEPT_ALL, REJECT, REJECT_ALL, REDIFF, NEXT, PREV, LEAVE,
];

/// Opens the proposal that was waiting behind the review that just ended,
/// if there is one, and says in the transcript that it has the floor now.
///
/// A queued proposal opens here rather than when it arrived, and binds
/// through [`rebind_owed`]: nothing is subscribed to a buffer whose review
/// is not the one on screen. It
/// announces itself because the review it was waiting behind has just
/// disappeared out of the buffer the user was looking at, and the next one
/// decorates a different file -- without a line saying so, the jump reads
/// as view having moved the cursor for no reason.
fn promote_queued(model: &mut Model) -> Vec<Effect> {
    let panel = model.ai_panel_mut();
    if panel.pending_diff.is_some() {
        return Vec::new();
    }
    let Some(queued) = panel.pending_diff_next.take() else {
        return Vec::new();
    };
    let shown = panel.display_proposed(&queued.path, queued.outside);
    let agent = queued.agent();
    panel.pending_diff = Some(queued.waiting());
    super::fleet::record_review(model, agent, format!("now reviewing {shown}"));
    model.dirty = true;
    Vec::new()
}

/// What the user is told when a verb is refused. Names the state that
/// refused it and the way forward, never just "cannot".
///
/// One formatter for every verb's refusal, on the same reasoning
/// [`crate::native::ai_panel::Refusal`] is one enum: two refusals worded as
/// if they were the same fact is how a user comes to press a key twice.
fn refusal_notice(why: Refusal) -> String {
    match why {
        Refusal::NotLive => "This review's buffer can no longer be written. Re-open the review.",
        Refusal::NotFresh => {
            "That hunk is not fresh. Re-diff it (<leader>hR) or reject it (<leader>hx) first."
        }
        Refusal::NothingFresh => {
            "No hunk here is fresh. Re-diff (<leader>hR) or reject (<leader>hx) what the \
             buffer moved under."
        }
        Refusal::NotOpen => "That hunk is decided already. ]c moves to the next one still open.",
        Refusal::NotStale => "That hunk is not stale, so there is nothing to re-diff.",
        Refusal::AnchorLost => {
            "Your own edits took this hunk's anchor with them. Reject it (<leader>hx) or \
             leave the review (<leader>hq)."
        }
    }
    .to_string()
}
