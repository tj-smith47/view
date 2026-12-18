#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use super::*;
use crate::native::ai_panel::PermissionPrompt;

fn asking(question: &str) -> AiPanelState {
    let mut panel = AiPanelState::new();
    panel.pending_permission = Some(PermissionPrompt::new(1, question, None, None, Vec::new()));
    panel
}

fn crashed(message: &str) -> AiPanelState {
    let mut panel = AiPanelState::new();
    panel.local_error = Some(message.to_owned());
    panel
}

fn done() -> AiPanelState {
    let mut panel = AiPanelState::new();
    panel.unread_turn = true;
    panel
}

fn working() -> AiPanelState {
    let mut panel = AiPanelState::new();
    panel.turn_in_flight = true;
    panel
}

fn proposal(request_id: u64, path: &str) -> HeldProposal {
    HeldProposal {
        tool_call_id: String::new(),
        request_id,
        path: PathBuf::from(path),
        resolved: PathBuf::from(path).into_boxed_path(),
        hunks: Vec::new(),
        outside: false,
    }
}

fn no_review(_: AgentId) -> Option<(&'static Path, bool)> {
    None
}

/// The fleet's rows as `(agent, attention)` pairs, in list order.
fn order(fleet: &Fleet, live: &AiPanelState) -> Vec<(AgentId, AgentAttention)> {
    fleet
        .rows(live, &no_review)
        .into_iter()
        .map(|row| (row.id, row.attention))
        .collect()
}

#[test]
fn attention_orders_blocked_then_crashed_then_done_then_working_then_idle() {
    let mut fleet = Fleet::default();
    let live = working();
    let idle = fleet.add(AiPanelState::new()).unwrap();
    let crash = fleet.add(crashed("the agent exited")).unwrap();
    let ask = fleet.add(asking("call-1")).unwrap();
    let finished = fleet.add(done()).unwrap();

    assert_eq!(
        order(&fleet, &live),
        vec![
            (ask, AgentAttention::Blocked),
            (crash, AgentAttention::Crashed),
            (finished, AgentAttention::Done),
            (AgentId::FIRST, AgentAttention::Working),
            (idle, AgentAttention::Idle),
        ]
    );
}

#[test]
fn agents_waiting_equally_long_keep_the_order_they_started_waiting() {
    let mut fleet = Fleet::default();
    let mut live = asking("call-1");
    let mut later = asking("call-2");
    fleet.note_edge(&mut later);
    fleet.note_edge(&mut live);
    let parked = fleet.add(later).unwrap();

    assert_eq!(
        order(&fleet, &live),
        vec![
            (parked, AgentAttention::Blocked),
            (AgentId::FIRST, AgentAttention::Blocked),
        ]
    );
}

#[test]
fn the_fleet_refuses_a_ninth_agent() {
    let mut fleet = Fleet::default();
    for _ in 1..MAX_AGENTS {
        assert!(fleet.add(AiPanelState::new()).is_some());
    }
    assert_eq!(fleet.count(), MAX_AGENTS);
    assert_eq!(fleet.add(AiPanelState::new()), None);
    assert_eq!(fleet.count(), MAX_AGENTS);
}

#[test]
fn a_parked_agent_holds_at_most_two_proposals() {
    let mut fleet = Fleet::default();
    let id = fleet.add(AiPanelState::new()).unwrap();
    assert_eq!(fleet.hold(id, proposal(1, "/w/a.rs")), Ok(()));
    assert_eq!(fleet.hold(id, proposal(2, "/w/b.rs")), Ok(()));
    assert_eq!(
        fleet.hold(id, proposal(3, "/w/c.rs")),
        Err(proposal(3, "/w/c.rs"))
    );
}

#[test]
fn a_held_proposal_or_an_open_review_is_waiting_on_you() {
    let panel = AiPanelState::new();
    assert_eq!(attention(&panel, None, false), AgentAttention::Idle);
    assert_eq!(
        attention(&panel, Some(Path::new("/w/a.rs")), false),
        AgentAttention::Blocked
    );
    assert_eq!(attention(&panel, None, true), AgentAttention::Blocked);
}

