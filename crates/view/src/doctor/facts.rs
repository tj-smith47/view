//! What `view doctor` asks the machine, each answer taken through the
//! function the editor itself decides the same thing with.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use view_core::config::Source;
use view_core::model::{TermCaps, Tier};
use view_engine::process::{Engine, EngineConfig};
use view_native::config::{NativeConfigError, ResolvedConfig};
use view_tui::terminal::Term;
use view_tui::tiers::{CapsSource, Fallback};

use super::Part;

/// The engine version this release is built and tested against, as
/// `.engine-pin` names it.
pub(crate) const ENGINE_PIN: &str = include_str!("../../../../.engine-pin");

/// The name of the one key whose answer needs the terminal's own probe.
pub(crate) const MODIFIER_KEY: &str = "keys.desktop_modifier";

/// Everything a report is built from.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    /// The version of view running.
    pub(crate) version: &'static str,
    /// The home directory, which paths under it are written from as `~`.
    pub(crate) home: Option<PathBuf>,
    /// The config file and every key.
    pub(crate) config: ConfigFacts,
    /// The editor, or `None` where the report leaves it out.
    pub(crate) engine: Option<EngineFacts>,
    /// The terminal's capabilities.
    pub(crate) terminal: TerminalFacts,
}

/// The config file this run read, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigFile {
    /// `--clean` reads none.
    Clean,
    /// This system has no place view looks for one.
    Unnamed,
    /// The file view looks for is not there.
    Absent(PathBuf),
    /// The file was read.
    Read(PathBuf),
    /// The file is there and could not be read or parsed.
    Unreadable {
        /// The file.
        path: PathBuf,
        /// What went wrong, with the line and column where there is one.
        error: String,
        /// Whether the error is in the file's syntax, at a line `error`
        /// names.
        syntax: bool,
    },
}

/// One config key's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyRow {
    /// `table.key`.
    pub(crate) name: String,
    /// The value, as a report prints it.
    pub(crate) value: String,
    /// The layer that answered.
    pub(crate) source: Source,
}

/// The config file and what every key resolved to.
#[derive(Debug, Clone)]
pub(crate) struct ConfigFacts {
    /// The file.
    pub(crate) file: ConfigFile,
    /// Every registry key, in registry order.
    pub(crate) keys: Vec<KeyRow>,
    /// Every notice the resolution owes, each a sentence.
    pub(crate) notices: Vec<String>,
    /// Why `[ai]` could not be read, where the rest of the file could.
    pub(crate) ai_error: Option<String>,
    /// Whether the terminal's keyboard support, which decides
    /// `keys.desktop_modifier`, is known: the terminal answered, or a tier
    /// override set it.
    pub(crate) keyboard_known: bool,
}

/// Which rule picked the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chosen {
    /// The engine shipped beside this executable.
    Bundled,
    /// A flag, a variable or the file named it.
    Named(Source),
    /// Nothing named one and none ships here, so `nvim` on `PATH`.
    Path,
}

/// An engine's version, as its handshake reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EngineVersion {
    /// The major component.
    pub(crate) major: u64,
    /// The minor component.
    pub(crate) minor: u64,
    /// The patch component, where the engine reports one.
    pub(crate) patch: Option<u64>,
    /// Whether the engine is a development build of that version.
    pub(crate) prerelease: bool,
}

impl std::fmt::Display for EngineVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "v{}.{}", self.major, self.minor)?;
        if let Some(patch) = self.patch {
            write!(f, ".{patch}")?;
        }
        if self.prerelease {
            write!(f, "-dev")?;
        }
        Ok(())
    }
}

/// Why the editor gave no version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartFailure {
    /// Whether it started and gave no answer in time.
    pub(crate) timed_out: bool,
    /// The error, as the spawn reported it.
    pub(crate) error: String,
}

/// The editor a session would run.
#[derive(Debug, Clone)]
pub(crate) struct EngineFacts {
    /// Which rule picked it.
    pub(crate) chosen: Chosen,
    /// The program the spawn runs, as the spawn names it.
    pub(crate) program: PathBuf,
    /// The file that program resolves to, or `None` where there is none.
    pub(crate) found: Option<PathBuf>,
    /// The version its handshake reported, why it gave none, or `None`
    /// where there was nothing to start.
    pub(crate) version: Option<Result<EngineVersion, StartFailure>>,
    /// `nvim` on `PATH`, whichever editor was chosen.
    pub(crate) path_nvim: Option<PathBuf>,
    /// The `NVIM_APPNAME` this process carries, which an unset
    /// `[engine] appname` runs the editor under.
    pub(crate) inherited_appname: Option<String>,
}

