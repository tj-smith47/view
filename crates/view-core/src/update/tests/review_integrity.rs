//! A review writes only over the text it was computed against, only on the
//! engine it was bound to, and says what reached the buffer only once nvim
//! has said so; an agent's own file write waits for the person's decision
//! and never lands over unsaved text.

use super::*;
use crate::native::ai_event::{
    AiCommand, AiEvent, FsError, PermissionOption, PermissionOptionKind, PermissionOutcome,
};
use crate::native::diff::HunkStatus;

const CALL: &str = "call_7";

fn propose(m: &mut Model, old: &str, new: &str) -> u64 {
    let effects = update(
        m,
        Msg::AiFrom {
            agent: AgentId::FIRST,
            event: AiEvent::DiffProposed {
                request_id: 1,
                tool_call_id: CALL.into(),
                path: std::path::PathBuf::from(REVIEW_FILE).into(),
                resolved: std::path::Path::new(REVIEW_FILE).into(),
                hunks: crate::native::diff::hunk::diff(Some(old), new),
                outside: false,
            },
        },
    );
    match rpc_calls(&effects).as_slice() {
        [RpcCall::LoadHidden { generation, .. }] => *generation,
        other => panic!("expected one LoadHidden, got {other:?}"),
    }
}

fn bind(m: &mut Model, generation: u64, rows: Vec<Vec<String>>) -> Vec<Effect> {
    update(
        m,
        Msg::HiddenBufferLoaded {
            generation,
            buf: Some(REVIEW_BUF),
            created: true,
            changedtick: REVIEW_TICK,
            rows,
            format: crate::msg::BufFormat::default(),
        },
    )
}

fn owned(rows: &[&str]) -> Vec<String> {
    rows.iter().map(|row| (*row).to_string()).collect()
}

fn notices(m: &Model) -> Vec<String> {
    m.engine
        .messages
        .entries
        .iter()
        .map(|entry| {
            entry
                .content()
                .iter()
                .map(|(_, text)| text.as_str())
                .collect()
        })
        .collect()
}

fn transcript(m: &Model) -> Vec<String> {
    m.ai_panel()
        .transcript
        .iter()
        .map(|entry| entry.text.clone())
        .collect()
}

fn written(effects: &[Effect]) -> Option<(BufferHandle, u64)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Rpc(RpcCall::BufSetText {
            buf, generation, ..
        }) => Some((*buf, *generation)),
        _ => None,
    })
}

fn ai_commands(effects: &[Effect]) -> Vec<AiCommand> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::AiTo { command, .. } => Some(command.clone()),
            _ => None,
        })
        .collect()
}

/// A buffer holding text the agent never saw over a hunk's rows opens that
/// hunk stale, refuses its accept, and says once that nothing can apply.
#[test]
fn a_hunk_over_rows_the_buffer_no_longer_holds_opens_stale_and_is_never_written() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "typed", "c"])]);

    let review = m
        .ai_panel()
        .pending_diff
        .as_ref()
        .expect("the review is open");
    assert_eq!(review.hunks[0].status, HunkStatus::Stale);
    assert!(!review.hunks[0].anchor_intact);
    assert!(
        notices(&m)
            .iter()
            .any(|text| text.contains("none of its changes can be applied")),
        "{:?}",
        notices(&m)
    );

    let effects = update(&mut m, review_msg("accept"));
    assert_eq!(written(&effects), None, "{effects:?}");
}

/// A buffer still holding the agent's text binds every hunk fresh and says
/// nothing about staleness.
#[test]
fn a_buffer_that_still_holds_the_proposed_against_text_binds_fresh() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);

    let review = m
        .ai_panel()
        .pending_diff
        .as_ref()
        .expect("the review is open");
    assert_eq!(review.hunks[0].status, HunkStatus::Fresh);
    assert!(notices(&m).iter().all(|text| !text.contains("applied")));
}