#[test]
fn a_row_names_what_its_agent_waits_on() {
    let mut fleet = Fleet::default();
    let mut live = AiPanelState::new();
    live.set_workspace(PathBuf::from("/w"), None);
    let ask = fleet.add(asking("call-1")).unwrap();
    let crash = fleet.add(crashed("the agent exited")).unwrap();
    let holder = fleet.add(AiPanelState::new()).unwrap();
    assert_eq!(fleet.hold(holder, proposal(1, "/w/src/a.rs")), Ok(()));
    let reviewer = fleet.add(AiPanelState::new()).unwrap();
    let finished = fleet.add(done()).unwrap();
    let review = Path::new("/w/src/b.rs");
    let reviewing = |id: AgentId| (id == reviewer).then_some((review, false));

    let detail = |id: AgentId| {
        fleet
            .rows(&live, &reviewing)
            .into_iter()
            .find(|row| row.id == id)
            .map(|row| (row.place, row.detail))
            .unwrap()
    };
    let only = |text: &str| (String::new(), text.to_owned());
    let place = |text: &str| (text.to_owned(), String::new());
    assert_eq!(detail(ask), only("Permission requested for call-1"));
    assert_eq!(detail(crash), only("the agent exited"));
    assert_eq!(detail(holder), place("src/a.rs"));
    assert_eq!(detail(reviewer), place("src/b.rs"));
    assert_eq!(detail(finished), only(""));
}

#[test]
fn focusing_an_agent_swaps_its_conversation_in_and_its_proposals_stay_with_it() {
    let mut fleet = Fleet::default();
    let mut live = working();
    let id = fleet.add(asking("call-1")).unwrap();
    assert_eq!(fleet.hold(id, proposal(1, "/w/a.rs")), Ok(()));

    fleet.focus(id, &mut live);

    assert_eq!(fleet.first_held(id), Some(&proposal(1, "/w/a.rs")));
    assert_eq!(fleet.focused(), id);
    assert!(live.pending_permission.is_some());
    assert_eq!(
        order(&fleet, &live),
        vec![
            (id, AgentAttention::Blocked),
            (AgentId::FIRST, AgentAttention::Working),
        ]
    );
}

#[test]
fn focusing_an_agent_that_is_not_parked_changes_nothing() {
    let mut fleet = Fleet::default();
    let mut live = working();
    assert!(fleet.add(asking("call-1")).is_some());
    let revision = fleet.revision();
    fleet.focus(AgentId(5), &mut live);
    assert_eq!(fleet.focused(), AgentId::FIRST);
    assert!(live.turn_in_flight);
    assert_eq!(fleet.revision(), revision);
}

#[test]
fn a_parked_agent_taken_out_comes_back_as_itself() {
    let mut fleet = Fleet::default();
    let id = fleet.add(AiPanelState::new()).unwrap();
    assert!(fleet.take_parked(AgentId(7), false).is_none());

    let mut parked = fleet.take_parked(id, false).unwrap();
    assert_eq!(parked.id(), id);
    assert_eq!(
        order(&fleet, &AiPanelState::new()),
        vec![(AgentId::FIRST, AgentAttention::Idle)]
    );
    parked.panel_mut().turn_in_flight = true;
    fleet.restore_parked(parked, false);

    assert_eq!(fleet.count(), 2);
    assert_eq!(
        order(&fleet, &AiPanelState::new()),
        vec![
            (id, AgentAttention::Working),
            (AgentId::FIRST, AgentAttention::Idle),
        ]
    );
}

#[test]
fn ids_wrap_past_the_largest_and_skip_the_ones_running() {
    let mut fleet = Fleet::default();
    let first = fleet.add(AiPanelState::new()).unwrap();
    let second = fleet.add(AiPanelState::new()).unwrap();
    assert!(first > AgentId::FIRST && second > first);
    fleet.issued = u16::MAX - 1;
    assert_eq!(fleet.add(AiPanelState::new()), Some(AgentId(u16::MAX)));
    // 0 is in front, 1 and 2 are parked
    assert_eq!(fleet.add(AiPanelState::new()), Some(AgentId(3)));
    assert_eq!(fleet.count(), 5);
}

#[test]
fn ending_and_starting_agents_all_day_is_never_refused_below_eight() {
    let mut fleet = Fleet::default();
    let mut live = AiPanelState::new();
    let kept = fleet.add(AiPanelState::new()).unwrap();
    for _ in 0..=usize::from(u16::MAX) + 1 {
        let id = fleet.add(AiPanelState::new()).expect("a slot is free");
        assert_ne!(id, kept);
        assert!(fleet.end(id, None, &mut live));
    }
    assert_eq!(fleet.count(), 2);
    assert_eq!(fleet.focused(), AgentId::FIRST);
}

#[test]
fn ending_a_parked_agent_drops_it_and_what_it_holds() {
    let mut fleet = Fleet::default();
    let mut live = working();
    let ended = fleet.add(asking("call-1")).unwrap();
    let kept = fleet.add(AiPanelState::new()).unwrap();
    assert_eq!(fleet.hold(ended, proposal(1, "/w/a.rs")), Ok(()));
    assert_eq!(fleet.hold(kept, proposal(2, "/w/b.rs")), Ok(()));
    fleet.arm(ended);
    let revision = fleet.revision();

    assert!(fleet.end(ended, None, &mut live));

    assert_eq!(fleet.count(), 2);
    assert_eq!(fleet.focused(), AgentId::FIRST);
    assert!(live.turn_in_flight, "the conversation in front stays");
    assert!(fleet.conversation(ended, &live).is_none());
    assert_eq!(fleet.first_held(ended), None);
    assert_eq!(fleet.first_held(kept), Some(&proposal(2, "/w/b.rs")));
    assert_eq!(fleet.armed(), None);
    assert_ne!(fleet.revision(), revision);
}

