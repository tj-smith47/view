//! The AI section: the agent `[ai]` names, the adapter and runtime it
//! needs, and the protocol view speaks.

use std::path::Path;

use view_core::native::ai_registry::SessionState;

use super::super::facts::{
    Adapter, AgentFacts, AgentSession, ConfigFile, Facts, Named, SessionFacts,
};
use super::super::{Part, Row, Section, Verdict};
use super::{answered, key, row, tilde};

/// What the adapter row says while the adapter is not yet on the machine.
const FETCHED_ON_FIRST_USE: &str = "view fetches it on first use: the first time the agent \
     panel opens (<leader>ai or :View ai toggle), view downloads the adapter and installs its \
     packages with npm";

/// What a row says to a person who does not use the agent, before the line
/// that turns it off.
const NOT_USED: &str = "If you do not use the agent, turn it off in view.toml:";

/// The line that turns the agent off.
const OFF_SWITCH: &str = "[ai] enabled = false";

/// The agent, whether its adapter is installed, `node` and `npm` for an
/// agent that runs under them, and the protocol view speaks.
pub(super) fn section(facts: &Facts, agent: &AgentFacts) -> Section {
    let home = facts.home.as_deref();
    let source = key(facts, "ai.agent").map_or_else(String::new, answered);
    let mut rows = Vec::new();
    if let Some(reason) = &agent.unreadable {
        rows.push(
            row(Verdict::Problem, "[ai]", "could not be read").hinted(format!(
                "{}. Until it is fixed, view uses the default agent",
                reason.trim_end_matches('.')
            )),
        );
    }
    match key(facts, "ai.enabled") {
        Some(enabled) if enabled.value == "false" => {
            rows.push(row(Verdict::Ok, "agent", "off").from(answered(enabled)));
        }
        _ => {
            rows.push(agent_row(agent, home).from(source));
            if let Some(Adapter::Pinned {
                package,
                version,
                ready,
            }) = agent.adapter
            {
                rows.extend(adapter_rows(agent, package, version, ready, home));
            }
        }
    }
    rows.push(row(
        Verdict::Ok,
        "protocol",
        format!("view speaks ACP version {}", view_ai::PROTOCOL_VERSION),
    ));
    Section {
        title: Part::Ai.title().to_owned(),
        rows,
        note: None,
    }
}

/// The AI section of a session's report: whether the agent is on and what
/// turned it off, each agent session and the version its agent agreed, and
/// the protocol view speaks. In a remote session the agent is refused, since
/// it would work on this machine's files.
pub(super) fn live_section(facts: &Facts, session: &SessionFacts) -> Section {
    let mut rows = Vec::new();
    let unreadable = facts.config.ai_error.is_some()
        || matches!(facts.config.file, ConfigFile::Unreadable { .. });
    if !session.ai_enabled {
        rows.push(match key(facts, "ai.enabled") {
            _ if unreadable => row(Verdict::Warn, "agent", "off: [ai] could not be read")
                .hinted("the Config section says why. The agent stays off until it is fixed"),
            Some(enabled) => row(Verdict::Ok, "agent", "off").from(answered(enabled)),
            None => row(Verdict::Ok, "agent", "off"),
        });
    } else if let Some(host) = &session.remote {
        rows.push(row(
            Verdict::Ok,
            "agent",
            format!("off in a remote session: the files are on {host}"),
        ));
    } else {
        if let Some(agent) = key(facts, "ai.agent") {
            rows.push(row(Verdict::Ok, "agent", agent.value.clone()).from(answered(agent)));
        }
        rows.extend(session.agents.iter().map(agent_session_row));
    }
    rows.push(row(
        Verdict::Ok,
        "protocol",
        format!("view speaks ACP version {}", view_ai::PROTOCOL_VERSION),
    ));
    Section {
        title: Part::Ai.title().to_owned(),
        rows,
        note: None,
    }
}

