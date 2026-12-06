//! The terminal's focus reports: each one told to nvim, whatever holds the
//! keyboard, and none of them a key. A gain also sends the check for files
//! changed elsewhere, one at a time.

use super::*;
use crate::msg::CheckTimeOutcome;

/// The focus calls among `effects`, in order.
fn told(effects: &[Effect]) -> Vec<bool> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::SetFocus { gained }) => Some(*gained),
            _ => None,
        })
        .collect()
}

fn picker() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "picker".to_string(),
        verb: "files".to_string(),
    }
}

/// The request ids of the checks over every shown buffer among `effects`.
fn checks(effects: &[Effect]) -> Vec<u64> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::ChecktimeShown { request_id }) => Some(*request_id),
            _ => None,
        })
        .collect()
}

/// The answer to the check numbered `request_id`, for `results`.
fn answered(request_id: u64, results: &[(&str, CheckTimeOutcome)]) -> Msg {
    Msg::CheckTimeReply {
        request_id,
        results: results
            .iter()
            .map(|(path, outcome)| (std::path::PathBuf::from(*path), *outcome))
            .collect(),
    }
}

/// How many questions about a file changed elsewhere are open.
fn questions(m: &Model) -> usize {
    m.overlays()
        .iter()
        .filter(|overlay| {
            matches!(&overlay.kind, OverlayKind::Prompt(p)
                if p.external_write_conflict_path().is_some())
        })
        .count()
}

const FILE: &str = "/elsewhere/notes.txt";

/// Folds the gain's check answering that [`FILE`] has unsaved text over a
/// change, and the frame that puts the question on screen.
fn asked_about_the_file(m: &mut Model) {
    let gained = checks(&update(m, Msg::FocusGained));
    let _ = update(
        m,
        answered(gained[0], &[(FILE, CheckTimeOutcome::Conflict)]),
    );
    assert_eq!(questions(m), 1);
    let unseen = update(m, key("r"));
    assert!(
        !unseen
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Checktime { .. }))),
        "a key typed before the question was drawn answers it: {unseen:?}"
    );
    assert_eq!(questions(m), 1);
    m.external_write_conflict_prompt_mut(std::path::Path::new(FILE))
        .unwrap()
        .note_shown();
}

#[test]
fn a_loss_tells_nvim_and_a_gain_tells_nvim_then_checks_the_shown_buffers() {
    let mut m = model();
    let lost = update(&mut m, Msg::FocusLost);
    assert_eq!(told(&lost), [false], "{lost:?}");
    assert_eq!(lost.len(), 1, "{lost:?}");
    let gained = update(&mut m, Msg::FocusGained);
    assert!(
        matches!(
            &gained[..],
            [
                Effect::Rpc(RpcCall::SetFocus { gained: true }),
                Effect::Rpc(RpcCall::ChecktimeShown { .. })
            ]
        ),
        "{gained:?}"
    );
}

/// Gains that arrive while a check is unanswered send the autocommand and
/// no second check. One check leaves when the answer lands, however many
/// gains waited for it.
#[test]
fn gains_behind_an_unanswered_check_are_owed_one_check_between_them() {
    let mut m = model();
    let first = checks(&update(&mut m, Msg::FocusGained));
    assert_eq!(first.len(), 1);
    for _ in 0..3 {
        let effects = update(&mut m, Msg::FocusGained);
        assert_eq!(told(&effects), [true], "{effects:?}");
        assert_eq!(checks(&effects), Vec::<u64>::new(), "{effects:?}");
    }
    let owed = checks(&update(&mut m, answered(first[0], &[])));
    assert_eq!(owed.len(), 1, "the gains that waited get one check");
    assert_ne!(owed, first);
    let settled = update(&mut m, answered(owed[0], &[]));
    assert_eq!(checks(&settled), Vec::<u64>::new(), "{settled:?}");
    assert_eq!(checks(&update(&mut m, Msg::FocusGained)).len(), 1);
}

/// The watcher names only the paths it watches, so a gain behind its check
/// still gets the whole look, once the watcher's is answered.
#[test]
fn a_gain_behind_the_watchers_check_checks_once_that_is_answered() {
    let mut m = model();
    let watched = update(
        &mut m,
        Msg::ExternalWritesDetected {
            paths: vec![FILE.into()],
        },
    );
    let [Effect::Rpc(RpcCall::Checktime { request_id, .. })] = &watched[..] else {
        panic!("{watched:?}");
    };
    let gained = update(&mut m, Msg::FocusGained);
    assert_eq!(checks(&gained), Vec::<u64>::new(), "{gained:?}");
    let reply = update(
        &mut m,
        answered(*request_id, &[(FILE, CheckTimeOutcome::Conflict)]),
    );
    assert_eq!(checks(&reply).len(), 1, "{reply:?}");
    assert_eq!(questions(&m), 1);
    // nvim answers a change it has already asked about as handled
    let _ = update(
        &mut m,
        answered(
            checks(&reply)[0],
            &[(FILE, CheckTimeOutcome::HandledSilently)],
        ),
    );
    assert_eq!(questions(&m), 1, "one question for one change");
}

