//! What `:View doctor` reports about the session it runs in: what the launch
//! decided, kept from startup, and what the session has observed since.
//! Nothing here asks the machine, the terminal or the engine anything, so a
//! report costs the event loop no wait.

use std::path::PathBuf;

use view_core::model::{Model, Panes};
use view_core::native::ai_registry::SessionState;
use view_core::native::chords::KeyProfile;
use view_core::native::ext::Ext;
use view_core::native::geometry::NativeSurface;
use view_native::config::ResolvedConfig;
use view_native::report::{Handover, Surface};
use view_tui::tiers::CapsSource;

use super::{
    config_facts, Asked, Chosen, ConfigFile, EngineFacts, EngineVersion, Facts, KeyRow, Named,
    TerminalFacts, VariableFacts,
};

/// What a session's launch worked out that a report reads, kept from
/// startup.
#[derive(Debug, Clone)]
pub(crate) struct Launch {
    /// The config file the session read.
    pub(crate) file: ConfigFile,
    /// Every name that file wrote that view does not read.
    pub(crate) unknown: Vec<String>,
    /// Every key, as the session resolved it.
    pub(crate) resolved: ResolvedConfig,
    /// `[ai]`, or why it could not be read.
    pub(crate) ai: Result<view_ai::AiConfig, String>,
    /// How the terminal's capabilities were reached.
    pub(crate) caps_source: CapsSource,
    /// The same, with an override named down to the layer that set it.
    pub(crate) caps_label: String,
    /// Each capability a variable decides when the terminal is not asked,
    /// beside the one variable that was set for it.
    pub(crate) caps_variables: Vec<(String, String)>,
    /// Which rule picked the editor.
    pub(crate) chosen: Chosen,
    /// The program the spawn ran, as the spawn named it.
    pub(crate) program: PathBuf,
    /// The file the launch found that program at, or `None` in a remote
    /// session, whose editor is on the other machine.
    pub(crate) found: Option<PathBuf>,
    /// The version the attached editor's handshake reported.
    pub(crate) version: EngineVersion,
    /// The `NVIM_APPNAME` the process carries.
    pub(crate) inherited_appname: Option<String>,
    /// The home directory.
    pub(crate) home: Option<PathBuf>,
    /// Every variable view reads, and whether it is set.
    pub(crate) variables: Vec<VariableFacts>,
}

/// What one native feature took over in this session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Takeover {
    /// The feature's registry id.
    pub(crate) feature: &'static str,
    /// Whether view holds the surface the feature draws.
    pub(crate) drawing: bool,
    /// The keys it registered over mappings the config had made.
    pub(crate) keys: Vec<String>,
}

/// One agent session as the report shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentSession {
    /// The number a person sees for it, counted from 1.
    pub(crate) number: u32,
    /// Where it sits in its lifecycle.
    pub(crate) state: SessionState,
    /// The ACP version its agent agreed to, while its session is ready.
    pub(crate) protocol: Option<i64>,
    /// How many proposed edits wait for a decision.
    pub(crate) pending_edits: usize,
}

/// What the running session observed about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionFacts {
    /// The machine the editor runs on in a remote session.
    pub(crate) remote: Option<String>,
    /// Whether the agent is on in this session.
    pub(crate) ai_enabled: bool,
    /// Whether the editor was attached with each window drawn on a grid of
    /// its own.
    pub(crate) multigrid: bool,
    /// Whether the takeover has run, so [`Self::taken`] is what the editor
    /// answered.
    pub(crate) handed_over: bool,
    /// What each feature took over, one entry per feature that took
    /// anything.
    pub(crate) taken: Vec<Takeover>,
    /// Every agent session, the one in front first.
    pub(crate) agents: Vec<AgentSession>,
}

/// `handovers` grouped by feature, in the order each feature first appears.
pub(crate) fn takeovers(handovers: &[Handover]) -> Vec<Takeover> {
    let mut taken: Vec<Takeover> = Vec::new();
    for handover in handovers {
        let at = match taken.iter().position(|t| t.feature == handover.feature) {
            Some(at) => at,
            None => {
                taken.push(Takeover {
                    feature: handover.feature,
                    drawing: false,
                    keys: Vec::new(),
                });
                taken.len() - 1
            }
        };
        match &handover.surface {
            Surface::Key { lhs } => taken[at].keys.push(lhs.clone()),
            _ => taken[at].drawing = true,
        }
    }
    taken
}

