//! The attention list: opening it, its keys, the agent each row reaches,
//! and the changes a person makes that move what it shows.

use super::*;
use crate::native::fleet::AgentAttention;

fn ai_agents() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: "agents".to_string(),
    }
}

fn invoke(feature: &str, verb: &str) -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: feature.to_string(),
        verb: verb.to_string(),
    }
}

/// The text of the newest notice.
fn last_notice(m: &Model) -> String {
    m.engine
        .messages
        .entries
        .last()
        .map(|entry| {
            entry
                .content()
                .iter()
                .map(|(_, text)| text.as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn chunk(text: &str) -> AiEvent {
    AiEvent::MessageChunk {
        message_id: Some("m".to_string()),
        text: text.to_string(),
        from_agent: true,
    }
}

fn asked(request_id: u64) -> AiEvent {
    event_of(permission_requested_msg(request_id, everyday_options()))
}

/// [`STARTED`] in front with an entered panel and the first agent parked
/// behind it, holding an answer it gave earlier.
fn listed_fleet() -> Model {
    let mut m = fleet_model();
    let _ = update(&mut m, Msg::Ai(chunk("earlier answer")));
    let _ = update(&mut m, ai_new());
    assert_eq!(m.fleet().focused(), STARTED);
    m
}

/// Marks the parked first agent as having had a session once.
fn ready_parked(m: &mut Model) {
    let mut parked = m.fleet.take_parked(AgentId::FIRST, false).unwrap();
    parked.panel_mut().ever_ready = true;
    let _ = m.fleet.restore_parked(parked, false);
}

fn row_ids(m: &Model) -> Vec<AgentId> {
    m.agent_rows().into_iter().map(|row| row.id).collect()
}

/// `agent`'s row as the list draws it, its reviews included.
fn listed_row(m: &Model, agent: AgentId) -> crate::native::fleet::AgentRow {
    m.agent_rows()
        .into_iter()
        .find(|row| row.id == agent)
        .unwrap()
}

/// The list's selected row as drawn.
fn selected_row(m: &Model) -> Option<usize> {
    m.fleet().list_row(&m.agent_rows())
}

/// Opens the list and moves the selection onto `agent`'s row.
fn select(m: &mut Model, agent: AgentId) {
    let _ = update(m, ai_agents());
    let at = row_ids(m).iter().position(|id| *id == agent).unwrap();
    for _ in 0..at {
        let _ = update(m, key("j"));
    }
}

#[test]
fn agents_opens_the_list_on_its_top_row_in_the_entered_panel() {
    let mut m = listed_fleet();
    m.dirty = false;

    let _ = update(&mut m, ai_agents());

    assert_eq!(selected_row(&m), Some(0));
    assert!(m.ai_panel().focused, "the list takes the keyboard");
    assert!(m.dirty);
}

#[test]
fn agents_opens_the_list_with_the_panel_closed() {
    let mut m = listed_fleet();
    assert!(m.close_ai_panel());

    let _ = update(&mut m, ai_agents());

    assert!(m.ai_panel_overlay_open());
    assert!(m.ai_panel().focused);
    assert_eq!(selected_row(&m), Some(0));
}

#[test]
fn agents_again_closes_the_list_and_keeps_the_panel() {
    let mut m = listed_fleet();
    let _ = update(&mut m, ai_agents());

    let _ = update(&mut m, ai_agents());

    assert_eq!(m.fleet().list_selected(), None);
    assert!(m.ai_panel_overlay_open());
}

#[test]
fn closing_the_panel_closes_the_list() {
    let mut m = listed_fleet();
    let _ = update(&mut m, ai_agents());

    let _ = update(&mut m, invoke("ai", "close"));

    assert_eq!(m.fleet().list_selected(), None);
    let _ = update(&mut m, invoke("ai", "open"));
    assert_eq!(
        m.fleet().list_selected(),
        None,
        "the panel opens on its conversation"
    );
}

#[test]
fn enter_on_an_idle_agent_opens_its_conversation() {
    let mut m = listed_fleet();
    let _ = update(&mut m, ai_agents());
    assert_eq!(row_ids(&m), [AgentId::FIRST, STARTED]);

    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), AgentId::FIRST);
    assert_eq!(m.fleet().list_selected(), None);
    assert!(m.ai_panel_overlay_open());
    assert!(m.ai_panel().focused, "the conversation holds the keyboard");
    assert!(!m.ai_panel().transcript.is_empty());
    assert_eq!(m.ai_panel().input(), "", "<CR> typed nothing");
}

#[test]
fn enter_on_the_agent_in_front_returns_to_its_conversation() {
    let mut m = listed_fleet();
    let _ = update(&mut m, ai_agents());
    let _ = update(&mut m, key("j"));

    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), STARTED);
    assert_eq!(m.fleet().list_selected(), None);
}

#[test]
fn q_returns_to_the_focused_conversation() {
    for leave in ["q", "<Esc>"] {
        let mut m = listed_fleet();
        let _ = update(&mut m, ai_agents());
        m.dirty = false;

        let _ = update(&mut m, key(leave));

        assert_eq!(m.fleet().list_selected(), None, "{leave}");
        assert_eq!(m.fleet().focused(), STARTED, "{leave}");
        assert!(m.ai_panel().focused, "{leave} stays in the panel");
        assert!(m.dirty, "{leave}");
    }
}

/// [`listed_fleet`] with a third agent in front, so two agents are parked,
/// with the agents listed first and last: a question from the last one
/// moves the first one down a row.
fn three_agents() -> (Model, AgentId, AgentId) {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(STARTED, chunk("second answer")));
    let _ = update(&mut m, ai_new());
    assert_eq!(m.fleet().count(), 3);
    let rows = row_ids(&m);
    (m, rows[0], rows[2])
}

#[test]
fn enter_reaches_the_selected_agent_after_the_rows_re_sort() {
    let (mut m, above, asker) = three_agents();
    select(&mut m, above);
    let at = row_ids(&m).iter().position(|id| *id == above);

    let _ = update(&mut m, from_agent(asker, asked(5)));
    assert_eq!(row_ids(&m)[0], asker, "the waiting agent sorts first");
    assert_ne!(
        row_ids(&m).iter().position(|id| *id == above),
        at,
        "the selected agent's row moved"
    );
    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), above);
}

#[test]
fn a_move_starts_from_the_selected_agents_row_after_the_rows_re_sort() {
    let (mut m, selected, asker) = three_agents();
    select(&mut m, selected);

    let _ = update(&mut m, from_agent(asker, asked(5)));
    let rows = row_ids(&m);
    let below = rows[rows.iter().position(|id| *id == selected).unwrap() + 1];
    let _ = update(&mut m, key("j"));
    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), below);
}

