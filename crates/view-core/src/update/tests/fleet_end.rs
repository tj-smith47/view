//! Ending an agent: at once when nothing would be lost, on a second press
//! otherwise, and everything of the agent going with it.

use super::*;
use crate::native::ai_panel::AiPanelState;
use crate::native::mappings::MappingClaim;

fn ai(verb: &str) -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: verb.to_string(),
    }
}

fn ai_end() -> Msg {
    ai("end")
}

fn chunk(text: &str) -> AiEvent {
    AiEvent::MessageChunk {
        message_id: Some("m".to_string()),
        text: text.to_string(),
        from_agent: true,
    }
}

/// [`STARTED`] in front with an entered panel and the first agent parked
/// behind it, holding an answer it gave earlier.
fn two_agents() -> Model {
    let mut m = fleet_model();
    let _ = update(&mut m, Msg::Ai(chunk("earlier answer")));
    let _ = update(&mut m, ai_new());
    assert_eq!(m.fleet().focused(), STARTED);
    m
}

fn ended(effects: &[Effect], agent: AgentId) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::AiEnd { agent: at } if *at == agent))
}

fn told(m: &Model, text: &str) -> bool {
    visible_texts(m).iter().any(|shown| shown.contains(text))
}

fn sent(effects: &[Effect], agent: AgentId, wanted: fn(&AiCommand) -> bool) -> Option<usize> {
    effects.iter().position(|effect| to(effect, agent, wanted))
}

fn to(effect: &Effect, agent: AgentId, wanted: fn(&AiCommand) -> bool) -> bool {
    matches!(effect, Effect::AiTo { agent: at, command } if *at == agent && wanted(command))
}

fn cancel(command: &AiCommand) -> bool {
    matches!(command, AiCommand::Cancel)
}

fn discard(command: &AiCommand) -> bool {
    matches!(command, AiCommand::DiscardProposal { .. })
}

fn ask(m: &mut Model, agent: AgentId, request_id: u64) {
    let _ = update(
        m,
        from_agent(
            agent,
            event_of(permission_requested_msg(request_id, everyday_options())),
        ),
    );
}

/// `agent` proposing a change to `path`.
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

#[test]
fn an_idle_agent_ends_at_once_and_the_one_behind_it_comes_forward() {
    let mut m = two_agents();
    m.dirty = false;

    let effects = update(&mut m, ai_end());

    assert!(ended(&effects, STARTED), "{effects:?}");
    assert_eq!(m.fleet().count(), 1);
    assert_eq!(m.fleet().focused(), AgentId::FIRST);
    assert!(
        !m.ai_panel().transcript.is_empty(),
        "its conversation is in front"
    );
    assert!(m.dirty);
    assert!(told(&m, "Agent 2 ended."));
    assert_eq!(sent(&effects, STARTED, cancel), None, "nothing was running");
}

#[test]
fn the_most_urgent_agent_left_comes_forward() {
    let mut m = two_agents();
    let asking = m.fleet_mut().add(AiPanelState::new()).unwrap();
    ask(&mut m, asking, 3);
    assert_eq!(m.agent_rows()[0].id, asking);

    let _ = update(&mut m, ai_end());

    assert_eq!(m.fleet().focused(), asking);
    assert!(m.ai_panel().pending_permission.is_some());
    assert_eq!(m.fleet().count(), 2);
}

#[test]
fn ending_the_only_agent_leaves_an_empty_conversation_with_no_session() {
    let mut m = entered_ai_panel_model();
    m.ai_panel_mut().session_id = Some("s1".to_string());
    let _ = update(&mut m, Msg::Ai(chunk("an answer")));
    assert!(!m.fleet().is_enabled());

    let effects = update(&mut m, ai_end());

    assert!(ended(&effects, AgentId::FIRST), "{effects:?}");
    assert_eq!(m.fleet().count(), 1);
    assert_ne!(m.fleet().focused(), AgentId::FIRST);
    assert!(m.ai_panel().session_id.is_none());
    assert!(m.ai_panel().transcript.is_empty());
    assert!(m.ai_panel().focused, "the panel keeps the keyboard");
    assert!(told(&m, "The agent ended."));
}