/// The facts for `:View doctor` in the session `model` holds, launched as
/// `launch`, which has taken over what `handovers` name once `handed_over`
/// and runs under the key `profile`.
pub(crate) fn live(
    launch: &Launch,
    model: &Model,
    handovers: &[Handover],
    handed_over: bool,
    profile: KeyProfile,
) -> Facts {
    let kitty_kbd = (launch.caps_source != CapsSource::Assumed).then_some(model.caps.kitty_kbd);
    let mut config = config_facts(
        launch.file.clone(),
        &launch.resolved,
        kitty_kbd,
        launch.ai.clone(),
    );
    if matches!(launch.file, ConfigFile::Unreadable { .. }) {
        // the same file, so its own error already says why
        config.ai_error = None;
    }
    config.unknown.clone_from(&launch.unknown);
    follow_the_session(&mut config.keys, model, profile);
    let agent = Named::of(&crate::ai_agent(&launch.ai)).shown();
    let agents = model
        .agent_statuses(&agent)
        .into_iter()
        .map(|(id, status)| AgentSession {
            number: id.shown(),
            state: status.session_state,
            protocol: status.protocol_version,
            pending_edits: status.pending_edit_count,
        })
        .collect();
    Facts {
        version: crate::VERSION,
        home: launch.home.clone(),
        config,
        engine: Some(EngineFacts {
            chosen: launch.chosen,
            program: launch.program.clone(),
            found: Some(
                launch
                    .found
                    .clone()
                    .unwrap_or_else(|| launch.program.clone()),
            ),
            version: Some(Ok(launch.version)),
            path_nvim: None,
            inherited_appname: launch.inherited_appname.clone(),
        }),
        terminal: TerminalFacts {
            asked: Asked::Answered,
            caps: model.caps,
            source: launch.caps_source,
            source_label: launch.caps_label.clone(),
            variables: launch.caps_variables.clone(),
            // asking tmux starts a program, which a session leaves to
            // `view doctor` in a shell
            tmux: None,
        },
        agent: None,
        media: None,
        browser: None,
        variables: launch.variables.clone(),
        remote: None,
        session: Some(SessionFacts {
            remote: model.remote.clone(),
            ai_enabled: model.ai_enabled,
            multigrid: model.owns(Ext::Multigrid),
            handed_over,
            taken: takeovers(handovers),
            agents,
        }),
    }
}

/// Puts each key a `:View` command can change while the session runs at the
/// value `model` and the key `profile` hold now, marking the ones that
/// moved since the launch resolved them.
fn follow_the_session(keys: &mut [KeyRow], model: &Model, profile: KeyProfile) {
    let panes = match model.look.panes {
        Panes::Tiles => "tiles",
        _ => "nvim",
    };
    let mut now = vec![
        ("ui.panes".to_owned(), panes.to_owned()),
        ("ui.gaps".to_owned(), model.look.gaps.to_string()),
        (
            "keys.profile".to_owned(),
            view_native::config::profile_report_value(profile, None),
        ),
        (
            "native.tabline".to_owned(),
            model.owns(Ext::Tabline).to_string(),
        ),
    ];
    for surface in NativeSurface::ALL {
        let layout = model.surfaces.layout(surface);
        let table = surface.dotted_table();
        now.push((
            format!("{table}.placement"),
            layout.placement.label().to_owned(),
        ));
        now.push((format!("{table}.size"), layout.size.to_string()));
    }
    for key in keys {
        let Some((_, value)) = now.iter().find(|(name, _)| *name == key.name) else {
            continue;
        };
        // a derived answer carries the marker that decided it, which a
        // value set since no longer has
        let held = key.value.split(" (").next().unwrap_or_default();
        if held != value {
            key.value.clone_from(value);
            key.session = true;
        }
    }
}