#[test]
fn ending_the_agent_in_front_brings_next_forward() {
    let mut fleet = Fleet::default();
    let mut live = working();
    let next = fleet.add(asking("call-1")).unwrap();
    let other = fleet.add(AiPanelState::new()).unwrap();
    fleet.note_landing(4);

    assert!(fleet.end(AgentId::FIRST, Some(next), &mut live));

    assert_eq!(fleet.focused(), next);
    assert!(
        live.pending_permission.is_some(),
        "its conversation is in front"
    );
    assert!(!live.turn_in_flight);
    assert_eq!(fleet.count(), 2);
    assert!(fleet.conversation(other, &live).is_some());
    assert!(fleet.conversation(AgentId::FIRST, &live).is_none());
    assert!(
        !fleet.take_landing(4),
        "the ended question's open goes with it"
    );
}

#[test]
fn ending_the_only_agent_leaves_an_empty_conversation_under_a_new_number() {
    let mut fleet = Fleet::default();
    let mut live = working();
    live.session_id = Some("s1".to_owned());
    live.focused = true;
    fleet.arm(AgentId::FIRST);

    assert!(fleet.end(AgentId::FIRST, None, &mut live));

    assert_eq!(fleet.count(), 1);
    assert_ne!(fleet.focused(), AgentId::FIRST);
    assert!(!live.turn_in_flight && live.session_id.is_none());
    assert!(live.focused, "the keyboard stays where it was");
    assert_eq!(fleet.armed(), None);
}

#[test]
fn ending_the_agent_in_front_with_a_next_that_is_not_parked_starts_afresh() {
    let mut fleet = Fleet::default();
    let mut live = working();
    let parked = fleet.add(AiPanelState::new()).unwrap();

    assert!(fleet.end(AgentId::FIRST, Some(AgentId(9)), &mut live));

    assert_ne!(fleet.focused(), parked);
    assert_ne!(fleet.focused(), AgentId::FIRST);
    assert!(!live.turn_in_flight);
    assert!(fleet.conversation(parked, &live).is_some());
}

#[test]
fn ending_an_agent_the_fleet_does_not_have_changes_nothing() {
    let mut fleet = Fleet::default();
    let mut live = working();
    let kept = fleet.add(AiPanelState::new()).unwrap();
    fleet.arm(kept);
    let revision = fleet.revision();

    assert!(!fleet.end(AgentId(9), None, &mut live));

    assert_eq!(fleet.count(), 2);
    assert_eq!(fleet.armed(), Some(kept));
    assert_eq!(fleet.revision(), revision);
}

#[test]
fn an_armed_end_collects_the_keys_typed_since_its_first_press() {
    let mut fleet = Fleet::default();
    assert_eq!(fleet.armed_keys("x".to_owned()), None);
    fleet.arm(AgentId::FIRST);
    assert_eq!(
        fleet.armed_keys("<Space>".to_owned()).map(<[String]>::len),
        Some(1)
    );
    assert_eq!(
        fleet.armed_keys("a".to_owned()).map(<[String]>::len),
        Some(2)
    );
    fleet.arm(AgentId::FIRST);
    assert_eq!(
        fleet.armed_keys("x".to_owned()).map(<[String]>::len),
        Some(1)
    );
}

/// Every field of the fleet is named here, so a store added to it later
/// fails to build until this test says whether it holds anything of an
/// agent and an ended agent leaves nothing in it.
#[test]
fn every_store_the_fleet_keeps_for_an_agent_is_emptied_when_it_ends() {
    let mut fleet = Fleet::default();
    let mut live = asking("call-0");
    let ended = AgentId::FIRST;
    let next = fleet.add(AiPanelState::new()).unwrap();
    assert_eq!(fleet.hold(ended, proposal(1, "/w/a.rs")), Ok(()));
    fleet.arm(ended);
    fleet.list_open(ended);
    fleet.note_landing(3);

    assert!(fleet.end(ended, Some(next), &mut live));

    let Fleet {
        enabled: _,
        focused,
        parked,
        held,
        taken,
        issued: _,
        armed,
        list,
        pending_g: _,
        edges: _,
        revision: _,
        landing,
        accepted_calls: _,
    } = &fleet;
    assert_ne!(*focused, ended, "focused");
    assert!(parked.iter().all(|entry| entry.id != ended), "parked");
    assert!(held.iter().all(|held| held.agent != ended), "held");
    assert_eq!(*taken, 0, "taken");
    assert!(armed.is_none(), "armed");
    assert!(landing.is_none(), "landing");
    // the list keeps its selection, which reads as the top row once no row
    // is that agent's
    assert_eq!(*list, Some(ended), "list");
    let rows = fleet.rows(&live, &no_review);
    assert_eq!(fleet.list_row(&rows), Some(0));
    assert!(
        live.pending_permission.is_none(),
        "the conversation in front"
    );
}

