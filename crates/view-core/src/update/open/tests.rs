#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use super::{dispatch, open_chosen, sort, Sorted};
use crate::model::Model;
use crate::msg::{Effect, LoanOutcome, Msg, OpenIn, ReplyToken, RpcCall, TerminalLoan};
use crate::native::open::{OpenConfig, OpenTarget};
use crate::native::picker::Picked;
use crate::update::update;

fn target(path: &str) -> OpenTarget {
    OpenTarget {
        path: PathBuf::from(path),
        line: None,
    }
}

/// A local model with pictures and media both switched on.
fn both_on() -> Model {
    let mut m = Model::new();
    m.open = OpenConfig {
        image: true,
        media: true,
        ..OpenConfig::default()
    };
    m
}

#[test]
fn dispatch_sends_text_to_the_engine() {
    let mut m = both_on();
    let effects = dispatch(
        &mut m,
        vec![OpenTarget {
            path: PathBuf::from("src/main.rs"),
            line: Some(12),
        }],
        OpenIn::Vertical,
    );
    let picked = Picked::File {
        path: "src/main.rs".to_string(),
        line: Some(12),
    };
    let direct = open_chosen(&mut Model::new(), picked.clone(), OpenIn::Vertical);
    assert_eq!(format!("{effects:?}"), format!("{direct:?}"));
    assert!(
        matches!(
            effects.last(),
            Some(Effect::Rpc(RpcCall::OpenPicked { target, how: OpenIn::Vertical, .. }))
                if *target == picked
        ),
        "{effects:?}"
    );
    assert!(
        m.submit_hold.is_holding(),
        "a text open holds the keys behind it"
    );
}

#[test]
fn dispatch_batches_every_media_target_of_one_open() {
    let mut m = both_on();
    let targets = vec![
        target("a.mp4"),
        target("notes.md"),
        target("b.MKV"),
        target("c.flac"),
    ];
    assert_eq!(
        sort(&m, targets.clone()),
        Sorted {
            text: vec![target("notes.md")],
            images: Vec::new(),
            media: ["a.mp4", "b.MKV", "c.flac"].map(PathBuf::from).to_vec(),
        }
    );
    let effects = dispatch(&mut m, targets, OpenIn::Tab);
    let opens = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Rpc(RpcCall::OpenPicked { .. })))
        .count();
    assert_eq!(
        opens, 1,
        "only the text target reaches the engine: {effects:?}"
    );
}

#[test]
fn several_media_operands_go_to_one_run() {
    let mut m = both_on();
    m.open.player = PathBuf::from("/opt/mpv");
    m.caps = m.caps.with_kitty_graphics(true);
    let effects = dispatch(&mut m, vec![target("a.mp4"), target("b.ogg")], OpenIn::Tab);
    let [Effect::LendTerminal(loan)] = effects.as_slice() else {
        panic!("one loan for the whole batch: {effects:?}");
    };
    assert_eq!(
        *loan,
        TerminalLoan::Media {
            player: PathBuf::from("/opt/mpv"),
            paths: ["a.mp4", "b.ogg"].map(PathBuf::from).to_vec(),
            kitty_graphics: true,
        }
    );
    assert!(!m.submit_hold.is_holding(), "nvim never answers a video");
}

/// Every native line standing on `model`, oldest first.
fn notices(model: &Model) -> Vec<String> {
    model
        .engine
        .messages
        .entries
        .iter()
        .filter(|entry| entry.is_native())
        .filter_map(|entry| entry.content().first().map(|(_, line)| line.clone()))
        .collect()
}

fn returned(outcome: LoanOutcome) -> Vec<String> {
    let mut m = Model::new();
    m.dirty = false;
    let _effects = update(&mut m, Msg::TerminalReturned(outcome));
    assert!(m.dirty, "the screen the player left is not repainted");
    notices(&m)
}

#[test]
fn a_nonzero_player_exit_raises_a_notice() {
    assert_eq!(
        returned(LoanOutcome::PlayerExited { code: Some(2) }),
        ["The media player exited with code 2."]
    );
    for quiet in [Some(0), Some(4), None] {
        assert!(
            returned(LoanOutcome::PlayerExited { code: quiet }).is_empty(),
            "{quiet:?}"
        );
    }
    assert_eq!(
        returned(LoanOutcome::PlayerFailed("permission denied".into())),
        ["The media player did not start: permission denied."]
    );
}