#[test]
fn j_k_and_the_arrows_move_the_selection_and_stop_at_the_ends() {
    let mut m = listed_fleet();
    let _ = update(&mut m, ai_agents());
    let mut seen = Vec::new();
    for step in ["j", "j", "k", "k", "<Down>", "<Up>"] {
        m.dirty = false;
        let _ = update(&mut m, key(step));
        seen.push((selected_row(&m), m.dirty));
    }

    assert_eq!(
        seen,
        [
            (Some(1), true),
            (Some(1), false),
            (Some(0), true),
            (Some(0), false),
            (Some(1), true),
            (Some(0), true),
        ]
    );
}

#[test]
fn a_key_the_list_does_not_answer_types_nothing() {
    let mut m = listed_fleet();
    let _ = update(&mut m, ai_agents());

    let effects = update(&mut m, key("z"));

    assert!(effects.is_empty());
    assert_eq!(m.ai_panel().input(), "");
    assert_eq!(selected_row(&m), Some(0));
}

#[test]
fn agents_is_refused_when_the_fleet_is_off() {
    let mut m = entered_ai_panel_model();
    let before = fleet_state_of(&m);
    m.dirty = false;

    let _ = update(&mut m, ai_agents());

    assert_eq!(
        last_notice(&m),
        "The agent list is off. Set [ai] fleet = true in view.toml."
    );
    assert!(m.dirty);
    assert_eq!(fleet_state_of(&m), before);
    assert_eq!(m.fleet().list_selected(), None);
}

/// A windowed agent panel with a parked agent behind it, the list opened
/// from the editor and nvim's cursor moved into the agent window.
fn list_in_window() -> Model {
    let mut m = windowed_agent_model();
    m.fleet_mut().set_enabled(true);
    add_parked(&mut m);
    let effects = update(&mut m, ai_agents());
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: opened_generation(&effects),
            surface: crate::native::geometry::NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );
    let _ = update(&mut m, agent_window_placed());
    assert_eq!(
        m.focus(),
        crate::model::Focus::Pane(crate::native::geometry::NativeSurface::Agent)
    );
    assert_eq!(selected_row(&m), Some(0));
    m
}

#[test]
fn esc_in_the_agent_window_leaves_the_list_and_stays_in_the_window() {
    let mut m = list_in_window();

    let effects = update(&mut m, key("<Esc>"));

    assert!(
        !rpc_calls(&effects).contains(&RpcCall::FocusPreviousWindow),
        "<Esc> leaves the list, not the window: {effects:?}"
    );
    assert_eq!(m.fleet().list_selected(), None);
}

#[test]
fn the_list_reaches_a_parked_agent_in_the_agent_window() {
    let mut m = list_in_window();

    let _ = update(&mut m, key("j"));
    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), PARKED);
    assert_eq!(m.fleet().list_selected(), None);
}

#[test]
fn leader_keys_typed_in_the_entered_panel_go_into_the_composer() {
    let mut m = listed_fleet();
    for typed in [" ", "a", "a", " ", "a", "n"] {
        let _ = update(&mut m, key(typed));
    }

    assert_eq!(m.ai_panel().input(), " aa an");
    assert_eq!(m.fleet().list_selected(), None);
    assert_eq!(m.fleet().count(), 2);
}

#[test]
fn the_entered_panel_reaches_the_list_through_esc_then_agents() {
    let mut m = listed_fleet();

    let _ = update(&mut m, key("<Esc>"));
    let _ = update(&mut m, ai_agents());

    assert_eq!(selected_row(&m), Some(0));
    assert!(m.ai_panel().focused);
}

#[test]
fn opening_the_panel_reads_the_turn_and_moves_the_list() {
    let mut m = listed_fleet();
    assert!(m.close_ai_panel());
    let _ = update(&mut m, from_agent(STARTED, turn_ended_event()));
    assert_eq!(row_of(&m, STARTED).attention, AgentAttention::Done);
    let (revision, edge) = (m.fleet().revision(), row_of(&m, STARTED).edge);

    let _ = update(&mut m, invoke("ai", "open"));

    assert_eq!(row_of(&m, STARTED).attention, AgentAttention::Idle);
    assert_ne!(m.fleet().revision(), revision);
    assert!(row_of(&m, STARTED).edge > edge);
}

#[test]
fn submitting_a_prompt_moves_the_list() {
    let mut m = listed_fleet();
    let _ = update(&mut m, key("h"));
    let revision = m.fleet().revision();

    let _ = update(&mut m, key("<CR>"));

    assert_eq!(row_of(&m, STARTED).attention, AgentAttention::Working);
    assert_ne!(m.fleet().revision(), revision);
}

#[test]
fn answering_a_question_moves_the_list() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(STARTED, asked(5)));
    m.note_frame_painted();
    let revision = m.fleet().revision();

    let _ = update(&mut m, key("<Esc>"));

    assert_ne!(row_of(&m, STARTED).attention, AgentAttention::Blocked);
    assert_ne!(m.fleet().revision(), revision);
}

#[test]
fn closing_a_review_moves_the_list() {
    let mut m = listed_fleet();
    open_review_from(&mut m, STARTED);
    let revision = m.fleet().revision();

    let _ = update(&mut m, invoke("review", "leave"));

    assert!(m.ai_panel().pending_diff.is_none());
    assert_ne!(m.fleet().revision(), revision);
}

#[test]
fn a_keystroke_that_changes_no_row_leaves_the_list() {
    let mut m = listed_fleet();
    let revision = m.fleet().revision();

    let _ = update(&mut m, key("h"));

    assert_eq!(m.fleet().revision(), revision);
}

#[test]
fn a_file_and_line_reaching_the_question_in_front_repaints() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(STARTED, asked(5)));
    let revision = m.fleet().revision();
    m.dirty = false;

    let _ = update(
        &mut m,
        from_agent(
            STARTED,
            AiEvent::PermissionLocations {
                request_id: 5,
                locations: vec![crate::native::ai_event::AgentLocation {
                    path: std::path::PathBuf::from(REVIEW_FILE),
                    line: Some(3),
                }],
            },
        ),
    );

    assert!(m.dirty);
    assert_ne!(m.fleet().revision(), revision);
}

/// With one agent and the list closed the agent in front still takes its
/// edge when what it waits on changes, and a change of its detail alone
/// moves nothing, since no row is drawn.
#[test]
fn one_agent_with_the_list_closed_keeps_its_edge_and_skips_its_detail() {
    let mut m = fleet_model();
    assert_eq!(m.fleet().count(), 1);
    let edge = m.ai_panel().attention_edge;
    let _ = update(&mut m, Msg::Ai(asked(5)));
    assert!(
        m.ai_panel().attention_edge > edge,
        "the edge was not stamped"
    );
    let revision = m.fleet().revision();
    let _ = update(&mut m, Msg::Ai(located(5)));
    assert_eq!(m.fleet().revision(), revision);
}

#[test]
fn a_parked_agents_chunk_paints_nothing() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(AgentId::FIRST, chunk("more")));
    m.dirty = false;
    let revision = m.fleet().revision();

    let _ = update(&mut m, from_agent(AgentId::FIRST, chunk(" and more")));

    assert!(!m.dirty, "nothing on screen changed");
    assert_eq!(m.fleet().revision(), revision);
}