#[test]
fn ending_with_nothing_running_says_so_and_stops_nothing() {
    let mut m = entered_ai_panel_model();
    let focused = m.fleet().focused();
    m.dirty = false;

    let effects = update(&mut m, ai_end());

    assert!(!ended(&effects, focused), "{effects:?}");
    assert_eq!(m.fleet().focused(), focused);
    assert!(m.dirty);
    assert!(told(&m, "No agent is running."));
}

#[test]
fn a_working_agent_ends_on_the_second_press() {
    let mut m = two_agents();
    m.ai_panel_mut().turn_in_flight = true;

    let first = update(&mut m, ai_end());

    assert!(!ended(&first, STARTED), "{first:?}");
    assert_eq!(m.fleet().count(), 2);
    assert_eq!(m.fleet().armed(), Some(STARTED));
    assert!(told(&m, "Agent 2 is still working. Press again to end it."));

    let second = update(&mut m, ai_end());

    assert!(ended(&second, STARTED), "{second:?}");
    let stop = second
        .iter()
        .position(|effect| matches!(effect, Effect::AiEnd { .. }))
        .unwrap();
    assert!(
        sent(&second, STARTED, cancel).is_some_and(|at| at < stop),
        "{second:?}"
    );
    assert_eq!(m.fleet().count(), 1);
    assert_eq!(m.fleet().armed(), None);
}

#[test]
fn an_agent_waiting_on_an_answer_ends_on_the_second_press_and_is_answered() {
    let mut m = two_agents();
    ask(&mut m, STARTED, 4);

    let first = update(&mut m, ai_end());
    assert!(!ended(&first, STARTED));
    assert!(told(
        &m,
        "Agent 2 is waiting on your answer. Press again to end it."
    ));

    let second = update(&mut m, ai_end());
    assert!(ended(&second, STARTED));
    assert!(sent(&second, STARTED, cancel).is_some(), "{second:?}");
    assert!(m.ai_panel().pending_permission.is_none());
}

#[test]
fn an_agent_with_its_review_open_ends_on_the_second_press_and_the_review_closes() {
    let mut m = two_agents();
    open_review_from(&mut m, STARTED);

    let _ = update(&mut m, ai_end());
    assert!(m.ai_panel().pending_diff.is_some());
    assert!(told(
        &m,
        "Agent 2 has changes you have not reviewed. Press again to end it."
    ));

    let second = update(&mut m, ai_end());

    assert!(ended(&second, STARTED));
    assert!(m.ai_panel().pending_diff.is_none(), "the review closes");
    assert!(sent(&second, STARTED, discard).is_some(), "{second:?}");
}

#[test]
fn ending_an_agent_opens_the_review_another_agent_queued_behind_its_own() {
    let mut m = two_agents();
    open_review_from(&mut m, STARTED);
    let _ = update(&mut m, proposed(AgentId::FIRST, 9, "/w/other.rs"));
    let _ = update(&mut m, ai_end());

    let _ = update(&mut m, ai_end());

    assert_eq!(
        m.ai_panel()
            .pending_diff
            .as_ref()
            .map(|review| review.agent()),
        Some(AgentId::FIRST)
    );
}

#[test]
fn x_in_the_list_ends_the_selected_agent() {
    let mut m = two_agents();
    let _ = update(&mut m, ai("agents"));
    let selected = m.agent_rows()[m.fleet().list_row(&m.agent_rows()).unwrap()].id;

    let effects = update(&mut m, key("x"));

    assert!(ended(&effects, selected), "{effects:?}");
    assert_eq!(m.fleet().count(), 1);
    assert!(m.fleet().list_selected().is_some(), "the list stays open");
}

#[test]
fn x_on_a_parked_agent_holding_proposals_ends_it_on_the_second_press() {
    let mut m = two_agents();
    let _ = update(&mut m, proposed(AgentId::FIRST, 4, "/w/held.rs"));
    assert!(m.fleet().first_held(AgentId::FIRST).is_some());
    let _ = update(&mut m, ai("agents"));
    assert_eq!(m.agent_rows()[0].id, AgentId::FIRST);

    let first = update(&mut m, key("x"));
    assert!(!ended(&first, AgentId::FIRST));
    assert!(told(
        &m,
        "Agent 1 has changes you have not reviewed. Press again to end it."
    ));

    let second = update(&mut m, key("x"));

    assert!(ended(&second, AgentId::FIRST), "{second:?}");
    assert!(
        sent(&second, AgentId::FIRST, discard).is_some(),
        "{second:?}"
    );
    assert_eq!(m.fleet().first_held(AgentId::FIRST), None);
    assert_eq!(m.fleet().focused(), STARTED, "the agent in front stays");
}