/// A launch on this machine with no config file, an editor at the pinned
/// version, a probed terminal and every key at its default.
#[cfg(test)]
pub(crate) fn sample_launch() -> Launch {
    use clap::Parser;
    let cli = crate::Cli::parse_from(["view", "--clean"]);
    let resolved =
        crate::resolve_session_config(&cli, &view_native::config::ViewConfig::defaults());
    Launch {
        file: ConfigFile::Clean,
        unknown: Vec::new(),
        resolved,
        ai: Ok(view_ai::AiConfig::default()),
        caps_source: CapsSource::Probed,
        caps_label: "probed".to_owned(),
        caps_variables: Vec::new(),
        chosen: Chosen::Path,
        program: PathBuf::from("nvim"),
        found: Some(PathBuf::from("/usr/bin/nvim")),
        version: EngineVersion {
            major: 0,
            minor: 12,
            patch: Some(4),
            prerelease: false,
        },
        inherited_appname: None,
        home: Some(PathBuf::from("/home/ada")),
        variables: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use view_core::model::{Look, Model, Panes};
    use view_core::msg::Msg;
    use view_core::native::chords::KeyProfile;

    use super::super::super::render::text;
    use super::super::super::rows::report;
    use super::*;

    fn invoke(model: &mut Model, feature: &str, verb: &str) {
        let _ = view_core::update::update(
            model,
            Msg::FeatureInvoke {
                generation: None,
                feature: feature.to_owned(),
                verb: verb.to_owned(),
            },
        );
    }

    fn key<'a>(facts: &'a Facts, name: &str) -> &'a KeyRow {
        facts
            .config
            .keys
            .iter()
            .find(|key| key.name == name)
            .unwrap()
    }

    /// A look flipped with `:View ui panes` is the look the report names,
    /// marked as set in this session, and a key left alone keeps the value
    /// and the layer the launch resolved.
    #[test]
    fn a_look_flipped_in_the_session_is_the_look_the_report_names() {
        let launch = sample_launch();
        let mut model = Model::new();
        model.ai_enabled = true;
        let resolved = launch.resolved.ui.panes.value;
        model.look = Look::new(resolved, model.look.gaps);
        let profile = launch.resolved.profile.value;
        let before = live(&launch, &model, &[], true, profile);
        let at_launch = key(&before, "ui.panes").clone();
        assert!(!at_launch.session, "{at_launch:?}");

        let (other, word) = match resolved {
            Panes::Tiles => (Panes::Nvim, "nvim"),
            _ => (Panes::Tiles, "tiles"),
        };
        invoke(&mut model, "ui", &format!("panes {word}"));
        assert_eq!(model.look.panes, other);
        let flipped = live(&launch, &model, &[], true, profile);
        let panes = key(&flipped, "ui.panes");
        assert_eq!((panes.value.as_str(), panes.session), (word, true));
        let printed = text(&report(&flipped, None));
        let line = printed
            .lines()
            .find(|line| line.contains("ui.panes"))
            .unwrap();
        assert!(
            line.contains(word) && line.ends_with("this session"),
            "{line}"
        );
        assert_eq!(key(&flipped, "ui.gaps"), key(&before, "ui.gaps"));

        let other_profile = match profile {
            KeyProfile::Editor => KeyProfile::Desktop,
            _ => KeyProfile::Editor,
        };
        let moved = live(&launch, &model, &[], true, other_profile);
        let row = key(&moved, "keys.profile");
        assert!(row.session, "{row:?}");
        assert_eq!(
            row.value,
            view_native::config::profile_report_value(other_profile, None)
        );
    }

    /// A broken `[ai]` table turns the agent off for the session, and the
    /// report says so in the AI section, beside the Config section's own
    /// problem row.
    #[test]
    fn an_unreadable_ai_table_reports_the_agent_off_and_why() {
        let dir = view_test_support::ScratchDir::new("doctor-live-broken-ai").unwrap();
        let path = dir.join("view.toml");
        std::fs::write(&path, "[ai]\nenabled = \"not a bool\"\n").unwrap();
        let mut model = Model::new();
        let (_, ai) = crate::seed_ai_enabled(Some(&path), false, &|_| None, &mut model);
        assert!(!model.ai_enabled);
        let launch = Launch {
            file: ConfigFile::Read(path.clone()),
            ai,
            ..sample_launch()
        };
        let facts = live(&launch, &model, &[], true, KeyProfile::Editor);
        let printed = text(&report(&facts, None));
        let section = |title: &str| -> Vec<&str> {
            printed
                .split("\n\n")
                .find(|block| block.starts_with(&format!("{title}\n")))
                .unwrap()
                .lines()
                .collect()
        };
        assert!(
            section("Config")
                .iter()
                .any(|line| line.contains("PROBLEM") && line.contains("[ai]")),
            "{printed}"
        );
        let ai = section("AI");
        assert!(
            ai.iter()
                .any(|line| line.contains("agent") && line.contains("off: [ai] could not be read")),
            "{printed}"
        );
        assert!(
            ai.iter().all(|line| !line.contains("session 1")),
            "{printed}"
        );
    }
}