/// The last write of a review is not the end of it: the review and its
/// outcome line wait for nvim's answer, and a refused write puts the hunk
/// back as a decision still owed.
#[test]
fn a_refused_last_write_reopens_its_hunk_and_records_no_outcome() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);

    let effects = update(&mut m, review_msg("accept"));
    let (buf, generation) = written(&effects).expect("the accept writes");
    assert!(
        m.ai_panel().pending_diff.is_some(),
        "open until nvim answers"
    );
    assert!(transcript(&m)
        .iter()
        .all(|line| !line.starts_with("accepted")));

    let _ = update(&mut m, Msg::BufWriteRefused { buf, generation });
    let review = m.ai_panel().pending_diff.as_ref().expect("still open");
    assert_eq!(review.hunks[0].status, HunkStatus::Stale);
    assert!(transcript(&m)
        .iter()
        .all(|line| !line.starts_with("accepted")));
}

/// A confirmed last write closes the review and records what it wrote.
#[test]
fn a_confirmed_last_write_closes_the_review_with_its_outcome() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    let effects = update(&mut m, review_msg("accept"));
    let (buf, generation) = written(&effects).expect("the accept writes");

    let _ = update(
        &mut m,
        Msg::BufWriteApplied {
            buf,
            generation,
            changedtick: REVIEW_TICK + 1,
        },
    );
    assert!(m.ai_panel().pending_diff.is_none());
    assert!(
        transcript(&m)
            .iter()
            .any(|line| line.starts_with("accepted 1 and rejected 0")),
        "{:?}",
        transcript(&m)
    );
}

/// An engine replaced under an open review: the review stops writing, binds
/// again on the new engine once it has started, and a file request the old
/// engine left unanswered is answered with an error.
#[test]
fn a_replaced_engine_rebinds_the_review_and_answers_its_file_requests() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    let _ = update(
        &mut m,
        Msg::Ai(AiEvent::FsReadRequested {
            request_id: 5,
            path: std::path::PathBuf::from(REVIEW_FILE),
            line: None,
            limit: None,
        }),
    );

    let effects = crate::update::forget_engine_reviews(&mut m);
    assert!(
        matches!(
            ai_commands(&effects).as_slice(),
            [AiCommand::FsReadReply {
                request_id: 5,
                result: Err(FsError::Other { .. })
            }]
        ),
        "{effects:?}"
    );
    let effects = update(&mut m, review_msg("accept"));
    assert_eq!(written(&effects), None, "no write reaches the old buffer");

    let effects = update(
        &mut m,
        Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 9 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    );
    let rebind = rpc_calls(&effects)
        .into_iter()
        .find_map(|call| match call {
            RpcCall::LoadHidden {
                path, generation, ..
            } if path == REVIEW_FILE => Some(generation),
            _ => None,
        })
        .expect("the review binds again on the new engine");
    assert_ne!(rebind, generation);

    let _ = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation: rebind,
            buf: None,
            created: false,
            changedtick: 0,
            rows: Vec::new(),
            format: crate::msg::BufFormat::default(),
        },
    );
    assert!(m.ai_panel().pending_diff.is_none());
    assert!(
        transcript(&m)
            .iter()
            .any(|line| line.ends_with("Nothing was written")),
        "{:?}",
        transcript(&m)
    );
}

fn permission(m: &mut Model) {
    let _ = update(
        m,
        Msg::Ai(AiEvent::PermissionRequested {
            request_id: 40,
            tool_call_id: CALL.to_string(),
            title: Some("Edit review.rs".to_string()),
            tool_kind: Some("edit".to_string()),
            options: vec![
                PermissionOption {
                    option_id: "allow".to_string(),
                    name: "Allow".to_string(),
                    kind: PermissionOptionKind::AllowOnce,
                },
                PermissionOption {
                    option_id: "deny".to_string(),
                    name: "Deny".to_string(),
                    kind: PermissionOptionKind::RejectOnce,
                },
            ],
        }),
    );
}

/// Rejecting the whole review answers its tool call's permission request
/// with the reject option.
#[test]
fn rejecting_a_whole_review_rejects_its_permission_request() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    permission(&mut m);

    let effects = update(&mut m, review_msg("reject_all"));
    assert_eq!(
        ai_commands(&effects)
            .into_iter()
            .filter(|command| matches!(command, AiCommand::AnswerPermission { .. }))
            .collect::<Vec<_>>(),
        vec![AiCommand::AnswerPermission {
            request_id: 40,
            outcome: PermissionOutcome::Selected {
                option_id: "deny".to_string()
            },
        }]
    );
    assert!(m.ai_panel().pending_permission.is_none());
}

