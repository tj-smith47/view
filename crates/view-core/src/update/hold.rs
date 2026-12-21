//! Input against the hold the submit hold keeps: what a key, click or paste
//! does while one stands, and the release of what it kept.

use super::supervision::{note_supervision_choice, restarts_at_standing_wedge};
use super::{dvr, route, update, update_one};
use crate::model::Model;
use crate::msg::{Effect, Key, Msg, RpcCall};
use crate::native::submit_hold::replace::restart_under_way;

pub(super) fn update_input(model: &mut Model, msg: Msg) -> Vec<Effect> {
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
    // the restart key at a standing wedge asks view for a restart and no
    // editor reads it, so it asks once and is spent behind a restart
    // already under way
    if let Msg::Key(Key { notation }) = &msg {
        if model.submit_hold.holds_replacement() && restarts_at_standing_wedge(model, notation) {
            if !restart_under_way(model) {
                effects.extend(note_supervision_choice(model, notation));
            }
            return effects;
        }
    }
    // a key at a question of view's own whose box was painted was typed by
    // someone who read it, so the hold standing ends ahead of it, and what
    // the hold kept reaches the question as input it lets go. A replacement
    // hold stands, since what it kept belongs to the editor that follows
    // and an answer that reaches the editor would go to the one closing
    let answers = !replayed
        && !model.submit_hold.releasing
        && matches!(msg, Msg::Key(_) | Msg::Paste(_))
        && model.submit_hold.is_holding()
        && !model.submit_hold.holds_replacement()
        && route::meets_a_painted_view_question(model);
    if answers {
        let held = model.submit_hold.end_for_painted_question();
        effects.extend(route_released(model, held, Vec::new()));
    }
    let msg = if answers {
        msg
    } else {
        let Some(msg) = model.submit_hold.hold(msg, replayed) else {
            return effects;
        };
        msg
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
    let (held, effects) = crate::native::submit_hold::replace::take_released(model);
    route_released(model, held, effects)
}

/// Routes `held`, input a hold that ended kept, behind `effects` and the
/// holds [`release_held`] arms.
fn route_released(model: &mut Model, held: Vec<Msg>, mut effects: Vec<Effect>) -> Vec<Effect> {
    effects.extend(crate::native::submit_hold::hold_for_window(model));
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