#[test]
fn any_other_action_disarms_the_end() {
    let actions: [(&str, Msg); 4] = [
        ("another verb", ai("agents")),
        ("a key nothing maps", key("j")),
        ("a paste", Msg::Paste("text".into())),
        ("a click", click(1, 1)),
    ];
    for (name, action) in actions {
        let mut m = two_agents();
        m.ai_panel_mut().turn_in_flight = true;
        let _ = update(&mut m, ai_end());
        assert_eq!(m.fleet().armed(), Some(STARTED), "{name}");

        let _ = update(&mut m, action);
        assert_eq!(m.fleet().armed(), None, "{name}");

        let again = update(&mut m, ai_end());
        assert!(!ended(&again, STARTED), "{name}: the press arms again");
        assert_eq!(m.fleet().armed(), Some(STARTED), "{name}");
    }
}

#[test]
fn the_keys_of_the_second_press_keep_the_end_armed() {
    let mut m = two_agents();
    assert!(m.close_ai_panel());
    m.engine.mode.current = "normal".to_string();
    m.submit_hold
        .learn_invoke_keys(&[MappingClaim::new("ai", "<leader>ax", false)
            .with_keys(Some("<Space>ax".to_string()))
            .with_verb("end")]);
    m.ai_panel_mut().turn_in_flight = true;
    let _ = update(&mut m, ai_end());

    for typed in ["<Space>", "a", "x"] {
        let _ = update(&mut m, key(typed));
        assert_eq!(m.fleet().armed(), Some(STARTED), "{typed}");
    }
    let effects = update(&mut m, ai_end());

    assert!(ended(&effects, STARTED), "{effects:?}");
}

#[test]
fn a_typed_end_line_keeps_the_end_armed() {
    let mut m = two_agents();
    assert!(m.close_ai_panel());
    m.engine.mode.current = "normal".to_string();
    m.ai_panel_mut().turn_in_flight = true;
    let _ = update(&mut m, ai_end());

    for typed in [":", "V", "i", "<CR>"] {
        let _ = update(&mut m, key(typed));
        assert_eq!(m.fleet().armed(), Some(STARTED), "{typed}");
    }
    let effects = update(&mut m, ai_end());

    assert!(ended(&effects, STARTED), "{effects:?}");
}

#[test]
fn a_key_after_a_typed_line_ends_disarms_the_end() {
    let mut m = two_agents();
    assert!(m.close_ai_panel());
    m.ai_panel_mut().turn_in_flight = true;
    let _ = update(&mut m, ai_end());

    for typed in [":", "w", "<CR>"] {
        let _ = update(&mut m, key(typed));
        assert_eq!(m.fleet().armed(), Some(STARTED), "{typed}");
    }
    let _ = update(&mut m, key("j"));

    assert_eq!(m.fleet().armed(), None);
}

#[test]
fn a_replayed_end_neither_arms_nor_ends() {
    let mut m = two_agents();
    let effects = update(&mut m, Msg::Replayed(Box::new(ai_end())));
    assert!(!ended(&effects, STARTED), "{effects:?}");
    assert_eq!(m.fleet().count(), 2);

    m.ai_panel_mut().turn_in_flight = true;
    let _ = update(&mut m, Msg::Replayed(Box::new(ai_end())));
    assert_eq!(m.fleet().armed(), None);
    let _ = update(&mut m, ai_end());
    let effects = update(&mut m, Msg::Replayed(Box::new(ai_end())));
    assert!(!ended(&effects, STARTED), "{effects:?}");
    let _ = update(&mut m, Msg::Replayed(Box::new(key("j"))));
    assert_eq!(
        m.fleet().armed(),
        Some(STARTED),
        "a replay leaves the end armed"
    );
}

#[test]
fn ending_another_agent_disarms_the_end() {
    let mut m = two_agents();
    m.fleet_mut().arm(AgentId::FIRST);

    let effects = update(&mut m, ai_end());

    assert!(ended(&effects, STARTED), "{effects:?}");
    assert_eq!(m.fleet().armed(), None);
}