#[test]
fn an_agent_is_shown_counted_from_one() {
    assert_eq!(AgentId::FIRST.shown(), 1);
    assert_eq!(AgentId(u16::MAX).shown(), 65_536);
}

/// Idle rows for the agents `ids`, in that order.
fn listed(ids: &[u16]) -> Vec<AgentRow> {
    ids.iter()
        .map(|&id| AgentRow {
            id: AgentId(id),
            attention: AgentAttention::Idle,
            place: String::new(),
            detail: String::new(),
            edge: 0,
        })
        .collect()
}

#[test]
fn the_list_moves_by_rows_and_stops_at_either_end() {
    let rows = listed(&[0, 1, 2]);
    let mut fleet = Fleet::default();
    fleet.list_move(1, &rows);
    assert_eq!(
        fleet.list_selected(),
        None,
        "a closed list has no selection"
    );
    fleet.list_open(AgentId(0));
    assert_eq!(fleet.list_row(&rows), Some(0));
    fleet.list_move(-1, &rows);
    assert_eq!(fleet.list_selected(), Some(AgentId(0)));
    fleet.list_move(2, &rows);
    assert_eq!(fleet.list_selected(), Some(AgentId(2)));
    fleet.list_move(5, &rows);
    assert_eq!(fleet.list_selected(), Some(AgentId(2)));
    fleet.list_close();
    assert_eq!(fleet.list_selected(), None);
    assert_eq!(fleet.list_row(&rows), None);
}

#[test]
fn the_selection_follows_its_agent_when_the_rows_re_sort() {
    let mut fleet = Fleet::default();
    fleet.list_open(AgentId(1));
    assert_eq!(fleet.list_row(&listed(&[0, 1, 2])), Some(1));

    let re_sorted = listed(&[2, 0, 1]);
    assert_eq!(fleet.list_row(&re_sorted), Some(2));
    fleet.list_move(-1, &re_sorted);
    assert_eq!(fleet.list_selected(), Some(AgentId(0)));
}

#[test]
fn a_selection_no_row_names_reads_as_the_top_row() {
    let rows = listed(&[0, 1, 2]);
    let mut fleet = Fleet::default();
    fleet.list_open(AgentId(9));
    assert_eq!(fleet.list_row(&rows), Some(0));

    fleet.list_move(1, &rows);
    assert_eq!(fleet.list_selected(), Some(AgentId(1)));
    fleet.list_open(AgentId(9));
    fleet.list_move(-1, &[]);
    assert_eq!(fleet.list_selected(), Some(AgentId(9)), "no row to move to");
}

#[test]
fn every_change_the_list_shows_moves_the_revision() {
    let mut fleet = Fleet::default();
    let mut live = AiPanelState::new();
    let mut seen = vec![fleet.revision()];
    let mut moved = |fleet: &Fleet| {
        let revision = fleet.revision();
        assert!(
            !seen.contains(&revision),
            "the revision stood at {revision}"
        );
        seen.push(revision);
    };
    fleet.set_enabled(true);
    moved(&fleet);
    assert!(fleet.is_enabled());
    let id = fleet.add(AiPanelState::new()).unwrap();
    moved(&fleet);
    fleet.hold(id, proposal(1, "/w/a.rs")).unwrap();
    moved(&fleet);
    let mut parked = fleet.take_parked(id, false).unwrap();
    parked.panel_mut().pending_permission =
        Some(PermissionPrompt::new(2, "call-2", None, None, Vec::new()));
    fleet.restore_parked(parked, false);
    moved(&fleet);
    fleet.note_edge(&mut live);
    moved(&fleet);
    fleet.focus(id, &mut live);
    moved(&fleet);
    fleet.list_open(AgentId::FIRST);
    moved(&fleet);
    fleet.list_move(1, &listed(&[0, 1]));
    moved(&fleet);
    fleet.list_close();
    moved(&fleet);
}

#[test]
fn an_agent_holds_at_most_two_proposals_across_a_take_and_restore() {
    let mut fleet = Fleet::default();
    let id = fleet.add(AiPanelState::new()).unwrap();
    assert_eq!(fleet.hold(id, proposal(1, "/w/a.rs")), Ok(()));
    let parked = fleet.take_parked(id, false).unwrap();
    fleet.restore_parked(parked, false);
    assert_eq!(fleet.hold(id, proposal(2, "/w/b.rs")), Ok(()));
    assert!(fleet.hold(id, proposal(3, "/w/c.rs")).is_err());
    assert_eq!(
        fleet.take_held(id),
        vec![proposal(1, "/w/a.rs"), proposal(2, "/w/b.rs")]
    );
}

