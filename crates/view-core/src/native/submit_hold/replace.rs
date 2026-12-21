//! The hold behind a command that replaces the editor: a typed `:restart`,
//! `:connect` or `:detach`, the restart picked at a stalled or dead engine,
//! and the restart a lost connection asks for on its own.
//!
//! From the moment view takes the command, every later key, click and
//! paste is held in the order it came. None reaches the editor that is
//! leaving, which would read them as the last thing it does. Once the
//! replacement has run its `VimEnter`, the first message after it hands
//! the held input to the new editor whole, the way input typed during
//! launch is handed over. An editor that stays, because nvim refused the
//! command and reported the line, takes the held input itself.
//!
//! A leave view learns of only when it has happened (a mapping or a Lua
//! call running `:restart`, an engine that died) may have taken keys with
//! it that were sent and never answered. The keys typed after them are the
//! tail of the same burst, and replayed alone they run as normal-mode
//! commands in the new editor, where `ihello` arriving as `llo` moves the
//! cursor and edits the buffer. So in that case the held input is dropped
//! and a notice says how many inputs were dropped: dropping loses typing,
//! and replaying can change a buffer. Where every key sent had been
//! answered, nothing was lost and the held input is replayed. The held
//! input is dropped the same way where the hold ends at [`BOUND`] with the
//! connection to the leaving editor closed and nothing attached after it.
//!
//! The hold ends sooner where the editor raises a prompt, in the one that
//! is leaving or in the replacement's startup, so the keys answer it; where
//! view's own modal about the engine is open, so the keys reach it; where
//! a replacement attached owes a `VimEnter` past the attach deadline; where
//! a typed line nvim never ran as a command line is found to have left
//! nothing running; and at [`BOUND`].

use std::time::Duration;

use super::commands::{names_replace, names_view};
use super::{arm, arm_line, same_line, shows_a_prompt, Armed, SubmitHold};
use crate::model::Model;
use crate::msg::{Effect, EngineRequest, Msg};
use crate::native::speculate::{cmdline_backstop, SpecStamp};
use crate::native::supervision::WedgeKind;

/// The longest the hold stands. It covers the stop of the leaving editor,
/// the handshake with its replacement (five seconds at most) and the
/// replacement's startup; past it the held input goes where focus stands.
pub const BOUND: Duration = Duration::from_secs(10);

/// A replacement hold: how far the replacement has come, and what becomes
/// of the input held once the hold ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replacing {
    stage: Stage,
    /// Whether the held input is dropped where it would be released.
    drop: bool,
    /// Whether view asked for a restart behind this hold.
    restarting: bool,
}

/// How far an editor replacement has come while the hold stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The leaving editor may still be the one attached.
    Leaving,
    /// A replacement is attached and has not yet run its `VimEnter`.
    Attached,
    /// The replacement has run its `VimEnter`, and its takeover is under
    /// way, so the next message ends the hold.
    Entered,
}

/// What made an editor leave before view could hold the input behind it,
/// which says how many keys it never answered can be lost ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftBy {
    /// A key nvim ran as the leave (a mapping, `ZR`): the newest key it
    /// never answered may be that key, and only one behind it is lost.
    Key,
    /// The editor died or its connection closed, which no key asked for, so
    /// every key it never answered is lost.
    Death,
}

impl Armed {
    /// Whether the hold waits for nvim's report of its line, or a prompt
    /// or text mode that shows the line ran or never will.
    pub(super) fn reports(self) -> bool {
        match self {
            Self::Command => true,
            Self::Replace(replacing) => replacing.stage == Stage::Leaving,
            _ => false,
        }
    }
}

impl SubmitHold {
    /// Whether the input is held for an editor replacement.
    #[must_use]
    pub fn holds_replacement(&self) -> bool {
        matches!(self.held, Some((Armed::Replace(_), _)))
    }

    /// Drops the held input, unless it is held for an editor replacement,
    /// which keeps it for the replacement.
    pub(crate) fn drop_held_unless_replacing(&mut self) {
        if !self.holds_replacement() {
            let _ = self.take_held();
        }
    }

    /// Counts a key sent to nvim, which `answered` says went out with no
    /// earlier key still unanswered.
    pub(crate) fn count_unanswered(&mut self, answered: bool) {
        self.unanswered = if answered {
            1
        } else {
            self.unanswered.saturating_add(1)
        };
    }

    /// Notes nvim answering the keys sent to it.
    pub(crate) fn count_answered(&mut self) {
        self.unanswered = 0;
    }

    /// Forgets the keys nvim never answered once the newest of them is older
    /// than `backstop` at `now`: nvim read them long ago and answered with
    /// nothing to draw (`j` at the last line, an unmapped key). Kept while
    /// a wedge stands (`wedged`), since an editor that stopped reading and
    /// then died did lose them.
    pub(crate) fn age_unanswered(&mut self, now: SpecStamp, backstop: Duration, wedged: bool) {
        let stale = self
            .last_key
            .is_some_and(|sent| now.age_since(sent) >= backstop);
        if stale && !wedged {
            self.unanswered = 0;
        }
    }
}