/// Accepting answers nothing: the agent's own write still asks.
#[test]
fn accepting_a_review_leaves_its_permission_request_to_the_person() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    permission(&mut m);

    let effects = update(&mut m, review_msg("accept_all"));
    let (buf, generation) = written(&effects).expect("the accept writes");
    let mut effects = effects;
    effects.extend(update(
        &mut m,
        Msg::BufWriteApplied {
            buf,
            generation,
            changedtick: REVIEW_TICK + 1,
        },
    ));
    assert!(ai_commands(&effects)
        .iter()
        .all(|command| !matches!(command, AiCommand::AnswerPermission { .. })));
    assert!(m.ai_panel().pending_permission.is_some());
}

/// The agent's write to a path under review waits for the review to close,
/// then goes through on its own.
#[test]
fn an_agent_write_to_a_reviewed_path_waits_for_the_review_to_close() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);

    let effects = update(
        &mut m,
        Msg::Ai(AiEvent::FsWriteRequested {
            request_id: 6,
            path: std::path::PathBuf::from(REVIEW_FILE),
            resolved: std::path::Path::new(REVIEW_FILE).into(),
            content: "a\nB\nc\n".to_string(),
        }),
    );
    assert!(
        effects.is_empty(),
        "held while the review is open: {effects:?}"
    );

    let effects = update(&mut m, review_msg("reject_all"));
    assert!(
        rpc_calls(&effects).iter().any(|call| matches!(
            call,
            RpcCall::LoadHidden { path, rows, .. } if path == REVIEW_FILE && rows.is_empty()
        )),
        "the held write starts once the review closes: {effects:?}"
    );
}

/// A write the agent makes after reading the file names the tick of that
/// read, so any change since refuses it.
#[test]
fn a_write_after_a_read_names_the_tick_the_read_saw() {
    let mut m = entered_ai_panel_model();
    let path = std::path::PathBuf::from(REVIEW_FILE);
    let effects = update(
        &mut m,
        Msg::Ai(AiEvent::FsReadRequested {
            request_id: 1,
            path: path.clone(),
            line: None,
            limit: None,
        }),
    );
    let read = match rpc_calls(&effects).as_slice() {
        [RpcCall::LoadHidden { generation, .. }] => *generation,
        other => panic!("{other:?}"),
    };
    let _ = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation: read,
            buf: Some(REVIEW_BUF),
            created: true,
            changedtick: 12,
            rows: Vec::new(),
            format: crate::msg::BufFormat::default(),
        },
    );
    let _ = update(
        &mut m,
        Msg::AiFsReadReply {
            request_id: read,
            result: Ok("a\n".to_string()),
        },
    );
    let effects = update(
        &mut m,
        Msg::Ai(AiEvent::FsWriteRequested {
            request_id: 2,
            resolved: path.as_path().into(),
            path,
            content: "b\n".to_string(),
        }),
    );
    let write = match rpc_calls(&effects).as_slice() {
        [RpcCall::LoadHidden { generation, .. }] => *generation,
        other => panic!("{other:?}"),
    };
    let effects = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation: write,
            buf: Some(REVIEW_BUF),
            created: false,
            changedtick: 13,
            rows: Vec::new(),
            format: crate::msg::BufFormat::default(),
        },
    );
    assert!(
        matches!(
            rpc_calls(&effects).as_slice(),
            [RpcCall::AiFsWrite {
                expected_changedtick: Some(12),
                ..
            }]
        ),
        "{effects:?}"
    );

    let _ = update(
        &mut m,
        Msg::AiFsWriteReply {
            request_id: write,
            result: Err(FsError::Other {
                message: "the buffer changed since the agent read it".to_string(),
            }),
            applied: false,
        },
    );
    assert!(
        notices(&m)
            .iter()
            .any(|text| text.contains("review.rs was refused")),
        "{:?}",
        notices(&m)
    );
}

fn vim_enter(m: &mut Model) -> Vec<Effect> {
    update(
        m,
        Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 9 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    )
}

fn load_hidden(effects: &[Effect]) -> Option<u64> {
    rpc_calls(effects).into_iter().find_map(|call| match call {
        RpcCall::LoadHidden {
            path, generation, ..
        } if path == REVIEW_FILE => Some(generation),
        _ => None,
    })
}