#[test]
fn a_parked_agent_that_starts_waiting_raises_one_notice_and_repaints() {
    let mut m = listed_fleet();
    m.dirty = false;
    let before = m.engine.messages.entries.len();

    let _ = update(&mut m, from_agent(AgentId::FIRST, asked(5)));

    assert!(m.dirty);
    assert_eq!(m.engine.messages.entries.len(), before + 1);
    assert_eq!(last_notice(&m), "Agent 1 is waiting on you.");
    let _ = update(&mut m, from_agent(AgentId::FIRST, chunk("still asking")));
    assert_eq!(
        m.engine.messages.entries.len(),
        before + 1,
        "once per edge, never per chunk"
    );
}

#[test]
fn a_parked_agent_that_crashes_raises_one_notice() {
    let mut m = listed_fleet();
    ready_parked(&mut m);
    let before = m.engine.messages.entries.len();

    let _ = update(&mut m, from_agent(AgentId::FIRST, crash_event()));

    assert_eq!(m.engine.messages.entries.len(), before + 1);
    assert_eq!(last_notice(&m), "Agent 1 crashed: agent exited.");
}

#[test]
fn a_parked_agent_that_never_started_raises_only_the_start_failure() {
    let mut m = listed_fleet();
    let before = m.engine.messages.entries.len();

    let _ = update(&mut m, from_agent(AgentId::FIRST, crash_event()));

    assert_eq!(m.engine.messages.entries.len(), before + 1);
    assert!(last_notice(&m).starts_with("The AI agent failed to start"));
}

#[test]
fn a_parked_question_reached_from_the_list_reads_keys_only_once_painted() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(AgentId::FIRST, asked(5)));
    let _ = update(&mut m, ai_agents());
    m.note_frame_painted();

    let _ = update(&mut m, key("<CR>"));
    assert_eq!(m.fleet().focused(), AgentId::FIRST);
    let early = update(&mut m, key("1"));
    assert!(
        agent_commands(&early).is_empty(),
        "read before it was painted"
    );
    assert!(m.ai_panel().pending_permission.is_some());

    m.note_frame_painted();
    let answered = update(&mut m, key("1"));
    assert!(matches!(
        agent_commands(&answered).as_slice(),
        [(
            AgentId::FIRST,
            AiCommand::AnswerPermission { request_id: 5, .. }
        )]
    ));
}

#[test]
fn the_list_hides_the_question_in_front_from_a_painted_frame() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(STARTED, asked(5)));
    m.note_frame_painted();
    let _ = update(&mut m, ai_agents());
    m.note_frame_painted();

    let _ = update(&mut m, key("q"));
    let early = update(&mut m, key("1"));

    assert!(agent_commands(&early).is_empty());
    assert!(m.ai_panel().pending_permission.is_some());
}

#[test]
fn a_parked_running_turn_is_cancelled_once_reached() {
    let mut m = listed_fleet();
    let mut parked = m.fleet.take_parked(AgentId::FIRST, false).unwrap();
    parked.panel_mut().turn_in_flight = true;
    let _ = m.fleet.restore_parked(parked, false);
    let _ = update(&mut m, ai_agents());
    let _ = update(&mut m, key("<CR>"));
    assert_eq!(m.fleet().focused(), AgentId::FIRST);

    let effects = update(&mut m, key("<C-c>"));

    assert_eq!(
        agent_commands(&effects),
        [(AgentId::FIRST, AiCommand::Cancel)]
    );
}

#[test]
fn a_held_proposal_opens_its_review_when_its_agent_is_reached() {
    let mut m = listed_fleet();
    let _ = update(
        &mut m,
        from_agent(
            AgentId::FIRST,
            event_of(diff_proposed(4, REVIEW_FILE, Some(REVIEW_OLD), REVIEW_NEW)),
        ),
    );
    assert!(m.ai_panel().pending_diff.is_none(), "held while parked");
    let _ = update(&mut m, ai_agents());
    assert_eq!(row_ids(&m)[0], AgentId::FIRST);

    let effects = update(&mut m, key("<CR>"));

    let review = m
        .ai_panel()
        .pending_diff
        .as_ref()
        .expect("the review opens");
    assert_eq!(review.agent(), AgentId::FIRST);
    assert_eq!(review.request_id, 4);
    assert!(rpc_calls(&effects)
        .iter()
        .any(|call| matches!(call, RpcCall::LoadHidden { .. })));
}

#[test]
fn a_crashed_parked_agent_is_reached_with_its_banner() {
    let mut m = listed_fleet();
    ready_parked(&mut m);
    let _ = update(&mut m, from_agent(AgentId::FIRST, crash_event()));
    let _ = update(&mut m, ai_agents());
    assert_eq!(row_ids(&m)[0], AgentId::FIRST);

    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), AgentId::FIRST);
    assert_eq!(m.ai_panel().local_error.as_deref(), Some("agent exited"));
}

#[test]
fn a_parked_agent_whose_review_is_open_is_reached_with_that_review() {
    let mut m = listed_fleet();
    bring_to_front(&mut m, AgentId::FIRST);
    open_review_from(&mut m, AgentId::FIRST);
    bring_to_front(&mut m, STARTED);
    let _ = update(&mut m, ai_agents());
    assert_eq!(row_ids(&m)[0], AgentId::FIRST);

    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), AgentId::FIRST);
    assert_eq!(
        m.ai_panel()
            .pending_diff
            .as_ref()
            .map(|review| review.agent()),
        Some(AgentId::FIRST)
    );
}

#[test]
fn a_parked_agent_whose_turn_ends_repaints() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(AgentId::FIRST, chunk("more")));
    m.dirty = false;
    let revision = m.fleet().revision();

    let _ = update(
        &mut m,
        from_agent(
            AgentId::FIRST,
            AiEvent::TurnEnded {
                stop_reason: crate::native::ai_event::StopReason::EndTurn,
            },
        ),
    );

    assert_ne!(m.fleet().revision(), revision);
    assert!(m.dirty, "the pill and the list read the ended turn");
}

/// Reaching one of two waiting agents leaves it where waiting the longest
/// put it, ahead of the one that started waiting after it.
#[test]
fn reaching_a_waiting_agent_keeps_its_place_in_the_list() {
    let mut m = listed_fleet();
    m.ai_panel_mut().push_input("typed");
    let _ = update(&mut m, ai_new());
    let third = m.fleet().focused();
    let _ = update(&mut m, from_agent(AgentId::FIRST, asked(5)));
    let _ = update(&mut m, from_agent(STARTED, asked(6)));
    assert_eq!(row_ids(&m)[..2], [AgentId::FIRST, STARTED]);

    select(&mut m, AgentId::FIRST);
    let _ = update(&mut m, key("<CR>"));

    assert_eq!(m.fleet().focused(), AgentId::FIRST);
    assert_eq!(row_ids(&m), [AgentId::FIRST, STARTED, third]);
}