/// The row for one agent session: where it stands, the version its agent
/// agreed while it is ready, and the edits waiting on a decision.
fn agent_session_row(agent: &AgentSession) -> Row {
    let label = format!("session {}", agent.number);
    let mut value = match (agent.state, agent.protocol) {
        (SessionState::Active, Some(version)) => {
            format!("running, agreed ACP version {version}")
        }
        (SessionState::Active, None) => "starting".to_owned(),
        (SessionState::Crashed, _) => {
            return row(Verdict::Warn, label, "stopped").hinted(
                "the agent panel says why. :View ai dismiss takes the notice down, and the next \
                 :View ai open starts the agent again",
            );
        }
        _ => "not started".to_owned(),
    };
    match agent.pending_edits {
        0 => {}
        1 => value.push_str(", 1 edit waits for review"),
        n => value.push_str(&format!(", {n} edits wait for review")),
    }
    row(Verdict::Ok, label, value)
}

/// The row naming the agent, a problem where it cannot start.
fn agent_row(agent: &AgentFacts, home: Option<&Path>) -> Row {
    const KNOWN: &str = "this build knows the agent claude-code. Set [ai] agent to it, or give \
         the agent's own command line, such as agent = [\"my-agent\", \"--acp\"]";
    match (&agent.named, &agent.adapter) {
        (Named::Id(id), Some(Adapter::Pinned { .. })) => row(Verdict::Ok, "agent", id.clone()),
        (Named::Id(id), _) => {
            row(Verdict::Problem, "agent", format!("{id} is not known")).hinted(KNOWN)
        }
        (Named::Unprintable, _) => {
            row(Verdict::Problem, "agent", agent.named.shown()).hinted(KNOWN)
        }
        (Named::CommandLine { program, arguments }, _) => {
            let program = tilde(Path::new(program), home);
            match &agent.program {
                Some(_) => row(
                    Verdict::Ok,
                    "agent",
                    Named::CommandLine {
                        program,
                        arguments: *arguments,
                    }
                    .shown(),
                ),
                None => {
                    row(Verdict::Problem, "agent", format!("{program} not found")).hinted(format!(
                        "no program named {program} is on PATH. Install it, or give its full \
                         path in [ai] agent"
                    ))
                }
            }
        }
    }
}

/// `remedy`, provisioning's own advice, as a report prints it.
fn advice(remedy: &str) -> String {
    remedy.replace('`', "")
}

