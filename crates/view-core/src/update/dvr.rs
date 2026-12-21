//! The session DVR's `:View dvr` verbs and the keys the scrub answers while
//! the screen shows a recorded frame.

use crate::model::{unsaved_files, unsaved_without_swap, Model, OverlayKind};
use crate::msg::{Effect, Msg, RpcCall};
use crate::native::dvr::{
    BranchRefusal, DvrIoReply, Elapsed, ExportRefusal, ScrubStep, StartupPrompt, DRAIN_BOUND,
    REPLAY_ANSWER_BOUND,
};
use crate::native::prompt::PromptState;

/// What `:View dvr` answers while recording is off.
const OFF: &str = "The DVR is off. Set [dvr] enabled = true in view.toml.";

/// What `:View dvr scrub` answers before the first frame is recorded.
const EMPTY: &str = "DVR has recorded no frame yet.";

/// What a branch answers when the editor reads its input from a pipe,
/// which a replacement cannot read again.
const BRANCH_PIPED: &str = "DVR cannot branch while the editor reads piped input.";

/// What `:View dvr play` answers with no path.
const PLAY_NO_PATH: &str =
    "DVR play needs a clip. Name it after the command (:View dvr play PATH).";

/// What the input log says once it fills, since a branch replays the log
/// and so cannot start from a frame painted after it stopped.
const LOG_FULL: &str =
    "The DVR input log is full, so a branch reaches no later frame. Raise [dvr] max_mb.";

/// Every key the scrub answers, and what it does. `docs/keymaps.md`
/// carries the rendered table. Test-only: the scrub matches on the keys
/// themselves.
#[cfg(test)]
pub(crate) const DVR_KEYS: [(&str, &str); 10] = [
    ("h", "one frame back"),
    ("l", "one frame forward"),
    ("H", "one second back"),
    ("L", "one second forward"),
    ("g", "the oldest frame kept"),
    ("G", "the newest frame"),
    ("q", "back to the live screen"),
    ("<Esc>", "back to the live screen"),
    (
        "b",
        "the editor replaced by one brought to this frame, after a confirm",
    ),
    ("e", "the recording written to a clip file, then live"),
];

/// Answers `:View dvr <verb>`.
pub(super) fn invoke(model: &mut Model, verb: &str) -> Vec<Effect> {
    model.dirty = true;
    if !model.dvr.is_recording() {
        return model.engine.record_native_notice(OFF.to_string(), false);
    }
    // the path is every byte after the first blank run, as typed
    let (word, path) = verb.split_once(char::is_whitespace).unwrap_or((verb, ""));
    model.dvr.mark_invoke();
    match word {
        "scrub" if !model.dvr.open_scrub() => {
            model.engine.record_native_notice(EMPTY.to_string(), false)
        }
        "scrub" => Vec::new(),
        "close" => {
            model.dvr.close_scrub();
            Vec::new()
        }
        "export" => export(model, path.trim_start()),
        "play" => play(model, path.trim_start()),
        _ => model.engine.record_native_notice(
            super::invoke::feature_invoke_notice("dvr", verb, false),
            false,
        ),
    }
}

/// Queues a read of the clip at `path`, which opens in the scrub once read,
/// closing the clip shown. Refused while another clip is being read.
fn play(model: &mut Model, path: &str) -> Vec<Effect> {
    if path.is_empty() {
        return model
            .engine
            .record_native_notice(PLAY_NO_PATH.to_owned(), false);
    }
    if let Some(loading) = model.dvr.loading() {
        let text = format!("DVR play is busy: {loading} is still being read.");
        return model.engine.record_native_notice(text, false);
    }
    // the loop frees the shown clip before the next read starts, so the
    // recording and one clip are the most it holds
    if model.dvr.clip().is_some() {
        model.dvr.close_scrub();
    }
    model.dvr.request_play(path.to_owned());
    Vec::new()
}

/// Closes a clip with the notice that `verb` does not run in one. `None`
/// when no clip is shown.
fn refuse_in_clip(model: &mut Model, verb: &str) -> Option<Vec<Effect>> {
    model.dvr.clip()?;
    model.dvr.close_scrub();
    model.dirty = true;
    let text = format!("DVR {verb} is not available in a clip.");
    Some(model.engine.record_native_notice(text, false))
}

/// Closes the scrub and queues an export to `path`, or to a derived path
/// when it is empty.
fn export(model: &mut Model, path: &str) -> Vec<Effect> {
    if let Some(refused) = refuse_in_clip(model, "export") {
        return refused;
    }
    model.dvr.close_scrub();
    model.dirty = true;
    let path = (!path.is_empty()).then(|| path.to_owned());
    if model.dvr.request_export(path) {
        return Vec::new();
    }
    on_io(model, &DvrIoReply::Refused(ExportRefusal::NoFrame))
}

/// Asks to branch from frame `at`, the frame the scrub shows, which stays
/// on screen under the confirm raised once the disk check answers. A
/// refusal closes the scrub with a notice saying why that frame cannot be
/// reproduced.
fn branch(model: &mut Model, at: u64) -> Vec<Effect> {
    if let Some(refused) = refuse_in_clip(model, "branch") {
        return refused;
    }
    model.dirty = true;
    if model.stdin_relay {
        model.dvr.close_scrub();
        return model
            .engine
            .record_native_notice(BRANCH_PIPED.to_owned(), false);
    }
    let Err(refusal) = model.dvr.ask_branch(at) else {
        return Vec::new();
    };
    model.dvr.close_scrub();
    let text = match refusal {
        BranchRefusal::Dead => format!(
            "DVR cannot branch from frame {at}: a later branch left it \
             behind."
        ),
        BranchRefusal::PastLog(full) => format!(
            "DVR cannot branch from frame {at}: the input log filled at \
             frame {full}. Raise [dvr] max_mb."
        ),
    };
    model.engine.record_native_notice(text, false)
}

/// Logs `msg`, and tells the person once when the log fills on it.
pub(super) fn record(model: &mut Model, msg: &Msg) -> Vec<Effect> {
    let was_full = model.dvr.overflowed_at().is_some();
    model.dvr.record(msg);
    if was_full || model.dvr.overflowed_at().is_none() {
        return Vec::new();
    }
    model
        .engine
        .record_native_notice(LOG_FULL.to_owned(), false)
}

/// Raises the confirm a pending branch waits on, or the notice a reply
/// from the DVR's file work carries.
pub(super) fn on_io(model: &mut Model, reply: &DvrIoReply) -> Vec<Effect> {
    match reply {
        DvrIoReply::ClipLoaded { path, left_out } => {
            model.dvr.open_clip(path.clone(), *left_out);
            model.dirty = true;
        }
        DvrIoReply::Failed { verb: "play", .. } => model.dvr.end_load(),
        _ => {}
    }
    if let DvrIoReply::DiskChecked {
        changed,
        unverifiable,
    } = reply
    {
        if let Some(at) = model.dvr.take_asked() {
            let unsaved = unsaved_files(&model.buffers);
            let mut state = PromptState::dvr_branch_prompt(
                at,
                &unsaved,
                changed,
                model.dvr.restarts_before(at),
                *unverifiable,
            );
            // a remote engine's swap files are out of view's reach, so a
            // branch that fails has nothing to offer back
            if model.remote.is_some() && !unsaved.is_empty() {
                state.add_sentence("If the branch fails, the unsaved text is lost.");
            } else {
                for path in unsaved_without_swap(&model.buffers) {
                    state.add_sentence(&format!(
                        "{path} has no swap file: its unsaved text is lost if the branch fails."
                    ));
                }
            }
            for sentence in agent_waits(model) {
                state.add_sentence(sentence);
            }
            // beneath a prompt the engine waits on, which keeps its answer
            // and is the question the live screen has to show
            if let Some(OverlayKind::Prompt(_)) = model.focused_overlay().map(|ov| &ov.kind) {
                model.dvr.close_scrub();
                model.insert_overlay_beneath_top(state.overlay_box(), OverlayKind::Prompt(state));
            } else {
                model.push_overlay(state.overlay_box(), OverlayKind::Prompt(state));
            }
            model.dirty = true;
            return Vec::new();
        }
    }
    let Some(text) = reply.notice() else {
        return Vec::new();
    };
    model.dirty = true;
    model.engine.record_native_notice(text, false)
}

/// What the branch confirm says of the agent, which a branch leaves
/// running: a turn in flight and a request waiting on the person.
fn agent_waits(model: &Model) -> Vec<&'static str> {
    let panel = model.ai_panel();
    [
        (
            panel.turn_in_flight,
            "The agent's turn in flight keeps running.",
        ),
        (
            panel.pending_permission.is_some(),
            "The agent's permission request stays waiting.",
        ),
        (
            panel.pending_diff.is_some(),
            "The agent's proposed change stays waiting for review.",
        ),
    ]
    .into_iter()
    .filter_map(|(waits, sentence)| waits.then_some(sentence))
    .collect()
}

/// What the first review, DVR or agent list verb dropped while a replay
/// drains says.
pub(super) const DRAIN_NOTICE: &str =
    "Review and DVR commands, new agents and switching agents do nothing until the branch's replay finishes. Press it again after.";

/// The opening of [`MEDIA_DRAIN_NOTICE`], which keeps one of them standing.
pub(super) const MEDIA_DRAIN_FAMILY: &str = "The branch's replay has not finished, so the media";

/// What media opened while a branch's replay drains says.
pub(super) const MEDIA_DRAIN_NOTICE: &str =
    "The branch's replay has not finished, so the media you opened was not played. Open it again after.";

/// What a replay whose answer has not come within its bound says.
pub(super) const UNANSWERED_NOTICE: &str =
    "The branch's replay has not finished; review and DVR commands, new agents and switching agents do nothing until it has.";

/// Refuses a command that would change what the replay is redrawing,
/// saying [`DRAIN_NOTICE`] once per drain.
pub(super) fn refuse_while_draining(model: &mut Model) -> Vec<Effect> {
    if !model.dvr.first_drop() {
        return Vec::new();
    }
    model.dirty = true;
    model
        .engine
        .record_native_notice(DRAIN_NOTICE.to_owned(), false)
}

/// What a replacement that has not settled within its bound says.
pub(super) const START_NOTICE: &str =
    "The new editor is slow to start; the branch's replay runs once it has.";

/// What a replacement that has not settled within its ceiling says.
pub(super) const ABANDON_NOTICE: &str =
    "The branch could not be replayed: the new editor never finished starting, and is left as it started.";

/// What `<C-c>` while a branch's fresh editor starts says.
pub(super) const DROP_NOTICE: &str =
    "The branch's replay was dropped; the new editor is left as it started.";

/// What a replacement whose startup stopped at a `kind` of prompt the
/// launch's did not says, naming the `keys` typed and the `others`, pastes
/// and clicks, made meanwhile.
fn prompt_notice(kind: &str, keys: usize, others: usize) -> String {
    let typed = match keys {
        0 => None,
        1 => Some("the key typed meanwhile".to_owned()),
        n => Some(format!("the {n} keys typed meanwhile")),
    };
    let made = match others {
        0 => None,
        1 => Some("the paste or click made meanwhile".to_owned()),
        n => Some(format!("the {n} pastes and clicks made meanwhile")),
    };
    let keys = match (typed, made) {
        (None, None) => String::new(),
        (Some(one), None) | (None, Some(one)) => format!("; {one} was not sent"),
        (Some(typed), Some(made)) => format!("; {typed} and {made} were not sent"),
    };
    let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!(
        "The branch could not be replayed: the new editor stopped at {article} {kind} prompt \
         while starting, which the recording does not answer, and is left there for you to answer{keys}."
    )
}

/// Notes nvim's answer to the replay's flush `generation`. The frame that
/// ends a drain paints the live screen.
pub(super) fn on_flushed(model: &mut Model, generation: u64) -> Vec<Effect> {
    let draining = model.dvr.draining();
    model.dvr.note_flushed(generation);
    model.dirty |= draining && !model.dvr.draining();
    Vec::new()
}

/// Drops a waiting replay when the replacement's startup stopped at a
/// `kind` of prompt the launch's did not, saying so, and lets the replay
/// answer it when the launch's did.
pub(super) fn on_startup_prompt(model: &mut Model, generation: u64, kind: &str) -> Vec<Effect> {
    match model.dvr.note_startup_prompt(generation, kind) {
        StartupPrompt::Ignored | StartupPrompt::Answered => Vec::new(),
        StartupPrompt::Abandoned { keys, others } => {
            let notice = prompt_notice(kind, keys, others);
            let mut effects = slow(model, &notice);
            effects.extend(close_dropped(model));
            effects
        }
    }
}

/// Asks the drain's flush again when its newest bound `generation`
/// elapsed unanswered, saying so once per drain. The flush and its bound
/// go out behind the message, from [`flush_behind`]. A flush whose
/// callback nvim has not started asks first whether nvim is blocked on a
/// prompt, and waits another bound. A replacement's start bound says the
/// editor is slow to start while the replay waits on, and the ceiling on
/// its settle abandons the replay.
pub(super) fn on_unanswered(model: &mut Model, generation: u64) -> Vec<Effect> {
    match model.dvr.note_unanswered(generation) {
        Elapsed::Nothing | Elapsed::Slow(false) | Elapsed::SlowStart(false) => Vec::new(),
        Elapsed::HoldOver => {
            model.dirty = true;
            Vec::new()
        }
        Elapsed::AskBlocking(generation) => vec![
            Effect::Rpc(RpcCall::ReplayBlocking { generation }),
            Effect::ScheduleReplayBound {
                after: REPLAY_ANSWER_BOUND,
                generation,
            },
        ],
        Elapsed::SlowStart(true) => slow(model, START_NOTICE),
        Elapsed::Abandoned => {
            let mut effects = slow(model, ABANDON_NOTICE);
            effects.extend(close_dropped(model));
            effects
        }
        Elapsed::Slow(true) => slow(model, UNANSWERED_NOTICE),
    }
}

/// Arms the start bound of a replacement whose settle `generation` has
/// started running.
pub(super) fn on_settle_started(model: &mut Model, generation: u64) -> Vec<Effect> {
    let after = model.dvr.start_bound_after();
    model
        .dvr
        .note_settle_started(generation)
        .map(|generation| Effect::ScheduleReplayBound { after, generation })
        .into_iter()
        .collect()
}