#[test]
fn an_agent_taken_out_still_counts_toward_the_cap() {
    let mut fleet = Fleet::default();
    let mut last = AgentId::FIRST;
    for _ in 1..MAX_AGENTS {
        last = fleet.add(AiPanelState::new()).unwrap();
    }
    let parked = fleet.take_parked(last, false).unwrap();
    assert_eq!(fleet.count(), MAX_AGENTS);
    assert_eq!(fleet.add(AiPanelState::new()), None);
    fleet.restore_parked(parked, false);
    assert_eq!(fleet.count(), MAX_AGENTS);
}

#[test]
fn taking_a_parked_agent_out_and_back_unchanged_leaves_the_revision() {
    let mut fleet = Fleet::default();
    let id = fleet.add(asking("call-1")).unwrap();
    assert_eq!(fleet.hold(id, proposal(1, "/w/a.rs")), Ok(()));
    let revision = fleet.revision();
    let mut parked = fleet.take_parked(id, false).unwrap();
    parked.panel_mut().session_id = Some("s-2".to_owned());
    fleet.restore_parked(parked, false);
    assert_eq!(fleet.revision(), revision);
}

#[test]
fn a_parked_agent_whose_row_changed_while_out_moves_the_revision() {
    let mut fleet = Fleet::default();
    let working_id = fleet.add(working()).unwrap();
    let crash = fleet.add(crashed("the agent exited")).unwrap();
    let ask = fleet.add(asking("call-1")).unwrap();

    let revision = fleet.revision();
    let mut parked = fleet.take_parked(working_id, false).unwrap();
    parked.panel_mut().turn_in_flight = false;
    fleet.restore_parked(parked, false);
    assert_ne!(fleet.revision(), revision, "Working became Idle");

    let revision = fleet.revision();
    let mut parked = fleet.take_parked(crash, false).unwrap();
    parked.panel_mut().local_error = Some("the agent was killed".to_owned());
    fleet.restore_parked(parked, false);
    assert_ne!(fleet.revision(), revision, "the error it shows changed");

    let revision = fleet.revision();
    let mut parked = fleet.take_parked(ask, false).unwrap();
    parked.panel_mut().pending_permission =
        Some(PermissionPrompt::new(2, "call-2", None, None, Vec::new()));
    fleet.restore_parked(parked, false);
    assert_ne!(fleet.revision(), revision, "the question it shows changed");
}

#[test]
fn rows_waiting_equally_long_keep_their_order_across_a_take_and_restore() {
    let mut fleet = Fleet::default();
    let live = AiPanelState::new();
    let first = fleet.add(AiPanelState::new()).unwrap();
    let second = fleet.add(AiPanelState::new()).unwrap();
    let before = order(&fleet, &live);
    let parked = fleet.take_parked(first, false).unwrap();
    fleet.restore_parked(parked, false);
    assert_eq!(order(&fleet, &live), before);
    assert_eq!(
        before,
        vec![
            (AgentId::FIRST, AgentAttention::Idle),
            (first, AgentAttention::Idle),
            (second, AgentAttention::Idle),
        ]
    );
}

#[test]
fn a_crashed_agent_with_an_unread_turn_is_crashed() {
    let mut panel = crashed("the agent exited");
    panel.unread_turn = true;
    assert_eq!(attention(&panel, None, false), AgentAttention::Crashed);
}

#[test]
fn a_blocked_row_names_its_held_proposal_before_its_review() {
    let mut fleet = Fleet::default();
    let mut live = AiPanelState::new();
    live.set_workspace(PathBuf::from("/w"), None);
    let id = fleet.add(AiPanelState::new()).unwrap();
    assert_eq!(fleet.hold(id, proposal(1, "/w/src/held.rs")), Ok(()));
    let review = Path::new("/w/src/review.rs");
    let rows = fleet.rows(&live, &|_| Some((review, false)));
    let row = rows.iter().find(|row| row.id == id).unwrap();
    assert_eq!(row.place, "src/held.rs");
}

#[test]
fn a_row_naming_a_proposal_outside_the_project_says_so() {
    let mut fleet = Fleet::default();
    let mut live = AiPanelState::new();
    live.set_workspace(PathBuf::from("/w"), None);
    let held = fleet.add(AiPanelState::new()).unwrap();
    let mut outside = proposal(1, "/etc/passwd");
    outside.outside = true;
    assert_eq!(fleet.hold(held, outside), Ok(()));
    let reviewer = fleet.add(AiPanelState::new()).unwrap();
    let review = Path::new("/home/u/.ssh/config");
    let rows = fleet.rows(&live, &|id| (id == reviewer).then_some((review, true)));
    let place = |id: AgentId| rows.iter().find(|row| row.id == id).unwrap().place.clone();
    assert_eq!(place(held), "/etc/passwd, outside this project");
    assert_eq!(place(reviewer), "/home/u/.ssh/config, outside this project");
}