#[test]
fn x_on_another_undecided_agent_arms_that_one() {
    let mut m = two_agents();
    ask(&mut m, AgentId::FIRST, 7);
    let _ = update(&mut m, ai("agents"));
    assert_eq!(m.agent_rows()[0].id, AgentId::FIRST);
    m.fleet_mut().arm(STARTED);

    let effects = update(&mut m, key("x"));

    assert!(!ended(&effects, AgentId::FIRST), "{effects:?}");
    assert_eq!(m.fleet().armed(), Some(AgentId::FIRST));
}

#[test]
fn an_event_the_ended_agent_sent_late_lands_nowhere() {
    let mut m = two_agents();
    let _ = update(&mut m, ai_end());
    let before = m.ai_panel().transcript.len();

    let _ = update(&mut m, from_agent(STARTED, chunk("late")));
    let _ = update(
        &mut m,
        from_agent(
            STARTED,
            AiEvent::SessionCrashed {
                message: "killed".to_string(),
            },
        ),
    );

    assert_eq!(m.ai_panel().transcript.len(), before);
    assert!(m.ai_panel().local_error.is_none());
}

#[test]
fn an_ended_agents_slot_starts_another() {
    let mut m = fleet_model();
    while m.fleet().count() < crate::native::fleet::MAX_AGENTS {
        let _ = m.fleet_mut().add(AiPanelState::new());
    }
    let _ = update(&mut m, Msg::Ai(chunk("busy")));
    let _ = update(&mut m, ai_new());
    assert!(told(
        &m,
        "Eight agents are running, the most this session runs at once. Type :View ai end to end the one in front."
    ));

    let _ = update(&mut m, ai_end());
    assert_eq!(m.fleet().count(), crate::native::fleet::MAX_AGENTS - 1);
    m.ai_panel_mut().push_input("typed");
    let _ = update(&mut m, ai_new());

    assert_eq!(m.fleet().count(), crate::native::fleet::MAX_AGENTS);
    assert!(m.ai_panel().input().is_empty(), "the new agent is in front");
}

/// Each store that keeps something for one agent, by name. A store added
/// later joins this list and the walk below.
fn agent_stores(m: &Model, agent: AgentId) -> Vec<(&'static str, bool)> {
    let panel = m.ai_panel();
    vec![
        (
            "conversation",
            m.fleet().conversation(agent, panel).is_some(),
        ),
        (
            "open review",
            panel
                .pending_diff
                .as_ref()
                .is_some_and(|review| review.agent() == agent),
        ),
        (
            "queued review",
            panel
                .pending_diff_next
                .as_ref()
                .is_some_and(|review| review.agent() == agent),
        ),
        ("held proposals", m.fleet().first_held(agent).is_some()),
        // only this agent asks for files in the walk below
        ("file reads and writes", !m.ai_fs.is_empty()),
        ("armed end", m.fleet().armed() == Some(agent)),
    ]
}

#[test]
fn every_store_an_agent_has_is_emptied_when_it_ends() {
    let mut m = two_agents();
    // STARTED's review open, its second queued and a third held
    open_review_from(&mut m, STARTED);
    let _ = update(&mut m, proposed(STARTED, 2, "/w/queued.rs"));
    let _ = update(&mut m, proposed(STARTED, 3, "/w/held.rs"));
    let _ = update(&mut m, from_agent(STARTED, read_event(5, FLEET_FILE_A)));
    let _ = update(&mut m, ai_end());
    let filled = agent_stores(&m, STARTED);
    assert!(filled.iter().all(|(_, holds)| *holds), "{filled:?}");

    let effects = update(&mut m, ai_end());

    assert!(ended(&effects, STARTED));
    let left = agent_stores(&m, STARTED);
    assert!(left.iter().all(|(_, holds)| !*holds), "{left:?}");
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::ReleaseHidden { .. }))),
        "{effects:?}"
    );
    let discarded = effects
        .iter()
        .filter(|effect| to(effect, STARTED, discard))
        .count();
    assert_eq!(discarded, 3, "{effects:?}");
}

#[test]
fn a_typed_prompt_in_front_ends_on_the_second_press() {
    let mut m = two_agents();
    m.ai_panel_mut().push_input("draft");

    let first = update(&mut m, ai_end());

    assert!(!ended(&first, STARTED), "{first:?}");
    assert!(told(
        &m,
        "Agent 2 has a prompt you have not sent. Press again to end it."
    ));
    let second = update(&mut m, ai_end());
    assert!(ended(&second, STARTED), "{second:?}");
}