fn located(request_id: u64) -> AiEvent {
    AiEvent::PermissionLocations {
        request_id,
        locations: vec![crate::native::ai_event::AgentLocation {
            path: std::path::PathBuf::from(REVIEW_FILE),
            line: Some(3),
        }],
    }
}

/// With one agent the list is the only thing that draws the file and line.
/// Its arrival repaints while the list is open. With the list closed it
/// paints as it did before the list existed.
#[test]
fn a_file_and_line_reaching_the_only_agent_repaints_only_while_listed() {
    for listed in [false, true] {
        let mut m = fleet_model();
        let _ = update(&mut m, Msg::Ai(asked(5)));
        if listed {
            let _ = update(&mut m, key("<Esc>"));
            let _ = update(&mut m, ai_agents());
        }
        m.dirty = false;

        let _ = update(&mut m, Msg::Ai(located(5)));

        assert_eq!(m.dirty, listed);
    }
}

#[test]
fn a_parked_agents_chunk_keeps_a_repaint_already_owed() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(AgentId::FIRST, chunk("more")));
    m.dirty = true;

    let _ = update(&mut m, from_agent(AgentId::FIRST, chunk(" and more")));

    assert!(m.dirty);
}

/// With a question in the entered panel the first `<Esc>` declines it and
/// the second leaves the panel, after which the list opens.
#[test]
fn the_entered_panel_with_a_question_reaches_the_list_after_declining_it() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(STARTED, asked(5)));
    m.note_frame_painted();

    let _ = update(&mut m, key("<Esc>"));
    assert!(m.ai_panel().pending_permission.is_none());
    assert!(m.ai_panel().focused);
    let _ = update(&mut m, key("<Esc>"));
    let _ = update(&mut m, ai_agents());

    assert_eq!(selected_row(&m), Some(0));
}

/// With a question in front and a second agent running, `a` opens the list
/// and answers nothing, whether or not the question has been painted, in
/// the entered panel and in the agent window alike; `q` comes back to the
/// question, which reads no key until it is painted again.
#[test]
fn a_opens_the_list_over_a_question_and_q_comes_back_to_it() {
    for painted in [true, false] {
        for windowed in [false, true] {
            let mut m = if windowed {
                list_in_window()
            } else {
                listed_fleet()
            };
            let _ = update(&mut m, key("q"));
            let front = m.fleet().focused();
            let _ = update(&mut m, from_agent(front, asked(5)));
            if painted {
                m.note_frame_painted();
            }
            let case = format!("painted {painted}, windowed {windowed}");

            let opened = update(&mut m, key("a"));
            assert_eq!(selected_row(&m), Some(0), "{case}");
            assert!(agent_commands(&opened).is_empty(), "{case}: {opened:?}");
            m.note_frame_painted();
            let closed = update(&mut m, key("q"));

            assert_eq!(m.fleet().list_selected(), None, "{case}");
            assert!(agent_commands(&closed).is_empty(), "{case}: {closed:?}");
            let prompt = m.ai_panel().pending_permission.as_ref();
            assert_eq!(prompt.map(|p| p.shown()), Some(false), "{case}");
        }
    }
}

#[test]
fn a_over_a_question_with_one_agent_opens_nothing() {
    let mut m = entered_ai_panel_model();
    m.fleet_mut().set_enabled(true);
    let _ = update(&mut m, Msg::Ai(asked(5)));
    m.note_frame_painted();

    let effects = update(&mut m, key("a"));

    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(m.fleet().list_selected(), None);
    assert!(m.ai_panel().pending_permission.is_some());
}

/// A parked agent whose review stays open through its crash, and so stays
/// listed as waiting, says that it crashed.
#[test]
fn a_parked_agent_that_crashes_with_its_review_open_raises_one_notice() {
    let mut m = listed_fleet();
    bring_to_front(&mut m, AgentId::FIRST);
    open_review_from(&mut m, AgentId::FIRST);
    bring_to_front(&mut m, STARTED);
    ready_parked(&mut m);
    m.dirty = false;
    let before = m.engine.messages.entries.len();

    let _ = update(&mut m, from_agent(AgentId::FIRST, crash_event()));

    assert_eq!(
        listed_row(&m, AgentId::FIRST).attention,
        AgentAttention::Blocked
    );
    assert_eq!(m.engine.messages.entries.len(), before + 1);
    assert_eq!(last_notice(&m), "Agent 1 crashed: agent exited.");
    assert!(m.dirty);

    let _ = update(&mut m, from_agent(AgentId::FIRST, crash_event()));
    assert_eq!(m.engine.messages.entries.len(), before + 1, "told twice");
}

/// Closing the review a crashed parked agent left open lists it as crashed,
/// on an edge of its own, and says nothing more.
#[test]
fn closing_a_crashed_parked_agents_review_moves_its_row() {
    let mut m = listed_fleet();
    bring_to_front(&mut m, AgentId::FIRST);
    open_review_from(&mut m, AgentId::FIRST);
    bring_to_front(&mut m, STARTED);
    ready_parked(&mut m);
    let _ = update(&mut m, from_agent(AgentId::FIRST, crash_event()));
    let edge = listed_row(&m, AgentId::FIRST).edge;
    let revision = m.fleet().revision();
    let told = m.engine.messages.entries.len();

    let _ = update(&mut m, invoke("review", "leave"));

    let row = listed_row(&m, AgentId::FIRST);
    assert_eq!(row.attention, AgentAttention::Crashed);
    assert_ne!(row.edge, edge);
    assert_ne!(m.fleet().revision(), revision);
    assert_eq!(m.engine.messages.entries.len(), told);
}

#[test]
fn a_new_agent_closes_the_open_list() {
    let mut m = listed_fleet();
    m.ai_panel_mut().session_id = Some("s1".to_owned());
    let _ = update(&mut m, ai_agents());
    assert!(m.fleet().list_selected().is_some());

    let _ = update(&mut m, ai_new());

    assert_eq!(m.fleet().count(), 3);
    assert_eq!(m.fleet().list_selected(), None);
}

/// In the agent window `<C-w>` closes the open list and goes on to be the
/// window command it starts.
#[test]
fn a_window_command_in_the_agent_window_closes_the_list() {
    let mut m = list_in_window();
    assert!(m.fleet().list_selected().is_some());

    let _ = update(&mut m, key("<C-w>"));
    let effects = update(&mut m, key("h"));

    assert_eq!(m.fleet().list_selected(), None);
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::Input { notation }) if notation == "<C-w>h"
        )),
        "{effects:?}"
    );
}