#[test]
fn a_list_move_that_stops_at_an_end_leaves_the_revision() {
    let rows = listed(&[0, 1, 2]);
    let mut fleet = Fleet::default();
    fleet.list_open(AgentId(0));
    let revision = fleet.revision();
    fleet.list_move(-1, &rows);
    assert_eq!(fleet.revision(), revision);
    fleet.list_move(1, &rows);
    assert_ne!(fleet.revision(), revision);
}

fn edge_of(fleet: &Fleet, live: &AiPanelState, id: AgentId) -> u64 {
    fleet
        .rows(live, &no_review)
        .into_iter()
        .find(|row| row.id == id)
        .map(|row| row.edge)
        .unwrap()
}

#[test]
fn a_parked_agent_that_starts_waiting_while_out_is_stamped() {
    let mut fleet = Fleet::default();
    let live = AiPanelState::new();
    let id = fleet.add(working()).unwrap();
    assert_eq!(edge_of(&fleet, &live, id), 0);

    let mut parked = fleet.take_parked(id, false).unwrap();
    parked.panel_mut().pending_permission =
        Some(PermissionPrompt::new(2, "call-2", None, None, Vec::new()));
    fleet.restore_parked(parked, false);
    let stamped = edge_of(&fleet, &live, id);
    assert_ne!(stamped, 0, "Working became Blocked");

    let mut parked = fleet.take_parked(id, false).unwrap();
    parked.panel_mut().pending_permission =
        Some(PermissionPrompt::new(3, "call-3", None, None, Vec::new()));
    let revision = fleet.revision();
    fleet.restore_parked(parked, false);
    assert_eq!(
        edge_of(&fleet, &live, id),
        stamped,
        "a new question while blocked is still the same wait"
    );
    assert_ne!(fleet.revision(), revision, "the question it shows changed");
}

#[test]
fn the_held_store_keeps_each_agents_proposals_apart() {
    let mut fleet = Fleet::default();
    let a = fleet.add(AiPanelState::new()).unwrap();
    let b = fleet.add(AiPanelState::new()).unwrap();
    assert_eq!(fleet.hold(a, proposal(1, "/w/a.rs")), Ok(()));
    assert_eq!(fleet.hold(b, proposal(2, "/w/b.rs")), Ok(()));
    assert_eq!(fleet.hold(a, proposal(3, "/w/c.rs")), Ok(()));
    assert_eq!(
        fleet.hold(a, proposal(4, "/w/d.rs")),
        Err(proposal(4, "/w/d.rs"))
    );
    assert_eq!(fleet.hold(b, proposal(5, "/w/e.rs")), Ok(()));

    let revision = fleet.revision();
    assert_eq!(fleet.take_first_held(b), Some(proposal(2, "/w/b.rs")));
    assert_ne!(fleet.revision(), revision, "its row changed");
    assert_eq!(fleet.first_held(a), Some(&proposal(1, "/w/a.rs")));
    let revision = fleet.revision();
    assert_eq!(fleet.take_held(b), vec![proposal(5, "/w/e.rs")]);
    assert_ne!(fleet.revision(), revision, "its row changed");
    assert_eq!(
        fleet.take_held(a),
        vec![proposal(1, "/w/a.rs"), proposal(3, "/w/c.rs")]
    );

    assert_eq!(fleet.hold(a, proposal(6, "/w/f.rs")), Ok(()));
    assert_eq!(fleet.hold(b, proposal(7, "/w/g.rs")), Ok(()));
    assert_eq!(fleet.hold(b, proposal(8, "/w/h.rs")), Ok(()));
    let announced = |fleet: &mut Fleet, agent| {
        let mut told = Vec::new();
        fleet.announce_held(agent, |held| told.push(held.request_id));
        told
    };
    assert_eq!(announced(&mut fleet, b), [7, 8], "oldest first");
    assert_eq!(announced(&mut fleet, b), [0_u64; 0], "told once");
    assert_eq!(announced(&mut fleet, a), [6]);
}

fn asking_at(question: &str, path: &str, line: Option<u32>) -> AiPanelState {
    let mut panel = asking(question);
    panel.set_workspace(PathBuf::from("/w"), None);
    panel.pending_permission = panel.pending_permission.take().map(|prompt| {
        prompt.with_locations(vec![crate::native::ai_event::AgentLocation {
            path: PathBuf::from(path),
            line,
        }])
    });
    panel
}

