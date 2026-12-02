//! Two agents in one editor: the agent list they are reached through, and
//! the preamble that puts both of them in flight.
//!
//! - **fleet** -- one agent streaming and one asking a question, the
//!   editor focused. Each sample presses `<leader>aa` and waits for the
//!   list showing both agents in those states, then closes it and leaves
//!   the panel. Every sample's own screen attests that the two agents were
//!   still running and waiting when it was taken.
//! - **ai_fleet_active** -- two agents running, the front one streaming on
//!   screen, sampled by the taps input-path sampler
//!   (`taps::run_ai_fleet_active`) with this module's
//!   preamble in front of it, and the list read once more at the end to
//!   show both turns still running.
//!
//! Both agents are the same stub fixture under one config, so they write
//! one progress file. That file attests that a stream was still flowing;
//! the list attests which agents were still running.

use std::path::Path;
use std::time::Duration;

use view_core::native::fleet::{AgentAttention, LIST_KEY, LIST_TITLE};

use crate::boundaries::{screen_holds, screen_lines};
use crate::sampling::{median_of_trials, Distribution};
use crate::scenarios::ai_session::{
    self, LiveTurn, STREAM_MARKER, SUSTAINED_PROMPT, TURN_DEADLINE,
};
use crate::scenarios::picker::{elapsed_ms, spawn_settled, wait_for};
use crate::scenarios::Protocol;
use crate::session::{BenchSession, ViewSpec};
use crate::BenchError;

/// `<leader>aa`, the measured action. The bench fixtures set no
/// `mapleader`, so the leader is nvim's default backslash; a fixture that
/// set another would leave the list unopened and fail the first sample.
const OPEN_LIST: &[u8] = b"\\aa";

/// The list's own key for closing it.
const CLOSE_LIST: &[u8] = b"q";

/// Starts a second agent beside the first and enters its panel.
const NEW_AGENT: &[u8] = b"\x1b:silent View ai new\r";

/// The prompt the stub fixture answers with one permission request.
const ASK_PROMPT: &[u8] = b"ask\r";

/// An option label that request offers, which says the question is on
/// screen.
const QUESTION_OPTION: &str = "Allow once";

/// The title the second agent's panel carries.
const SECOND_AGENT: &str = "Agent 2";

/// The title the first agent's panel carries once a second runs.
const FIRST_AGENT: &str = "Agent 1";

/// What the entered panel's title ends with (`ai_panel::FOCUSED_SUFFIX` in
/// view-core, private there): its absence says the panel has given the
/// keyboard back to the editor.
const FOCUSED_SUFFIX: &str = ": Esc returns";

/// Moves the list's selection down one row, and picks the selected row.
const LIST_DOWN: &[u8] = b"j";
const LIST_PICK: &[u8] = b"\r";

/// How long the leader key's Esc in front of the end-of-run check is given
/// to be read as a lone Esc: four times the 50ms `ttimeoutlen` view's key
/// decoder holds it for before it could fold the next key into an Alt
/// chord. A pace on a sleep, since a streaming panel never lets the screen
/// go quiet.
const ESC_PACE: Duration = Duration::from_millis(200);

/// The `fleet` row's outcome: per-trial distributions, the median of
/// their p99s, and the chunks the streaming agent wrote across the run.
#[derive(Debug)]
pub struct FleetOutcome {
    pub trials: Vec<Distribution>,
    pub gated_open_paint_p99_ms: f64,
    pub streamed: u64,
}

/// The row of the list one agent stands on: its number and its word, the
/// way `view_core::native::fleet::row_spans` starts it.
fn list_row(shown: u32, attention: AgentAttention) -> String {
    format!("{shown}  {}", attention.word())
}

/// Whether `screen` is the agent list holding every row in `rows`.
fn list_shows(screen: &str, rows: &[String]) -> bool {
    screen.contains(LIST_TITLE) && rows.iter().all(|row| screen.contains(row.as_str()))
}

/// Runs the `fleet` row: two agents, one streaming and one asking, then
/// `protocol.trials` trials of `<leader>aa` to the list on screen.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] when either agent never reaches its
/// state, when a sample's list does not show both agents in those states
/// within the sample timeout, or when the stream stopped before the run
/// ended.
pub fn run(
    view_spec: ViewSpec<'_>,
    cwd: &Path,
    protocol: &Protocol,
    settle_deadline: Duration,
) -> Result<FleetOutcome, BenchError> {
    let mut session = spawn_settled(view_spec.0, settle_deadline)?;
    let turn = ai_session::start(&mut session, cwd)?;
    second_agent(&mut session, ASK_PROMPT, QUESTION_OPTION)?;
    focus_first_agent(&mut session)?;
    let trials = sample_open(&mut session, protocol);
    let streamed = turn.still_streaming();
    session.shutdown();
    let trials = trials?;
    let p99s: Vec<f64> = trials.iter().map(Distribution::p99).collect();
    Ok(FleetOutcome {
        gated_open_paint_p99_ms: median_of_trials(&p99s)?,
        trials,
        streamed: streamed?,
    })
}

/// Puts two agents' turns in flight and leaves the session in insert mode
/// in the editor, the state the taps samplers type into.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] when either agent's stream never reaches
/// the screen.
pub fn start_streaming_pair(
    session: &mut BenchSession,
    cwd: &Path,
) -> Result<LiveTurn, BenchError> {
    let turn = ai_session::start(session, cwd)?;
    second_agent(session, SUSTAINED_PROMPT, STREAM_MARKER)?;
    ai_session::back_to_insert(session)?;
    Ok(turn)
}