/// Whether the terminal was asked, and how that went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The terminal was asked, or a tier override made asking needless.
    Answered,
    /// This run has no terminal on any descriptor or at `/dev/tty`.
    NoTerminal,
    /// There is a terminal and asking it failed, with the error.
    Failed(String),
}

/// The terminal's capabilities and how they were reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalFacts {
    /// Whether the terminal was asked.
    pub(crate) asked: Asked,
    /// The capabilities.
    pub(crate) caps: TermCaps,
    /// How they were reached.
    pub(crate) source: CapsSource,
    /// How they were reached, with an override named down to the layer
    /// that set it.
    pub(crate) source_label: String,
    /// Each capability a variable decides when the terminal is not asked,
    /// beside the one variable that was set for it.
    pub(crate) variables: Vec<(String, String)>,
}

/// The facts for `view doctor` run with `cli`, before any session: the
/// editor is started and asked its version only when `part` includes it,
/// and the terminal is asked the way `--print-caps` asks it.
pub(crate) fn standalone(
    cli: &crate::Cli,
    resolved: &ResolvedConfig,
    config_path: Option<&Path>,
    config_error: Option<&NativeConfigError>,
    part: Option<Part>,
) -> Facts {
    let terminal = terminal(resolved);
    let file = match (cli.clean, config_path, config_error) {
        (true, _, _) => ConfigFile::Clean,
        (false, None, _) => ConfigFile::Unnamed,
        (false, Some(path), Some(err)) => ConfigFile::Unreadable {
            path: path.to_path_buf(),
            error: config_error_line(err),
            syntax: matches!(err, NativeConfigError::ParseFile { .. }),
        },
        (false, Some(path), None) if path.exists() => ConfigFile::Read(path.to_path_buf()),
        (false, Some(path), None) => ConfigFile::Absent(path.to_path_buf()),
    };
    let ai = view_ai::AiConfig::resolve(config_path, cli.clean).map_err(|err| err.to_string());
    let kitty_kbd = (terminal.source != CapsSource::Assumed).then_some(terminal.caps.kitty_kbd);
    let mut config = config_facts(file, resolved, kitty_kbd, ai);
    if config_error.is_some() {
        // the same file, so its own error already says why
        config.ai_error = None;
    }
    Facts {
        version: crate::VERSION,
        home: std::env::home_dir(),
        config,
        engine: matches!(part, None | Some(Part::Engine)).then(|| engine(cli, resolved)),
        terminal,
    }
}

/// The config facts for `file` and `resolved`, with the desktop modifier
/// decided by `kitty_kbd` and `[ai]` as `ai` answered it. `kitty_kbd` is
/// `None` where the terminal's keyboard support is not known: the modifier
/// is then the one a terminal without the protocol gets, and the notice a
/// `super` modifier owes such a terminal is left out, since no terminal
/// said it lacks the protocol.
pub(crate) fn config_facts(
    file: ConfigFile,
    resolved: &ResolvedConfig,
    kitty_kbd: Option<bool>,
    ai: Result<view_ai::AiConfig, String>,
) -> ConfigFacts {
    let (ai_config, ai_error) = match ai {
        Ok(cfg) => (cfg, None),
        Err(err) => (view_ai::AiConfig::default(), Some(err)),
    };
    let (mut keys, held_notices, modifier_notice) = held_rows_apart(
        resolved,
        kitty_kbd.unwrap_or(false),
        ai_config.enabled(),
        ai_config.fleet(),
    );
    keys.extend(
        ai_config
            .rows()
            .into_iter()
            .map(|(table, key, value, source)| KeyRow {
                name: format!("{table}.{key}"),
                value,
                source,
            }),
    );
    let order: Vec<String> = view_native::config::keys()
        .iter()
        .map(|key| format!("{}.{}", key.table, key.key))
        .collect();
    keys.sort_by_key(|row| order.iter().position(|name| *name == row.name));
    let notices = resolved
        .notices()
        .iter()
        .chain(ai_config.notices())
        .cloned()
        .chain(held_notices)
        .chain(modifier_notice.filter(|_| kitty_kbd.is_some()))
        .collect();
    ConfigFacts {
        file,
        keys,
        notices,
        ai_error,
        keyboard_known: kitty_kbd.is_some(),
    }
}

