//! The AI section: the agent `[ai]` names, the adapter and runtime it
//! needs, and the protocol view speaks.

use std::path::Path;

use view_ai::AdapterSource;
use view_core::native::ai_registry::SessionState;

use super::super::facts::{
    Adapter, AgentFacts, AgentSession, ConfigFile, Facts, Named, SessionFacts, SourceFailure,
};
use super::super::{Part, Row, Section, Seen, Verdict};
use super::{answered, key, remote_host, row, tilde};

/// What the adapter row says while the adapter is not yet on the machine,
/// `opens` being what opens the agent panel.
fn fetched_on_first_use(opens: &str) -> String {
    format!(
        "the first time the agent panel opens ({opens}), view downloads the adapter and \
         installs its packages with npm"
    )
}

/// What the adapter row says while the tarball is on the machine and its
/// packages are not yet installed.
fn packages_on_first_use(opens: &str) -> String {
    format!(
        "view installs its packages with npm the first time the agent panel opens \
         ({opens}), which needs the npm registry"
    )
}

/// What the adapter row says while the adapter is installed and its tarball
/// is no longer in the cache.
fn tarball_gone(opens: &str) -> String {
    format!(
        "its tarball is no longer in the cache, so view downloads it again the next time \
         the agent panel opens ({opens})"
    )
}

/// What opens the agent panel: the key `[keys] ai_toggle` resolves to,
/// then the `:View` form, which always works.
fn opens(facts: &Facts) -> String {
    let id = view_core::native::key_ids::key_ids()
        .iter()
        .find(|id| (id.feature, id.verb) == ("ai", "toggle"));
    let row = id.and_then(|id| key(facts, &format!("keys.{}", id.id)));
    let lhs = row.map_or_else(
        || {
            id.map_or("", view_core::native::key_ids::default_key)
                .to_owned()
        },
        |row| row.value.clone(),
    );
    if lhs.is_empty() {
        ":View ai toggle".to_owned()
    } else {
        format!("{lhs} or :View ai toggle")
    }
}

/// What a row says to a person who does not use the agent, before the line
/// that turns it off.
const NOT_USED: &str = "if you do not use the agent, turn it off in view.toml:";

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
                "{}; until it is fixed, view uses the default agent",
                reason.trim_end_matches('.')
            )),
        );
    }
    match (key(facts, "ai.enabled"), remote_host(facts)) {
        (Some(enabled), _) if enabled.value == "false" => {
            rows.push(row(Verdict::Ok, "agent", "off").from(answered(enabled)));
        }
        (_, Some(host)) => rows.push(
            row(
                Verdict::Ok,
                "agent",
                format!("off in a remote session: the files are on {host}"),
            )
            .seen(Seen::Predicted),
        ),
        _ => {
            rows.push(agent_row(agent, home).from(source));
            if let Some(Adapter::Pinned {
                package,
                version,
                ready,
                source,
            }) = &agent.adapter
            {
                rows.push(adapter_row(package, version, *ready, source, &opens(facts)));
                rows.extend(runtime_rows(agent, *ready, home));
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
                .hinted("the Config section says why; the agent stays off until it is fixed"),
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
    const KNOWN: &str = "this build knows the agent claude-code; set [ai] agent to it, or give \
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
                        "no program named {program} is on PATH; install it, or give its full \
                         path in [ai] agent"
                    ))
                }
            }
        }
    }
}

/// The adapter row for the pinned adapter `package` at `version`: where a
/// session takes its tarball from, and whether it is installed.
fn adapter_row(
    package: &str,
    version: &str,
    ready: bool,
    source: &Result<AdapterSource, SourceFailure>,
    opens: &str,
) -> Row {
    let named = format!("{package} {version}");
    let from = match source {
        Ok(AdapterSource::Bundled) => "bundled with this install",
        Ok(AdapterSource::Cache) => "already fetched",
        Ok(_) if ready => {
            return row(Verdict::Note, "adapter", format!("{named}, installed"))
                .hinted(tarball_gone(opens))
        }
        Ok(_) => {
            return row(
                Verdict::Note,
                "adapter",
                format!("{named}, fetched on first use"),
            )
            .hinted(fetched_on_first_use(opens))
        }
        Err(failure) => return failure_row(&named, failure),
    };
    if ready {
        row(
            Verdict::Ok,
            "adapter",
            format!("{named}, {from}, installed"),
        )
    } else {
        row(Verdict::Note, "adapter", format!("{named}, {from}"))
            .hinted(packages_on_first_use(opens))
    }
}