/// Opens the list from insert mode and confirms both agents still read as
/// running, while the session is still up.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] when the list does not show both agents
/// running, which a turn that ended or an agent that crashed leaves.
pub fn both_still_running(session: &mut BenchSession) -> Result<(), BenchError> {
    session.send(b"\x1b")?;
    std::thread::sleep(ESC_PACE);
    session.send(OPEN_LIST)?;
    let rows = [
        list_row(1, AgentAttention::Working),
        list_row(2, AgentAttention::Working),
    ];
    wait_for(
        session,
        TURN_DEADLINE,
        "the agent list with both agents still running at the end of the sampling run",
        |screen| list_shows(&screen_lines(screen), &rows),
    )
}

/// Starts the second agent and submits `prompt` to it, returning once
/// `shown` is on screen in its panel. The panel is left entered.
fn second_agent(session: &mut BenchSession, prompt: &[u8], shown: &str) -> Result<(), BenchError> {
    session.send(NEW_AGENT)?;
    wait_for(
        session,
        TURN_DEADLINE,
        "the second agent's panel",
        |screen| screen_holds(screen, SECOND_AGENT),
    )?;
    session.send(prompt)?;
    wait_for(
        session,
        TURN_DEADLINE,
        "the second agent's answer to its prompt",
        |screen| screen_holds(screen, SECOND_AGENT) && screen_holds(screen, shown),
    )
}

/// Moves focus from the asking second agent to the streaming first one
/// through the list, and leaves the panel for the editor.
///
/// The question keeps the keyboard in the panel, and the panel's Esc would
/// cancel it, so the way out runs through the list's own key over the
/// question.
fn focus_first_agent(session: &mut BenchSession) -> Result<(), BenchError> {
    let rows = [
        list_row(2, AgentAttention::Blocked),
        list_row(1, AgentAttention::Working),
    ];
    session.send(LIST_KEY.as_bytes())?;
    wait_for(
        session,
        TURN_DEADLINE,
        "the list over the question",
        |screen| list_shows(&screen_lines(screen), &rows),
    )?;
    // the waiting agent sorts first, so the streaming one is the next row
    session.send(LIST_DOWN)?;
    session.send(LIST_PICK)?;
    wait_for(
        session,
        TURN_DEADLINE,
        "the first agent's panel",
        |screen| !screen_holds(screen, LIST_TITLE) && screen_holds(screen, FIRST_AGENT),
    )?;
    leave_panel(session, TURN_DEADLINE)
}

/// Gives the keyboard back to the editor, and waits for the panel to say so.
fn leave_panel(session: &mut BenchSession, timeout: Duration) -> Result<(), BenchError> {
    session.send(b"\x1b")?;
    wait_for(
        session,
        timeout,
        "the panel giving the keyboard back",
        |screen| !screen_holds(screen, FOCUSED_SUFFIX),
    )
}

/// The `fleet` row's sampling: each sample times `<leader>aa` to the list
/// on screen, then closes the list and leaves the panel before the next.
///
/// Leaving is waited on: the panel's title loses its suffix once view has
/// read the Esc, so the next sample's backslash cannot fold into it.
fn sample_open(
    session: &mut BenchSession,
    protocol: &Protocol,
) -> Result<Vec<Distribution>, BenchError> {
    let rows = [
        list_row(1, AgentAttention::Working),
        list_row(2, AgentAttention::Blocked),
    ];
    let mut trials = Vec::with_capacity(protocol.trials);
    for _ in 0..protocol.trials {
        let mut samples = Vec::with_capacity(protocol.warmup + protocol.samples);
        for _ in 0..(protocol.warmup + protocol.samples) {
            let start = std::time::Instant::now();
            session.send(OPEN_LIST)?;
            wait_for(
                session,
                protocol.sample_timeout,
                "the agent list with one agent running and one waiting",
                |screen| list_shows(&screen_lines(screen), &rows),
            )?;
            samples.push(elapsed_ms(start));
            session.send(CLOSE_LIST)?;
            wait_for(
                session,
                protocol.sample_timeout,
                "the list closed",
                |screen| !screen_holds(screen, LIST_TITLE),
            )?;
            leave_panel(session, protocol.sample_timeout)?;
            std::thread::sleep(protocol.inter_sample);
        }
        trials.push(Distribution::from_samples(&samples, protocol.warmup)?);
    }
    Ok(trials)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> [String; 2] {
        [
            list_row(1, AgentAttention::Working),
            list_row(2, AgentAttention::Blocked),
        ]
    }

    #[test]
    fn a_row_reads_the_agents_number_then_its_word() {
        assert_eq!(list_row(1, AgentAttention::Working), "1  running");
        assert_eq!(list_row(2, AgentAttention::Blocked), "2  waiting");
    }

    #[test]
    fn the_list_with_both_agents_in_their_states_is_the_list_painted() {
        let screen = "| Agents: Esc returns |\n| > 2  waiting  Run the tool? |\n| 1  running |\n";
        assert!(list_shows(screen, &rows()));
    }

    /// The conversation behind the list draws neither the title nor the
    /// rows, and a frame still arriving can hold the title alone.
    #[test]
    fn a_screen_missing_the_title_or_a_row_is_not_the_list() {
        let untitled = "| Agent 1 · Stub |\n| 2  waiting |\n| 1  running |\n";
        assert!(!list_shows(untitled, &rows()));
        let torn = "| Agents: Esc returns |\n| > 2  waiting  Run the tool? |\n";
        assert!(!list_shows(torn, &rows()));
    }

    /// A sample attests the agents' states: an agent whose turn ended reads
    /// another word, and the list showing it is not the list this row
    /// times.
    #[test]
    fn an_agent_in_another_state_is_not_the_list_this_row_times() {
        let done = "| Agents |\n| > 2  waiting |\n| 1  done |\n";
        assert!(!list_shows(done, &rows()));
    }
}