/// Every key `resolved` holds once collisions are settled, under the
/// desktop modifier `kitty_kbd` decides, with the agent panel's keys
/// counted when `ai` is on and its fleet keys when `fleet` is:
/// [`ResolvedConfig::held_rows`], then the `keys.desktop_modifier` row it
/// cannot answer without the terminal. Then the notice each collision owes,
/// and the one a `super` modifier the terminal cannot carry owes.
pub(crate) fn held_rows(
    resolved: &ResolvedConfig,
    kitty_kbd: bool,
    ai: bool,
    fleet: bool,
) -> (Vec<KeyRow>, Vec<String>) {
    let (rows, mut notices, modifier_notice) = held_rows_apart(resolved, kitty_kbd, ai, fleet);
    notices.extend(modifier_notice);
    (rows, notices)
}

/// [`held_rows`] with the modifier's notice apart from the collisions'.
fn held_rows_apart(
    resolved: &ResolvedConfig,
    kitty_kbd: bool,
    ai: bool,
    fleet: bool,
) -> (Vec<KeyRow>, Vec<String>, Option<String>) {
    let (modifier, modifier_row, modifier_notice) =
        view_native::config::profile::modifier_for(resolved.desktop_modifier.value, kitty_kbd);
    // `mapleader` is the nvim config's, which runs only in the engine, so a
    // key written with `<leader>` is compared as written
    let (held, notices) = resolved.held_rows(modifier, ai, fleet, None);
    let mut rows: Vec<KeyRow> = held
        .into_iter()
        .map(|(key, value, source)| KeyRow {
            name: format!("{}.{}", key.table, key.key),
            value,
            source,
        })
        .collect();
    rows.push(KeyRow {
        name: MODIFIER_KEY.to_owned(),
        value: modifier_row.to_owned(),
        source: resolved.desktop_modifier.source,
    });
    (rows, notices, modifier_notice.map(str::to_owned))
}

/// `err` on one line: a parse error's position and message, any other
/// error as it prints.
fn config_error_line(err: &NativeConfigError) -> String {
    match err {
        NativeConfigError::ParseFile { source, .. } => {
            // the first line names the line and column, and the lines after
            // it quote the file and point at the column
            let full = source.to_string();
            let position = full.lines().next().unwrap_or_default();
            let message: Vec<&str> = source
                .message()
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            format!("{position}: {}", message.join(", "))
        }
        err => err.to_string(),
    }
}

/// The terminal's capabilities: asked the way `--print-caps` asks wherever
/// this process has a terminal, through `/dev/tty` when its input or output
/// is a pipe or a file, and taken from the environment, the way a session
/// with no terminal takes them, otherwise.
fn terminal(resolved: &ResolvedConfig) -> TerminalFacts {
    let tier = resolved.ui.tier.value.map(Tier::from);
    let (asked, probed) = ask_terminal(tier);
    let (caps, source) = probed.unwrap_or_else(|| view_tui::tiers::unprobed(tier));
    TerminalFacts {
        asked,
        caps,
        source,
        source_label: crate::caps_source_label(source, resolved.ui.tier.source),
        variables: deciding_variables(|name| {
            std::env::var_os(name).is_some_and(|value| !value.is_empty())
        }),
    }
}

/// The terminal's answer under `tier`, with standard output pointed at the
/// terminal while it is asked and given back before this returns.
#[cfg(unix)]
fn ask_terminal(tier: Option<Tier>) -> (Asked, Option<(TermCaps, CapsSource)>) {
    let loan = match view_tui::input::StdoutOnTerminal::point() {
        Ok(Some(loan)) => loan,
        Ok(None) => return (Asked::NoTerminal, None),
        Err(err) => return (Asked::Failed(err.to_string()), None),
    };
    let probed = probe_terminal(tier);
    drop(loan);
    match probed {
        Ok(found) => (Asked::Answered, Some(found)),
        Err(err) => (Asked::Failed(format!("{err:#}")), None),
    }
}

/// The terminal's answer under `tier`, asked when this process's input and
/// output are both the terminal.
#[cfg(not(unix))]
fn ask_terminal(tier: Option<Tier>) -> (Asked, Option<(TermCaps, CapsSource)>) {
    use std::io::IsTerminal;
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return (Asked::NoTerminal, None);
    }
    match probe_terminal(tier) {
        Ok(found) => (Asked::Answered, Some(found)),
        Err(err) => (Asked::Failed(format!("{err:#}")), None),
    }
}

/// Each capability the register lets a variable decide, beside the first
/// of its variables `is_set` holds for, in the order the register names
/// them.
fn deciding_variables(is_set: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    view_tui::tiers::register()
        .iter()
        .filter_map(|entry| match entry.fallback {
            Fallback::EnvHint { var, .. } => var
                .split('/')
                .find(|name| is_set(name))
                .map(|name| (entry.capability.to_owned(), name.to_owned())),
            _ => None,
        })
        .collect()
}