/// Opening and closing the list and starting an agent each retitle the
/// agent window, so the frame that follows repaints its title row, which
/// nvim sends nothing for.
#[test]
fn the_list_and_a_new_agent_repaint_the_agent_windows_title_row() {
    let mut m = focused_windowed_agent();
    m.fleet_mut().set_enabled(true);
    add_parked(&mut m);
    m.ai_panel_mut().session_id = Some("s1".to_owned());
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    let slot = m
        .engine
        .grids()
        .window_filled(AGENT_WIN)
        .expect("placed agent window");
    let [top, _] = m.look.edge_rows(slot);

    for (what, msg) in [
        ("open", ai_agents()),
        ("close", key("q")),
        ("new", ai_new()),
    ] {
        let _ = m.take_paint_damage();
        let _ = update(&mut m, msg);
        let rows = m.take_paint_damage().rows;
        assert!(
            rows.contains(&top),
            "{what}: title row {top} left: {rows:?}"
        );
    }
}

/// `<CR>` in the list leaves the keyboard where the list had it: in the
/// agent window, which is not opened again, and in the entered panel.
#[test]
fn enter_on_another_agent_keeps_the_keyboard_in_its_conversation() {
    let mut m = list_in_window();
    let _ = update(&mut m, key("q"));
    let other = row_ids(&m)
        .into_iter()
        .find(|id| *id != m.fleet().focused())
        .unwrap();
    select(&mut m, other);
    let effects = update(&mut m, key("<CR>"));
    assert_eq!(m.fleet().focused(), other);
    assert_eq!(
        m.focus(),
        Focus::Pane(crate::native::geometry::NativeSurface::Agent)
    );
    assert!(rpc_calls(&effects).is_empty(), "{effects:?}");

    let mut m = listed_fleet();
    let other = row_ids(&m)
        .into_iter()
        .find(|id| *id != m.fleet().focused())
        .unwrap();
    select(&mut m, other);
    let _ = update(&mut m, key("<CR>"));
    assert_eq!(m.fleet().focused(), other);
    assert!(m.ai_panel().focused);
}

/// A parked agent's review queued behind the open one lists it as waiting.
#[test]
fn a_parked_agents_queued_review_lists_it_as_waiting() {
    let mut m = listed_fleet();
    open_review_from(&mut m, STARTED);
    bring_to_front(&mut m, AgentId::FIRST);
    let _ = update(
        &mut m,
        Msg::AiFrom {
            agent: AgentId::FIRST,
            event: crate::native::ai_event::AiEvent::DiffProposed {
                request_id: 7,
                path: std::path::PathBuf::from("/w/queued.rs").into(),
                resolved: std::path::Path::new("/w/queued.rs").into(),
                tool_call_id: "".into(),
                hunks: crate::native::diff::hunk::diff(
                    Option::<String>::as_deref(&Some("a\n".to_string())),
                    "b\n",
                ),
                outside: false,
            },
        },
    );
    bring_to_front(&mut m, STARTED);
    assert_eq!(
        m.ai_panel()
            .pending_diff_next
            .as_ref()
            .map(|review| review.agent()),
        Some(AgentId::FIRST)
    );

    let row = listed_row(&m, AgentId::FIRST);

    assert_eq!(row.attention, AgentAttention::Blocked);
    assert_eq!(row.place, "/w/queued.rs");
}

/// A question from `agent` that names [`REVIEW_FILE`] at line 42.
fn ask_at(m: &mut Model, agent: AgentId, request_id: u64) {
    let _ = update(m, from_agent(agent, asked(request_id)));
    let _ = update(
        m,
        from_agent(
            agent,
            AiEvent::PermissionLocations {
                request_id,
                locations: vec![crate::native::ai_event::AgentLocation {
                    path: std::path::PathBuf::from(REVIEW_FILE),
                    line: Some(42),
                }],
            },
        ),
    );
}

/// The files and lines an effect list opens.
fn opened_at(effects: &[Effect]) -> Vec<(String, Option<u32>, Vec<crate::events::WinHandle>)> {
    rpc_calls(effects)
        .into_iter()
        .filter_map(|call| match call {
            RpcCall::OpenFileAt {
                path,
                line,
                open_target,
                claimed,
                ..
            } => {
                assert_eq!(open_target, crate::msg::ReviewOpenTarget::Split);
                Some((path, line, claimed))
            }
            _ => None,
        })
        .collect()
}

/// `<CR>` on a parked agent whose question names a file and line opens it
/// there and leaves the question unanswered in the panel, which keeps
/// floating or keeps its window and gives up the keyboard. From the agent
/// window the window is claimed, so the file opens outside it.
#[test]
fn enter_on_a_waiting_agent_opens_its_file_at_the_line() {
    for windowed in [false, true] {
        let mut m = if windowed {
            list_in_window()
        } else {
            listed_fleet()
        };
        let _ = update(&mut m, key("q"));
        m.ai_review_open_target = crate::msg::ReviewOpenTarget::Split;
        let parked = row_ids(&m)
            .into_iter()
            .find(|id| *id != m.fleet().focused())
            .unwrap();
        ask_at(&mut m, parked, 5);
        select(&mut m, parked);

        let effects = update(&mut m, key("<CR>"));

        let claimed = if windowed { vec![AGENT_WIN] } else { vec![] };
        assert_eq!(
            opened_at(&effects),
            [(REVIEW_FILE.to_string(), Some(42), claimed)],
            "windowed {windowed}"
        );
        assert!(agent_commands(&effects).is_empty(), "{effects:?}");
        assert!(
            !rpc_calls(&effects)
                .iter()
                .any(|call| matches!(call, RpcCall::ConfirmWindowLeave { .. })),
            "the open holds the keys behind it: {effects:?}"
        );
        assert_eq!(m.fleet().focused(), parked);
        assert!(m.ai_panel().pending_permission.is_some());
        assert!(!m.ai_panel().focused, "windowed {windowed}");
        if windowed {
            assert!(m
                .engine
                .grids()
                .native_window(crate::native::geometry::NativeSurface::Agent)
                .is_some());
        } else {
            assert!(m.ai_panel_overlay_open());
        }
    }
}