/// Says the replay has not finished when nvim answered that it was
/// `blocking` on a prompt while flush `generation` waited for its callback.
pub(super) fn on_blocking(model: &mut Model, generation: u64, blocking: bool) -> Vec<Effect> {
    if !model.dvr.note_blocking(generation, blocking) {
        return Vec::new();
    }
    slow(model, UNANSWERED_NOTICE)
}

/// The resize a staged replay would have closed on, once it is dropped: the
/// replacement may have attached at the size the terminal had when it was
/// spawned. One still to attach is attached at the terminal's size.
fn close_dropped(model: &Model) -> Option<Effect> {
    if model.awaits_attach() {
        return None;
    }
    let (width, height) = model.grid_target();
    Some(Effect::Rpc(RpcCall::TryResize { width, height }))
}

/// Raises `notice`, which says the branch is slow or was not replayed.
fn slow(model: &mut Model, notice: &str) -> Vec<Effect> {
    model.dirty = true;
    model.engine.record_native_notice(notice.to_owned(), false)
}

/// Re-arms the drain's bound from the moment nvim started the callback of
/// flush `generation`, since the inputs ahead of it run for as long as
/// they take.
pub(super) fn on_ran(model: &mut Model, generation: u64) -> Vec<Effect> {
    model
        .dvr
        .note_ran(generation)
        .map(|generation| Effect::ScheduleReplayBound {
            after: REPLAY_ANSWER_BOUND,
            generation,
        })
        .into_iter()
        .collect()
}

/// Notes that the engine settled `after` its settle started, `capped` when its
/// wait on a language server reached the cap, and the prompt its startup
/// stopped at, if any.
pub(super) fn on_settled(
    model: &mut Model,
    after: std::time::Duration,
    capped: bool,
    prompted: Option<String>,
) -> Vec<Effect> {
    model.dvr.note_settled_after(after, capped, prompted);
    Vec::new()
}

/// Takes the attach an engine owes, and asks the attached engine to say
/// when it has settled: a replacement a staged replay waits on, with the
/// bound on that wait, and the launch, whose time to settle sizes that
/// bound. Empty once the attach was taken.
pub(super) fn take_attach(model: &mut Model) -> Vec<Effect> {
    let Some(attach) = model.takes_attach() else {
        return Vec::new();
    };
    let mut effects = vec![Effect::Rpc(attach)];
    effects.extend(model.dvr.settle_attached());
    effects
}

/// Runs `fold`, the fold of one message, and puts the one flush it owes,
/// while a replay drains, behind every input it sent, with the bound on
/// its answer. A flush an inner fold asked for is dropped, since only the
/// newest one's answer ends the drain.
pub(super) fn flush_behind(
    model: &mut Model,
    fold: impl FnOnce(&mut Model) -> Vec<Effect>,
) -> Vec<Effect> {
    let asked = model.dvr.flush();
    let mut effects = fold(model);
    if model.dvr.flush() == asked {
        return effects;
    }
    effects.retain(|effect| {
        !matches!(
            effect,
            Effect::Rpc(RpcCall::FlushReplay { .. }) | Effect::ScheduleReplayBound { .. }
        )
    });
    if let Some(generation) = model.dvr.flush() {
        effects.push(Effect::Rpc(RpcCall::FlushReplay {
            generation,
            settle: None,
        }));
        effects.push(Effect::ScheduleReplayBound {
            after: REPLAY_ANSWER_BOUND,
            generation,
        });
    }
    if let Some(generation) = model.dvr.arm_deadline() {
        effects.push(Effect::ScheduleReplayBound {
            after: DRAIN_BOUND,
            generation,
        });
    }
    effects
}

/// Runs `fold`, the fold of one input, keeping every effect that reaches
/// the agent from leaving it while a `replayed` input, or one folded inside
/// it, is folded.
pub(super) fn fold_replayed(
    model: &mut Model,
    replayed: bool,
    fold: impl FnOnce(&mut Model) -> Vec<Effect>,
) -> Vec<Effect> {
    let replaying = replayed || model.dvr.replaying();
    let outer = model.dvr.set_replaying(replaying);
    let mut effects = fold(model);
    // the agent outlives a branch, so a recorded prompt or answer replayed
    // into it would be sent again, now
    if replaying {
        effects.retain(|effect| {
            !matches!(
                effect,
                Effect::AiTo { .. } | Effect::AiSubmitTo { .. } | Effect::AiTrustSet { .. }
            )
        });
    }
    model.dvr.set_replaying(outer);
    effects
}

/// Closes every view overlay and drops any held keys but those held for
/// the editor replacing this one, returning what each close owes the
/// executor. A replayed launch reaches the frame from a screen with none of
/// them open.
pub(super) fn close_view_surfaces(model: &mut Model) -> Vec<Effect> {
    model.submit_hold.drop_held_unless_replacing();
    let _ = model.submit_hold.take_deferred();
    let mut effects = Vec::new();
    if model.close_tree() {
        effects.push(Effect::TreeClose);
    }
    // a windowed viewer, media tile or browser takes no keyboard, so the
    // pops below would leave it on the stack
    model.close_image_viewer();
    effects.extend(super::media::close_media_state(model));
    effects.extend(super::browser::close_browser_state(model));
    while let Some(overlay) = model.pop_focused_overlay() {
        if let OverlayKind::Picker(p) = &overlay.kind {
            effects.extend(super::picker_far::close(p.source()));
        }
    }
    model.dirty = true;
    effects
}

/// Takes every key, paste and click while the scrub is open, so none
/// reaches the engine, and holds each one once a branch is confirmed or
/// while input is owed behind it, to follow the replay. `None` on the
/// live screen with nothing owed, for a key while the branch confirm
/// answers keys over the frame it names, and for any other message.
pub(super) fn scrub_input(model: &mut Model, msg: &Msg) -> Option<Vec<Effect>> {
    let input = matches!(msg, Msg::Key(_) | Msg::Paste(_) | Msg::Mouse(_));
    let Some(shown) = model.dvr.scrub_frame() else {
        // the replacement runs its typeahead after `VimEnter`, so input
        // sent now would run ahead of the replay and the input held behind it
        return (input && model.dvr.owes_input()).then(|| hold(model, msg));
    };
    match msg {
        Msg::Key(_) if model.branch_confirm_focused() => None,
        _ if input && model.dvr.is_branching() => Some(hold(model, msg)),
        Msg::Key(key) => Some(scrub_key(model, &key.notation, shown)),
        Msg::Paste(_) | Msg::Mouse(_) => Some(Vec::new()),
        _ => None,
    }
}

/// Holds `msg`, input folded while a branch is started, to follow its
/// replay, or drops that replay on `<C-c>`, saying so.
fn hold(model: &mut Model, msg: &Msg) -> Vec<Effect> {
    let interrupt = matches!(msg, Msg::Key(key) if key.notation == "<C-c>");
    let staged = model.dvr.has_replay();
    if interrupt && model.dvr.drop_replay() {
        let mut effects = slow(model, DROP_NOTICE);
        if staged {
            effects.extend(close_dropped(model));
        }
        return effects;
    }
    model.dvr.hold_live(msg.clone());
    // the bar counts the queued input once the hold on paint has passed
    model.dirty = true;
    Vec::new()
}