#[test]
fn focusing_an_agent_marks_its_last_turn_read() {
    let mut fleet = Fleet::default();
    let id = fleet.add(done()).unwrap();
    let mut live = AiPanelState::new();

    fleet.focus(id, &mut live);

    assert!(!live.unread_turn, "its conversation is on screen now");
}

#[test]
fn focusing_an_agent_hides_both_questions_until_a_frame_carries_them() {
    let mut fleet = Fleet::default();
    let mut parked = asking("Edit a.rs");
    parked.pending_permission.as_mut().unwrap().note_shown();
    let id = fleet.add(parked).unwrap();
    let mut live = asking("Run tests");
    live.pending_permission.as_mut().unwrap().note_shown();

    fleet.focus(id, &mut live);

    assert!(!live.pending_permission.as_ref().unwrap().shown());
    let mut back = fleet.take_parked(AgentId::FIRST, false).unwrap();
    assert!(!back
        .panel_mut()
        .pending_permission
        .as_ref()
        .unwrap()
        .shown());
    let _ = fleet.restore_parked(back, false);
}

#[test]
fn a_put_back_names_the_attention_its_agent_reached() {
    let mut fleet = Fleet::default();
    let id = fleet.add(working()).unwrap();

    let mut parked = fleet.take_parked(id, false).unwrap();
    parked.panel_mut().local_error = Some("adapter exited".to_owned());
    assert_eq!(
        fleet.restore_parked(parked, false),
        Some(AgentAttention::Crashed)
    );

    let mut parked = fleet.take_parked(id, false).unwrap();
    parked.panel_mut().local_error = Some("adapter exited again".to_owned());
    assert_eq!(fleet.restore_parked(parked, false), None, "still crashed");
}

#[test]
fn a_question_row_names_the_file_and_line_it_is_about() {
    let mut fleet = Fleet::default();
    let _ = fleet
        .add(asking_at("Edit", "/w/src/wire.rs", Some(42)))
        .unwrap();
    let _ = fleet.add(asking_at("Read", "/w/src/lib.rs", None)).unwrap();
    let mut live = AiPanelState::new();
    live.set_workspace(PathBuf::from("/w"), None);

    let details: Vec<(String, String)> = fleet
        .rows(&live, &no_review)
        .into_iter()
        .filter(|row| row.attention == AgentAttention::Blocked)
        .map(|row| (row.place, row.detail))
        .collect();

    assert_eq!(
        details,
        [
            (
                "src/wire.rs:42".to_owned(),
                "Permission requested for Edit".to_owned()
            ),
            (
                "src/lib.rs".to_owned(),
                "Permission requested for Read".to_owned()
            )
        ]
    );
}

#[test]
fn a_location_attached_while_parked_moves_the_revision() {
    let mut fleet = Fleet::default();
    let id = fleet.add(asking("Edit")).unwrap();
    let revision = fleet.revision();

    let mut parked = fleet.take_parked(id, false).unwrap();
    let located = asking_at("Edit", "/w/src/wire.rs", Some(42)).pending_permission;
    parked.panel_mut().pending_permission = located;
    let _ = fleet.restore_parked(parked, false);

    assert_ne!(fleet.revision(), revision);
}

#[test]
fn a_row_draws_its_number_word_file_and_question() {
    let row = AgentRow {
        id: AgentId(1),
        attention: AgentAttention::Blocked,
        place: "src/wire.rs:42".to_owned(),
        detail: "Edit".to_owned(),
        edge: 3,
    };
    let texts = |spans: Vec<Span>| -> Vec<(String, StyleRole)> {
        spans
            .into_iter()
            .map(|span| (span.text, span.role))
            .collect()
    };

    assert_eq!(
        texts(row_spans(&row, 80)),
        [
            ("2  ".to_owned(), StyleRole::Plain),
            ("waiting  ".to_owned(), StyleRole::AiPermissionAsk),
            ("src/wire.rs:42".to_owned(), StyleRole::Plain),
            ("  Edit".to_owned(), StyleRole::Plain),
        ]
    );
    let idle = AgentRow {
        id: AgentId::FIRST,
        attention: AgentAttention::Idle,
        place: String::new(),
        detail: String::new(),
        edge: 0,
    };
    assert_eq!(
        texts(row_spans(&idle, 80)),
        [
            ("1  ".to_owned(), StyleRole::Plain),
            ("idle".to_owned(), StyleRole::Plain),
        ]
    );
    let crashed = AgentRow {
        attention: AgentAttention::Crashed,
        place: String::new(),
        detail: "the agent exited".to_owned(),
        ..idle
    };
    assert_eq!(
        texts(row_spans(&crashed, 80))[2],
        ("the agent exited".to_owned(), StyleRole::Plain)
    );
    let proposed = AgentRow {
        detail: String::new(),
        ..row
    };
    assert_eq!(
        texts(row_spans(&proposed, 80)).last(),
        Some(&("src/wire.rs:42".to_owned(), StyleRole::Plain)),
        "a file with no question after it ends the row"
    );
}