#[test]
fn a_missing_player_names_the_player_it_looked_for() {
    assert_eq!(
        returned(LoanOutcome::PlayerMissing {
            player: PathBuf::from("mpv")
        }),
        ["The media player mpv was not found on PATH. Set [media] player."]
    );
    assert_eq!(
        returned(LoanOutcome::PlayerMissing {
            player: PathBuf::from("/opt/bin/vlc")
        }),
        ["The media player /opt/bin/vlc was not found. Set [media] player."]
    );
}

#[test]
fn dispatch_collects_every_picture_for_the_viewer_and_holds_nothing() {
    let mut m = both_on();
    let targets = vec![target("a.png"), target("b.JPEG")];
    assert_eq!(
        sort(&m, targets.clone()),
        Sorted {
            images: ["a.png", "b.JPEG"].map(PathBuf::from).to_vec(),
            ..Sorted::default()
        }
    );
    let effects = dispatch(&mut m, targets, OpenIn::Current);
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::DecodeImage { path, .. }] if path == &PathBuf::from("a.png")
        ),
        "one decode, for the first picture: {effects:?}"
    );
    assert!(!m.submit_hold.is_holding(), "nvim never answers a picture");
}

#[test]
fn dispatch_in_a_remote_session_sends_everything_to_text() {
    let m = both_on().with_remote(Some("box".to_string()));
    let targets = vec![target("a.png"), target("b.mp4"), target("c.rs")];
    assert_eq!(
        sort(&m, targets.clone()),
        Sorted {
            text: targets,
            ..Sorted::default()
        }
    );
}

#[test]
fn command_line_paths_open_in_the_current_window() {
    let mut m = Model::new();
    let effects = update(
        &mut m,
        Msg::OpenPaths {
            paths: vec![PathBuf::from("a.png")],
        },
    );
    assert!(
        matches!(
            effects.last(),
            Some(Effect::Rpc(RpcCall::OpenPicked {
                how: OpenIn::Current,
                ..
            }))
        ),
        "with pictures off a picture opens as text: {effects:?}"
    );
}

fn handoffs(model: &mut Model) -> Vec<RpcCall> {
    crate::update::theme::on_vim_enter(model, ReplyToken { msgid: 1 })
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(call @ RpcCall::RegisterOpenHandoff { .. }) => Some(call),
            _ => None,
        })
        .collect()
}

#[test]
fn every_vim_enter_hands_the_enabled_classes_to_the_engine() {
    let mut m = Model::new();
    m.open.media = true;
    let calls = handoffs(&mut m);
    assert!(
        matches!(
            calls.as_slice(),
            [RpcCall::RegisterOpenHandoff {
                image: false,
                media: true
            }]
        ),
        "{calls:?}"
    );
    assert_eq!(
        handoffs(&mut m).len(),
        1,
        "a replacement engine's VimEnter registers it again"
    );
    assert!(
        handoffs(&mut Model::new()).is_empty(),
        "both classes off registers nothing"
    );
    assert!(
        handoffs(&mut both_on().with_remote(Some("box".to_string()))).is_empty(),
        "a remote session registers nothing"
    );
}

#[test]
fn a_remote_session_opens_nothing_an_engine_hands_over() {
    let mut m = both_on().with_remote(Some("box".to_string()));
    for path in ["/far/a.png", "/far/b.mp4"] {
        let effects = update(
            &mut m,
            Msg::OpenHandedOver {
                generation: None,
                path: PathBuf::from(path),
            },
        );
        assert!(effects.is_empty(), "{path}: {effects:?}");
    }
}

#[test]
fn a_handed_over_path_view_opens_as_text_is_never_edited_back() {
    let mut m = both_on();
    for path in ["/w/.png", "/w/notes.txt"] {
        let effects = update(
            &mut m,
            Msg::OpenHandedOver {
                generation: None,
                path: PathBuf::from(path),
            },
        );
        assert!(effects.is_empty(), "{path} was answered: {effects:?}");
    }
    let mut pictures_off = Model::new();
    let effects = update(
        &mut pictures_off,
        Msg::OpenHandedOver {
            generation: None,
            path: PathBuf::from("/w/a.png"),
        },
    );
    assert!(effects.is_empty(), "a class turned off: {effects:?}");
    let effects = update(
        &mut m,
        Msg::OpenHandedOver {
            generation: None,
            path: PathBuf::from("/w/a.mp4"),
        },
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::LendTerminal(TerminalLoan::Media { paths, .. })]
                if paths == &[PathBuf::from("/w/a.mp4")]
        ),
        "{effects:?}"
    );
}