/// Whether `msg` ends the hold `armed`, where it is a replacement hold,
/// judged ahead of the reading every other hold gets. `None` leaves `msg`
/// to that reading, which ends a hold still waiting on its typed line the
/// way it ends a `:View` line's hold.
pub(super) fn ended_by(hold: &SubmitHold, armed: Armed, msg: &Msg) -> Option<bool> {
    let Armed::Replace(Replacing { stage, .. }) = armed else {
        return None;
    };
    let typed = stage == Stage::Leaving && !hold.armed_line.is_empty();
    let prompted = matches!(msg, Msg::Redraw(events) if events.iter().any(shows_a_prompt));
    let ended = match msg {
        Msg::SubmitHoldExpired { generation } => *generation == hold.generation,
        Msg::AttachDeadline => stage == Stage::Attached,
        Msg::EngineAttached => false,
        // the editor stayed: nvim ran the line and reported it, its text
        // as typed or as a completion left it
        Msg::CommandLineRan { line } if stage == Stage::Leaving => {
            typed
                && !hold.reports_timed_out(line)
                && (same_line(&hold.armed_line, line)
                    || names_replace(line) && !hold.owes_unreported())
        }
        // nothing is left running and no key waits: nvim never ran the line
        // as a command line, and a replacement under way never answers
        Msg::LineReportRestored { armed } if typed => *armed >= hold.lines_armed,
        _ if stage == Stage::Entered || prompted => true,
        _ if stage == Stage::Leaving => return None,
        _ => false,
    };
    Some(ended)
}

/// Whether `msg` is the wake on which a typed replacement line asks nvim
/// whether anything is left running ([`ended_by`] reads the answer).
pub(super) fn probes(hold: &SubmitHold, msg: &Msg) -> bool {
    matches!(
        hold.held,
        Some((
            Armed::Replace(Replacing {
                stage: Stage::Leaving,
                ..
            }),
            _
        ))
    ) && !hold.armed_line.is_empty()
        && matches!(msg, Msg::SubmitHoldSettle { generation } if *generation == hold.generation)
}

/// Whether input arriving now ends a replacement hold: view's own modal
/// about the engine takes the keys, and a replacement that has run its
/// `VimEnter` takes them as any message would end the hold.
pub(super) fn released_by_input(model: &Model) -> bool {
    match model.submit_hold.held {
        Some((Armed::Replace(Replacing { stage, .. }), _)) => {
            stage == Stage::Entered || model.engine_busy().is_some()
        }
        _ => false,
    }
}

/// Whether a restart is already under way behind the hold standing: one
/// view asked for that is not waiting out a reconnect's backoff, or a
/// replacement already attached.
#[must_use]
pub(crate) fn restart_under_way(model: &Model) -> bool {
    match model.submit_hold.held {
        Some((
            Armed::Replace(Replacing {
                stage, restarting, ..
            }),
            _,
        )) => stage != Stage::Leaving || restarting && model.supervision.reconnect().is_none(),
        _ => false,
    }
}

/// Holds the input behind a submitted `line` that replaces the editor, or
/// else names a view command, and holds nothing behind any other line. A
/// line doing both, `:View tree | restart`, ends the editor its invocation
/// ran in. A replacing line also wakes once the link's backstop has passed,
/// to ask whether nvim ran it ([`probes`]).
pub(super) fn arm_submitted(model: &mut Model, line: String, opened: bool) -> Vec<Effect> {
    if names_replace(&line) {
        let armed = Armed::Replace(Replacing {
            stage: Stage::Leaving,
            drop: false,
            restarting: false,
        });
        let mut effects = arm_line(model, line, opened, armed, BOUND);
        effects.push(Effect::ScheduleSubmitSettle {
            after: cmdline_backstop(model),
            generation: model.submit_hold.generation,
        });
        return effects;
    }
    if names_view(&line) {
        let bound = cmdline_backstop(model);
        return arm_line(model, line, opened, Armed::Command, bound);
    }
    Vec::new()
}

/// Holds every later input for an editor about to be replaced, keeping
/// what a hold standing now already holds, ahead of it. `drop` says the
/// leaving editor may have taken keys sent before the hold, so the held
/// input is dropped where it would be released. A replacement hold already
/// standing is left as it is. Returns the effect arming [`BOUND`].
pub fn hold_for_replacement(model: &mut Model, drop: bool) -> Vec<Effect> {
    let hold = &mut model.submit_hold;
    if hold.holds_replacement() {
        return Vec::new();
    }
    let kept = hold.held.take().map(|(_, held)| held).unwrap_or_default();
    // a late report of an earlier line names no command this hold waits on
    hold.armed_line.clear();
    hold.armed_unshown = false;
    let armed = Armed::Replace(Replacing {
        stage: Stage::Leaving,
        drop,
        restarting: false,
    });
    let effects = arm(model, armed, BOUND);
    if let Some((_, held)) = &mut model.submit_hold.held {
        *held = kept;
    }
    effects
}

/// [`hold_for_replacement`] for a restart view asks for, with the restart
/// last among the effects, since the flow it answers with stops the pass.
pub(crate) fn hold_for_restart(model: &mut Model, drop: bool) -> Vec<Effect> {
    let mut effects = hold_for_replacement(model, drop);
    if let Some((Armed::Replace(replacing), _)) = &mut model.submit_hold.held {
        replacing.restarting = true;
    }
    effects.push(Effect::RestartEngine);
    effects
}