/// The terminal's capabilities and how they were reached, taken through
/// [`Term::init_bare`] and [`Term::settle_probe`], the detection half of a
/// session's start, with no alternate screen and the terminal given back
/// before this returns.
pub(crate) fn probe_terminal(tier: Option<Tier>) -> Result<(TermCaps, CapsSource)> {
    let mut term = Term::init_bare(tier).context("failed to initialize terminal backend")?;
    let _probe = term
        .settle_probe()
        .context("failed to take the terminal capability probe off the terminal")?;
    let found = (term.caps(), term.caps_source());
    term.restore_now();
    Ok(found)
}

/// The editor `cli` would start, found the way the spawn finds it, and its
/// version from a handshake with no UI attached, so it sources no config.
fn engine(cli: &crate::Cli, resolved: &ResolvedConfig) -> EngineFacts {
    let cfg = crate::engine_config(cli, &resolved.engine);
    let program = cfg.nvim_bin.clone();
    let chosen = match resolved.engine.nvim_bin.value {
        Some(_) => Chosen::Named(resolved.engine.nvim_bin.source),
        None if program != EngineConfig::default().nvim_bin => Chosen::Bundled,
        None => Chosen::Path,
    };
    let path_var = std::env::var_os("PATH");
    let path_ext = std::env::var_os("PATHEXT");
    let locate =
        |program: &Path| crate::on_path::locate(program, path_var.as_deref(), path_ext.as_deref());
    let found = locate(&program);
    let version = found.is_some().then(|| handshake(cfg));
    EngineFacts {
        chosen,
        program,
        found,
        version,
        path_nvim: locate(Path::new("nvim")),
        inherited_appname: resolved.inherited_appname().map(str::to_owned),
    }
}

/// The version the engine `cfg` names reports when started and asked, or
/// why it could not be asked.
fn handshake(cfg: EngineConfig) -> Result<EngineVersion, StartFailure> {
    use view_engine::EngineError;
    let engine = Engine::spawn(cfg).map_err(|err| StartFailure {
        timed_out: matches!(
            err,
            EngineError::Timeout { .. } | EngineError::RemoteHandshakeTimeout { .. }
        ),
        error: err.to_string(),
    })?;
    let info = &engine.api_info;
    let version = EngineVersion {
        major: info.version_major,
        minor: info.version_minor,
        patch: info.version_patch,
        prerelease: info.version_prerelease,
    };
    // the version is in hand, and a slow exit is force-killed by shutdown
    // itself, so its outcome changes nothing in the report
    let _ = engine.shutdown();
    Ok(version)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use view_test_support::ScratchDir;

    use super::*;

    #[test]
    fn an_unparseable_config_file_is_a_problem_with_its_line() {
        let dir = ScratchDir::new("doctor-unparseable").unwrap();
        let path = dir.join("view.toml");
        std::fs::write(&path, "[ui]\npanes = = \"tiles\"\n").unwrap();
        let err = view_native::config::ViewConfig::load(Some(&path)).unwrap_err();
        let line = config_error_line(&err);
        assert!(line.contains("line 2"), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn every_key_comes_in_registry_order_with_the_modifier_and_the_agent_keys() {
        use clap::Parser;
        let cli = crate::Cli::parse_from(["view", "--clean"]);
        let resolved =
            crate::resolve_session_config(&cli, &view_native::config::ViewConfig::defaults());
        let facts = config_facts(
            ConfigFile::Clean,
            &resolved,
            Some(true),
            Err("bad [ai]".to_owned()),
        );
        let names: Vec<String> = facts.keys.iter().map(|row| row.name.clone()).collect();
        let registry: Vec<String> = view_native::config::keys()
            .iter()
            .map(|key| format!("{}.{}", key.table, key.key))
            .collect();
        assert_eq!(names, registry);
        let modifier = facts
            .keys
            .iter()
            .find(|row| row.name == MODIFIER_KEY)
            .unwrap();
        assert_eq!(modifier.value, "super (kitty keyboard protocol)");
        assert_eq!(facts.ai_error.as_deref(), Some("bad [ai]"));
    }

    #[test]
    fn the_pin_names_one_version() {
        let pin = ENGINE_PIN.trim();
        assert!(
            pin.starts_with('v') && !pin.contains(char::is_whitespace),
            "{pin:?}"
        );
    }
}