/// The adapter row for `named` where its source could not be told.
fn failure_row(named: &str, failure: &SourceFailure) -> Row {
    match failure {
        SourceFailure::Refused { path, reason } => row(
            Verdict::Problem,
            "adapter",
            format!("{named}, the bundled tarball is refused"),
        )
        .hinted(format!(
            "{} {reason}; reinstall view from its release archive",
            path.display()
        )),
        SourceFailure::NoCacheFolder => row(
            Verdict::Problem,
            "adapter",
            format!("{named}, no cache folder"),
        )
        .hinted(format!(
            "view unpacks the adapter into a cache folder found from {}, and none of them is \
             set; set one of them",
            view_ai::CACHE_VARIABLES.join(", ")
        )),
        SourceFailure::Other(reason) => row(
            Verdict::Problem,
            "adapter",
            format!("{named}, could not be checked"),
        )
        .hinted(reason.clone()),
    }
}

/// The `node` and `npm` rows the pinned adapter needs, `ready` when it is
/// already installed.
fn runtime_rows(agent: &AgentFacts, ready: bool, home: Option<&Path>) -> Vec<Row> {
    let node = match &agent.runtime.node {
        Some(path) => row(Verdict::Ok, "node", tilde(path, home)),
        None => row(Verdict::Problem, "node", "not found")
            .hinted(format!(
                "the claude-code adapter runs under Node.js; install it (https://nodejs.org) \
                 and put node on PATH, or {NOT_USED}"
            ))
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
                "the claude-code adapter's own packages are installed with it, and view needs \
                 it only until they are; put the npm that ships with Node.js on PATH, or \
                 {NOT_USED}"
            ))
            .run(OFF_SWITCH),
    };
    vec![node, npm]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::PathBuf;

    use view_ai::{AdapterSource, RuntimePresence};
    use view_core::config::Source;

    use super::super::super::facts::{Adapter, AgentFacts, Named, SourceFailure};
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
                source: Ok(if ready {
                    AdapterSource::Cache
                } else {
                    AdapterSource::Downloaded
                }),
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
            "claude-agent-acp 0.81.2, fetched on first use"
        );
        assert!(
            adapter
                .hint
                .as_deref()
                .unwrap()
                .starts_with("the first time the agent panel opens"),
            "{adapter:?}"
        );
        let installed = agent_rows(pinned(true, true, false));
        let adapter = labelled(&installed, "adapter");
        assert_eq!(
            (adapter.verdict, adapter.value.as_str()),
            (
                Some(Verdict::Ok),
                "claude-agent-acp 0.81.2, already fetched, installed"
            )
        );
        assert_eq!(labelled(&installed, "npm").verdict, Some(Verdict::Ok));
    }

    /// The adapter row names the key that opens the agent panel as
    /// `[keys] ai_toggle` resolved it, and the `:View` form beside it.
    #[test]
    fn the_adapter_hint_names_the_key_the_config_moved() {
        let hint = |facts: &super::Facts| {
            labelled(section(&report(facts, Some(Part::Ai)), "AI"), "adapter")
                .hint
                .clone()
                .unwrap()
        };
        let mut facts = sample();
        facts.agent = Some(pinned(false, true, true));
        assert!(hint(&facts).contains("(<leader>ai or :View ai toggle)"));
        facts.config.keys.push(super::super::super::facts::KeyRow {
            name: "keys.ai_toggle".to_owned(),
            value: "<F9>".to_owned(),
            source: Source::File,
            session: false,
        });
        assert!(
            hint(&facts).contains("(<F9> or :View ai toggle)"),
            "{}",
            hint(&facts)
        );
    }

    fn adapter_with(ready: bool, source: Result<AdapterSource, SourceFailure>) -> super::Row {
        let mut agent = pinned(ready, true, true);
        if let Some(Adapter::Pinned { source: at, .. }) = &mut agent.adapter {
            *at = source;
        }
        labelled(&agent_rows(agent), "adapter").clone()
    }

    #[test]
    fn the_adapter_row_says_where_the_adapter_comes_from() {
        let with = adapter_with;
        let bundled = with(false, Ok(AdapterSource::Bundled));
        assert_eq!(
            (bundled.verdict, bundled.value.as_str()),
            (
                Some(Verdict::Note),
                "claude-agent-acp 0.81.2, bundled with this install"
            )
        );
        let hint = bundled.hint.as_deref().unwrap();
        assert!(hint.contains("installs its packages with npm"), "{hint}");
        assert!(hint.contains("npm registry"), "{hint}");
        let fetched = with(false, Ok(AdapterSource::Cache));
        assert_eq!(
            (fetched.verdict, fetched.value.as_str()),
            (
                Some(Verdict::Note),
                "claude-agent-acp 0.81.2, already fetched"
            )
        );
    }

    /// An installed adapter reads installed whatever its source, and never
    /// as an adapter view has yet to download.
    #[test]
    fn an_installed_adapter_reads_installed_on_every_source() {
        for (source, value, verdict) in [
            (
                AdapterSource::Bundled,
                "claude-agent-acp 0.81.2, bundled with this install, installed",
                Verdict::Ok,
            ),
            (
                AdapterSource::Cache,
                "claude-agent-acp 0.81.2, already fetched, installed",
                Verdict::Ok,
            ),
            (
                AdapterSource::Downloaded,
                "claude-agent-acp 0.81.2, installed",
                Verdict::Note,
            ),
        ] {
            let row = with_source(source);
            assert_eq!((row.verdict, row.value.as_str()), (Some(verdict), value));
            let hint = row.hint.unwrap_or_default();
            assert!(
                !hint.contains("view downloads the adapter") && !row.value.contains("first use"),
                "{hint}"
            );
        }
        let gone = with_source(AdapterSource::Downloaded);
        assert!(
            gone.hint
                .as_deref()
                .unwrap()
                .starts_with("its tarball is no longer in the cache"),
            "{gone:?}"
        );
    }

    fn with_source(source: AdapterSource) -> super::Row {
        adapter_with(true, Ok(source))
    }

    /// Each way the source can fail is told as what it is, with a hint a
    /// person can act on.
    #[test]
    fn each_failure_to_tell_the_source_is_told_as_itself() {
        let refused = adapter_with(
            false,
            Err(SourceFailure::Refused {
                path: PathBuf::from("/opt/view/libexec/view/adapters/a.tgz"),
                reason: "does not match the pinned checksum".to_owned(),
            }),
        );
        assert_eq!(
            (refused.verdict, refused.value.as_str()),
            (
                Some(Verdict::Problem),
                "claude-agent-acp 0.81.2, the bundled tarball is refused"
            )
        );
        assert_eq!(
            refused.hint.as_deref(),
            Some(
                "/opt/view/libexec/view/adapters/a.tgz does not match the pinned checksum; \
                 reinstall view from its release archive"
            )
        );

        let no_cache = adapter_with(false, Err(SourceFailure::NoCacheFolder));
        assert_eq!(
            (no_cache.verdict, no_cache.value.as_str()),
            (
                Some(Verdict::Problem),
                "claude-agent-acp 0.81.2, no cache folder"
            )
        );
        let hint = no_cache.hint.as_deref().unwrap();
        for variable in ["XDG_CACHE_HOME", "HOME", "LOCALAPPDATA"] {
            assert!(hint.contains(variable), "{hint}");
        }
        assert!(
            !hint.contains("bundled") && !hint.contains("Reinstall"),
            "{hint}"
        );

        let other = adapter_with(false, Err(SourceFailure::Other("the reason".to_owned())));
        assert_eq!(
            (other.verdict, other.value.as_str(), other.hint.as_deref()),
            (
                Some(Verdict::Problem),
                "claude-agent-acp 0.81.2, could not be checked",
                Some("the reason")
            )
        );
    }

    #[test]
    fn a_missing_node_is_a_problem_with_provisionings_advice_and_the_off_switch() {
        let rows = agent_rows(pinned(true, false, true));
        let node = labelled(&rows, "node");
        assert_eq!(node.verdict, Some(Verdict::Problem));
        let hint = node.hint.as_deref().unwrap();
        assert!(
            hint.starts_with(
                "the claude-code adapter runs under Node.js; install it (https://nodejs.org) and \
                 put node on PATH"
            ),
            "{hint}"
        );
        assert!(!hint.contains('`') && !hint.contains("retry"), "{hint}");
        assert!(hint.ends_with("turn it off in view.toml:"), "{hint}");
        assert_eq!(node.command.as_deref(), Some("[ai] enabled = false"));
        let npm = labelled(&agent_rows(pinned(false, true, false)), "npm").clone();
        assert_eq!(npm.verdict, Some(Verdict::Problem));
        let hint = npm.hint.as_deref().unwrap();
        assert!(
            hint.starts_with("the claude-code adapter's own packages are installed with it"),
            "{hint}"
        );
        assert!(hint.contains("view needs it only until they are"), "{hint}");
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
                "TOML parse error at line 2, column 9: invalid array; until it is fixed, view \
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