/// The cursor in an ordinary window of the editor, where an open of the
/// question's file leaves it.
fn cursor_in_the_editor() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridCursorGoto {
            grid: 1,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// The way back to the question after the jump: `<leader>ai` in the
/// floating placement, `:View ai focus` from the editor in the windowed
/// one, which enters the agent window and never closes it. Either way the
/// question answers the next key once it is painted.
#[test]
fn the_question_left_by_the_jump_is_answered_after_coming_back() {
    for windowed in [false, true] {
        let mut m = if windowed {
            list_in_window()
        } else {
            listed_fleet()
        };
        let _ = update(&mut m, key("q"));
        let parked = row_ids(&m)
            .into_iter()
            .find(|id| *id != m.fleet().focused())
            .unwrap();
        ask_at(&mut m, parked, 5);
        select(&mut m, parked);
        let effects = update(&mut m, key("<CR>"));
        let generation = match rpc_calls(&effects).as_slice() {
            [.., RpcCall::OpenFileAt { generation, .. }] => *generation,
            other => panic!("no open: {other:?}"),
        };
        let _ = update(&mut m, cursor_in_the_editor());
        let _ = update(
            &mut m,
            Msg::PickedOpened {
                generation,
                window: Some(crate::events::WinHandle(1000)),
            },
        );
        assert_eq!(
            m.focus(),
            crate::model::Focus::Engine,
            "windowed {windowed}"
        );

        if windowed {
            let effects = update(&mut m, invoke("ai", "focus"));
            let calls = rpc_calls(&effects);
            assert!(
                !calls
                    .iter()
                    .any(|call| matches!(call, RpcCall::CloseNativeWindow { .. })),
                "{calls:?}"
            );
            let _ = update(
                &mut m,
                Msg::NativeWindowOpened {
                    generation: opened_generation(&effects),
                    surface: crate::native::geometry::NativeSurface::Agent,
                    win: AGENT_WIN,
                },
            );
            let _ = update(&mut m, agent_window_placed());
        } else {
            let _ = update(&mut m, invoke("ai", "toggle"));
            assert!(m.ai_panel().focused);
        }
        m.note_frame_painted();
        let answered = update(&mut m, key("1"));

        assert!(
            matches!(
                agent_commands(&answered).as_slice(),
                [(agent, AiCommand::AnswerPermission { request_id: 5, .. })] if *agent == parked
            ),
            "windowed {windowed}: {answered:?}"
        );
    }
}

#[test]
fn enter_on_a_waiting_agent_without_locations_opens_its_conversation() {
    let mut m = listed_fleet();
    let _ = update(&mut m, from_agent(AgentId::FIRST, asked(5)));
    select(&mut m, AgentId::FIRST);

    let effects = update(&mut m, key("<CR>"));

    assert!(opened_at(&effects).is_empty(), "{effects:?}");
    assert_eq!(m.fleet().focused(), AgentId::FIRST);
    assert!(m.ai_panel().focused, "the question holds the keyboard");
}

/// `<CR>` on the agent in front whose question names a file opens it too.
#[test]
fn enter_on_the_waiting_agent_in_front_opens_its_file() {
    let mut m = listed_fleet();
    m.ai_review_open_target = crate::msg::ReviewOpenTarget::Split;
    let _ = update(&mut m, key("<Esc>"));
    ask_at(&mut m, STARTED, 5);
    select(&mut m, STARTED);

    let effects = update(&mut m, key("<CR>"));

    assert_eq!(opened_at(&effects).len(), 1, "{effects:?}");
    assert!(!m.ai_panel().focused);
}

#[test]
fn enter_on_an_agent_with_a_held_proposal_opens_the_review_and_not_its_file() {
    let mut m = listed_fleet();
    ask_at(&mut m, AgentId::FIRST, 5);
    let _ = update(
        &mut m,
        from_agent(
            AgentId::FIRST,
            event_of(diff_proposed(4, REVIEW_FILE, Some(REVIEW_OLD), REVIEW_NEW)),
        ),
    );
    select(&mut m, AgentId::FIRST);

    let effects = update(&mut m, key("<CR>"));

    assert!(opened_at(&effects).is_empty(), "{effects:?}");
    assert!(rpc_calls(&effects)
        .iter()
        .any(|call| matches!(call, RpcCall::LoadHidden { .. })));
}

/// `<CR>` on an agent whose review is open brings the review to the person
/// with the cursor in it. From the agent window the cursor leaves the
/// window first, so the review never opens inside it.
#[test]
fn enter_on_an_agent_whose_review_is_open_shows_that_review() {
    for windowed in [false, true] {
        let mut m = if windowed {
            list_in_window()
        } else {
            listed_fleet()
        };
        let _ = update(&mut m, key("q"));
        let front = m.fleet().focused();
        let other = row_ids(&m).into_iter().find(|id| *id != front).unwrap();
        bring_to_front(&mut m, other);
        open_review_from(&mut m, other);
        bring_to_front(&mut m, front);
        if windowed {
            let _ = update(&mut m, agent_window_placed());
        } else {
            m.ai_panel_mut().focused = true;
        }
        ask_at(&mut m, other, 5);
        select(&mut m, other);

        let effects = update(&mut m, key("<CR>"));

        let calls = rpc_calls(&effects);
        let shown = calls
            .iter()
            .position(|call| matches!(call, RpcCall::ReviewShow { focus: true, .. }));
        assert!(shown.is_some(), "windowed {windowed}: {calls:?}");
        assert!(opened_at(&effects).is_empty(), "{calls:?}");
        let left = calls
            .iter()
            .position(|call| *call == RpcCall::FocusPreviousWindow);
        if windowed {
            assert!(left < shown && left.is_some(), "{calls:?}");
        } else {
            assert_eq!(left, None, "{calls:?}");
            assert!(!m.ai_panel().focused);
        }
    }
}

/// With one agent, and with the fleet off, the list key and `<CR>` over a
/// question naming a file open no list and no file, and the question keeps
/// the keyboard, as it did before the list existed.
#[test]
fn one_agent_and_the_fleet_off_open_no_file() {
    for fleet in [true, false] {
        let mut m = entered_ai_panel_model();
        m.fleet_mut().set_enabled(fleet);
        let mut effects = update(&mut m, Msg::Ai(asked(5)));
        effects.extend(update(&mut m, Msg::Ai(located(5))));
        m.note_frame_painted();
        effects.extend(update(&mut m, key(crate::native::fleet::LIST_KEY)));
        assert_eq!(m.fleet().list_selected(), None, "fleet {fleet}");
        effects.extend(update(&mut m, key("<CR>")));

        assert!(opened_at(&effects).is_empty(), "fleet {fleet}: {effects:?}");
        assert!(m.ai_panel().focused, "fleet {fleet}");
        m.note_frame_painted();
        let answered = update(&mut m, key("1"));
        assert!(
            matches!(
                agent_commands(&answered).as_slice(),
                [(
                    AgentId::FIRST,
                    AiCommand::AnswerPermission { request_id: 5, .. }
                )]
            ),
            "fleet {fleet}: {answered:?}"
        );
    }
}

/// Another agent's open review is not what the waiting agent asks about.
#[test]
fn enter_on_a_waiting_agent_beside_another_agents_review_opens_its_file() {
    let mut m = listed_fleet();
    m.ai_review_open_target = crate::msg::ReviewOpenTarget::Split;
    let _ = update(&mut m, key("<Esc>"));
    open_review_from(&mut m, STARTED);
    ask_at(&mut m, AgentId::FIRST, 5);
    select(&mut m, AgentId::FIRST);

    let effects = update(&mut m, key("<CR>"));

    assert_eq!(opened_at(&effects).len(), 1, "{effects:?}");
    assert!(!rpc_calls(&effects)
        .iter()
        .any(|call| matches!(call, RpcCall::ReviewShow { .. })));
}

/// Jumps to a parked agent asking about [`REVIEW_FILE`] from the floating
/// list, returning the generation the open carries.
fn landed(m: &mut Model) -> (AgentId, u64) {
    let _ = update(m, key("q"));
    let parked = row_ids(m)
        .into_iter()
        .find(|id| *id != m.fleet().focused())
        .unwrap();
    ask_at(m, parked, 5);
    select(m, parked);
    let effects = update(m, key("<CR>"));
    match rpc_calls(&effects).as_slice() {
        [.., RpcCall::OpenFileAt { generation, .. }] => (parked, *generation),
        other => panic!("no open: {other:?}"),
    }
}

/// An open of the question's file that lands nowhere (the file does not
/// exist yet, or the engine refused its path) gives the keyboard back to
/// the question, which answers the next key once painted.
#[test]
fn a_landing_that_opens_nothing_gives_the_keyboard_back_to_the_question() {
    let mut m = listed_fleet();
    let (parked, generation) = landed(&mut m);
    assert!(!m.ai_panel().focused);

    let _ = update(
        &mut m,
        Msg::PickedOpened {
            generation,
            window: None,
        },
    );

    assert!(m.ai_panel().focused);
    m.note_frame_painted();
    let answered = update(&mut m, key("1"));
    assert!(
        matches!(
            agent_commands(&answered).as_slice(),
            [(agent, AiCommand::AnswerPermission { request_id: 5, .. })] if *agent == parked
        ),
        "{answered:?}"
    );
}

/// In the tile the jump takes no keyboard from the question, so an open
/// that lands nowhere gives it none.
#[test]
fn a_landing_from_the_tile_that_opens_nothing_leaves_the_keyboard_where_it_is() {
    let mut m = list_in_window();
    let focused = m.ai_panel().focused;
    let (_, generation) = landed(&mut m);
    assert_eq!(m.ai_panel().focused, focused);

    let _ = update(
        &mut m,
        Msg::PickedOpened {
            generation,
            window: None,
        },
    );

    assert!(!m.ai_panel().focused);
}

/// Only the landing's own answer gives the keyboard back: an answer to
/// another open, or one after the landing found its window, leaves it with
/// the file.
#[test]
fn only_the_landings_answer_naming_no_window_gives_the_keyboard_back() {
    let mut m = listed_fleet();
    let (_, generation) = landed(&mut m);
    let _ = update(
        &mut m,
        Msg::PickedOpened {
            generation: generation + 1,
            window: None,
        },
    );
    assert!(!m.ai_panel().focused, "another open's answer");

    for window in [Some(crate::events::WinHandle(1000)), None] {
        let _ = update(&mut m, Msg::PickedOpened { generation, window });
        assert!(!m.ai_panel().focused, "{window:?}");
    }
}

const HELD_FILE: &str = "/w/held.rs";

/// A proposal from `agent` to `path`.
fn proposed(agent: AgentId, request_id: u64, path: &str) -> Msg {
    from_agent(
        agent,
        AiEvent::DiffProposed {
            request_id,
            path: std::path::PathBuf::from(path).into(),
            resolved: std::path::Path::new(path).into(),
            tool_call_id: "".into(),
            hunks: crate::native::diff::hunk::diff(
                Option::<String>::as_deref(&Some("a\n".to_string())),
                "b\n",
            ),
            outside: false,
        },
    )
}

/// [`listed_fleet`] with both review slots taken by proposals of
/// [`STARTED`], in front, and the parked first agent holding proposal 4
/// to [`HELD_FILE`].
fn both_slots_full() -> Model {
    let mut m = listed_fleet();
    open_review_from(&mut m, STARTED);
    let _ = update(&mut m, proposed(STARTED, 2, "/w/queued.rs"));
    assert!(m.ai_panel().pending_diff_next.is_some());
    let _ = update(&mut m, proposed(AgentId::FIRST, 4, HELD_FILE));
    m
}

/// Reaches `agent` through the list.
fn reach(m: &mut Model, agent: AgentId) -> Vec<Effect> {
    select(m, agent);
    let effects = update(m, key("<CR>"));
    assert_eq!(m.fleet().focused(), agent);
    effects
}

/// The proposals `effects` tells an agent to forget.
fn discarded(effects: &[Effect]) -> Vec<(AgentId, u64)> {
    agent_commands(effects)
        .into_iter()
        .filter_map(|(agent, command)| match command {
            AiCommand::DiscardProposal { request_id } => Some((agent, request_id)),
            _ => None,
        })
        .collect()
}

/// The proposals `effects` tells `agent` to forget.
fn discarded_by(effects: &[Effect], agent: AgentId) -> Vec<u64> {
    discarded(effects)
        .into_iter()
        .filter(|(to, _)| *to == agent)
        .map(|(_, request_id)| request_id)
        .collect()
}

/// How many notices carry `text`.
fn told(m: &Model, text: &str) -> usize {
    m.engine
        .messages
        .entries
        .iter()
        .filter(|entry| entry.content().iter().any(|(_, said)| said.contains(text)))
        .count()
}

/// The agent and proposal of the queued review.
fn queued(m: &Model) -> Option<(AgentId, u64)> {
    m.ai_panel()
        .pending_diff_next
        .as_ref()
        .map(|review| (review.agent(), review.request_id))
}

/// Asserts `agent`'s row reads waiting on [`HELD_FILE`].
fn waits_on_held(m: &Model, agent: AgentId) {
    let row = listed_row(m, agent);
    assert_eq!(row.attention, AgentAttention::Blocked, "{row:?}");
    assert!(row.place.ends_with("held.rs"), "{row:?}");
}

#[test]
fn reaching_an_agent_while_both_reviews_are_open_keeps_what_it_proposed() {
    let mut m = both_slots_full();

    let effects = reach(&mut m, AgentId::FIRST);

    assert_eq!(discarded(&effects), [], "{effects:?}");
    assert!(
        last_notice(&m).ends_with("held.rs wait until a review closes."),
        "{}",
        last_notice(&m)
    );
    waits_on_held(&m, AgentId::FIRST);
}

#[test]
fn a_held_proposal_opens_when_a_review_closes_with_its_agent_in_front() {
    for verb in ["leave", "reject_all", "accept_all"] {
        let mut m = both_slots_full();
        let _ = reach(&mut m, AgentId::FIRST);
        let edge = listed_row(&m, AgentId::FIRST).edge;

        let mut effects = update(&mut m, review_msg(verb));
        // an accept closes the review once nvim confirms the write
        let written = effects.iter().find_map(|effect| match effect {
            Effect::Rpc(RpcCall::BufSetText {
                buf, generation, ..
            }) => Some((*buf, *generation)),
            _ => None,
        });
        if let Some((buf, generation)) = written {
            effects.extend(update(
                &mut m,
                Msg::BufWriteApplied {
                    buf,
                    generation,
                    changedtick: 99,
                },
            ));
        }

        assert_eq!(queued(&m), Some((AgentId::FIRST, 4)), "{verb}: {effects:?}");
        waits_on_held(&m, AgentId::FIRST);
        let edge_now = listed_row(&m, AgentId::FIRST).edge;
        assert_eq!(edge_now, edge, "{verb}: still the same wait");
        assert_eq!(discarded_by(&effects, AgentId::FIRST), [], "{verb}");
    }
}

#[test]
fn a_held_proposal_is_announced_once_however_often_its_agent_is_reached() {
    let mut m = both_slots_full();
    let _ = reach(&mut m, AgentId::FIRST);
    let _ = reach(&mut m, STARTED);
    let _ = reach(&mut m, AgentId::FIRST);

    assert_eq!(told(&m, "wait until a review closes"), 1);
    waits_on_held(&m, AgentId::FIRST);
}

#[test]
fn a_held_proposal_stays_with_its_agent_parked_again_and_opens_when_reached() {
    let mut m = both_slots_full();
    let mut effects = reach(&mut m, AgentId::FIRST);
    effects.extend(reach(&mut m, STARTED));
    waits_on_held(&m, AgentId::FIRST);
    effects.extend(update(&mut m, review_msg("leave")));
    assert_eq!(
        queued(&m),
        None,
        "a parked agent's proposal waits for its agent"
    );

    effects.extend(reach(&mut m, AgentId::FIRST));

    assert_eq!(queued(&m), Some((AgentId::FIRST, 4)));
    assert_eq!(discarded_by(&effects, AgentId::FIRST), []);
}

#[test]
fn reaching_an_agent_with_two_free_slots_opens_both_its_proposals() {
    let mut m = listed_fleet();
    let _ = update(&mut m, proposed(AgentId::FIRST, 4, HELD_FILE));
    let _ = update(&mut m, proposed(AgentId::FIRST, 5, "/w/second.rs"));

    let _ = reach(&mut m, AgentId::FIRST);

    let open = m.ai_panel().pending_diff.as_ref().map(|r| r.request_id);
    assert_eq!(open, Some(4));
    assert_eq!(queued(&m), Some((AgentId::FIRST, 5)));
}

#[test]
fn an_agent_that_crashes_drops_what_it_held_in_front_or_parked() {
    for in_front in [true, false] {
        let mut m = both_slots_full();
        let _ = reach(&mut m, AgentId::FIRST);
        if !in_front {
            let _ = reach(&mut m, STARTED);
        }

        let effects = update(&mut m, from_agent(AgentId::FIRST, crash_event()));

        assert_eq!(
            discarded(&effects),
            [(AgentId::FIRST, 4)],
            "in front {in_front}"
        );
        assert!(
            told(&m, "session ended before that review opened") >= 1,
            "in front {in_front}"
        );
        let row = listed_row(&m, AgentId::FIRST);
        assert_eq!(
            row.attention,
            AgentAttention::Crashed,
            "in front {in_front}"
        );
    }
}

#[test]
fn a_turn_ending_keeps_what_its_agent_held() {
    for in_front in [true, false] {
        let mut m = both_slots_full();
        let _ = reach(&mut m, AgentId::FIRST);
        if !in_front {
            let _ = reach(&mut m, STARTED);
        }

        let effects = update(&mut m, from_agent(AgentId::FIRST, turn_ended_event()));

        assert_eq!(discarded(&effects), [], "in front {in_front}");
        waits_on_held(&m, AgentId::FIRST);
    }
}

#[test]
fn a_proposal_past_the_held_bound_is_dropped_and_the_held_ones_stay() {
    let mut m = both_slots_full();
    let mut effects = update(&mut m, proposed(AgentId::FIRST, 5, "/w/second.rs"));
    effects.extend(reach(&mut m, AgentId::FIRST));
    effects.extend(reach(&mut m, STARTED));
    assert_eq!(discarded(&effects), []);

    let effects = update(&mut m, proposed(AgentId::FIRST, 6, "/w/third.rs"));

    assert_eq!(discarded(&effects), [(AgentId::FIRST, 6)]);
    assert!(last_notice(&m).contains("dropped them"));
    waits_on_held(&m, AgentId::FIRST);
}

#[test]
fn a_slot_freed_by_another_agents_crash_opens_the_held_proposal() {
    let mut m = both_slots_full();
    let _ = reach(&mut m, AgentId::FIRST);

    let effects = update(&mut m, from_agent(STARTED, crash_event()));

    assert_eq!(queued(&m), Some((AgentId::FIRST, 4)), "{effects:?}");
    assert_eq!(discarded(&effects), [(STARTED, 2)]);
}

#[test]
fn a_parked_agent_that_proposes_is_told_once_and_a_question_after_it_is_the_same_wait() {
    let mut m = listed_fleet();
    let waiting = format!("Agent {} is waiting on you.", AgentId::FIRST.shown());
    let _ = update(&mut m, proposed(AgentId::FIRST, 4, HELD_FILE));
    assert_eq!(told(&m, &waiting), 1);
    let edge = listed_row(&m, AgentId::FIRST).edge;

    let _ = update(&mut m, from_agent(AgentId::FIRST, asked(5)));

    assert_eq!(told(&m, &waiting), 1);
    assert_eq!(listed_row(&m, AgentId::FIRST).edge, edge);
}

#[test]
fn reaching_an_agent_that_asks_about_a_file_while_both_reviews_are_open_opens_it() {
    let mut m = both_slots_full();
    m.ai_review_open_target = crate::msg::ReviewOpenTarget::Split;
    ask_at(&mut m, AgentId::FIRST, 7);

    let effects = reach(&mut m, AgentId::FIRST);

    assert_eq!(
        opened_at(&effects),
        [(REVIEW_FILE.to_string(), Some(42), vec![])],
        "{effects:?}"
    );
    assert_eq!(
        m.fleet().first_held(AgentId::FIRST).map(|h| h.request_id),
        Some(4)
    );
}

#[test]
fn a_proposal_from_the_agent_in_front_waits_while_both_reviews_are_open() {
    let mut m = both_slots_full();

    let effects = update(&mut m, proposed(STARTED, 5, "/w/front.rs"));

    assert_eq!(discarded(&effects), [], "{effects:?}");
    assert_eq!(told(&m, "front.rs wait until a review closes"), 1);
    assert_eq!(queued(&m), Some((STARTED, 2)));
    let _ = update(&mut m, review_msg("leave"));
    assert_eq!(queued(&m), Some((STARTED, 5)));
}

#[test]
fn a_proposal_from_the_agent_in_front_past_the_held_bound_is_dropped() {
    let mut m = both_slots_full();
    let mut effects = update(&mut m, proposed(STARTED, 5, "/w/front.rs"));
    effects.extend(update(&mut m, proposed(STARTED, 6, "/w/front2.rs")));
    assert_eq!(discarded(&effects), [], "{effects:?}");

    let effects = update(&mut m, proposed(STARTED, 7, "/w/front3.rs"));

    assert_eq!(discarded(&effects), [(STARTED, 7)], "{effects:?}");
    assert!(
        last_notice(&m).contains("front3.rs and dropped them"),
        "{}",
        last_notice(&m)
    );
    assert_eq!(m.fleet().first_held(STARTED).map(|h| h.request_id), Some(5));
}