fn changed(
    m: &mut Model,
    generation: u64,
    (first, last): (u64, u64),
    lines: &[&str],
    tick: u64,
) -> Vec<Effect> {
    update(
        m,
        Msg::BufTextChanged {
            buf: REVIEW_BUF,
            generation,
            firstline: first,
            lastline: last,
            linedata: owned(lines),
            changedtick: tick,
            desynced: false,
        },
    )
}

fn proposal(request_id: u64, tool_call_id: &str, path: &str, resolved: &str) -> Msg {
    Msg::AiFrom {
        agent: AgentId::FIRST,
        event: AiEvent::DiffProposed {
            request_id,
            tool_call_id: tool_call_id.into(),
            path: std::path::PathBuf::from(path).into(),
            resolved: std::path::Path::new(resolved).into(),
            hunks: crate::native::diff::hunk::diff(Some("a\nb\nc\n"), "a\nB\nc\n"),
            outside: false,
        },
    }
}

fn answers(effects: &[Effect]) -> Vec<PermissionOutcome> {
    ai_commands(effects)
        .into_iter()
        .filter_map(|command| match command {
            AiCommand::AnswerPermission { outcome, .. } => Some(outcome),
            _ => None,
        })
        .collect()
}

/// The attach's announcement naming a tick past the bound one is an edit
/// no event reported, and the review binds again.
#[test]
fn an_edit_between_the_bind_and_the_attach_reads_the_buffer_again() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    let effects = changed(&mut m, generation, (0, 0), &[], REVIEW_TICK + 1);
    let again = load_hidden(&effects).expect("the review reads the buffer again");
    assert_ne!(again, generation);
    let effects = update(&mut m, review_msg("accept"));
    assert_eq!(
        written(&effects),
        None,
        "nothing is written before the read"
    );
}

/// The engine being replaced is asked to drop the review's decoration,
/// subscription and hold, once, before the review waits for the next one.
#[test]
fn a_replaced_engine_is_asked_to_let_go_of_the_review() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    let effects = crate::update::forget_engine_reviews(&mut m);
    assert_eq!(
        rpc_calls(&effects),
        vec![
            RpcCall::ReviewClear {
                buf: REVIEW_BUF,
                keys: crate::native::mappings::default_review_lhs(),
            },
            RpcCall::BufDetach { buf: REVIEW_BUF },
            RpcCall::ReleaseHidden {
                path: REVIEW_FILE.to_string()
            },
        ]
    );
    let effects = crate::update::forget_engine_reviews(&mut m);
    assert!(
        rpc_calls(&effects).is_empty(),
        "a review waiting for its bind holds nothing: {effects:?}"
    );
}

/// A review that comes back to an engine without the text its accepted
/// hunks wrote closes, naming the hunks that were lost.
#[test]
fn a_rebind_without_the_accepted_text_closes_the_review_naming_the_hunks() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\nd\ne\nf\ng\n", "a\nB\nc\nd\ne\nF\ng\n");
    let _ = bind(
        &mut m,
        generation,
        vec![owned(&["a", "b", "c"]), owned(&["e", "f", "g"])],
    );
    let effects = update(&mut m, review_msg("accept"));
    let (buf, write) = written(&effects).expect("the accept writes");
    let _ = update(
        &mut m,
        Msg::BufWriteApplied {
            buf,
            generation: write,
            changedtick: REVIEW_TICK + 1,
        },
    );
    let _ = crate::update::forget_engine_reviews(&mut m);
    let rebind = load_hidden(&vim_enter(&mut m)).expect("the review binds again");
    let effects = bind(
        &mut m,
        rebind,
        vec![owned(&["a", "b", "c"]), owned(&["e", "f", "g"])],
    );
    assert!(m.ai_panel().pending_diff.is_none());
    assert!(
        rpc_calls(&effects).contains(&RpcCall::ReleaseHidden {
            path: REVIEW_FILE.to_string()
        }),
        "{effects:?}"
    );
    assert!(
        transcript(&m).iter().any(
            |line| line.contains("(hunk 1 of 2)") && line.ends_with("Nothing more was written")
        ),
        "{:?}",
        transcript(&m)
    );
}