#[test]
fn a_typed_prompt_in_a_parked_agent_ends_on_the_second_press() {
    let mut m = fleet_model();
    let _ = update(&mut m, Msg::Ai(chunk("earlier answer")));
    m.ai_panel_mut().push_input("draft");
    let _ = update(&mut m, ai_new());
    assert_eq!(m.fleet().focused(), STARTED);
    let _ = update(&mut m, ai("agents"));
    let rows = m.agent_rows();
    let at = rows
        .iter()
        .position(|row| row.id == AgentId::FIRST)
        .unwrap();
    while m.fleet().list_row(&m.agent_rows()) != Some(at) {
        let _ = update(&mut m, key("j"));
    }

    let first = update(&mut m, key("x"));

    assert!(!ended(&first, AgentId::FIRST), "{first:?}");
    assert!(told(
        &m,
        "Agent 1 has a prompt you have not sent. Press again to end it."
    ));
    let second = update(&mut m, key("x"));
    assert!(ended(&second, AgentId::FIRST), "{second:?}");
}

#[test]
fn the_only_agent_with_a_typed_prompt_ends_on_the_second_press() {
    let mut m = entered_ai_panel_model();
    assert!(!m.fleet().is_enabled());
    m.ai_panel_mut().push_input("draft");
    let focused = m.fleet().focused();

    let first = update(&mut m, ai_end());

    assert!(!ended(&first, focused), "{first:?}");
    assert_eq!(m.ai_panel().input(), "draft");
    assert!(told(
        &m,
        "The agent has a prompt you have not sent. Press again to end it."
    ));
    let second = update(&mut m, ai_end());
    assert!(ended(&second, focused), "{second:?}");
}

/// Two agents with the agent list open on the one asking a question, and
/// an end armed on the one in front.
fn armed_with_the_list_open() -> Model {
    let mut m = two_agents();
    m.submit_hold
        .learn_invoke_keys(&[MappingClaim::new("ai", "<leader>ax", false)
            .with_keys(Some("<Space>ax".to_string()))
            .with_verb("end")]);
    ask(&mut m, AgentId::FIRST, 7);
    let _ = update(&mut m, ai("agents"));
    assert_eq!(m.agent_rows()[0].id, AgentId::FIRST);
    m.ai_panel_mut().turn_in_flight = true;
    let _ = update(&mut m, ai_end());
    assert_eq!(m.fleet().armed(), Some(STARTED));
    m
}

#[test]
fn no_key_in_the_agent_list_but_x_leaves_an_end_armed() {
    let keys = [
        "j", "<Down>", "k", "<Up>", "q", "<Esc>", "<CR>", "x", ":", "<Space>", "a", "i",
    ];
    for typed in keys {
        let mut m = armed_with_the_list_open();

        let _ = update(&mut m, key(typed));

        let left = (typed == "x").then_some(AgentId::FIRST);
        assert_eq!(m.fleet().armed(), left, "{typed}");
    }
}

#[test]
fn x_after_a_colon_and_moves_in_the_list_warns_again() {
    let mut m = armed_with_the_list_open();
    let _ = update(&mut m, key("x"));
    assert_eq!(m.fleet().armed(), Some(AgentId::FIRST));

    for typed in [":", "j", "k"] {
        let _ = update(&mut m, key(typed));
    }
    let effects = update(&mut m, key("x"));

    assert!(!ended(&effects, AgentId::FIRST), "{effects:?}");
    assert_eq!(m.fleet().armed(), Some(AgentId::FIRST));
}

#[test]
fn a_replayed_key_in_the_agent_list_leaves_the_end_armed() {
    let mut m = armed_with_the_list_open();

    let _ = update(&mut m, Msg::Replayed(Box::new(key("j"))));

    assert_eq!(m.fleet().armed(), Some(STARTED));
}

#[test]
fn a_colon_typed_into_the_prompt_disarms_the_end() {
    let mut m = two_agents();
    m.ai_panel_mut().turn_in_flight = true;
    let _ = update(&mut m, ai_end());
    assert_eq!(m.fleet().armed(), Some(STARTED));

    let _ = update(&mut m, key(":"));

    assert_eq!(m.ai_panel().input(), ":", "the key went to the prompt");
    assert_eq!(m.fleet().armed(), None);
}