/// A file longer than the room left after the word keeps its end, led by
/// the cut mark, and leaves the question nothing to show.
#[test]
fn a_file_past_the_rows_width_keeps_its_end() {
    let row = AgentRow {
        id: AgentId(1),
        attention: AgentAttention::Blocked,
        place: "src/deep/nested/wire.rs:42".to_owned(),
        detail: "Edit".to_owned(),
        edge: 0,
    };
    let line = |width| -> String {
        row_spans(&row, width)
            .into_iter()
            .map(|span| span.text)
            .collect()
    };

    assert_eq!(
        line(12 + 26 + 6),
        "2  waiting  src/deep/nested/wire.rs:42  Edit"
    );
    // past the row's width the question gives way, so the edge never cuts
    // into the file
    assert_eq!(line(12 + 26 + 3), "2  waiting  src/deep/nested/wire.rs:42");
    assert_eq!(line(12 + 26), "2  waiting  src/deep/nested/wire.rs:42");
    assert_eq!(line(12 + 25), "2  waiting  …c/deep/nested/wire.rs:42");
    assert_eq!(line(12 + 14), "2  waiting  …ed/wire.rs:42");
    assert_eq!(line(12), "2  waiting  ");
    assert_eq!(line(0), "2  waiting  ");
}

/// A question is shown only where its first word and the mark after it
/// fit beside the file; a shorter fragment is left out.
#[test]
fn a_question_shorter_than_its_first_word_is_left_out() {
    let row = AgentRow {
        id: AgentId(1),
        attention: AgentAttention::Blocked,
        place: "src/deep/nested/wire.rs:42".to_owned(),
        detail: "Permission requested".to_owned(),
        edge: 0,
    };
    let line = |width| -> String {
        row_spans(&row, width)
            .into_iter()
            .map(|span| span.text)
            .collect()
    };
    let bare = "2  waiting  src/deep/nested/wire.rs:42";
    for extra in 0..14 {
        assert_eq!(line(12 + 26 + extra), bare, "at +{extra}");
    }
    assert_eq!(line(12 + 26 + 14), format!("{bare}  Permission requested"));
}

/// A file kept from its end keeps its whole name wherever the room holds
/// it, and a name wider than the room keeps its start.
#[test]
fn a_kept_file_keeps_its_name() {
    let place = "~/proj/view-ai-stub-diff.txt";
    assert_eq!(keep_tail(place, 40), place);
    assert_eq!(keep_tail(place, 23), "…/view-ai-stub-diff.txt");
    assert_eq!(keep_tail(place, 22), "…view-ai-stub-diff.txt");
    assert_eq!(keep_tail(place, 21), "view-ai-stub-diff.txt");
    assert_eq!(keep_tail(place, 16), "view-ai-stub-di…");
    assert_eq!(keep_tail(place, 4), "vie…");
    assert_eq!(keep_tail(place, 1), "");
    for room in 0..=40_u16 {
        let kept = keep_tail(place, room);
        assert!(text_width(&kept) <= room, "at {room}: {kept:?}");
    }
}

#[test]
fn each_attention_draws_its_own_word_and_style() {
    let drawn: Vec<(&str, StyleRole)> = [
        AgentAttention::Blocked,
        AgentAttention::Crashed,
        AgentAttention::Done,
        AgentAttention::Working,
        AgentAttention::Idle,
    ]
    .into_iter()
    .map(|attention| (attention.word(), attention.role()))
    .collect();

    assert_eq!(
        drawn,
        [
            ("waiting", StyleRole::AiPermissionAsk),
            ("crashed", StyleRole::NoticeError),
            ("done", StyleRole::AiToolDone),
            ("running", StyleRole::AiToolRunning),
            ("idle", StyleRole::Plain),
        ]
    );
}

#[test]
fn the_most_urgent_attention_is_read_off_every_agent() {
    let mut fleet = Fleet::default();
    let live = working();
    assert_eq!(
        fleet.most_urgent(&live, &|_| false),
        AgentAttention::Working
    );
    let id = fleet.add(crashed("gone")).unwrap();
    assert_eq!(
        fleet.most_urgent(&live, &|_| false),
        AgentAttention::Crashed
    );
    assert_eq!(
        fleet.most_urgent(&live, &|agent| agent == id),
        AgentAttention::Blocked,
        "its own review waits on you"
    );
    assert_eq!(
        fleet.most_urgent(&asking("Edit"), &|_| false),
        AgentAttention::Blocked
    );
}

#[test]
fn closing_a_closed_list_leaves_the_revision() {
    let mut fleet = Fleet::default();
    let revision = fleet.revision();

    fleet.list_close();

    assert_eq!(fleet.revision(), revision);
}