/// Arms [`BOUND`] afresh on a replacement hold standing, so it outlasts
/// another attempt to reach the replacement, and arms nothing where no
/// replacement hold stands. The bound armed before is spent.
#[must_use]
pub fn rearm_replacement(model: &mut Model) -> Vec<Effect> {
    let hold = &mut model.submit_hold;
    if !hold.holds_replacement() {
        return Vec::new();
    }
    hold.generation = hold.generation.wrapping_add(1);
    vec![Effect::ScheduleSubmitHold {
        after: BOUND,
        generation: hold.generation,
    }]
}

/// Keeps `input`, held while view waited for an editor to leave, behind
/// what a replacement hold keeps, so it is released, or dropped, with it.
/// Hands it back where no replacement hold stands.
#[must_use]
pub fn keep_for_replacement(model: &mut Model, input: Vec<Msg>) -> Vec<Msg> {
    match &mut model.submit_hold.held {
        Some((Armed::Replace(_), held)) => {
            held.extend(input);
            Vec::new()
        }
        _ => input,
    }
}

/// Whether the editor leaving now may have taken keys with it: no
/// replacement hold stood to keep them, and more keys went to it
/// unanswered than `by` allows for the key that may have caused the leave.
/// Read before the model forgets the leaving editor.
#[must_use]
pub fn leave_lost_keys(model: &Model, by: LeftBy) -> bool {
    let allowed = match by {
        LeftBy::Key => 1,
        LeftBy::Death => 0,
    };
    !model.submit_hold.holds_replacement()
        && model.engine.key_unanswered.is_some()
        && model.submit_hold.unanswered > allowed
}

/// Moves the replacement hold on with `msg`: the replacement's attach, then
/// its `VimEnter`.
pub(super) fn note_replacement(model: &mut Model, msg: &Msg) {
    let Some((Armed::Replace(Replacing { stage, .. }), _)) = &mut model.submit_hold.held else {
        return;
    };
    match msg {
        Msg::EngineAttached if *stage == Stage::Leaving => *stage = Stage::Attached,
        Msg::EngineRequest(EngineRequest::VimEnter { .. }) => *stage = Stage::Entered,
        _ => {}
    }
}

/// Ends the standing hold, handing back what it kept in the order it
/// arrived, or nothing where the hold drops it. A drop raises a notice
/// that counts what was dropped, and its effects come back beside it.
pub(crate) fn take_released(model: &mut Model) -> (Vec<Msg>, Vec<Effect>) {
    let dead = model.supervision.wedge() == Some(WedgeKind::Dead);
    let notice: fn(usize) -> String = match model.submit_hold.held {
        Some((Armed::Replace(Replacing { drop: true, .. }), _)) => dropped_input_notice,
        Some((Armed::Replace(Replacing { stage, .. }), _)) if dead && stage == Stage::Leaving => {
            unclaimed_input_notice
        }
        _ => return (model.submit_hold.take_held(), Vec::new()),
    };
    let held = model.submit_hold.take_held();
    if held.is_empty() {
        return (held, Vec::new());
    }
    model.dirty = true;
    let effects = model.engine.record_native_notice(notice(held.len()), false);
    (Vec::new(), effects)
}

/// What view says when it drops `count` inputs typed while the editor was
/// replaced, after keys typed just before them went to the editor that
/// closed. It counts the inputs and quotes none of them.
#[must_use]
pub fn dropped_input_notice(count: usize) -> String {
    format!(
        "View dropped {count} {} typed while the editor was replaced: \
         the keys typed just before them went to the editor that closed.",
        inputs(count)
    )
}

/// What view says when it drops `count` inputs held for a replacement that
/// never came up, with the connection to the editor before it closed. It
/// counts the inputs and quotes none of them.
#[must_use]
pub fn unclaimed_input_notice(count: usize) -> String {
    format!(
        "View dropped {count} {} typed while the editor was replaced: \
         no editor came up to take them.",
        inputs(count)
    )
}