/// The adapter, `node` and `npm` rows for the pinned adapter `package` at
/// `version`, `ready` or still to be fetched.
fn adapter_rows(
    agent: &AgentFacts,
    package: &str,
    version: &str,
    ready: bool,
    home: Option<&Path>,
) -> Vec<Row> {
    let adapter = if ready {
        row(
            Verdict::Ok,
            "adapter",
            format!("{package} {version}, installed"),
        )
    } else {
        row(
            Verdict::Note,
            "adapter",
            format!("{package} {version}, not on this machine yet"),
        )
        .hinted(FETCHED_ON_FIRST_USE)
    };
    let node = match &agent.runtime.node {
        Some(path) => row(Verdict::Ok, "node", tilde(path, home)),
        None => row(Verdict::Problem, "node", "not found")
            .hinted(format!("{}. {NOT_USED}", advice(view_ai::NODE_REMEDY)))
            .run(OFF_SWITCH),
    };
    let npm = match (&agent.runtime.npm, ready) {
        (Some(path), _) => row(Verdict::Ok, "npm", tilde(path, home)),
        (None, true) => row(
            Verdict::Ok,
            "npm",
            "not found, and the installed adapter needs none",
        ),
        (None, false) => row(Verdict::Problem, "npm", "not found")
            .hinted(format!(
                "{}. view needs it only until the adapter is installed. {NOT_USED}",
                advice(view_ai::NPM_REMEDY)
            ))
            .run(OFF_SWITCH),
    };
    vec![adapter, node, npm]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::PathBuf;

    use view_ai::RuntimePresence;
    use view_core::config::Source;

    use super::super::super::facts::{Adapter, AgentFacts, Named};
    use super::super::super::render::text;
    use super::super::super::{Seen, Verdict};
    use super::super::tests::{labelled, sample, section};
    use super::super::{report, Part};

    fn pinned(ready: bool, node: bool, npm: bool) -> AgentFacts {
        AgentFacts {
            named: Named::Id("claude-code".to_owned()),
            adapter: Some(Adapter::Pinned {
                package: "claude-agent-acp",
                version: "0.81.2",
                ready,
            }),
            program: None,
            runtime: RuntimePresence::new(
                node.then(|| PathBuf::from("/usr/bin/node")),
                npm.then(|| PathBuf::from("/usr/bin/npm")),
            ),
            unreadable: None,
        }
    }

    fn command(program: &str, arguments: usize, found: bool) -> AgentFacts {
        AgentFacts {
            named: Named::CommandLine {
                program: program.to_owned(),
                arguments,
            },
            adapter: None,
            program: found.then(|| PathBuf::from(program)),
            runtime: RuntimePresence::new(None, None),
            unreadable: None,
        }
    }

    fn agent_rows(agent: AgentFacts) -> Vec<super::Row> {
        let mut facts = sample();
        facts.agent = Some(agent);
        section(&report(&facts, Some(Part::Ai)), "AI").to_vec()
    }

    #[test]
    fn the_agent_row_names_the_agent_and_the_adapter_row_its_package() {
        let rows = agent_rows(pinned(false, true, true));
        let agent = labelled(&rows, "agent");
        assert_eq!(agent.value, "claude-code");
        assert_eq!(agent.source.as_deref(), Some("default"));
        let adapter = labelled(&rows, "adapter");
        assert_eq!(adapter.verdict, Some(Verdict::Note));
        assert_eq!(
            adapter.value,
            "claude-agent-acp 0.81.2, not on this machine yet"
        );
        assert!(
            adapter
                .hint
                .as_deref()
                .unwrap()
                .starts_with("view fetches it on first use"),
            "{adapter:?}"
        );
        let installed = agent_rows(pinned(true, true, false));
        let adapter = labelled(&installed, "adapter");
        assert_eq!(
            (adapter.verdict, adapter.value.as_str()),
            (Some(Verdict::Ok), "claude-agent-acp 0.81.2, installed")
        );
        assert_eq!(labelled(&installed, "npm").verdict, Some(Verdict::Ok));
    }

    #[test]
    fn a_missing_node_is_a_problem_with_provisionings_advice_and_the_off_switch() {
        let rows = agent_rows(pinned(true, false, true));
        let node = labelled(&rows, "node");
        assert_eq!(node.verdict, Some(Verdict::Problem));
        let hint = node.hint.as_deref().unwrap();
        assert!(
            hint.starts_with(&view_ai::NODE_REMEDY.replace('`', "")),
            "{hint}"
        );
        assert!(!hint.contains('`') && !hint.contains("retry"), "{hint}");
        assert!(hint.ends_with("turn it off in view.toml:"), "{hint}");
        assert_eq!(node.command.as_deref(), Some("[ai] enabled = false"));
        let npm = labelled(&agent_rows(pinned(false, true, false)), "npm").clone();
        assert_eq!(npm.verdict, Some(Verdict::Problem));
        let hint = npm.hint.as_deref().unwrap();
        assert!(
            hint.starts_with(&view_ai::NPM_REMEDY.replace('`', "")),
            "{hint}"
        );
        assert!(
            hint.contains("only until the adapter is installed"),
            "{hint}"
        );
        assert_eq!(npm.command.as_deref(), Some("[ai] enabled = false"));
    }

    #[test]
    fn a_command_line_shows_its_program_and_a_count_and_needs_no_node() {
        let rows = agent_rows(command("my-agent", 2, true));
        assert_eq!(labelled(&rows, "agent").value, "my-agent (and 2 arguments)");
        assert_eq!(
            labelled(&agent_rows(command("my-agent", 1, true)), "agent").value,
            "my-agent (and 1 argument)"
        );
        assert_eq!(
            labelled(
                &agent_rows(command("/home/ada/bin/agent", 0, true)),
                "agent"
            )
            .value,
            "~/bin/agent"
        );
        assert!(
            rows.iter()
                .all(|row| !["node", "npm", "adapter"].contains(&row.label.as_str())),
            "{rows:#?}"
        );
        assert!(rows.iter().all(|row| row.verdict != Some(Verdict::Problem)));
        let missing = agent_rows(command("my-agent", 3, false));
        let agent = labelled(&missing, "agent");
        assert_eq!(agent.verdict, Some(Verdict::Problem));
        assert_eq!(agent.value, "my-agent not found");
        assert!(
            agent.hint.as_deref().unwrap().contains("my-agent"),
            "{agent:?}"
        );
    }

    #[test]
    fn an_agent_this_build_does_not_know_is_a_problem() {
        let unknown = |named: Named| {
            agent_rows(AgentFacts {
                named,
                adapter: Some(Adapter::Unknown),
                program: None,
                runtime: RuntimePresence::new(None, None),
                unreadable: None,
            })
        };
        let rows = unknown(Named::Id("gemini".to_owned()));
        let agent = labelled(&rows, "agent");
        assert_eq!(agent.verdict, Some(Verdict::Problem));
        assert_eq!(agent.value, "gemini is not known");
        assert!(rows.iter().all(|row| row.label != "node"), "{rows:#?}");
        let rows = unknown(Named::Unprintable);
        let agent = labelled(&rows, "agent");
        assert_eq!(agent.verdict, Some(Verdict::Problem));
        assert_eq!(agent.value, "a value that is no agent name");
    }

    #[test]
    fn an_unreadable_ai_table_opens_the_section_and_fails_the_run() {
        let mut agent = pinned(true, true, true);
        agent.unreadable = Some("TOML parse error at line 2, column 9: invalid array".to_owned());
        let mut facts = sample();
        facts.agent = Some(agent);
        let report = report(&facts, Some(Part::Ai));
        let rows = section(&report, "AI");
        let first = &rows[0];
        assert_eq!(
            (first.label.as_str(), first.verdict),
            ("[ai]", Some(Verdict::Problem))
        );
        assert_eq!(
            first.hint.as_deref(),
            Some(
                "TOML parse error at line 2, column 9: invalid array. Until it is fixed, view \
                 uses the default agent"
            )
        );
        assert_eq!(super::super::super::exit_code(&report), 1);
    }

    #[test]
    fn the_report_states_the_protocol_view_speaks_and_no_agreement() {
        let rows = agent_rows(pinned(true, true, true));
        let protocol = labelled(&rows, "protocol");
        assert_eq!(
            protocol.value,
            format!("view speaks ACP version {}", view_ai::PROTOCOL_VERSION)
        );
        assert_eq!(protocol.seen, Seen::Observed);
        for row in &rows {
            assert!(!row.value.contains("agree"), "{row:?}");
        }
    }

    #[test]
    fn an_agent_turned_off_is_one_row_and_needs_nothing() {
        let mut facts = sample();
        facts.agent = Some(pinned(false, false, false));
        let at = facts
            .config
            .keys
            .iter()
            .position(|row| row.name == "ai.enabled")
            .unwrap();
        facts.config.keys[at].value = "false".to_owned();
        facts.config.keys[at].source = Source::File;
        let report = report(&facts, Some(Part::Ai));
        let rows = section(&report, "AI");
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, ["agent", "protocol"]);
        assert_eq!(labelled(rows, "agent").value, "off");
        assert_eq!(super::super::super::exit_code(&report), 0);
        assert!(text(&report).starts_with("view 0.1.0 doctor\n\nAI\n"));
    }
}