/// A write whose answer was lost tells the person and reads the buffer
/// again before anything more is written.
#[test]
fn an_unconfirmed_write_says_so_and_reads_the_buffer_again() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    permission(&mut m);
    let effects = update(&mut m, review_msg("accept"));
    let (buf, write) = written(&effects).expect("the accept writes");
    let effects = update(
        &mut m,
        Msg::BufWriteUnconfirmed {
            buf,
            generation: write,
        },
    );
    let again = load_hidden(&effects).expect("the buffer is read again");
    assert!(
        m.ai_panel().pending_diff.is_some(),
        "the outcome waits for the read"
    );
    assert!(
        notices(&m)
            .iter()
            .any(|text| text.contains("did not confirm a change")),
        "{:?}",
        notices(&m)
    );
    let _ = bind(
        &mut m,
        again,
        vec![owned(&["a", "b", "c"]), owned(&["a", "B", "c"])],
    );
    assert!(
        transcript(&m)
            .iter()
            .any(|line| line.starts_with("accepted 1 and rejected 0")),
        "the write was found in the buffer: {:?}",
        transcript(&m)
    );
}

/// A proposal arriving while a replay runs, or before a replaced engine
/// has started, binds once the gate opens.
#[test]
fn a_first_bind_waits_for_the_replay_and_the_engine() {
    let mut m = entered_ai_panel_model();
    m.dvr.branched(0, vec![Msg::AnimTick]);
    let effects = update(&mut m, proposal(1, CALL, REVIEW_FILE, REVIEW_FILE));
    assert_eq!(load_hidden(&effects), None, "{effects:?}");

    let mut m = entered_ai_panel_model();
    let _ = crate::update::forget_engine_reviews(&mut m);
    let effects = update(&mut m, proposal(1, CALL, REVIEW_FILE, REVIEW_FILE));
    assert_eq!(load_hidden(&effects), None, "{effects:?}");
    assert!(load_hidden(&vim_enter(&mut m)).is_some());
}

/// Two reviews from one tool call answer its permission request once,
/// when the last closes, with reject-once when neither accepted a hunk.
#[test]
fn reviews_from_one_tool_call_answer_its_permission_once_the_last_closes() {
    let mut m = entered_ai_panel_model();
    let first = load_hidden(&update(&mut m, proposal(1, CALL, REVIEW_FILE, REVIEW_FILE))).unwrap();
    let _ = update(&mut m, proposal(2, CALL, "/tmp/other.rs", "/tmp/other.rs"));
    let _ = bind(&mut m, first, vec![owned(&["a", "b", "c"])]);
    permission(&mut m);

    let effects = update(&mut m, review_msg("reject_all"));
    assert!(
        answers(&effects).is_empty(),
        "the second review is still open"
    );
    let second = rpc_calls(&effects)
        .into_iter()
        .find_map(|call| match call {
            RpcCall::LoadHidden { generation, .. } => Some(generation),
            _ => None,
        })
        .or_else(|| {
            m.ai_panel()
                .pending_diff
                .as_ref()
                .map(|review| review.generation)
        })
        .unwrap();
    let _ = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation: second,
            buf: Some(BufferHandle(8)),
            created: true,
            changedtick: 2,
            rows: vec![owned(&["a", "b", "c"])],
            format: crate::msg::BufFormat::default(),
        },
    );
    let effects = update(&mut m, review_msg("reject_all"));
    assert_eq!(
        answers(&effects),
        vec![PermissionOutcome::Selected {
            option_id: "deny".to_string()
        }]
    );
}

/// A request offering no reject-once option is cancelled: a reject-always
/// would stand for every later call.
#[test]
fn a_permission_without_reject_once_is_cancelled() {
    let mut m = entered_ai_panel_model();
    let generation = propose(&mut m, "a\nb\nc\n", "a\nB\nc\n");
    let _ = bind(&mut m, generation, vec![owned(&["a", "b", "c"])]);
    let _ = update(
        &mut m,
        Msg::Ai(AiEvent::PermissionRequested {
            request_id: 40,
            tool_call_id: CALL.to_string(),
            title: None,
            tool_kind: None,
            options: vec![PermissionOption {
                option_id: "never".to_string(),
                name: "Never".to_string(),
                kind: PermissionOptionKind::RejectAlways,
            }],
        }),
    );
    let effects = update(&mut m, review_msg("reject_all"));
    assert_eq!(answers(&effects), vec![PermissionOutcome::Cancelled]);
}