/// The noun for `count` inputs.
fn inputs(count: usize) -> &'static str {
    if count == 1 {
        "input"
    } else {
        "inputs"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::UiEvent;
    use crate::msg::{Key, ReplyToken, RpcCall};
    use crate::native::supervision::{ReconnectProgress, RESTART_NOTATION};

    fn key(notation: &str) -> Msg {
        Msg::Key(Key {
            notation: notation.to_string(),
        })
    }

    fn normal_mode() -> Model {
        let mut model = Model::new();
        model.engine.mode.current = "normal".to_string();
        model
    }

    fn type_keys(model: &mut Model, keys: &[&str]) -> Vec<Effect> {
        keys.iter()
            .flat_map(|k| crate::update::update(model, key(k)))
            .collect()
    }

    /// Types `line` as a `:` command line and submits it.
    fn submit(model: &mut Model, line: &str) -> Vec<Effect> {
        let mut keys = vec![":".to_string()];
        keys.extend(line.chars().map(|c| match c {
            ' ' => "<Space>".to_string(),
            '|' => "<Bar>".to_string(),
            c => c.to_string(),
        }));
        keys.push("<CR>".to_string());
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        type_keys(model, &keys)
    }

    fn inputs(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Rpc(RpcCall::Input { notation }) => Some(notation.clone()),
                _ => None,
            })
            .collect()
    }

    const TYPED: [&str; 7] = ["i", "h", "e", "l", "l", "o", "<Esc>"];

    /// What the loop does to the model as one editor is torn down and the
    /// next is attached: the teardown `forget_engine` runs, the reattach's
    /// own closes, and the cutover's `EngineAttached`.
    fn replace_engine(model: &mut Model) -> Vec<Effect> {
        let mut effects =
            crate::update::prepare_reattach_after(model, crate::msg::Reattached::Restart);
        effects.extend(crate::update::forget_native_windows(model));
        model.engine.forget_overlays();
        model.forget_engine_windows();
        model.forget_engine_conflicts();
        model.rearm_attach();
        effects.extend(crate::update::update(model, Msg::EngineAttached));
        effects
    }

    fn vim_enter() -> Msg {
        Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 1 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        })
    }

    /// The replacement's `VimEnter`, and the first message after it, which
    /// nvim always sends: the takeover's answer.
    fn enter(model: &mut Model) -> Vec<Effect> {
        let mut effects = crate::update::update(model, vim_enter());
        effects.extend(crate::update::update(
            model,
            Msg::StdoutTtyClaimed { generation: 0 },
        ));
        effects
    }

    fn bound_of(effects: &[Effect]) -> Option<Duration> {
        effects.iter().find_map(|effect| match effect {
            Effect::ScheduleSubmitHold { after, .. } => Some(*after),
            _ => None,
        })
    }

    /// A hold re-armed while view tries the replacement again outlives the
    /// bound armed before it, and keeps every key for the replacement.
    #[test]
    fn a_rearmed_replacement_hold_outlives_its_first_bound() {
        let mut model = normal_mode();
        let submitted = submit(&mut model, "restart");
        let first = submitted.iter().find_map(|effect| match effect {
            Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
            _ => None,
        });
        assert!(first.is_some(), "the line armed no bound");
        let first = first.unwrap_or_default();
        assert!(inputs(&type_keys(&mut model, &TYPED[..3])).is_empty());
        let rearmed = rearm_replacement(&mut model);
        assert_eq!(bound_of(&rearmed), Some(BOUND));
        let spent = crate::update::update(&mut model, Msg::SubmitHoldExpired { generation: first });
        assert!(
            inputs(&spent).is_empty(),
            "the spent bound released {spent:?}"
        );
        assert!(
            model.submit_hold.holds_replacement(),
            "the spent bound ended the hold"
        );
        assert!(inputs(&type_keys(&mut model, &TYPED[3..])).is_empty());
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), TYPED);
        assert!(
            rearm_replacement(&mut model).is_empty(),
            "a bound was armed with no hold standing"
        );
    }

    #[test]
    fn keys_typed_behind_each_replacing_command_reach_the_next_editor_whole() {
        let lines = [
            "restart",
            "rest",
            "restart +qall!",
            "restart lua print(1)",
            "connect /tmp/other.sock",
            "connect! /tmp/other.sock",
            "conn /tmp/other.sock",
            "detach",
            "det",
            "w | restart",
            "silent restart",
        ];
        for line in lines {
            let mut model = normal_mode();
            let submitted = submit(&mut model, line);
            assert_eq!(
                inputs(&submitted).last().map(String::as_str),
                Some("<CR>"),
                "{line}: the line itself goes to nvim"
            );
            assert_eq!(bound_of(&submitted), Some(BOUND), "{line}: {submitted:?}");
            let behind = type_keys(&mut model, &TYPED);
            assert!(
                inputs(&behind).is_empty(),
                "{line}: nothing typed behind the line reaches the editor leaving: {behind:?}"
            );
            let attached = replace_engine(&mut model);
            assert!(inputs(&attached).is_empty(), "{line}: {attached:?}");
            let before_enter = crate::update::update(&mut model, vim_enter());
            assert!(inputs(&before_enter).is_empty(), "{line}: {before_enter:?}");
            let released =
                crate::update::update(&mut model, Msg::StdoutTtyClaimed { generation: 0 });
            assert_eq!(inputs(&released), TYPED, "{line}");
            assert!(!model.submit_hold.is_holding(), "{line}");
        }
    }

    #[test]
    fn keys_typed_during_the_attach_follow_the_keys_typed_before_it() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i", "h"]);
        let _ = replace_engine(&mut model);
        let later = type_keys(&mut model, &["e", "l"]);
        assert!(inputs(&later).is_empty(), "{later:?}");
        let _ = crate::update::update(&mut model, vim_enter());
        let released = type_keys(&mut model, &["l"]);
        assert_eq!(inputs(&released), ["i", "h", "e", "l", "l"]);
    }

    #[test]
    fn a_line_nvim_refused_to_run_hands_the_keys_to_the_editor_that_stayed() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &TYPED);
        let released = crate::update::update(
            &mut model,
            Msg::CommandLineRan {
                line: "restart".to_string(),
            },
        );
        assert_eq!(inputs(&released), TYPED);
        assert!(!model.submit_hold.is_holding());
    }

    #[test]
    fn the_report_of_an_earlier_line_keeps_the_keys_held() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "w");
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i"]);
        let early = crate::update::update(
            &mut model,
            Msg::CommandLineRan {
                line: "w".to_string(),
            },
        );
        assert!(inputs(&early).is_empty(), "{early:?}");
        assert!(model.submit_hold.holds_replacement());
    }

    #[test]
    fn a_prompt_in_the_replacements_startup_takes_the_keys() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["e"]);
        let _ = replace_engine(&mut model);
        let prompt = Msg::Redraw(vec![UiEvent::CmdlineShow {
            content: Vec::new(),
            pos: 0,
            firstc: String::new(),
            prompt: "Name: ".to_string(),
            indent: 0,
            level: 1,
        }]);
        let released = crate::update::update(&mut model, prompt);
        assert_eq!(
            inputs(&released),
            ["e"],
            "{released:?} {:?}",
            model.submit_hold.held
        );
    }

    #[test]
    fn the_attach_deadline_ends_a_hold_whose_replacement_never_entered() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["x"]);
        let _ = replace_engine(&mut model);
        let released = crate::update::update(&mut model, Msg::AttachDeadline);
        assert_eq!(inputs(&released), ["x"]);
    }

    #[test]
    fn the_bound_releases_the_keys_where_nothing_else_ends_the_hold() {
        let mut model = normal_mode();
        let submitted = submit(&mut model, "restart");
        let generation = submitted
            .iter()
            .find_map(|effect| match effect {
                Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
                _ => None,
            })
            .unwrap_or_default();
        assert!(bound_of(&submitted).is_some(), "the line arms its bound");
        let _ = type_keys(&mut model, &["x"]);
        let released = crate::update::update(&mut model, Msg::SubmitHoldExpired { generation });
        assert_eq!(inputs(&released), ["x"]);
    }

    #[test]
    fn the_restart_picked_at_a_stalled_engine_holds_the_keys_behind_it() {
        let mut model = normal_mode();
        let _ = crate::update::update(
            &mut model,
            Msg::EngineLiveness {
                wedge: Some(WedgeKind::ReadSide),
                observed_for: Duration::from_secs(12),
            },
        );
        let picked = type_keys(&mut model, &[RESTART_NOTATION]);
        let restart = picked
            .iter()
            .position(|effect| matches!(effect, Effect::RestartEngine));
        // effects behind the restart are never run: it stops the pass
        assert!(
            restart.is_some_and(|at| bound_of(&picked[..at]).is_some()),
            "{picked:?}"
        );
        assert_eq!(bound_of(&picked), Some(BOUND));
        let behind = type_keys(&mut model, &TYPED);
        assert!(inputs(&behind).is_empty(), "{behind:?}");
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), TYPED);
    }

    #[test]
    fn a_restart_after_a_death_replays_the_keys_when_none_was_lost() {
        let mut model = normal_mode();
        let asked = crate::update::update(
            &mut model,
            Msg::EngineLiveness {
                wedge: Some(WedgeKind::Dead),
                observed_for: Duration::ZERO,
            },
        );
        assert!(
            matches!(asked.last(), Some(Effect::RestartEngine)),
            "{asked:?}"
        );
        let _ = type_keys(&mut model, &TYPED);
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), TYPED);
    }

    #[test]
    fn a_restart_after_a_death_that_took_keys_drops_the_rest_of_the_burst() {
        let mut model = normal_mode();
        send_unanswered(&mut model, &["i", "h"]);
        assert!(leave_lost_keys(&model, LeftBy::Death));
        let _ = crate::update::update(
            &mut model,
            Msg::EngineLiveness {
                wedge: Some(WedgeKind::Dead),
                observed_for: Duration::ZERO,
            },
        );
        let _ = type_keys(&mut model, &["e", "l", "l", "o", "<Esc>"]);
        let _ = replace_engine(&mut model);
        let released = enter(&mut model);
        assert!(inputs(&released).is_empty(), "{released:?}");
        assert!(!model.submit_hold.is_holding());
        let told = model
            .engine
            .messages
            .entries
            .iter()
            .any(|entry| format!("{entry:?}").contains(&dropped_input_notice(5)));
        assert!(told, "the drop is told with its count");
    }

    /// Sends `keys` to nvim, none of which it answers.
    fn send_unanswered(model: &mut Model, keys: &[&str]) {
        for (key, at) in keys.iter().zip(1..) {
            for effect in type_keys(model, &[key]) {
                if let Effect::Rpc(call) = &effect {
                    let stamp = crate::native::speculate::SpecStamp::new(Duration::from_millis(at));
                    crate::native::speculate::fold_engine_call(model, call, stamp);
                }
            }
        }
    }

    #[test]
    fn the_one_key_a_leaving_editor_never_answered_loses_nothing_behind_it() {
        let mut model = normal_mode();
        send_unanswered(&mut model, &["R"]);
        assert!(
            !leave_lost_keys(&model, LeftBy::Key),
            "the key may be the one that left"
        );
        send_unanswered(&mut model, &["i"]);
        assert!(
            leave_lost_keys(&model, LeftBy::Key),
            "a key behind it went unanswered"
        );
    }

    #[test]
    fn one_key_an_editor_that_died_never_answered_is_a_lost_key() {
        let mut model = normal_mode();
        send_unanswered(&mut model, &["i"]);
        assert!(leave_lost_keys(&model, LeftBy::Death));
        let _ = crate::update::update(&mut model, liveness(Some(WedgeKind::Dead)));
        let _ = type_keys(&mut model, &["h", "e", "l", "l", "o", "<Esc>"]);
        let _ = replace_engine(&mut model);
        let released = enter(&mut model);
        assert!(inputs(&released).is_empty(), "{released:?}");
        assert!(told(&model, &dropped_input_notice(6)));
    }

    fn liveness(wedge: Option<WedgeKind>) -> Msg {
        Msg::EngineLiveness {
            wedge,
            observed_for: Duration::from_secs(12),
        }
    }

    /// Whether a notice reading `text` is in the message history.
    fn told(model: &Model, text: &str) -> bool {
        model
            .engine
            .messages
            .entries
            .iter()
            .any(|entry| format!("{entry:?}").contains(text))
    }

    /// Whether any notice says inputs were dropped.
    fn told_of_a_drop(model: &Model) -> bool {
        told(model, "View dropped")
    }

    fn restarts(effects: &[Effect]) -> usize {
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::RestartEngine))
            .count()
    }

    fn held_count(model: &Model) -> usize {
        model
            .submit_hold
            .held
            .as_ref()
            .map_or(0, |(_, held)| held.len())
    }

    fn generation_of(effects: &[Effect]) -> u64 {
        effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[test]
    fn f5_at_a_dead_link_waiting_to_reconnect_asks_for_the_restart_at_once() {
        for drop in [false, true] {
            let mut model = normal_mode();
            let _ = hold_for_replacement(&mut model, drop);
            let _ = type_keys(&mut model, &["i", "x"]);
            let _ = model
                .supervision
                .note_reconnect(Some(ReconnectProgress::new(2, 5)));
            let _ = crate::update::update(&mut model, liveness(Some(WedgeKind::Dead)));
            let asked = type_keys(&mut model, &[RESTART_NOTATION]);
            assert_eq!(restarts(&asked), 1, "drop {drop}: {asked:?}");
            assert!(inputs(&asked).is_empty(), "drop {drop}: {asked:?}");
            assert_eq!(held_count(&model), 2, "drop {drop}: the key is not held");
            let again = type_keys(&mut model, &[RESTART_NOTATION]);
            assert_eq!(restarts(&again), 1, "drop {drop}: still waiting: {again:?}");
            let _ = model.supervision.note_reconnect(None);
            let _ = crate::update::update(&mut model, liveness(None));
            let _ = replace_engine(&mut model);
            let released = enter(&mut model);
            if drop {
                assert!(inputs(&released).is_empty(), "{released:?}");
                assert!(told(&model, &dropped_input_notice(2)));
            } else {
                assert_eq!(inputs(&released), ["i", "x"]);
            }
        }
    }

    #[test]
    fn f5_at_an_editor_stalled_behind_a_typed_restart_asks_once() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i"]);
        let _ = crate::update::update(&mut model, liveness(Some(WedgeKind::ReadSide)));
        let asked = type_keys(&mut model, &[RESTART_NOTATION]);
        assert_eq!(restarts(&asked), 1, "{asked:?}");
        let again = type_keys(&mut model, &[RESTART_NOTATION, "x"]);
        assert_eq!(restarts(&again), 0, "{again:?}");
        assert!(inputs(&again).is_empty(), "{again:?}");
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), ["i", "x"]);
    }

    #[test]
    fn a_second_f5_behind_a_restart_under_way_reaches_no_editor() {
        let mut model = normal_mode();
        let _ = crate::update::update(&mut model, liveness(Some(WedgeKind::ReadSide)));
        let first = type_keys(&mut model, &[RESTART_NOTATION]);
        assert_eq!(restarts(&first), 1, "{first:?}");
        let second = type_keys(&mut model, &[RESTART_NOTATION, "j"]);
        assert_eq!(restarts(&second), 0, "{second:?}");
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), ["j"]);
    }

    #[test]
    fn f5_pressed_as_the_engine_dies_and_restarts_reaches_no_editor() {
        let mut model = normal_mode();
        let died = crate::update::update(&mut model, liveness(Some(WedgeKind::Dead)));
        assert_eq!(restarts(&died), 1, "{died:?}");
        let pressed = type_keys(&mut model, &[RESTART_NOTATION, "j"]);
        assert_eq!(restarts(&pressed), 0, "{pressed:?}");
        let _ = crate::update::update(&mut model, liveness(None));
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), ["j"]);
        assert!(!told_of_a_drop(&model));
    }

    #[test]
    fn keys_nvim_never_answered_long_ago_are_no_lost_keys_at_a_death() {
        let mut model = normal_mode();
        send_unanswered(&mut model, &["j", "j", "j", "j"]);
        crate::native::speculate::fold_expiry(&mut model, SpecStamp::new(Duration::from_secs(60)));
        let _ = crate::update::update(&mut model, liveness(Some(WedgeKind::Dead)));
        let _ = type_keys(&mut model, &TYPED);
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), TYPED);
        assert!(!told_of_a_drop(&model));
    }

    #[test]
    fn keys_an_editor_stalled_on_and_then_died_with_stay_lost_keys() {
        let mut model = normal_mode();
        send_unanswered(&mut model, &["i", "h"]);
        let _ = crate::update::update(&mut model, liveness(Some(WedgeKind::ReadSide)));
        crate::native::speculate::fold_expiry(&mut model, SpecStamp::new(Duration::from_secs(60)));
        assert!(leave_lost_keys(&model, LeftBy::Death));
    }

    /// A detach ends view whatever is held behind it, at any point of the
    /// hold. The held input has no editor left to reach, so it goes nowhere.
    #[test]
    fn view_ends_on_a_typed_detach_whatever_is_held_behind_it() {
        let down = Msg::EngineDown(crate::msg::ExitInfo {
            code: Some(0),
            by_signal: false,
        });
        for probed in [false, true] {
            let mut model = normal_mode();
            let submitted = submit(&mut model, "detach");
            let _ = type_keys(&mut model, &TYPED);
            let mut effects = Vec::new();
            if probed {
                let generation = submitted
                    .iter()
                    .find_map(|effect| match effect {
                        Effect::ScheduleSubmitSettle { generation, .. } => Some(*generation),
                        _ => None,
                    })
                    .unwrap_or_default();
                effects.extend(crate::update::update(
                    &mut model,
                    Msg::SubmitHoldSettle { generation },
                ));
            }
            effects.extend(crate::update::update(&mut model, down.clone()));
            assert!(
                effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::Quit { exit_code: 0 })),
                "probed {probed}: {effects:?}"
            );
            assert!(inputs(&effects).is_empty(), "probed {probed}: {effects:?}");
            assert!(!model.running, "probed {probed}");
        }
    }

    #[test]
    fn a_replacing_line_nvim_never_ran_as_a_command_line_ends_on_the_probe() {
        let mut model = normal_mode();
        let submitted = submit(&mut model, "connect /a.sock");
        let wake = submitted
            .iter()
            .find_map(|effect| match effect {
                Effect::ScheduleSubmitSettle { after, generation } => Some((*after, *generation)),
                _ => None,
            })
            .unwrap_or_default();
        // the line wakes at the link's backstop
        assert_eq!(wake.0, crate::native::speculate::cmdline_backstop(&model));
        let _ = type_keys(&mut model, &["n"]);
        let probe = crate::update::update(&mut model, Msg::SubmitHoldSettle { generation: wake.1 });
        let armed = probe
            .iter()
            .find_map(|effect| match effect {
                Effect::Rpc(RpcCall::RestoreLineReport { armed }) => Some(*armed),
                _ => None,
            })
            .unwrap_or_default();
        assert!(armed > 0, "the wake asks what is left running: {probe:?}");
        assert!(model.submit_hold.holds_replacement(), "{probe:?}");
        let stale = crate::update::update(
            &mut model,
            Msg::LineReportRestored {
                armed: armed.wrapping_sub(1),
            },
        );
        assert!(
            inputs(&stale).is_empty(),
            "an older line's answer: {stale:?}"
        );
        let released = crate::update::update(&mut model, Msg::LineReportRestored { armed });
        assert_eq!(inputs(&released), ["n"]);
        assert!(!model.submit_hold.is_holding());
    }

    #[test]
    fn the_probes_answer_ends_no_hold_once_the_replacement_attached() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let armed = model.submit_hold.lines_armed;
        let _ = type_keys(&mut model, &["n"]);
        let _ = replace_engine(&mut model);
        let answered = crate::update::update(&mut model, Msg::LineReportRestored { armed });
        assert!(inputs(&answered).is_empty(), "{answered:?}");
        assert!(model.submit_hold.holds_replacement());
    }

    #[test]
    fn a_refused_line_whose_text_nvim_completed_hands_back_the_keys() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "rest");
        let _ = type_keys(&mut model, &["x"]);
        let released = crate::update::update(
            &mut model,
            Msg::CommandLineRan {
                line: "restart".to_string(),
            },
        );
        assert_eq!(inputs(&released), ["x"]);
    }

    #[test]
    fn a_line_read_as_replacing_by_mistake_is_released_by_its_report() {
        for line in ["s/a|restart/b/", "echo \"a|detach\""] {
            let mut model = normal_mode();
            let submitted = submit(&mut model, line);
            assert_eq!(bound_of(&submitted), Some(BOUND), "{line}");
            let _ = type_keys(&mut model, &["x"]);
            let released = crate::update::update(
                &mut model,
                Msg::CommandLineRan {
                    line: line.to_string(),
                },
            );
            assert_eq!(inputs(&released), ["x"], "{line}");
        }
    }

    #[test]
    fn the_bound_with_no_editor_left_drops_the_keys_and_says_how_many() {
        let mut model = normal_mode();
        model.supervision.auto_restart = false;
        let submitted = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i", "x"]);
        let _ = crate::update::update(&mut model, liveness(Some(WedgeKind::Dead)));
        let generation = generation_of(&submitted);
        let expired = crate::update::update(&mut model, Msg::SubmitHoldExpired { generation });
        assert!(inputs(&expired).is_empty(), "{expired:?}");
        assert!(told(&model, &unclaimed_input_notice(2)));
    }

    #[test]
    fn a_replacement_that_never_comes_up_ends_at_the_bound() {
        let mut model = normal_mode();
        let picked = crate::update::update(&mut model, liveness(Some(WedgeKind::Dead)));
        let _ = type_keys(&mut model, &["x"]);
        let expired = crate::update::update(
            &mut model,
            Msg::SubmitHoldExpired {
                generation: generation_of(&picked),
            },
        );
        assert!(inputs(&expired).is_empty(), "{expired:?}");
        assert!(told(&model, &unclaimed_input_notice(1)));
        assert!(!model.submit_hold.is_holding());
    }

    #[test]
    fn the_bound_releases_the_keys_once_a_replacement_attached_or_entered() {
        for entered in [false, true] {
            let mut model = normal_mode();
            let submitted = submit(&mut model, "restart");
            let _ = type_keys(&mut model, &["x"]);
            let _ = replace_engine(&mut model);
            if entered {
                let _ = crate::update::update(&mut model, vim_enter());
            }
            let expired = crate::update::update(
                &mut model,
                Msg::SubmitHoldExpired {
                    generation: generation_of(&submitted),
                },
            );
            assert_eq!(inputs(&expired), ["x"], "entered {entered}");
        }
    }

    #[test]
    fn a_second_replacement_while_one_stands_keeps_every_key_in_order() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i"]);
        assert!(hold_for_replacement(&mut model, true).is_empty());
        let _ = type_keys(&mut model, &["x"]);
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), ["i", "x"]);
    }

    #[test]
    fn a_crash_after_the_replacement_attached_keeps_the_keys_for_the_next() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i"]);
        let _ = replace_engine(&mut model);
        let died = crate::update::update(&mut model, liveness(Some(WedgeKind::Dead)));
        assert_eq!(restarts(&died), 1, "{died:?}");
        let _ = type_keys(&mut model, &["x"]);
        let _ = crate::update::update(&mut model, liveness(None));
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), ["i", "x"]);
    }

    #[test]
    fn a_vim_enter_staged_ahead_of_the_attach_still_waits_for_it() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i", "x"]);
        let entered = crate::update::update(&mut model, vim_enter());
        assert!(inputs(&entered).is_empty(), "{entered:?}");
        let attached = replace_engine(&mut model);
        assert!(inputs(&attached).is_empty(), "{attached:?}");
        let resized = crate::update::update(
            &mut model,
            Msg::Resized {
                width: 80,
                height: 24,
            },
        );
        assert_eq!(inputs(&resized), ["i", "x"]);
    }

    #[test]
    fn a_paste_and_a_click_held_behind_a_restart_are_replayed_in_order() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i"]);
        let _ = crate::update::update(&mut model, Msg::Paste("text".to_string()));
        let click = Msg::Mouse(crate::msg::MouseInput {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            row: 5,
            col: 10,
        });
        let _ = crate::update::update(&mut model, click);
        let _ = replace_engine(&mut model);
        let _ = crate::update::update(&mut model, vim_enter());
        assert!(released_by_input(&model));
        let (held, notices) = take_released(&mut model);
        assert!(notices.is_empty(), "{notices:?}");
        let order: Vec<&str> = held
            .iter()
            .map(|msg| match msg {
                Msg::Key(_) => "key",
                Msg::Paste(text) if text == "text" => "paste",
                Msg::Mouse(input) if (input.row, input.col) == (5, 10) => "click",
                _ => "other",
            })
            .collect();
        assert_eq!(order, ["key", "paste", "click"], "{held:?}");
    }

    #[test]
    fn a_hold_armed_at_the_attach_waits_for_the_replacements_vim_enter() {
        let mut model = normal_mode();
        let armed = hold_for_replacement(&mut model, false);
        assert_eq!(bound_of(&armed), Some(BOUND));
        let _ = replace_engine(&mut model);
        let _ = type_keys(&mut model, &["i", "x"]);
        assert_eq!(inputs(&enter(&mut model)), ["i", "x"]);
    }

    #[test]
    fn a_replacement_hold_keeps_the_keys_a_standing_hold_kept() {
        let mut model = normal_mode();
        let _ = submit(&mut model, "View tree");
        let _ = type_keys(&mut model, &["j"]);
        let _ = hold_for_replacement(&mut model, false);
        let _ = type_keys(&mut model, &["k"]);
        let _ = replace_engine(&mut model);
        assert_eq!(inputs(&enter(&mut model)), ["j", "k"]);
    }

    #[test]
    fn the_modal_about_the_engine_takes_a_key_typed_while_keys_are_held() {
        let mut model = normal_mode();
        model.supervision.auto_restart = false;
        let _ = submit(&mut model, "restart");
        let _ = type_keys(&mut model, &["i"]);
        let _ = crate::update::update(
            &mut model,
            Msg::EngineLiveness {
                wedge: Some(WedgeKind::Dead),
                observed_for: Duration::ZERO,
            },
        );
        assert!(model.engine_busy().is_some());
        let _ = type_keys(&mut model, &["x"]);
        assert!(!model.submit_hold.holds_replacement());
    }

    #[test]
    fn a_line_naming_no_replacing_command_holds_nothing() {
        for line in ["res 10", "re file", "de", "con", "echo 'restart'"] {
            let mut model = normal_mode();
            let submitted = submit(&mut model, line);
            assert!(bound_of(&submitted).is_none(), "{line}: {submitted:?}");
            assert_eq!(inputs(&type_keys(&mut model, &["j"])), ["j"], "{line}");
        }
    }
}