/// The gain's check finds the change first and the watcher's check of the
/// same path lands behind it, as a conflict or as handled: one question.
#[test]
fn the_watcher_reporting_a_change_the_gain_found_leaves_one_question() {
    for late in [
        CheckTimeOutcome::Conflict,
        CheckTimeOutcome::HandledSilently,
    ] {
        let mut m = model();
        let gained = checks(&update(&mut m, Msg::FocusGained));
        let _ = update(
            &mut m,
            answered(gained[0], &[(FILE, CheckTimeOutcome::Conflict)]),
        );
        assert_eq!(questions(&m), 1);
        let watched = update(
            &mut m,
            Msg::ExternalWritesDetected {
                paths: vec![FILE.into()],
            },
        );
        let [Effect::Rpc(RpcCall::Checktime { request_id, .. })] = &watched[..] else {
            panic!("{watched:?}");
        };
        let _ = update(&mut m, answered(*request_id, &[(FILE, late)]));
        assert_eq!(questions(&m), 1, "{late:?}");
    }
}

/// A check the engine before this one took is answered by nobody, so the
/// engine that replaces it starts with none in flight.
#[test]
fn a_check_lost_with_its_engine_does_not_hold_back_the_next_gain() {
    let mut m = model();
    assert_eq!(checks(&update(&mut m, Msg::FocusGained)).len(), 1);
    let _ = update(&mut m, Msg::FocusGained);
    let attached = update(&mut m, Msg::EngineAttached);
    assert_eq!(checks(&attached), Vec::<u64>::new(), "nothing is replayed");
    assert_eq!(checks(&update(&mut m, Msg::FocusGained)).len(), 1);
}

/// The question takes the keyboard over the picker, and answering it gives
/// the keyboard back.
#[test]
fn a_gain_raises_the_question_over_the_picker_and_the_picker_gets_the_keyboard_back() {
    let mut m = model();
    let _ = update(&mut m, picker());
    asked_about_the_file(&mut m);
    let kept = update(&mut m, key("k"));
    assert!(kept.is_empty(), "keeping the text sends nothing: {kept:?}");
    assert_eq!(questions(&m), 0);
    let typed = update(&mut m, Msg::Paste("src".into()));
    assert!(
        matches!(&typed[..], [Effect::PickerQuery { needle, .. }] if needle == "src"),
        "the picker has the keyboard again: {typed:?}"
    );
}

/// The same over the agent panel: the question is answered first, with
/// the reload it asks for, and the panel holds the keyboard after it.
#[test]
fn a_gain_raises_the_question_over_the_ai_panel_and_the_panel_gets_the_keyboard_back() {
    let mut m = fleet_model();
    assert!(m.ai_panel().focused, "the panel holds the keyboard");
    asked_about_the_file(&mut m);
    let reload = update(&mut m, key("r"));
    assert!(
        matches!(
            &reload[..],
            [Effect::Rpc(RpcCall::Checktime { paths, force: true, .. })] if paths[..] == [FILE.to_string()]
        ),
        "{reload:?}"
    );
    assert_eq!(questions(&m), 0);
    assert!(m.ai_panel().focused, "the panel keeps the keyboard");
}

/// A terminal started behind another window reports a gain with no loss
/// before it, and tmux repeats a report when a client attaches, so each one
/// is passed on the way nvim's own terminal UI passes it.
#[test]
fn a_repeated_focus_report_is_told_again() {
    let mut m = model();
    let effects: Vec<Effect> = [
        Msg::FocusGained,
        Msg::FocusGained,
        Msg::FocusLost,
        Msg::FocusLost,
    ]
    .into_iter()
    .flat_map(|msg| update(&mut m, msg))
    .collect();
    assert_eq!(told(&effects), [true, true, false, false], "{effects:?}");
    assert_eq!(m.focus_gains, 2);
}

#[test]
fn a_focus_report_reaches_nvim_while_the_picker_holds_the_keyboard() {
    let mut m = model();
    let _ = update(&mut m, picker());
    let effects = update(&mut m, Msg::FocusGained);
    assert_eq!(told(&effects), [true], "{effects:?}");
    let typed = update(&mut m, Msg::Paste("src".into()));
    assert!(
        matches!(&typed[..], [Effect::PickerQuery { needle, .. }] if needle == "src"),
        "the picker keeps the keyboard: {typed:?}"
    );
}

#[test]
fn a_focus_report_reaches_nvim_while_the_ai_panel_holds_the_keyboard() {
    let mut m = fleet_model();
    assert!(m.ai_panel().focused, "the panel holds the keyboard");
    let effects = update(&mut m, Msg::FocusLost);
    assert_eq!(told(&effects), [false], "{effects:?}");
    assert!(m.ai_panel().focused, "the panel keeps the keyboard");
}

/// A key held as the start of a sequence waits for the key after it, and a
/// focus report is no key: it sends nothing typed, and the held key stays.
#[test]
fn a_focus_report_neither_sends_nor_drops_a_held_key() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let _ = typed(&mut m, &[" "]);
    assert!(m.submit_hold.holds_sequence(), "`<Space>` is held");
    for msg in [Msg::FocusLost, Msg::FocusGained] {
        let effects = update(&mut m, msg);
        assert_eq!(meta_inputs(&effects), Vec::<&str>::new(), "{effects:?}");
        assert_eq!(told(&effects).len(), 1, "{effects:?}");
        assert!(m.submit_hold.holds_sequence(), "the held key stays held");
    }
}

/// A recording is replayed into another engine, where a focus change the
/// person made while recording never happened.
#[test]
fn a_focus_report_is_left_out_of_a_recording() {
    let mut m = model();
    m.dvr.enable(1 << 20);
    let _ = update(&mut m, Msg::FocusLost);
    let _ = update(&mut m, Msg::FocusGained);
    assert_eq!(m.dvr.inputs().count(), 0);
}