/// Moves the scrub cursor off frame `shown`, closes the scrub, exports the
/// recording or branches from `shown`. `<C-z>` suspends view with the
/// scrub open. Any other key does nothing, and while a branch waits on its
/// disk check only closing acts.
fn scrub_key(model: &mut Model, notation: &str, shown: u64) -> Vec<Effect> {
    if notation == super::route::SUSPEND_KEY {
        return super::route::suspend(model);
    }
    if model.dvr.is_asking() && !matches!(notation, "q" | "<Esc>") {
        return Vec::new();
    }
    let step = match notation {
        "h" => ScrubStep::Frames(-1),
        "l" => ScrubStep::Frames(1),
        "H" => ScrubStep::Seconds(-1),
        "L" => ScrubStep::Seconds(1),
        "g" => ScrubStep::Oldest,
        "G" => ScrubStep::Newest,
        "e" => return export(model, ""),
        "b" => return branch(model, shown),
        "q" | "<Esc>" => {
            model.dvr.close_scrub();
            model.dirty = true;
            return Vec::new();
        }
        _ => return Vec::new(),
    };
    model.dvr.step(step);
    model.dirty = true;
    Vec::new()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::time::Duration;

    use crate::events::UiEvent;
    use crate::msg::{Key, MouseInput};
    use crate::native::dvr::{BranchPhase, DvrRequest, Marker, BUSY_BOUND_CEILING, HOLD_BOUND};
    use crate::update::update;

    fn key(notation: &str) -> Msg {
        Msg::Key(Key {
            notation: notation.to_owned(),
        })
    }

    fn invoke_msg(verb: &str) -> Msg {
        Msg::FeatureInvoke {
            generation: None,
            feature: "dvr".to_owned(),
            verb: verb.to_owned(),
        }
    }

    fn recorded() -> Model {
        let mut m = Model::with_term_size(80, 24);
        m.engine.mode.current = "normal".to_owned();
        m.dvr.enable(1 << 20);
        m.dvr.note_frame(9, 2);
        m
    }

    fn reaches_engine(effects: &[Effect]) -> bool {
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. })))
    }

    #[test]
    fn scrub_opens_on_the_newest_frame_and_steps_through_the_ring() {
        let mut m = recorded();
        let _ = update(&mut m, invoke_msg("scrub"));
        assert_eq!(m.dvr.scrub_frame(), Some(9));
        assert_eq!(m.dvr.markers(), [(9, Marker::Invoke)]);
        for k in ["h", "h", "H", "L", "g", "l", "G"] {
            let _ = update(&mut m, key(k));
        }
        let steps: Vec<_> = std::iter::from_fn(|| m.dvr.take_step()).collect();
        assert_eq!(
            steps,
            [
                ScrubStep::Newest,
                ScrubStep::Frames(-2),
                ScrubStep::Seconds(0),
                ScrubStep::Oldest,
                ScrubStep::Frames(1),
                ScrubStep::Newest,
            ]
        );
        m.dvr.show(4);
        assert_eq!(m.dvr.scrub_frame(), Some(4));
    }

    #[test]
    fn scrub_keys_never_reach_the_engine() {
        let mut m = recorded();
        let before = m.dvr.inputs().count();
        let _ = update(&mut m, invoke_msg("scrub"));
        let mut effects = Vec::new();
        for k in ["h", "i", "x", ":", "<CR>", " ", "f", "f", "<C-w>"] {
            effects.extend(update(&mut m, key(k)));
        }
        effects.extend(update(&mut m, Msg::Paste("text".to_owned())));
        effects.extend(update(
            &mut m,
            Msg::Mouse(MouseInput {
                button: "left".to_owned(),
                action: "press".to_owned(),
                modifier: String::new(),
                row: 1,
                col: 1,
            }),
        ));
        assert!(effects.is_empty(), "{effects:?}");
        assert_eq!(
            m.dvr.inputs().count(),
            before,
            "no swallowed input is logged"
        );
        assert!(m.dvr.scrub_frame().is_some());
        let _ = update(&mut m, key("q"));
        assert!(reaches_engine(&update(&mut m, key("j"))));
    }

    #[test]
    fn closing_scrub_repaints_the_live_screen_in_full() {
        for close in [key("q"), key("<Esc>")] {
            let mut m = recorded();
            let _ = update(&mut m, invoke_msg("scrub"));
            m.dirty = false;
            let _ = update(&mut m, close);
            assert!(m.dvr.scrub_frame().is_none());
            assert!(m.dvr.take_step().is_none(), "no move outlives the scrub");
            assert!(m.dirty, "the live frame that closes the scrub is owed");
        }
        let mut m = recorded();
        m.dvr.open_scrub();
        m.dirty = false;
        let _ = update(&mut m, invoke_msg("close"));
        assert!(m.dvr.scrub_frame().is_none());
        assert!(m.dirty);
    }

    #[test]
    fn a_disabled_dvr_refuses_every_verb_in_one_notice() {
        for verb in ["scrub", "close", "play"] {
            let mut m = Model::with_term_size(80, 24);
            let _ = update(&mut m, invoke_msg(verb));
            let raised = format!("{:?}", m.engine.messages.entries);
            assert_eq!(
                raised.matches("The DVR is off").count(),
                1,
                "{verb}: {raised}"
            );
            assert!(
                raised.contains("Set [dvr] enabled = true"),
                "{verb}: {raised}"
            );
            assert!(m.dvr.scrub_frame().is_none());
            assert!(scrub_input(&mut m, &key("h")).is_none());
        }
    }

    #[test]
    fn every_scrub_key_moves_or_closes_and_no_other_key_does() {
        for (notation, _) in DVR_KEYS {
            let mut m = recorded();
            let _ = update(&mut m, invoke_msg("scrub"));
            assert_eq!(m.dvr.take_step(), Some(ScrubStep::Newest));
            let _ = update(&mut m, key(notation));
            let ended = m.dvr.scrub_frame().is_none() || m.dvr.is_asking();
            assert!(
                ended != m.dvr.take_step().is_some(),
                "{notation} neither moved, closed nor branched from the scrub"
            );
        }
        let mut m = recorded();
        let _ = update(&mut m, invoke_msg("scrub"));
        let _ = m.dvr.take_step();
        let _ = update(&mut m, key("j"));
        assert!(m.dvr.scrub_frame().is_some() && m.dvr.take_step().is_none());
    }

    #[test]
    fn the_bar_names_only_keys_the_scrub_answers() {
        let named: Vec<&str> = crate::native::dvr::SCRUB_HINT
            .split("  ")
            .filter_map(|hint| hint.split(' ').next())
            .flat_map(|keys| keys.split('/'))
            .collect();
        assert_eq!(named.len(), 9, "{named:?}");
        for k in named {
            assert!(
                DVR_KEYS.iter().any(|(notation, _)| *notation == k),
                "the bar names {k}, which the scrub does not answer"
            );
        }
    }

    fn exports(m: &mut Model) -> Vec<Option<String>> {
        std::iter::from_fn(|| m.dvr.take_request())
            .filter_map(|r| match r {
                crate::native::dvr::DvrRequest::Export(path) => Some(path),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn export_from_the_scrub_or_the_command_queues_a_clip() {
        let mut m = recorded();
        let _ = update(&mut m, invoke_msg("scrub"));
        let effects = update(&mut m, key("e"));
        assert!(effects.is_empty(), "{effects:?}");
        assert!(
            m.dvr.scrub_frame().is_none(),
            "the export shows the live screen"
        );
        assert!(m.dirty);
        let _ = update(&mut m, invoke_msg("export"));
        let _ = update(&mut m, invoke_msg("export   /w/clips/a  b.vdvr "));
        let _ = update(&mut m, invoke_msg("export\t/w/c.vdvr"));
        assert_eq!(
            exports(&mut m),
            [
                None,
                None,
                Some("/w/clips/a  b.vdvr ".to_owned()),
                Some("/w/c.vdvr".to_owned())
            ]
        );
    }

    #[test]
    fn every_export_reply_is_told_in_its_own_words() {
        use crate::native::dvr::ExportRefusal;
        let mut fresh = Model::with_term_size(80, 24);
        fresh.dvr.enable(1 << 20);
        let _ = update(&mut fresh, invoke_msg("export"));
        assert!(exports(&mut fresh).is_empty());
        let mut told = vec![format!("{:?}", fresh.engine.messages.entries)];
        let replies = [
            DvrIoReply::Exported {
                path: "/w/view-dvr-1.vdvr".to_owned(),
                cut: 0,
            },
            DvrIoReply::Exported {
                path: "/w/view-dvr-2.vdvr".to_owned(),
                cut: 3,
            },
            DvrIoReply::Refused(ExportRefusal::Busy),
            DvrIoReply::Refused(ExportRefusal::OverBudget),
            DvrIoReply::Refused(ExportRefusal::NoWriter),
            DvrIoReply::Failed {
                verb: "export",
                reason: "/w/x.vdvr already exists, left as it is".to_owned(),
            },
            DvrIoReply::Refused(ExportRefusal::Queued),
        ];
        for reply in replies {
            let mut m = recorded();
            m.dirty = false;
            let _ = update(&mut m, Msg::DvrIo(reply.clone()));
            assert!(m.dirty, "{reply:?}");
            told.push(format!("{:?}", m.engine.messages.entries));
        }
        for (i, text) in told.iter().enumerate() {
            assert!(text.contains("DVR"), "{text}");
            assert!(!text.contains("no room for") && !text.contains("DVR is off"));
            assert!(
                told.iter().skip(i + 1).all(|other| other != text),
                "{text} is told twice"
            );
        }
        assert!(told[1].contains("DVR clip written: /w/view-dvr-1.vdvr"));
        assert!(told[2].contains('3'), "{}", told[2]);
        assert!(told[2].contains("3 symbols cut"), "{}", told[2]);
        assert!(told[4].contains("Raise [dvr] max_mb"), "{}", told[4]);
        assert!(
            told[6].contains("/w/x.vdvr already exists, left as it is"),
            "{}",
            told[6]
        );
        assert!(told[7].contains("queued file work"), "{}", told[7]);
        let mut m = recorded();
        let quiet = DvrIoReply::DiskChecked {
            changed: Vec::new(),
            unverifiable: false,
        };
        assert!(update(&mut m, Msg::DvrIo(quiet)).is_empty());
    }

    fn disk_checks(m: &mut Model) -> usize {
        std::iter::from_fn(|| m.dvr.take_request())
            .filter(|r| matches!(r, DvrRequest::DiskCheck))
            .count()
    }

    fn checked(m: &mut Model, changed: &[&str], unverifiable: bool) {
        let reply = DvrIoReply::DiskChecked {
            changed: changed.iter().map(|p| (*p).to_owned()).collect(),
            unverifiable,
        };
        let _ = update(m, Msg::DvrIo(reply));
    }

    /// Opens the scrub, steps back `back` frames and presses `b`.
    fn branch_back(m: &mut Model, back: u64) {
        let _ = update(m, invoke_msg("scrub"));
        let shown = m.dvr.scrub_frame().unwrap() - back;
        m.dvr.show(shown);
        let _ = update(m, key("b"));
    }

    fn prompt_text(m: &Model) -> Option<String> {
        m.overlays().iter().rev().find_map(|ov| match &ov.kind {
            crate::model::OverlayKind::Prompt(p) => p.dvr_branch_at().map(|_| format!("{p:?}")),
            _ => None,
        })
    }

    fn told_once(m: &Model, words: &str) -> bool {
        format!("{:?}", m.engine.messages.entries)
            .matches(words)
            .count()
            == 1
    }

    #[test]
    fn a_remote_branch_confirm_says_unsaved_text_is_lost_if_it_fails() {
        let confirm = |remote: Option<&str>| {
            let mut m = recorded();
            m.remote = remote.map(str::to_owned);
            let doc = crate::model::BufferEntry::new(1, "doc.txt".into(), true, true);
            let _ = update(
                &mut m,
                Msg::BufferList {
                    buffers: vec![doc.with_path("/w/doc.txt".into())],
                },
            );
            branch_back(&mut m, 2);
            checked(&mut m, &[], false);
            prompt_text(&m).unwrap()
        };
        let lost = "If the branch fails, the unsaved text is lost.";
        assert!(confirm(Some("host")).contains(lost));
        assert!(!confirm(None).contains(lost), "a local swap is kept");
    }

    #[test]
    fn the_branch_confirm_names_each_unsaved_buffer_no_swap_keeps() {
        let mut m = recorded();
        let entry = |buf: u64, path: &str, swap: &str| {
            crate::model::BufferEntry::new(buf, String::new(), true, false)
                .with_path(path.into())
                .with_swap(swap.into())
        };
        let buffers = vec![
            entry(1, "/w/kept.txt", "/s/%w%kept.txt.swp"),
            entry(2, "/w/scratch.txt", ""),
        ];
        let _ = update(&mut m, Msg::BufferList { buffers });
        branch_back(&mut m, 2);
        checked(&mut m, &[], false);
        let text = prompt_text(&m).unwrap();
        let lost = "has no swap file: its unsaved text is lost if the branch fails.";
        assert!(text.contains(&format!("/w/scratch.txt {lost}")), "{text}");
        assert_eq!(text.matches(lost).count(), 1, "{text}");
    }

    #[test]
    fn a_full_input_log_says_so_once() {
        let mut m = Model::with_term_size(80, 24);
        m.engine.mode.current = "normal".to_owned();
        m.dvr.enable(8 * 64);
        m.dvr.note_frame(3, 1);
        let mut keys = 0;
        while m.dvr.overflowed_at().is_none() {
            let _ = update(&mut m, key("<C-x>"));
            keys += 1;
            assert!(keys < 1000, "the log never filled");
        }
        assert!(told_once(&m, "input log is full"));
        for _ in 0..5 {
            let _ = update(&mut m, key("<C-x>"));
        }
        assert!(told_once(&m, "input log is full"), "once per fill");
    }

    #[test]
    fn branch_refuses_under_stdin_relay() {
        let mut m = recorded();
        m.stdin_relay = true;
        branch_back(&mut m, 2);
        assert!(m.dvr.scrub_frame().is_none(), "b leaves the scrub");
        assert_eq!(disk_checks(&mut m), 0);
        assert!(told_once(&m, "piped"), "{:?}", m.engine.messages.entries);
        checked(&mut m, &[], false);
        assert!(prompt_text(&m).is_none());
    }

    /// The settle a replacement's attach asks for, and the start bound it
    /// carries, from the effects of that attach.
    fn settle_asked(effects: &[Effect]) -> Option<(u64, Duration)> {
        effects.iter().find_map(|effect| match effect {
            Effect::Rpc(RpcCall::FlushReplay {
                generation,
                settle: Some(cap),
            }) => Some((*generation, *cap)),
            _ => None,
        })
    }

    /// The ceiling an attach's `effects` arm on the replay's wait,
    /// [`BUSY_BOUND_CEILING`] times the start bound its settle carries.
    fn ceiling_armed(effects: &[Effect]) -> Option<u64> {
        let (_, cap) = settle_asked(effects)?;
        effects.iter().find_map(|effect| match effect {
            Effect::ScheduleReplayBound { after, generation }
                if *after == cap * BUSY_BOUND_CEILING =>
            {
                Some(*generation)
            }
            _ => None,
        })
    }

    /// The start bound runs from the settle starting to run, since an
    /// engine attached ahead of its startup runs that first, and is armed
    /// once, for the settle the replay waits on.
    #[test]
    fn the_start_bound_runs_from_the_settle_starting() {
        let mut m = recorded();
        m.dvr.branched(2, vec![key("i")]);
        let (generation, after) =
            settle_asked(&crate::update::take_attach(&mut m)).expect("the settle and its ceiling");
        let other = update(
            &mut m,
            Msg::SettleStarted {
                generation: generation + 1,
            },
        );
        assert!(other.is_empty(), "another settle armed it: {other:?}");
        let started = update(&mut m, Msg::SettleStarted { generation });
        assert!(
            matches!(started.as_slice(), [Effect::ScheduleReplayBound { after: a, generation: g }]
                if *a == after && *g != generation),
            "{started:?}"
        );
        let again = update(&mut m, Msg::SettleStarted { generation });
        assert!(again.is_empty(), "armed twice: {again:?}");
    }

    /// A replacement slow to settle says so at its start bound, and its
    /// replay still waits for the settle, the keys typed meanwhile behind
    /// it. One that never settles by the ceiling has its replay dropped,
    /// and the keys go to it as it started.
    #[test]
    fn a_replay_never_runs_into_an_editor_that_has_not_settled() {
        for settles in [true, false] {
            let mut m = recorded();
            let _ = update(&mut m, key("x"));
            m.dvr.branched(10, vec![key("x")]);
            m.rearm_attach();
            let attach = crate::update::take_attach(&mut m);
            let (generation, _) = settle_asked(&attach).expect("the settle");
            let ceiling = ceiling_armed(&attach).expect("the ceiling");
            let started = update(&mut m, Msg::SettleStarted { generation });
            let start = bounds_armed(&started)[0];
            assert!(m.dvr.holds_paint());
            let _ = update(&mut m, Msg::ReplayUnanswered { generation: start });
            assert!(m.dirty, "the notice is never drawn");
            assert_eq!(told(&m, START_NOTICE), 1);
            assert!(update(&mut m, key("i")).is_empty(), "the key overtook");
            assert!(
                crate::update::due_replay(&mut m).is_empty(),
                "replayed into an editor that has not settled"
            );
            let sent = if settles {
                let _ = update(&mut m, Msg::ReplayFlushed { generation });
                let replay = crate::update::due_replay(&mut m);
                inputs_sent(&mut m, replay)
            } else {
                let _ = update(&mut m, Msg::ReplayUnanswered { generation });
                assert!(m.dvr.has_replay(), "the settle's own number dropped it");
                let _ = update(
                    &mut m,
                    Msg::ReplayUnanswered {
                        generation: ceiling,
                    },
                );
                assert_eq!(told(&m, ABANDON_NOTICE), 1);
                assert!(!m.dvr.has_replay(), "the replay waits on");
                assert!(
                    m.dvr.markers().last().map(|(_, k)| *k) == Some(Marker::EngineRestart),
                    "a later branch replays what never ran"
                );
                let late = update(&mut m, Msg::ReplayFlushed { generation });
                assert!(late.is_empty(), "{late:?}");
                let held = crate::update::due_replay(&mut m);
                inputs_sent(&mut m, held)
            };
            let expected: &[&str] = if settles { &["x", "i"] } else { &["i"] };
            assert_eq!(sent, expected, "settles={settles}");
            assert!(!m.dvr.owes_input());
            assert_eq!(told(&m, UNANSWERED_NOTICE), 0);
        }
    }

    /// The drain holds the screen for its own bound at most, armed once
    /// with its first flush: a callback that starts at the last busy bound
    /// re-arms no more than that.
    #[test]
    fn the_drain_frees_the_screen_at_its_own_bound() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let replayed = branched(&mut m, 10, 10);
        let first = bounds(&replayed)[0];
        let deadline = replayed
            .iter()
            .find_map(|e| match e {
                Effect::ScheduleReplayBound { after, generation } if *after == DRAIN_BOUND => {
                    Some(*generation)
                }
                _ => None,
            })
            .expect("the drain's own bound");
        // a replayed key held as the start of a mapped sequence resolves
        // mid-drain, which asks a flush behind it
        let mut later = flush_behind(&mut m, |m| {
            let outer = m.dvr.set_replaying(true);
            m.dvr.hold_sequenced(true, false);
            m.dvr.set_replaying(outer);
            m.dvr.note_sequence(false);
            Vec::new()
        });
        let flush = *bounds(&later).last().expect("a flush behind the sequence");
        assert!(flush > first.max(deadline), "no newer flush: {later:?}");
        for _ in 1..BUSY_BOUND_CEILING {
            later.extend(update(&mut m, Msg::ReplayUnanswered { generation: flush }));
            later.extend(update(
                &mut m,
                Msg::ReplayBlocking {
                    generation: flush,
                    blocking: false,
                },
            ));
        }
        later.extend(update(&mut m, Msg::ReplayRan { generation: flush }));
        assert!(
            !later.iter().any(|e| matches!(e,
                Effect::ScheduleReplayBound { after, .. } if *after == DRAIN_BOUND)),
            "the drain's bound armed again: {later:?}"
        );
        assert!(m.dvr.holds_paint(), "a busy engine released paint");
        let _ = update(
            &mut m,
            Msg::ReplayUnanswered {
                generation: deadline,
            },
        );
        assert_eq!(told(&m, UNANSWERED_NOTICE), 1);
        assert!(!m.dvr.holds_paint(), "the screen stays frozen");
        assert!(m.dvr.draining(), "the bound ends no drain");
        let again = update(
            &mut m,
            Msg::ReplayUnanswered {
                generation: deadline,
            },
        );
        assert!(again.is_empty(), "{again:?}");
        assert_eq!(told(&m, UNANSWERED_NOTICE), 1, "said twice");
    }

    /// A start said to be slow leaves the drain its own notice: a replay
    /// that then stops at a prompt says so, and frees the screen.
    #[test]
    fn a_slow_start_leaves_the_drain_its_own_notice() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.branched(10, vec![key("x")]);
        m.rearm_attach();
        let (generation, _) =
            settle_asked(&crate::update::take_attach(&mut m)).expect("the settle");
        let started = update(&mut m, Msg::SettleStarted { generation });
        let _ = update(
            &mut m,
            Msg::ReplayUnanswered {
                generation: bounds_armed(&started)[0],
            },
        );
        assert_eq!(told(&m, START_NOTICE), 1);
        let _ = update(&mut m, Msg::ReplayFlushed { generation });
        let mut replayed = Vec::new();
        for msg in crate::update::due_replay(&mut m) {
            replayed.extend(update(&mut m, msg));
        }
        let flush = bounds(&replayed)[0];
        assert!(m.dvr.holds_paint(), "the slow start freed the drain");
        let _ = update(&mut m, Msg::ReplayUnanswered { generation: flush });
        let _ = update(
            &mut m,
            Msg::ReplayBlocking {
                generation: flush,
                blocking: true,
            },
        );
        assert_eq!(told(&m, UNANSWERED_NOTICE), 1, "the prompt went unsaid");
        assert!(!m.dvr.holds_paint(), "the prompt is never shown");
    }

    /// The generations of every bound `effects` arm.
    fn bounds_armed(effects: &[Effect]) -> Vec<u64> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::ScheduleReplayBound { generation, .. } => Some(*generation),
                _ => None,
            })
            .collect()
    }

    /// The work a config queues at startup ran ahead of the recorded
    /// input, so the replay waits for the replacement to have run it.
    #[test]
    fn a_replay_waits_for_the_replacement_to_settle() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.branched(10, vec![key("x")]);
        let sent = crate::update::take_attach(&mut m);
        assert!(
            crate::update::due_replay(&mut m).is_empty(),
            "the replay runs ahead of the config's queued work"
        );
        let (generation, _) = settle_asked(&sent).expect("the replacement is asked to settle");
        let _ = update(&mut m, Msg::ReplayFlushed { generation });
        assert!(m.dvr.holds_paint(), "settling shows the fresh editor");
        let replay = crate::update::due_replay(&mut m);
        assert!(format!("{:?}", replay[0]).contains("\"x\""), "{replay:?}");
    }

    /// Confirms a branch from frame `at` and settles it the way the loop
    /// does once the fresh engine is up, then paints frames up to `upto`.
    /// Returns what folding the replay owed the executor.
    fn branched(m: &mut Model, at: u64, upto: u64) -> Vec<Effect> {
        // opened directly: a scrub invoked with no keys behind it would
        // count as one the replay invokes again
        m.dvr.open_scrub();
        m.dvr.show(at);
        let _ = update(m, key("b"));
        checked(m, &[], false);
        m.note_frame_painted();
        let _ = update(m, key("y"));
        let plan = std::iter::from_fn(|| m.dvr.take_request())
            .find_map(|r| match r {
                DvrRequest::Branch(plan) => Some(plan),
                _ => None,
            })
            .expect("y queues the branch");
        assert_eq!(plan.at_frame, at);
        replaced(m, plan);
        attached(m);
        let mut effects = Vec::new();
        for msg in crate::update::due_replay(m) {
            effects.extend(update(m, msg));
        }
        for seq in m.dvr.markers().last().map_or(0, |(f, _)| *f) + 1..=upto {
            m.dvr.note_frame(seq, 2);
        }
        effects
    }

    fn reaches_agent(effects: &[Effect]) -> bool {
        effects.iter().any(|e| {
            matches!(
                e,
                Effect::AiTo { .. } | Effect::AiSubmitTo { .. } | Effect::AiTrustSet { .. }
            )
        })
    }

    /// A model recording with the agent panel open and holding the keys.
    fn panel_open() -> Model {
        let mut m = recorded();
        m.ai_enabled = true;
        m.ai_trusted = true;
        let open = Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_owned(),
            verb: "open".to_owned(),
        };
        let _ = update(&mut m, open);
        assert!(m.ai_panel().focused);
        m
    }

    /// A command or prompt for any agent is held back during a replay.
    #[test]
    fn a_replay_holds_back_what_names_an_agent() {
        use crate::native::ai_event::{AgentId, AiCommand};
        let named = [
            || Effect::AiTo {
                agent: AgentId(1),
                command: AiCommand::Cancel,
            },
            || Effect::AiSubmitTo {
                agent: AgentId(1),
                text: "hi".to_owned(),
            },
        ];
        let mut m = recorded();
        for effect in named {
            let live = fold_replayed(&mut m, false, |_| vec![effect()]);
            assert!(reaches_agent(&live), "{live:?}");
            let replayed = fold_replayed(&mut m, true, |_| vec![effect(), Effect::TreeClose]);
            assert!(
                matches!(replayed.as_slice(), [Effect::TreeClose]),
                "{replayed:?}"
            );
        }
    }

    #[test]
    fn a_replayed_panel_prompt_reaches_no_agent() {
        let mut m = panel_open();
        let mut live = Vec::new();
        for k in ["h", "i", "<CR>"] {
            live.extend(update(&mut m, key(k)));
        }
        assert!(reaches_agent(&live), "recorded as sent: {live:?}");
        m.ai_panel_mut().turn_in_flight = false;
        m.dvr.note_frame(10, 2);

        let replayed = branched(&mut m, 10, 12);
        assert!(!reaches_agent(&replayed), "{replayed:?}");
        assert!(!m.ai_panel().turn_in_flight);
        assert!(m.ai_panel().input().is_empty(), "the composer empties");
    }

    #[test]
    fn a_replayed_panel_enter_keeps_what_a_live_one_keeps() {
        for (typed, in_flight) in [("hi", true), ("  ", false)] {
            let mut m = panel_open();
            m.ai_panel_mut().turn_in_flight = in_flight;
            for c in typed.chars() {
                let _ = update(&mut m, key(&c.to_string()));
            }
            let _ = update(&mut m, key("<CR>"));
            assert_eq!(m.ai_panel().input(), typed, "kept live");
            let _ = m.ai_panel_mut().take_input();
            m.dvr.note_frame(10, 2);

            let replayed = branched(&mut m, 10, 12);
            assert!(!reaches_agent(&replayed), "{replayed:?}");
            assert_eq!(m.ai_panel().input(), typed, "kept on replay");
        }
    }

    #[test]
    fn a_pending_permission_survives_a_replay_of_its_option_keys() {
        let mut m = panel_open();
        for k in ["1", "2", "<Esc>"] {
            let _ = update(&mut m, key(k));
        }
        m.ai_panel_mut().focused = true;
        m.dvr.note_frame(10, 2);
        let options =
            ["allow-once", "reject-once"].map(|id| crate::native::ai_event::PermissionOption {
                option_id: id.to_owned(),
                name: id.to_owned(),
                kind: crate::native::ai_event::PermissionOptionKind::AllowOnce,
            });
        let asked = Msg::Ai(crate::native::ai_event::AiEvent::PermissionRequested {
            request_id: 7,
            tool_call_id: "call".to_owned(),
            title: None,
            tool_kind: None,
            options: options.to_vec(),
        });
        let _ = update(&mut m, asked);
        let pending = m.ai_panel_mut().pending_permission.as_mut().unwrap();
        pending.note_shown();
        let before = pending.clone();

        let replayed = branched(&mut m, 11, 12);
        assert!(!reaches_agent(&replayed), "{replayed:?}");
        assert_eq!(m.ai_panel().pending_permission.as_ref(), Some(&before));
    }

    /// Types `line` on nvim's command line and submits it.
    fn type_line(m: &mut Model, line: &str) {
        let _ = update(m, key(":"));
        for c in line.chars() {
            let _ = update(m, key(&c.to_string()));
        }
        let _ = update(m, key("<CR>"));
    }

    fn review_invoke(verb: &str) -> Msg {
        Msg::FeatureInvoke {
            generation: None,
            feature: "review".to_owned(),
            verb: verb.to_owned(),
        }
    }

    /// Folds nvim's answer to every flush in `effects`.
    fn flushed(m: &mut Model, effects: &[Effect]) {
        for effect in effects {
            if let Effect::Rpc(RpcCall::FlushReplay { generation, .. }) = effect {
                let _ = update(
                    m,
                    Msg::ReplayFlushed {
                        generation: *generation,
                    },
                );
            }
        }
    }

    /// How many of the messages the session holds say `text`.
    fn told(m: &Model, text: &str) -> usize {
        format!("{:?}", m.engine.messages.entries)
            .matches(text)
            .count()
    }

    /// A review of one hunk, pending in the agent panel.
    fn pending_review(m: &mut Model) -> crate::native::ai_panel::DiffReviewState {
        use crate::native::diff::hunk::Hunk;
        let hunk = Hunk::new((0, 1), vec!["new".to_owned()], 0, vec!["old".to_owned()]);
        let review = crate::native::ai_panel::DiffReviewState::new(
            4,
            std::path::PathBuf::from("/w/a.rs"),
            m.next_hidden_generation(),
            vec![hunk],
        );
        m.ai_panel_mut().pending_diff = Some(review.clone());
        review
    }

    #[test]
    fn a_review_verb_decides_nothing_while_the_replay_drains() {
        for verb in ["accept", "accept_all", "reject", "reject_all", "leave"] {
            for typed in [true, false] {
                let mut m = recorded();
                m.ai_enabled = true;
                m.ai_trusted = true;
                let _ = update(&mut m, key("x"));
                let line = format!("View review {verb}");
                if typed {
                    type_line(&mut m, &line);
                }
                let _ = update(&mut m, review_invoke(verb));
                let _ = update(&mut m, Msg::CommandLineRan { line });
                m.dvr.note_frame(10, 2);

                let review = pending_review(&mut m);
                let replayed = branched(&mut m, 10, 12);
                assert!(!reaches_agent(&replayed), "{verb}: {replayed:?}");
                assert!(m.dvr.draining(), "{verb}: drains until nvim answers");
                let _ = update(&mut m, review_invoke(verb));
                let again = update(&mut m, review_invoke(verb));
                assert!(again.is_empty(), "{verb}: {again:?}");
                assert_eq!(told(&m, DRAIN_NOTICE), 1, "{verb}: said once for the drain");
                assert_eq!(
                    m.ai_panel().pending_diff.as_ref(),
                    Some(&review),
                    "{verb}: the live review is untouched"
                );
            }
        }
    }

    /// A session recording, branched, and draining its replay, with media
    /// set to play in the tile.
    fn draining_with_media() -> Model {
        let mut m = recorded();
        m.open = crate::native::open::OpenConfig {
            media: true,
            media_mode: crate::native::open::MediaMode::Pane,
            ..crate::native::open::OpenConfig::default()
        };
        m.media_pane_available = true;
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let _ = branched(&mut m, 10, 12);
        assert!(m.dvr.draining(), "drains until nvim answers");
        m
    }

    /// An open nvim hands over while the replay drains.
    fn opened_while_draining(m: &mut Model) -> Vec<Effect> {
        update(
            m,
            Msg::OpenPaths {
                paths: vec![std::path::PathBuf::from("a.flac")],
            },
        )
    }

    fn plays_media(effects: &[Effect]) -> bool {
        effects
            .iter()
            .any(|e| matches!(e, Effect::Media(_) | Effect::LendTerminal(_)))
    }

    /// Media opened while the replay drains, with no input of the person's
    /// since the drain began, is a replayed open: it is not played and
    /// nothing is said, since it was heard when it was recorded.
    #[test]
    fn a_replayed_open_while_the_replay_drains_plays_nothing_and_says_nothing() {
        let mut m = draining_with_media();
        let effects = opened_while_draining(&mut m);
        assert!(!plays_media(&effects), "{effects:?}");
        assert_eq!(told(&m, MEDIA_DRAIN_NOTICE), 0);
    }

    /// Once the person has typed, pasted or clicked since the drain began,
    /// media opened while it drains may be theirs: it is not played, and
    /// the person is told so once, the way a command refused during the
    /// drain is. The next drain starts with nothing heard.
    #[test]
    fn media_opened_after_live_input_while_the_replay_drains_says_it_was_not_played() {
        let inputs = [
            key("j"),
            Msg::Paste("p".to_owned()),
            Msg::Mouse(MouseInput {
                button: "left".to_owned(),
                action: "press".to_owned(),
                modifier: String::new(),
                row: 1,
                col: 1,
            }),
        ];
        for input in inputs {
            let mut m = draining_with_media();
            let what = format!("{input:?}");
            let _ = update(&mut m, input);
            assert!(m.dvr.draining(), "{what}: the drain ended");
            let mut effects = opened_while_draining(&mut m);
            effects.extend(opened_while_draining(&mut m));
            assert!(!plays_media(&effects), "{what}: {effects:?}");
            assert_eq!(told(&m, MEDIA_DRAIN_NOTICE), 1, "{what}: said once");
        }
    }

    /// While the replay drains `new` starts no agent and enters the panel
    /// in front, `end` ends none, and `agents` opens the list, whose `<CR>`
    /// switches to no agent.
    #[test]
    fn a_fleet_verb_changes_no_agent_while_the_replay_drains() {
        let mut m = recorded();
        m.ai_enabled = true;
        m.ai_trusted = true;
        m.fleet_mut().set_enabled(true);
        m.ai_panel_mut().session_id = Some("s1".to_owned());
        let ai = |verb: &str| Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_owned(),
            verb: verb.to_owned(),
        };
        let _ = update(&mut m, ai("new"));
        m.ai_panel_mut().session_id = Some("s2".to_owned());
        let _ = update(&mut m, ai("close"));
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let front = m.fleet().focused();

        let _ = branched(&mut m, 10, 12);
        assert!(m.dvr.draining(), "drains until nvim answers");
        let _ = update(&mut m, ai("new"));
        let _ = update(&mut m, ai("new"));
        assert_eq!(m.fleet().count(), 2, "no agent was started");
        assert_eq!(told(&m, DRAIN_NOTICE), 1, "said once for the drain");
        assert!(m.ai_panel().focused, "the panel in front is entered");
        let ended = update(&mut m, ai("end"));
        assert!(
            !ended.iter().any(|e| matches!(e, Effect::AiEnd { .. })),
            "{ended:?}"
        );
        assert_eq!(m.fleet().count(), 2, "no agent was ended");

        let _ = update(&mut m, ai("agents"));
        assert!(m.fleet().list_selected().is_some(), "the list opens");
        let _ = update(&mut m, Msg::Replayed(Box::new(key("j"))));
        let _ = update(&mut m, Msg::Replayed(Box::new(key("<CR>"))));
        assert_eq!(m.fleet().list_selected(), None, "the list closes");
        assert_eq!(m.fleet().focused(), front, "no agent was switched to");
    }

    /// While the replay drains, a free review slot opens none of the
    /// proposals the agent in front holds.
    #[test]
    fn a_held_proposal_opens_nothing_while_the_replay_drains() {
        let mut m = recorded();
        m.ai_enabled = true;
        m.ai_trusted = true;
        m.fleet_mut().set_enabled(true);
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let _ = branched(&mut m, 10, 12);
        assert!(m.dvr.draining(), "drains until nvim answers");
        let front = m.fleet().focused();
        let held = crate::native::fleet::HeldProposal {
            tool_call_id: String::new(),
            request_id: 4,
            path: std::path::PathBuf::from("/w/held.rs"),
            resolved: std::path::Path::new("/w/held.rs").into(),
            hunks: Vec::new(),
            outside: false,
        };
        assert_eq!(m.fleet_mut().hold(front, held), Ok(()));

        let effects = update(&mut m, key("x"));

        assert!(m.ai_panel().pending_diff.is_none(), "{effects:?}");
        assert_eq!(m.fleet().first_held(front).map(|h| h.request_id), Some(4));
    }

    /// A `<CR>` typed on an agent while the replay drains lands on the file
    /// its question names: the proposal it holds opens nothing until the
    /// drain ends.
    #[test]
    fn reaching_an_agent_while_the_replay_drains_lands_on_its_question() {
        use crate::native::ai_event::AgentId;
        let mut m = recorded();
        m.ai_enabled = true;
        m.ai_trusted = true;
        m.fleet_mut().set_enabled(true);
        m.ai_panel_mut().session_id = Some("s1".to_owned());
        let ai = |verb: &str| Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_owned(),
            verb: verb.to_owned(),
        };
        let _ = update(&mut m, ai("new"));
        let held = crate::native::fleet::HeldProposal {
            tool_call_id: String::new(),
            request_id: 4,
            path: std::path::PathBuf::from("/w/held.rs"),
            resolved: std::path::Path::new("/w/held.rs").into(),
            hunks: Vec::new(),
            outside: false,
        };
        assert_eq!(m.fleet_mut().hold(AgentId::FIRST, held), Ok(()));
        let mut parked = m.fleet.take_parked(AgentId::FIRST, false).unwrap();
        let location = crate::native::ai_event::AgentLocation {
            path: std::path::PathBuf::from("/w/asked.rs"),
            line: Some(42),
        };
        parked.panel_mut().pending_permission = Some(
            crate::native::ai_panel::PermissionPrompt::new(7, "call", None, None, Vec::new())
                .with_locations(vec![location]),
        );
        let _ = m.fleet.restore_parked(parked, false);
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let _ = branched(&mut m, 10, 12);
        assert!(m.dvr.draining(), "drains until nvim answers");
        let _ = update(&mut m, ai("agents"));
        while m
            .fleet()
            .list_row(&m.agent_rows())
            .and_then(|at| m.agent_rows().get(at).map(|row| row.id))
            != Some(AgentId::FIRST)
        {
            let _ = update(&mut m, key("j"));
        }

        let effects = update(&mut m, key("<CR>"));

        assert_eq!(m.fleet().focused(), AgentId::FIRST);
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Rpc(RpcCall::OpenFileAt { .. }))),
            "{effects:?}"
        );
        assert!(m.ai_panel().pending_diff.is_none());
        let first = m.fleet().first_held(AgentId::FIRST);
        assert_eq!(first.map(|held| held.request_id), Some(4));
    }

    /// A proposal that finds both slots full while the replay drains waits
    /// with its agent, and opens in the queued slot once the drain has
    /// ended and a review closes.
    #[test]
    fn a_proposal_that_finds_both_slots_full_in_a_drain_opens_after_it() {
        let mut m = recorded();
        m.ai_enabled = true;
        m.ai_trusted = true;
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let mut queued = pending_review(&mut m);
        queued.request_id = 5;
        m.ai_panel_mut().pending_diff_next = Some(queued);
        let replayed = branched(&mut m, 10, 12);
        assert!(m.dvr.draining(), "drains until nvim answers");

        let proposed = update(
            &mut m,
            Msg::AiFrom {
                agent: crate::native::ai_event::AgentId::FIRST,
                event: crate::native::ai_event::AiEvent::DiffProposed {
                    request_id: 7,
                    path: std::path::PathBuf::from("/w/held.rs").into(),
                    resolved: std::path::Path::new("/w/held.rs").into(),
                    tool_call_id: "".into(),
                    hunks: crate::native::diff::hunk::diff(
                        Option::<String>::as_deref(&Some("a\n".to_owned())),
                        "b\n",
                    ),
                    outside: false,
                },
            },
        );
        assert!(!reaches_agent(&proposed), "{proposed:?}");
        flushed(&mut m, &replayed);
        assert!(!m.dvr.draining());
        assert_eq!(told(&m, "held.rs wait until a review closes"), 1);
        let line = "View review leave".to_owned();
        type_line(&mut m, &line);
        let _ = update(&mut m, review_invoke("leave"));
        let _ = update(&mut m, Msg::CommandLineRan { line });

        let next = m.ai_panel().pending_diff_next.as_ref();
        assert_eq!(next.map(|review| review.request_id), Some(7));
    }

    /// The bounds `effects` arm, each with the flush it was armed for.
    fn bounds(effects: &[Effect]) -> Vec<u64> {
        let flushes: Vec<u64> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Rpc(RpcCall::FlushReplay { generation, .. }) => Some(*generation),
                _ => None,
            })
            .collect();
        let bounds: Vec<u64> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::ScheduleReplayBound { generation, after } if *after != DRAIN_BOUND => {
                    Some(*generation)
                }
                _ => None,
            })
            .collect();
        assert_eq!(flushes, bounds, "one bound per flush: {effects:?}");
        bounds
    }

    /// Elapses the bound on flush `generation`, whose callback nvim has not
    /// started, and answers that nvim is blocked on a prompt, returning
    /// what the answer asks.
    fn blocked(m: &mut Model, generation: u64) -> Vec<Effect> {
        let asked = update(m, Msg::ReplayUnanswered { generation });
        assert!(
            asked.iter().any(|e| matches!(e,
                Effect::Rpc(RpcCall::ReplayBlocking { generation: g }) if *g == generation)),
            "the bound asks nothing of nvim: {asked:?}"
        );
        update(
            m,
            Msg::ReplayBlocking {
                generation,
                blocking: true,
            },
        )
    }

    /// Replayed input nvim runs past the bound, blocked on no prompt, holds
    /// the drain and the screen without a notice, and up to the ceiling of
    /// bounds at most.
    #[test]
    fn replayed_input_running_past_the_bound_unblocked_raises_no_notice() {
        for starts in [true, false] {
            let mut m = recorded();
            let _ = update(&mut m, key("x"));
            m.dvr.note_frame(10, 2);
            let flush = bounds(&branched(&mut m, 10, 10))[0];
            for bound in 1..BUSY_BOUND_CEILING {
                let asked = update(&mut m, Msg::ReplayUnanswered { generation: flush });
                assert!(
                    matches!(
                        asked.as_slice(),
                        [
                            Effect::Rpc(RpcCall::ReplayBlocking { generation: a }),
                            Effect::ScheduleReplayBound { after, generation: b },
                        ] if *a == flush && *b == flush && *after == REPLAY_ANSWER_BOUND
                    ),
                    "bound {bound}: {asked:?}"
                );
                let busy = update(
                    &mut m,
                    Msg::ReplayBlocking {
                        generation: flush,
                        blocking: false,
                    },
                );
                assert!(busy.is_empty(), "{busy:?}");
                assert!(m.dvr.holds_paint(), "bound {bound} released paint");
                assert_eq!(told(&m, UNANSWERED_NOTICE), 0, "bound {bound}");
                if starts {
                    break;
                }
            }
            if starts {
                let _ = update(&mut m, Msg::ReplayRan { generation: flush });
                m.dirty = false;
                let _ = update(&mut m, Msg::ReplayFlushed { generation: flush });
                assert!(!m.dvr.draining(), "nvim's answer ends the drain");
                assert!(m.dirty, "the screen the drain held is never drawn");
                assert_eq!(told(&m, UNANSWERED_NOTICE), 0);
            } else {
                let past = update(&mut m, Msg::ReplayUnanswered { generation: flush });
                assert_eq!(bounds(&past).len(), 1, "no newer flush: {past:?}");
                assert_eq!(told(&m, UNANSWERED_NOTICE), 1);
                assert!(!m.dvr.holds_paint(), "the screen stays frozen");
            }
        }
    }

    /// A replayed command nvim runs past the bound keeps the drain: the
    /// bound asks again, and only nvim's answer ends it.
    #[test]
    fn a_replay_running_past_its_bound_drains_until_nvim_answers() {
        let mut m = recorded();
        m.ai_enabled = true;
        m.ai_trusted = true;
        let _ = update(&mut m, key("x"));
        type_line(&mut m, "%!sort");
        let _ = update(&mut m, review_invoke("accept"));
        m.dvr.note_frame(10, 2);
        let review = pending_review(&mut m);
        let replayed = branched(&mut m, 10, 12);
        let first = bounds(&replayed);
        assert_eq!(first.len(), 1, "{replayed:?}");

        let stale = update(
            &mut m,
            Msg::ReplayUnanswered {
                generation: first[0].wrapping_sub(1),
            },
        );
        assert!(stale.is_empty(), "an older bound asks nothing: {stale:?}");

        let asked = blocked(&mut m, first[0]);
        let second = bounds(&asked);
        assert_eq!(second.len(), 1, "the bound asks again: {asked:?}");
        assert!(second[0] > first[0], "a newer flush: {asked:?}");
        assert!(m.dvr.draining(), "the bound ends no drain");
        assert_eq!(told(&m, UNANSWERED_NOTICE), 1);

        let late = update(&mut m, review_invoke("accept"));
        assert!(late.is_empty(), "{late:?}");
        assert_eq!(
            m.ai_panel().pending_diff.as_ref(),
            Some(&review),
            "the late replayed verb leaves the live review"
        );

        let third = bounds(&blocked(&mut m, second[0]));
        assert_eq!(third.len(), 1);
        assert_eq!(told(&m, UNANSWERED_NOTICE), 1, "said once per drain");

        let _ = update(
            &mut m,
            Msg::ReplayFlushed {
                generation: second[0],
            },
        );
        assert!(m.dvr.draining(), "an older answer ends nothing");
        let _ = update(
            &mut m,
            Msg::ReplayFlushed {
                generation: third[0],
            },
        );
        assert!(!m.dvr.draining(), "nvim's answer ends the drain");
    }

    #[test]
    fn a_review_verb_typed_after_the_drain_decides_the_review() {
        let mut m = recorded();
        m.ai_enabled = true;
        m.ai_trusted = true;
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let _ = pending_review(&mut m);
        let replayed = branched(&mut m, 10, 12);
        flushed(&mut m, &replayed);
        assert!(!m.dvr.draining());
        let line = "View review leave".to_owned();
        type_line(&mut m, &line);
        let _ = update(&mut m, review_invoke("leave"));
        let _ = update(&mut m, Msg::CommandLineRan { line });
        assert!(m.ai_panel().pending_diff.is_none(), "the review is decided");
    }

    #[test]
    fn replayed_keys_a_hold_releases_after_the_resize_ask_one_flush_behind_them() {
        let mut m = recorded();
        let line = "View review leave".to_owned();
        type_line(&mut m, &line);
        for k in ["j", "k"] {
            let _ = update(&mut m, key(k));
        }
        let _ = update(&mut m, Msg::CommandLineRan { line: line.clone() });
        m.dvr.note_frame(10, 2);
        staged(&mut m, 10);
        attached(&mut m);
        let mut folded = Vec::new();
        for msg in crate::update::due_replay(&mut m) {
            folded.extend(update(&mut m, msg));
        }
        let sent = |effects: &[Effect]| -> Vec<String> {
            effects
                .iter()
                .filter_map(|e| match e {
                    Effect::Rpc(RpcCall::Input { notation }) => Some(notation.clone()),
                    _ => None,
                })
                .collect()
        };
        assert!(!sent(&folded).contains(&"j".to_owned()), "{folded:?}");
        let released = update(&mut m, Msg::CommandLineRan { line });
        assert_eq!(sent(&released), ["j", "k"], "{released:?}");
        let flushes: Vec<usize> = released
            .iter()
            .enumerate()
            .filter_map(|(at, e)| {
                matches!(e, Effect::Rpc(RpcCall::FlushReplay { .. })).then_some(at)
            })
            .collect();
        assert_eq!(flushes.len(), 1, "one flush: {released:?}");
        let last_input = released
            .iter()
            .rposition(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. })));
        assert!(Some(flushes[0]) > last_input, "behind them: {released:?}");
        flushed(&mut m, &released);
        assert!(!m.dvr.draining());
    }

    #[test]
    fn the_drain_ends_with_the_answer_behind_the_last_replayed_input() {
        let mut m = recorded();
        for k in ["a", "b", "c"] {
            let _ = update(&mut m, key(k));
        }
        m.dvr.note_frame(10, 2);
        staged(&mut m, 10);
        attached(&mut m);
        let replay = crate::update::due_replay(&mut m);
        let resize = replay[3].clone();
        // `b` and `c` wait in a hold the resize does not
        let mut flushes = Vec::new();
        for msg in [replay[0].clone(), resize] {
            flushes.extend(update(&mut m, msg));
        }
        let first = flushes.clone();
        flushed(&mut m, &first);
        assert!(m.dvr.draining(), "`b` and `c` still wait in the hold");
        for msg in [replay[1].clone(), replay[2].clone()] {
            flushes.extend(update(&mut m, msg));
        }
        let _ = update(&mut m, key("x"));
        let asked: Vec<_> = flushes
            .iter()
            .filter_map(|e| match e {
                Effect::Rpc(RpcCall::FlushReplay { generation, .. }) => Some(*generation),
                _ => None,
            })
            .collect();
        assert_eq!(asked.len(), 3, "behind the resize, `b` and `c`");
        flushed(&mut m, &first);
        assert!(m.dvr.draining(), "the answer before `b` and `c` went out");
        flushed(&mut m, &flushes);
        assert!(!m.dvr.draining());

        let logged: Vec<_> = m.dvr.inputs().map(|i| i.body.to_vec()).collect();
        let engine_order: [&[u8]; 5] = [b"a", &[80, 0, 24, 0], b"b", b"c", b"x"];
        assert_eq!(logged, engine_order);
        m.dvr.note_frame(13, 2);
        let shown = |msgs: &[Msg]| msgs.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>();
        let resized = Msg::Resized {
            width: 80,
            height: 24,
        };
        assert_eq!(
            shown(&m.dvr.replay_until(13)),
            shown(&[key("a"), resized, key("b"), key("c"), key("x")]),
            "a second branch sends what the first did"
        );
    }

    #[test]
    fn the_branch_confirm_names_what_the_agent_has_waiting() {
        let mut m = recorded();
        branch_back(&mut m, 2);
        checked(&mut m, &[], false);
        let quiet = prompt_text(&m).unwrap();
        assert!(!quiet.contains("agent"), "{quiet}");

        let mut m = recorded();
        m.ai_panel_mut().turn_in_flight = true;
        m.ai_panel_mut().pending_permission = Some(crate::native::ai_panel::PermissionPrompt::new(
            7,
            "call",
            None,
            None,
            Vec::new(),
        ));
        branch_back(&mut m, 2);
        checked(&mut m, &[], false);
        let text = prompt_text(&m).unwrap();
        assert!(text.contains("turn in flight keeps running"), "{text}");
        assert!(text.contains("permission request stays waiting"), "{text}");
    }

    #[test]
    fn branch_refuses_a_dead_frame() {
        let mut m = recorded();
        for (frame, k) in [(3, "i"), (5, "a"), (7, "b"), (9, "c")] {
            m.dvr.note_frame(frame, 2);
            let _ = update(&mut m, key(k));
        }
        let replayed = branched(&mut m, 6, 12);
        flushed(&mut m, &replayed);
        assert_eq!(m.dvr.dead(), std::slice::from_ref(&(7..=9)));
        assert_eq!(
            m.dvr.inputs().map(|i| i.body.to_vec()).collect::<Vec<_>>(),
            [b"i".to_vec(), b"a".to_vec(), vec![80, 0, 24, 0]],
            "the log keeps what was folded before frame 6, once, then the size \
             the branch went on at"
        );
        assert!(m.dvr.markers().iter().any(|(_, k)| *k == Marker::Branch));
        let _ = update(&mut m, invoke_msg("scrub"));
        m.dvr.show(8);
        let _ = update(&mut m, key("b"));
        assert_eq!(disk_checks(&mut m), 0);
        assert!(told_once(&m, "frame 8"), "{:?}", m.engine.messages.entries);
        let _ = update(&mut m, invoke_msg("scrub"));
        m.dvr.show(11);
        let _ = update(&mut m, key("b"));
        assert_eq!(disk_checks(&mut m), 1, "a frame after the dead run is live");
    }

    #[test]
    fn branch_prompt_names_unsaved_and_changed_files() {
        use crate::model::BufferEntry;
        let mut m = recorded();
        let _ = update(
            &mut m,
            Msg::BufferList {
                buffers: vec![
                    BufferEntry::new(1, "a.rs".into(), true, true).with_path("/w/a.rs".into()),
                    BufferEntry::new(2, "b.rs".into(), false, false).with_path("/w/b.rs".into()),
                    BufferEntry::new(3, "c.rs".into(), true, false).with_path("/w/c.rs".into()),
                ],
            },
        );
        branch_back(&mut m, 2);
        assert_eq!(disk_checks(&mut m), 1);
        assert!(
            prompt_text(&m).is_none(),
            "the prompt waits for the disk check"
        );
        checked(&mut m, &["/w/c.toml"], false);
        let text = prompt_text(&m).unwrap();
        assert!(text.contains("frame 7"), "{text}");
        assert!(text.contains("Unsaved: /w/a.rs, /w/c.rs."), "{text}");
        assert!(!text.contains("b.rs"), "{text}");
        assert!(text.contains("Changed on disk: /w/c.toml."), "{text}");
        assert!(!text.contains("not checked"), "{text}");
        let _ = update(&mut m, key("<Esc>"));

        let mut remote = recorded();
        branch_back(&mut remote, 1);
        checked(&mut remote, &[], true);
        let text = prompt_text(&remote).unwrap();
        assert!(text.contains("Disk not checked"), "{text}");
        assert!(
            !text.contains("Unsaved") && !text.contains("Changed"),
            "{text}"
        );
        remote.note_frame_painted();
        let logged = remote.dvr.inputs().count();
        let _ = update(&mut remote, key("n"));
        assert!(prompt_text(&remote).is_none());
        assert!(!remote.dvr.is_branching(), "n cancels");
        assert_eq!(
            remote.dvr.inputs().count(),
            logged,
            "a later replay would type the answer into the engine"
        );
    }

    #[test]
    fn the_chosen_frame_stays_on_screen_under_the_branch_confirm() {
        for (answer, branches) in [("y", true), ("n", false), ("<Esc>", false)] {
            let mut m = recorded();
            branch_back(&mut m, 2);
            let at = m.dvr.scrub_frame();
            assert_eq!(at, Some(7), "{answer}: b keeps the frame it was pressed on");
            let _ = update(&mut m, key("h"));
            assert_eq!(
                m.dvr.scrub_frame(),
                at,
                "{answer}: the frame holds for the check"
            );
            checked(&mut m, &[], false);
            assert!(prompt_text(&m).is_some(), "{answer}");
            assert_eq!(m.dvr.scrub_frame(), at, "{answer}: and under the confirm");
            m.note_recorded_frame_painted();
            let _ = update(&mut m, key(answer));
            assert!(
                prompt_text(&m).is_none(),
                "{answer}: the key answers the confirm"
            );
            assert_eq!(
                m.dvr.scrub_frame(),
                at.filter(|_| branches),
                "{answer}: a branch holds the frame until the editor is \
                 replaced, and a cancel closes it"
            );
            assert_eq!(m.dvr.is_branching(), branches, "{answer}");
            if branches {
                let _ = update(&mut m, key("q"));
                assert_eq!(m.dvr.scrub_frame(), at, "a key acts on nothing meanwhile");
                let _ = crate::update::prepare_branch(&mut m);
                assert!(m.dvr.scrub_frame().is_none(), "the replacement closes it");
            }
        }
    }

    #[test]
    fn a_click_or_paste_under_the_branch_confirm_never_reaches_the_engine() {
        let mut m = recorded();
        branch_back(&mut m, 2);
        checked(&mut m, &[], false);
        m.note_recorded_frame_painted();
        let logged = m.dvr.inputs().count();
        let mut effects = update(&mut m, Msg::Paste("text".to_owned()));
        effects.extend(update(
            &mut m,
            Msg::Mouse(MouseInput {
                button: "left".to_owned(),
                action: "press".to_owned(),
                modifier: String::new(),
                row: 1,
                col: 1,
            }),
        ));
        assert!(effects.is_empty(), "{effects:?}");
        assert_eq!(m.dvr.inputs().count(), logged, "nothing is recorded");
        assert!(prompt_text(&m).is_some(), "the confirm stays up");
        assert_eq!(m.dvr.scrub_frame(), Some(7), "over the frame it names");
    }

    #[test]
    fn backing_out_during_the_disk_check_cancels_the_confirm() {
        for close in ["q", "<Esc>"] {
            let mut m = recorded();
            branch_back(&mut m, 2);
            let _ = update(&mut m, key(close));
            assert!(m.dvr.scrub_frame().is_none(), "{close}");
            assert!(!m.dvr.is_asking(), "{close}: the ask ends with the scrub");
            checked(&mut m, &[], false);
            assert!(prompt_text(&m).is_none(), "{close}: no confirm on live");

            let _ = update(&mut m, invoke_msg("scrub"));
            let _ = m.dvr.take_step();
            checked(&mut m, &[], false);
            assert!(prompt_text(&m).is_none(), "{close}: nor on a new scrub");
            let _ = update(&mut m, key("h"));
            assert!(m.dvr.take_step().is_some(), "{close}: the scrub moves");
        }
    }

    #[test]
    fn only_closing_acts_while_the_disk_check_runs() {
        let mut m = recorded();
        branch_back(&mut m, 2);
        assert_eq!(disk_checks(&mut m), 1);
        let _ = std::iter::from_fn(|| m.dvr.take_step()).count();
        let mut effects = Vec::new();
        for k in ["e", "b", "h", "l", "g", "G"] {
            effects.extend(update(&mut m, key(k)));
        }
        assert!(effects.is_empty(), "{effects:?}");
        assert!(m.dvr.take_step().is_none(), "no move while asking");
        assert!(exports(&mut m).is_empty(), "no export while asking");
        assert_eq!(disk_checks(&mut m), 0, "no second check");
        assert_eq!(m.dvr.scrub_frame(), Some(7));
        for close in ["q", "<Esc>"] {
            let mut m = recorded();
            branch_back(&mut m, 2);
            let _ = update(&mut m, key(close));
            assert!(m.dvr.scrub_frame().is_none(), "{close} closes");
        }
    }

    #[test]
    fn a_confirm_under_a_prompt_the_engine_waits_on_closes_the_scrub() {
        let mut m = recorded();
        branch_back(&mut m, 2);
        let engine =
            PromptState::external_write_conflict_prompt("/w/a.rs".into(), "Reload?".into());
        m.push_overlay(engine.overlay_box(), OverlayKind::Prompt(engine));
        checked(&mut m, &[], false);
        assert!(
            m.dvr.scrub_frame().is_none(),
            "the live prompt is the one on screen"
        );
    }

    #[test]
    fn branch_across_an_engine_restart_asks_first() {
        let mut m = recorded();
        m.dvr.note_frame(4, 2);
        m.dvr.note_restart();
        m.dvr.note_frame(9, 2);
        branch_back(&mut m, 3);
        checked(&mut m, &[], false);
        let text = prompt_text(&m).unwrap();
        assert!(text.contains("restarted once"), "{text}");

        let mut before = recorded();
        before.dvr.note_frame(4, 2);
        before.dvr.note_restart();
        before.dvr.note_frame(9, 2);
        branch_back(&mut before, 6);
        checked(&mut before, &[], false);
        let text = prompt_text(&before).unwrap();
        assert!(!text.contains("restarted"), "{text}");
    }

    #[test]
    fn a_dvr_verb_runs_nothing_until_the_replay_drains() {
        let mut m = recorded();
        for k in [" ", "f", "v"] {
            let _ = update(&mut m, key(k));
        }
        let _ = update(&mut m, invoke_msg("scrub"));
        let _ = update(&mut m, key("q"));
        m.dvr.note_frame(10, 2);
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(11, 2);
        let replayed = branched(&mut m, 11, 11);
        assert_eq!(
            m.dvr.inputs().count(),
            5,
            "the replay is not logged twice, and the closing size is"
        );
        let _ = update(&mut m, invoke_msg("scrub"));
        assert!(
            m.dvr.scrub_frame().is_none(),
            "the scrub the replayed keys open again runs nothing"
        );
        flushed(&mut m, &replayed);
        let _ = update(&mut m, invoke_msg("scrub"));
        assert!(
            m.dvr.scrub_frame().is_some(),
            "a scrub asked for after the drain opens"
        );
    }

    /// Stages a branch from frame `at` that waits for the new engine's
    /// attach, the state between the replacement and its `VimEnter`.
    fn staged(m: &mut Model, at: u64) {
        m.dvr.open_scrub();
        m.dvr.show(at);
        let _ = update(m, key("b"));
        checked(m, &[], false);
        m.note_frame_painted();
        let _ = update(m, key("y"));
        let plan = std::iter::from_fn(|| m.dvr.take_request())
            .find_map(|r| match r {
                DvrRequest::Branch(plan) => Some(plan),
                _ => None,
            })
            .expect("y queues the branch");
        replaced(m, plan);
    }

    /// Replaces the editor for `plan` the way the loop does.
    fn replaced(m: &mut Model, plan: crate::native::dvr::BranchPlan) {
        let _ = m.dvr.close_scrub();
        m.dvr.branched(plan.at_frame, plan.replay);
        m.rearm_attach();
    }

    /// Attaches the replacement and answers the settle it is asked for.
    fn attached(m: &mut Model) {
        let sent = crate::update::take_attach(m);
        if let Some((generation, _)) = settle_asked(&sent) {
            let _ = update(m, Msg::ReplayFlushed { generation });
        }
    }

    #[test]
    fn a_replay_waits_for_the_attach() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        staged(&mut m, 10);
        assert!(crate::update::due_replay(&mut m).is_empty());
        assert!(m.dvr.has_replay());
        attached(&mut m);
        let replay = crate::update::due_replay(&mut m);
        assert!(format!("{:?}", replay[0]).contains("\"x\""), "{replay:?}");
        assert!(!m.dvr.has_replay());
        assert!(crate::update::due_replay(&mut m).is_empty(), "once");
    }

    #[test]
    fn keys_typed_while_a_replay_is_owed_land_after_it() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        staged(&mut m, 10);
        let mut early = update(&mut m, key("i"));
        early.extend(update(&mut m, Msg::Paste("p".to_owned())));
        assert!(early.is_empty(), "{early:?}");
        assert_eq!(
            m.dvr.inputs().count(),
            1,
            "nothing typed meanwhile is logged"
        );
        attached(&mut m);
        let mut sent = Vec::new();
        for msg in crate::update::due_replay(&mut m) {
            for effect in update(&mut m, msg) {
                if let Effect::Rpc(RpcCall::Input { notation }) = effect {
                    sent.push(notation);
                }
            }
        }
        assert_eq!(sent, ["x", "i"], "the replay reaches the engine first");
        let logged: Vec<_> = m.dvr.inputs().map(|i| i.kind).collect();
        use crate::native::dvr::InputKind;
        assert_eq!(
            logged,
            [
                InputKind::Key,
                InputKind::Resized,
                InputKind::Key,
                InputKind::Paste
            ],
            "the log reads in the order the engine got them"
        );
    }

    fn loaded(path: &str) -> Msg {
        Msg::DvrIo(DvrIoReply::ClipLoaded {
            path: path.to_owned(),
            left_out: 0,
        })
    }

    fn plays(m: &mut Model) -> Vec<String> {
        std::iter::from_fn(|| m.dvr.take_request())
            .filter_map(|r| match r {
                DvrRequest::Play(path) => Some(path),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_play_while_a_clip_loads_is_refused_naming_it() {
        let mut m = recorded();
        let _ = update(&mut m, invoke_msg("play /w/a.vdvr"));
        let _ = update(&mut m, invoke_msg("play /w/b.vdvr"));
        assert_eq!(plays(&mut m), ["/w/a.vdvr"], "one clip is read at a time");
        assert!(
            told_once(&m, "DVR play is busy: /w/a.vdvr is still being read."),
            "{:?}",
            m.engine.messages.entries
        );
        let _ = update(&mut m, loaded("/w/a.vdvr"));
        let _ = update(&mut m, invoke_msg("play /w/c.vdvr"));
        assert_eq!(plays(&mut m), ["/w/c.vdvr"], "a loaded clip ends the load");
        let failed = DvrIoReply::Failed {
            verb: "play",
            reason: "/w/c.vdvr: not a file".to_owned(),
        };
        let _ = update(&mut m, Msg::DvrIo(failed));
        let _ = update(&mut m, invoke_msg("play /w/d.vdvr"));
        assert_eq!(plays(&mut m), ["/w/d.vdvr"], "a failed read ends the load");
    }

    #[test]
    fn a_play_closes_the_clip_open_before_it_queues() {
        let mut m = recorded();
        let _ = update(&mut m, loaded("/w/a.vdvr"));
        let _ = update(&mut m, invoke_msg("play /w/b.vdvr"));
        assert!(m.dvr.clip().is_none(), "the open clip is closed first");
        assert_eq!(plays(&mut m), ["/w/b.vdvr"]);
    }

    #[test]
    fn a_clip_cut_to_fit_says_how_many_oldest_frames_were_left_out() {
        let mut m = recorded();
        let cut = DvrIoReply::ClipLoaded {
            path: "/w/a.vdvr".to_owned(),
            left_out: 40,
        };
        let _ = update(&mut m, Msg::DvrIo(cut));
        assert_eq!(m.dvr.clip(), Some("/w/a.vdvr"));
        assert_eq!(m.dvr.clip_left_out(), 40, "the clip's bar has no count");
        // a notice waits under the clip's frame and shows once it closes
        assert!(
            !format!("{:?}", m.engine.messages.entries).contains("not loaded"),
            "{:?}",
            m.engine.messages.entries
        );
        let _ = update(&mut m, invoke_msg("close"));
        assert_eq!(m.dvr.clip_left_out(), 0, "the count outlived its clip");
        let mut whole = recorded();
        let _ = update(&mut whole, loaded("/w/a.vdvr"));
        assert_eq!(whole.dvr.clip_left_out(), 0);
    }

    #[test]
    fn play_queues_a_clip_and_a_loaded_clip_opens_in_the_scrub() {
        let mut m = recorded();
        let _ = update(&mut m, invoke_msg("play"));
        assert!(
            told_once(&m, "DVR play needs a clip"),
            "{:?}",
            m.engine.messages.entries
        );
        let _ = update(&mut m, invoke_msg("play /w/a b.vdvr"));
        let plays: Vec<_> = std::iter::from_fn(|| m.dvr.take_request())
            .filter_map(|r| match r {
                DvrRequest::Play(path) => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(plays, ["/w/a b.vdvr"]);
        assert!(
            m.dvr.clip().is_none(),
            "nothing opens before the clip is read"
        );
        m.dirty = false;
        let _ = update(&mut m, loaded("/w/a b.vdvr"));
        assert!(m.dirty);
        assert_eq!(m.dvr.clip(), Some("/w/a b.vdvr"));
        assert!(m.dvr.scrub_frame().is_some());
        assert_eq!(m.dvr.take_step(), Some(ScrubStep::Newest));
        assert!(m.dvr.take_opened_clip());
        assert!(!m.dvr.take_opened_clip(), "once");
        let _ = update(&mut m, key("q"));
        assert!(m.dvr.clip().is_none() && m.dvr.scrub_frame().is_none());
    }

    #[test]
    fn a_clip_refuses_branch_and_export() {
        for refused in [key("b"), key("e"), invoke_msg("export /w/b.vdvr")] {
            let mut m = recorded();
            let _ = update(&mut m, loaded("/w/a.vdvr"));
            let _ = update(&mut m, refused.clone());
            let queued: Vec<_> = std::iter::from_fn(|| m.dvr.take_request()).collect();
            assert!(queued.is_empty(), "{refused:?}: {queued:?}");
            assert!(
                told_once(&m, "not available in a clip"),
                "{refused:?}: {:?}",
                m.engine.messages.entries
            );
            assert!(m.dvr.clip().is_none(), "the refusal shows the live screen");
        }
    }

    #[test]
    fn a_replayed_export_writes_nothing_however_late_it_arrives() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        let _ = update(&mut m, invoke_msg("export a.vdvr"));
        let _ = exports(&mut m);
        m.dvr.note_frame(10, 2);
        let replayed = branched(&mut m, 10, 10);
        let _ = update(
            &mut m,
            Msg::Resized {
                width: 100,
                height: 30,
            },
        );
        let _ = update(&mut m, key("j"));
        let _ = update(&mut m, invoke_msg("export a.vdvr"));
        let _ = update(&mut m, invoke_msg("scrub"));
        assert!(
            exports(&mut m).is_empty(),
            "the replayed export runs nothing"
        );
        assert!(m.dvr.scrub_frame().is_none(), "nor does any other verb");
        flushed(&mut m, &replayed);
        let _ = update(&mut m, invoke_msg("export b.vdvr"));
        assert_eq!(exports(&mut m), [Some("b.vdvr".to_owned())]);
    }

    #[test]
    fn a_restart_ends_the_drain() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let _ = branched(&mut m, 10, 10);
        assert!(m.dvr.draining());
        m.dvr.note_restart();
        let _ = update(&mut m, invoke_msg("scrub"));
        assert!(m.dvr.scrub_frame().is_some());
    }

    /// The keys `msgs` send to the engine, in order.
    fn inputs_sent(m: &mut Model, msgs: Vec<Msg>) -> Vec<String> {
        let mut sent = Vec::new();
        for msg in msgs {
            for effect in update(m, msg) {
                if let Effect::Rpc(RpcCall::Input { notation }) = effect {
                    sent.push(notation);
                }
            }
        }
        sent
    }

    /// A replacement that dies before its settle is answered is followed
    /// by one the replay waits on afresh: its own attach asks its own
    /// settle, held to the ceiling the branch's first attach armed, which
    /// no restart arms again. The input held meanwhile follows the replay
    /// into it once that settle answers, or goes alone where the ceiling
    /// elapses first.
    #[test]
    fn a_replacement_that_dies_before_it_settles_replays_into_the_next_one() {
        for answered in [false, true] {
            for settles in [true, false] {
                let mut m = recorded();
                let _ = update(&mut m, key("x"));
                m.dvr.branched(10, vec![key("x")]);
                m.rearm_attach();
                assert!(update(&mut m, key("i")).is_empty(), "held");
                let attach = crate::update::take_attach(&mut m);
                let (first, _) = settle_asked(&attach).expect("settle");
                let ceiling = ceiling_armed(&attach).expect("the ceiling");
                if answered {
                    let _ = update(&mut m, Msg::ReplayFlushed { generation: first });
                }
                let mut last = first;
                // the replacement dies twice, and recovery replaces it
                for _ in 0..2 {
                    m.dvr.note_restart();
                    m.rearm_attach();
                    assert!(
                        crate::update::due_replay(&mut m).is_empty(),
                        "replayed into a dead engine"
                    );
                    let stale = update(&mut m, Msg::ReplayUnanswered { generation: last });
                    assert!(stale.is_empty() && m.dvr.holds_paint(), "{stale:?}");
                    assert_eq!(told(&m, START_NOTICE), 0, "the dead one's bound spoke");
                    let attach = crate::update::take_attach(&mut m);
                    let (next, after) = settle_asked(&attach).expect("asked afresh");
                    assert!(next > last, "the dead engine's settle reused");
                    assert_eq!(after, REPLAY_ANSWER_BOUND);
                    assert_eq!(ceiling_armed(&attach), None, "the restart armed a ceiling");
                    last = next;
                }
                assert!(
                    crate::update::due_replay(&mut m).is_empty(),
                    "replayed ahead of the replacement's settle"
                );
                let _ = if settles {
                    update(&mut m, Msg::ReplayFlushed { generation: last })
                } else {
                    update(
                        &mut m,
                        Msg::ReplayUnanswered {
                            generation: ceiling,
                        },
                    )
                };
                assert_eq!(told(&m, ABANDON_NOTICE), usize::from(!settles));
                let replay = crate::update::due_replay(&mut m);
                let expected: &[&str] = if settles { &["x", "i"] } else { &["i"] };
                assert_eq!(
                    inputs_sent(&mut m, replay),
                    expected,
                    "answered={answered} settles={settles}"
                );
                assert!(!m.dvr.owes_input());
                let again = update(
                    &mut m,
                    Msg::ReplayUnanswered {
                        generation: ceiling,
                    },
                );
                assert!(again.is_empty(), "the ceiling spoke twice: {again:?}");
            }
        }
    }

    /// Past the hold armed at the confirm the screen shows the frame and
    /// what the branch waits on, with the keys queued behind it, while the
    /// replacement's settle never starts. `<C-c>` then drops the replay
    /// with a notice, and the queued keys go to the editor as it started,
    /// in order.
    #[test]
    fn the_hold_frees_the_screen_at_its_bound_and_ctrl_c_drops_the_replay() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        m.dvr.open_scrub();
        m.dvr.show(10);
        let _ = update(&mut m, key("b"));
        checked(&mut m, &[], false);
        m.note_frame_painted();
        let confirmed = update(&mut m, key("y"));
        let hold = match confirmed.as_slice() {
            [Effect::ScheduleReplayBound { after, generation }] if *after == HOLD_BOUND => {
                Some(*generation)
            }
            _ => None,
        }
        .expect("the confirm arms the hold");
        let plan = std::iter::from_fn(|| m.dvr.take_request())
            .find_map(|r| match r {
                DvrRequest::Branch(plan) => Some(plan),
                _ => None,
            })
            .expect("y queues the branch");
        replaced(&mut m, plan);
        let attach = crate::update::take_attach(&mut m);
        assert!(settle_asked(&attach).is_some());
        for notation in ["a", "b"] {
            assert!(
                update(&mut m, key(notation)).is_empty(),
                "{notation} overtook"
            );
        }
        assert!(m.dvr.holds_paint());
        m.dirty = false;
        assert!(update(&mut m, Msg::ReplayUnanswered { generation: hold }).is_empty());
        assert!(m.dirty, "the wait is never drawn");
        assert!(
            !m.dvr.holds_paint(),
            "the screen stays frozen past the hold"
        );
        assert_eq!(m.dvr.waiting_frame(), Some(10));
        assert_eq!(m.dvr.branch_wait(), Some((BranchPhase::Starting, 2)));
        assert!(m.dvr.has_replay(), "the hold dropped the replay");
        assert!(crate::update::due_replay(&mut m).is_empty());
        m.dirty = false;
        let _ = update(&mut m, key("c"));
        assert!(m.dirty, "the count of keys waiting is never drawn");
        assert_eq!(m.dvr.branch_wait(), Some((BranchPhase::Starting, 3)));
        let dropped = update(&mut m, key("<C-c>"));
        assert!(!dropped.is_empty(), "the drop said nothing");
        assert_eq!(told(&m, DROP_NOTICE), 1);
        assert!(!m.dvr.has_replay(), "the replay outlived <C-c>");
        assert_eq!(m.dvr.branch_wait(), Some((BranchPhase::Dropped, 3)));
        assert_eq!(m.dvr.waiting_frame(), Some(10), "the stopped editor shows");
        let held = crate::update::due_replay(&mut m);
        assert_eq!(inputs_sent(&mut m, held), ["a", "b", "c"]);
        assert!(!m.dvr.owes_input());
        assert_eq!(
            m.dvr.waiting_frame(),
            Some(10),
            "the frame went before a draw"
        );
        let _ = update(&mut m, Msg::Redraw(vec![UiEvent::Flush]));
        assert_eq!(
            m.dvr.waiting_frame(),
            None,
            "the fresh editor's draw stays hidden"
        );
    }

    /// `<C-c>` between the confirm and the replacement drops the replay
    /// the loop has yet to stage, and the keys before it go to the editor
    /// as it started.
    #[test]
    fn ctrl_c_before_the_replacement_starts_drops_its_replay() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        m.dvr.open_scrub();
        m.dvr.show(10);
        let _ = update(&mut m, key("b"));
        checked(&mut m, &[], false);
        m.note_frame_painted();
        let _ = update(&mut m, key("y"));
        let _ = update(&mut m, key("a"));
        let _ = update(&mut m, key("<C-c>"));
        assert_eq!(told(&m, DROP_NOTICE), 1);
        let _ = update(&mut m, key("<C-c>"));
        assert_eq!(told(&m, DROP_NOTICE), 1, "said twice");
        let plan = std::iter::from_fn(|| m.dvr.take_request())
            .find_map(|r| match r {
                DvrRequest::Branch(plan) => Some(plan),
                _ => None,
            })
            .expect("y queues the branch");
        replaced(&mut m, plan);
        assert!(!m.dvr.has_replay(), "the dropped replay was staged");
        let attach = crate::update::take_attach(&mut m);
        assert!(ceiling_armed(&attach).is_none(), "{attach:?}");
        let held = crate::update::due_replay(&mut m);
        assert_eq!(inputs_sent(&mut m, held), ["a", "<C-c>"]);
    }

    /// A key folded after the confirm with the scrub closed waits behind
    /// the branch, since the editor it would reach is being stopped.
    #[test]
    fn a_key_after_the_confirm_with_the_scrub_closed_waits_for_the_branch() {
        let mut m = recorded();
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        m.dvr.open_scrub();
        m.dvr.show(10);
        let _ = update(&mut m, key("b"));
        checked(&mut m, &[], false);
        m.note_frame_painted();
        let _ = update(&mut m, key("y"));
        let _ = m.dvr.close_scrub();
        assert!(
            update(&mut m, key("a")).is_empty(),
            "the key reached the stopped editor"
        );
        assert_eq!(m.dvr.branch_wait(), Some((BranchPhase::Starting, 1)));
    }

    /// A replacement whose startup stops at a prompt the launch's did not
    /// has its replay dropped at once, with a notice naming the prompt,
    /// and the keys typed at the frame meanwhile are not sent into it. One
    /// that stops at the prompt the launch did replays into it, since the
    /// recording holds the answer.
    #[test]
    fn a_startup_prompt_the_launch_never_showed_drops_the_replay() {
        for launch in [None, Some("hit-enter"), Some("input")] {
            let mut m = recorded();
            let settled = Msg::EngineSettled {
                after: Duration::from_millis(200),
                capped: false,
                prompted: launch.map(str::to_owned),
            };
            let _ = update(&mut m, settled);
            let _ = update(&mut m, key("x"));
            m.dvr.branched(10, vec![key("x")]);
            m.rearm_attach();
            let (generation, _) =
                settle_asked(&crate::update::take_attach(&mut m)).expect("the settle");
            assert!(update(&mut m, key("i")).is_empty(), "the key overtook");
            let pasted = Msg::Paste("p".to_owned());
            assert!(update(&mut m, pasted).is_empty(), "the paste overtook");
            let other = Msg::StartupPrompt {
                generation: generation + 1,
                kind: "input".to_owned(),
            };
            assert!(update(&mut m, other).is_empty(), "another engine's prompt");
            let prompt = Msg::StartupPrompt {
                generation,
                kind: "input".to_owned(),
            };
            let said = update(&mut m, prompt);
            let replay = crate::update::due_replay(&mut m);
            if launch == Some("input") {
                assert!(said.is_empty(), "{said:?}");
                assert_eq!(inputs_sent(&mut m, replay), ["x", "i"]);
                continue;
            }
            assert!(!said.is_empty(), "launch={launch:?}: nothing said");
            let entries = format!("{:?}", m.engine.messages.entries);
            assert!(
                entries.contains("stopped at an input prompt")
                    && entries.contains(
                        "the key typed meanwhile and the paste or click made meanwhile were not sent"
                    ),
                "{entries}"
            );
            assert!(!m.dvr.has_replay(), "launch={launch:?}: replayed into it");
            assert!(!m.dvr.holds_paint(), "the prompt is never shown");
            assert!(replay.is_empty(), "typed into the prompt: {replay:?}");
            assert!(
                m.dvr.markers().last().map(|(_, k)| *k) == Some(Marker::EngineRestart),
                "a later branch replays what never ran"
            );
            let answer = update(&mut m, key("<CR>"));
            assert!(reaches_engine(&answer), "the answer is held: {answer:?}");
        }
    }

    /// The replayed answer to a startup prompt both editors stopped at
    /// reaches the replacement, while the rest of the replay waits for its
    /// settle.
    #[test]
    fn a_replayed_answer_to_a_shared_startup_prompt_reaches_the_engine() {
        let mut m = recorded();
        let (launch, _) = settle_asked(&m.dvr.settle_attached()).expect("the launch's settle");
        let _ = update(&mut m, key("y"));
        let _ = update(&mut m, Msg::SettleStarted { generation: launch });
        let settled = Msg::EngineSettled {
            after: Duration::from_millis(200),
            capped: false,
            prompted: Some("input".to_owned()),
        };
        let _ = update(&mut m, settled);
        let _ = update(&mut m, key("x"));
        m.dvr.note_frame(10, 2);
        let replay = m.dvr.replay_until(10);
        m.dvr.branched(10, replay);
        m.rearm_attach();
        let (generation, _) =
            settle_asked(&crate::update::take_attach(&mut m)).expect("the settle");
        let prompt = Msg::StartupPrompt {
            generation,
            kind: "input".to_owned(),
        };
        let _ = update(&mut m, prompt);
        let answers = crate::update::due_replay(&mut m);
        assert_eq!(inputs_sent(&mut m, answers), ["y"], "the answer is held");
        assert!(m.dvr.has_replay(), "the rest ran ahead of the settle");
    }

    /// A key, paste or click folded between the confirm and the
    /// replacement follows the replay, and goes to the restarted engine
    /// when the replacement cannot start.
    #[test]
    fn input_folded_while_a_branch_is_confirmed_follows_it() {
        for starts in [true, false] {
            let mut m = recorded();
            let _ = update(&mut m, key("x"));
            m.dvr.note_frame(10, 2);
            m.dvr.open_scrub();
            m.dvr.show(10);
            let _ = update(&mut m, key("b"));
            checked(&mut m, &[], false);
            m.note_frame_painted();
            let _ = update(&mut m, key("y"));
            assert!(m.dvr.is_branching());
            let mut early = update(&mut m, key("i"));
            early.extend(update(&mut m, Msg::Paste("p".to_owned())));
            assert!(early.is_empty(), "{early:?}");
            let plan = std::iter::from_fn(|| m.dvr.take_request())
                .find_map(|r| match r {
                    DvrRequest::Branch(plan) => Some(plan),
                    _ => None,
                })
                .expect("y queues the branch");
            let _ = m.dvr.close_scrub();
            if starts {
                m.dvr.branched(plan.at_frame, plan.replay);
            } else {
                m.dvr.branch_failed();
                m.dvr.note_restart();
            }
            m.rearm_attach();
            assert!(update(&mut m, key("j")).is_empty(), "a later key overtakes");
            assert!(
                crate::update::due_replay(&mut m).is_empty(),
                "before the attach"
            );
            attached(&mut m);
            let sent: Vec<String> = crate::update::due_replay(&mut m)
                .into_iter()
                .flat_map(|msg| update(&mut m, msg))
                .filter_map(|effect| match effect {
                    Effect::Rpc(RpcCall::Input { notation }) => Some(notation),
                    Effect::Rpc(RpcCall::Paste { .. }) => Some("<paste>".to_owned()),
                    _ => None,
                })
                .collect();
            let expected: &[&str] = if starts {
                &["x", "i", "<paste>", "j"]
            } else {
                &["i", "<paste>", "j"]
            };
            assert_eq!(sent, expected, "starts={starts}");
            assert!(!m.dvr.owes_input());
        }
    }

    /// The launch's own settle sizes the bound a replacement's settle is
    /// held to, three times over, never under the floor, and a launch whose
    /// wait on a language server reached the cap sizes nothing.
    #[test]
    fn the_start_bound_scales_with_the_launchs_own_settle() {
        for (launch_ms, capped, bound_ms) in [
            (400, false, 3000),
            (1500, false, 4500),
            (1500, true, 3000),
            (5000, false, 10_000),
        ] {
            let mut m = recorded();
            let launch = crate::update::take_attach(&mut m);
            let asked = launch.iter().any(|effect| {
                matches!(
                    effect,
                    Effect::Rpc(RpcCall::FlushReplay { settle: Some(cap), .. })
                        if *cap == REPLAY_ANSWER_BOUND
                )
            });
            assert!(asked, "the launch is not asked to settle: {launch:?}");
            assert!(
                !launch
                    .iter()
                    .any(|e| matches!(e, Effect::ScheduleReplayBound { .. })),
                "nothing waits on the launch's settle: {launch:?}"
            );
            let after = Duration::from_millis(launch_ms);
            let prompted = None;
            let _ = update(
                &mut m,
                Msg::EngineSettled {
                    after,
                    capped,
                    prompted,
                },
            );
            let _ = update(
                &mut m,
                Msg::EngineSettled {
                    after: Duration::from_secs(60),
                    capped: false,
                    prompted: None,
                },
            );
            m.rearm_attach();
            assert!(
                settle_asked(&crate::update::take_attach(&mut m)).is_none(),
                "a restart with no replay is asked to settle"
            );
            let _ = update(&mut m, key("x"));
            m.dvr.branched(10, vec![key("x")]);
            m.rearm_attach();
            let (_, after) = settle_asked(&crate::update::take_attach(&mut m)).expect("settle");
            assert_eq!(
                after,
                Duration::from_millis(bound_ms),
                "launch {launch_ms} ms"
            );
        }
    }

    /// The drain's bound runs from the moment nvim starts the flush's
    /// callback, so replayed inputs that run past the bound's length raise
    /// no notice, and the bound armed then still asks again.
    #[test]
    fn replayed_inputs_that_outrun_the_bound_are_bounded_from_their_callback() {
        for answered in [true, false] {
            let mut m = recorded();
            let _ = update(&mut m, key("x"));
            m.dvr.note_frame(10, 2);
            let replayed = branched(&mut m, 10, 10);
            let flush = bounds(&replayed)[0];
            let early = update(
                &mut m,
                Msg::ReplayUnanswered {
                    generation: flush - 1,
                },
            );
            assert!(early.is_empty());
            let ran = update(&mut m, Msg::ReplayRan { generation: flush });
            let rearmed = ran.iter().find_map(|effect| match effect {
                Effect::ScheduleReplayBound { after, generation }
                    if *after == REPLAY_ANSWER_BOUND && *generation != flush =>
                {
                    Some(*generation)
                }
                _ => None,
            });
            assert_eq!(ran.len(), 1, "{ran:?}");
            let rearmed = rearmed.expect("the bound is armed again");
            assert!(
                update(&mut m, Msg::ReplayRan { generation: flush }).is_empty(),
                "armed twice"
            );
            let sent = update(&mut m, Msg::ReplayUnanswered { generation: flush });
            assert!(
                sent.is_empty(),
                "the bound from the send asked again: {sent:?}"
            );
            assert!(
                m.dvr.holds_paint(),
                "the bound from the send released paint"
            );
            assert_eq!(told(&m, UNANSWERED_NOTICE), 0);
            if answered {
                let _ = update(&mut m, Msg::ReplayFlushed { generation: flush });
                assert!(!m.dvr.draining());
                let late = update(
                    &mut m,
                    Msg::ReplayUnanswered {
                        generation: rearmed,
                    },
                );
                assert!(late.is_empty(), "{late:?}");
                assert_eq!(told(&m, UNANSWERED_NOTICE), 0);
            } else {
                let asked = update(
                    &mut m,
                    Msg::ReplayUnanswered {
                        generation: rearmed,
                    },
                );
                assert_eq!(bounds(&asked).len(), 1, "no newer flush: {asked:?}");
                assert_eq!(told(&m, UNANSWERED_NOTICE), 1);
                assert!(m.dvr.draining());
            }
        }
    }

    #[test]
    fn a_recorded_agent_list_new_or_end_types_nothing_on_replay() {
        for (verb, last, keys) in [
            (
                "agents",
                "a",
                &["j", "<CR>", "t", "e", "x", "t", "<CR>"][..],
            ),
            ("new", "n", &["t", "e", "x", "t", "<CR>"][..]),
            ("end", "x", &[][..]),
        ] {
            let mut m = recorded();
            m.ai_enabled = true;
            m.ai_trusted = true;
            m.fleet_mut().set_enabled(true);
            m.ai_panel_mut().session_id = Some("s1".to_owned());
            let lhs = format!("<Space>a{last}");
            let claimed = vec![
                crate::native::mappings::MappingClaim::new("ai", &lhs, false)
                    .with_keys(Some(lhs.clone()))
                    .with_verb(verb),
            ];
            let _ = update(
                &mut m,
                Msg::MappingsClaimed {
                    claimed,
                    colon_mapped: false,
                    generation: 0,
                },
            );
            let ai = |verb: &str| Msg::FeatureInvoke {
                generation: None,
                feature: "ai".to_owned(),
                verb: verb.to_owned(),
            };
            if verb != "new" {
                let _ = update(&mut m, ai("new"));
                let _ = update(&mut m, ai("close"));
            }
            for k in ["<Space>", "a", last] {
                let _ = update(&mut m, key(k));
            }
            let _ = update(&mut m, ai(verb));
            for k in keys {
                let _ = update(&mut m, key(k));
            }
            let _ = update(&mut m, ai("close"));
            m.dvr.note_frame(10, 2);
            let (count, front) = (m.fleet().count(), m.fleet().focused());

            let mut replayed = branched(&mut m, 10, 12);
            replayed.extend(update(&mut m, ai(verb)));

            let typed: Vec<String> = replayed
                .iter()
                .filter_map(|effect| match effect {
                    Effect::Rpc(RpcCall::Input { notation }) => Some(notation.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(typed, ["<Space>", "a", last], "{verb}");
            assert!(!reaches_agent(&replayed), "{verb}: {replayed:?}");
            assert_eq!(m.fleet().count(), count, "{verb}: no agent was started");
            assert_eq!(
                m.fleet().focused(),
                front,
                "{verb}: no agent was switched to"
            );
            assert_eq!(m.fleet().list_selected(), None, "{verb}");
        }
    }

    /// While the replay drains, nvim's hand-over of audio a replayed edit
    /// opened plays nothing, in the tile or with the terminal lent.
    #[test]
    fn audio_handed_over_while_the_replay_drains_plays_nothing() {
        for pane in [true, false] {
            let mut m = recorded();
            m.open = crate::native::open::OpenConfig {
                media: true,
                media_mode: crate::native::open::MediaMode::Pane,
                ..crate::native::open::OpenConfig::default()
            };
            m.media_pane_available = pane;
            let _ = update(&mut m, key("x"));
            m.dvr.note_frame(10, 2);
            let _ = branched(&mut m, 10, 12);
            assert!(m.dvr.draining(), "drains until nvim answers");
            let effects = update(
                &mut m,
                Msg::OpenHandedOver {
                    generation: None,
                    path: std::path::PathBuf::from("a.flac"),
                },
            );
            assert!(
                !effects
                    .iter()
                    .any(|e| matches!(e, Effect::Media(_) | Effect::LendTerminal(_))),
                "pane {pane}: {effects:?}"
            );
        }
    }
}