/// The agent's write is held by its review of the same file reached by
/// another spelling, which the agent session resolved to the same path.
#[test]
fn a_write_to_the_reviewed_file_by_another_spelling_is_held() {
    let mut m = entered_ai_panel_model();
    let real = REVIEW_FILE;
    let _ = update(&mut m, proposal(1, CALL, "/tmp/link/review.rs", real));
    let effects = update(
        &mut m,
        Msg::Ai(AiEvent::FsWriteRequested {
            request_id: 6,
            path: std::path::PathBuf::from("/tmp/./review.rs"),
            resolved: std::path::Path::new(real).into(),
            content: "a\nB\nc\n".to_string(),
        }),
    );
    assert!(effects.is_empty(), "held: {effects:?}");
}

/// A refused write leaves the agent's read as it was, so a retry names
/// the same tick; a saved one counts as a read at the tick it left.
#[test]
fn a_write_reply_keeps_or_moves_the_read_tick() {
    let mut m = entered_ai_panel_model();
    let path = std::path::PathBuf::from(REVIEW_FILE);
    let read = load_hidden(&update(
        &mut m,
        Msg::Ai(AiEvent::FsReadRequested {
            request_id: 1,
            path: path.clone(),
            line: None,
            limit: None,
        }),
    ))
    .unwrap();
    let _ = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation: read,
            buf: Some(REVIEW_BUF),
            created: true,
            changedtick: 12,
            rows: Vec::new(),
            format: crate::msg::BufFormat::default(),
        },
    );
    let _ = update(
        &mut m,
        Msg::AiFsReadReply {
            request_id: read,
            result: Ok("a\n".to_string()),
        },
    );
    let write = |m: &mut Model, request_id: u64, reply: Result<u64, FsError>| {
        let generation = load_hidden(&update(
            m,
            Msg::Ai(AiEvent::FsWriteRequested {
                request_id,
                path: path.clone(),
                resolved: path.as_path().into(),
                content: "b\n".to_string(),
            }),
        ))
        .unwrap();
        let effects = update(
            m,
            Msg::HiddenBufferLoaded {
                generation,
                buf: Some(REVIEW_BUF),
                created: false,
                changedtick: 20,
                rows: Vec::new(),
                format: crate::msg::BufFormat::default(),
            },
        );
        let named = rpc_calls(&effects).into_iter().find_map(|call| match call {
            RpcCall::AiFsWrite {
                expected_changedtick,
                ..
            } => Some(expected_changedtick),
            _ => None,
        });
        let applied = reply.is_ok();
        let _ = update(
            m,
            Msg::AiFsWriteReply {
                request_id: generation,
                result: reply,
                applied,
            },
        );
        named.flatten()
    };
    let refused = Err(FsError::Other {
        message: "the buffer changed since the agent read it".to_string(),
    });
    assert_eq!(write(&mut m, 2, refused), Some(12));
    assert_eq!(
        write(&mut m, 3, Ok(21)),
        Some(12),
        "the retry names the same read"
    );
    assert_eq!(
        write(&mut m, 4, Ok(22)),
        Some(21),
        "a saved write counts as a read"
    );
}

/// A save that failed after the buffer was replaced says the text is in
/// the buffer and unsaved.
#[test]
fn a_failed_save_after_the_buffer_was_replaced_says_the_text_is_unsaved() {
    let mut m = entered_ai_panel_model();
    let path = std::path::PathBuf::from(REVIEW_FILE);
    let generation = load_hidden(&update(
        &mut m,
        Msg::Ai(AiEvent::FsWriteRequested {
            request_id: 2,
            resolved: path.as_path().into(),
            path,
            content: "b\n".to_string(),
        }),
    ))
    .unwrap();
    let _ = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation,
            buf: Some(REVIEW_BUF),
            created: false,
            changedtick: 20,
            rows: Vec::new(),
            format: crate::msg::BufFormat::default(),
        },
    );
    let _ = update(
        &mut m,
        Msg::AiFsWriteReply {
            request_id: generation,
            result: Err(FsError::Other {
                message: "E212: Can't open file for writing".to_string(),
            }),
            applied: true,
        },
    );
    assert!(
        notices(&m)
            .iter()
            .any(|text| text.ends_with("The buffer holds the agent's text, and it is not saved")),
        "{:?}",
        notices(&m)
    );
}
