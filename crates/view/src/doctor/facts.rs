//! What `view doctor` asks the machine, each answer taken through the
//! function the editor itself decides the same thing with.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use view_core::config::Source;
use view_core::model::{TermCaps, Tier};
use view_engine::process::{Engine, EngineConfig};
use view_native::browser::detect::Detection;
use view_native::config::{NativeConfigError, ResolvedConfig};
use view_tui::terminal::Term;
use view_tui::tiers::{CapsSource, Fallback};

use super::Part;
use crate::config_file::Unused;

mod live;
mod remote;
mod tiles;
mod tmux;
mod variables;

#[cfg(test)]
pub(crate) use live::sample_launch;
pub(crate) use live::{live, AgentSession, Launch, SessionFacts, Takeover};
pub(crate) use remote::{FarAnswer, FarFacts, RemoteFacts, FAR_BOUND, PLAIN_BOUND};

pub(crate) use tiles::{
    printable_notice, printable_url, Adapter, AgentFacts, Libmpv, Machine, MediaFacts, Named,
    SourceFailure,
};
#[cfg(test)]
pub(crate) use tmux::NO_PICTURES;
pub(crate) use tmux::{TmuxAnswer, TmuxClient, TmuxFacts, TMUX_BOUND};
pub(crate) use variables::{Shows, State, VariableFacts};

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
    /// The agent, or `None` where the report leaves it out.
    pub(crate) agent: Option<AgentFacts>,
    /// The media player, or `None` where the report leaves it out.
    pub(crate) media: Option<MediaFacts>,
    /// The browser the tile would drive, or `None` where the report leaves
    /// it out.
    pub(crate) browser: Option<Detection>,
    /// Every variable view reads, and whether it is set.
    pub(crate) variables: Vec<VariableFacts>,
    /// The ssh client and the machine `--remote` names, or `None` where the
    /// report leaves them out.
    pub(crate) remote: Option<RemoteFacts>,
    /// What the running session observed, or `None` for a report taken
    /// before any session.
    pub(crate) session: Option<SessionFacts>,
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
    /// The file `--config` names is not there.
    Missing(PathBuf),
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
    /// Whether a `:View` command has set the value since the launch.
    pub(crate) session: bool,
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
    /// Every name the file wrote that view does not read, each with the
    /// closest known name where there is one.
    pub(crate) unknown: Vec<String>,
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
    /// Whether view refused to start it, because the install folder holds a
    /// character the editor reads as a wildcard.
    pub(crate) refused: bool,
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
    /// tmux's clipboard setting, or `None` outside tmux and where the
    /// report leaves it out.
    pub(crate) tmux: Option<TmuxFacts>,
}

/// The facts for `view doctor` run with `cli`, before any session: the
/// editor is started and asked its version only when `part` includes it,
/// and the terminal is asked the way `--print-caps` asks it. With
/// `--remote`, the far machine is asked about its editor in place of this
/// one, and the media player, which a remote session does not run, is not
/// looked for.
pub(crate) fn standalone(
    cli: &crate::Cli,
    resolved: &ResolvedConfig,
    config_path: Option<&Path>,
    config_error: Option<&Unused>,
    part: Option<Part>,
) -> Facts {
    let wanted = |section: Part| part.is_none_or(|named| named == section);
    let mut terminal = terminal(resolved);
    let file = config_file(cli, config_path, config_error);
    // the agent section names an `[ai]` it could not read, and a file one
    // loader could not use is used by neither
    let read =
        view_ai::AiConfig::resolve(config_path, cli.clean).map_err(|err| ai_error_line(&err));
    let unreadable = read.as_ref().err().cloned();
    let ai = match config_error {
        Some(_) => view_ai::AiConfig::resolve(None, cli.clean).map_err(|err| ai_error_line(&err)),
        None => read,
    };
    let agent_config = ai.clone().unwrap_or_default();
    let kitty_kbd = (terminal.source != CapsSource::Assumed).then_some(terminal.caps.kitty_kbd);
    let mut config = config_facts(file, resolved, kitty_kbd, ai);
    config.unknown = unknown_names(cli, config_path, config_error);
    if config_error.is_some() {
        // the same file, so its own error already says why
        config.ai_error = None;
    }
    let var = |name: &str| std::env::var_os(name);
    #[cfg(unix)]
    let root = rustix::process::geteuid().is_root();
    #[cfg(not(unix))]
    let root = false;
    let machine = Machine {
        var: &var,
        home: std::env::home_dir(),
        root,
        pipewire: Path::new(crate::media::pane::SYSTEM_PIPEWIRE),
        applications: Path::new(crate::browser::SYSTEM_APPLICATIONS),
    };
    if wanted(Part::Terminal) {
        terminal.tmux = tmux::tmux(&var);
    }
    let far = cli.remote.is_some();
    Facts {
        version: crate::VERSION,
        home: machine.home.clone(),
        config,
        engine: (wanted(Part::Engine) && !far).then(|| engine(cli, resolved)),
        terminal,
        agent: wanted(Part::Ai)
            .then(|| tiles::agent(&machine, agent_config.agent_spec(), unreadable)),
        media: (wanted(Part::Media) && !far)
            .then(|| tiles::media(&machine, resolved, Libmpv::on_this_host())),
        browser: wanted(Part::Browser).then(|| tiles::browser(&machine, resolved)),
        variables: variables::of_this_process(),
        // every section of a report for another machine names it, and only
        // these two need its answer
        remote: (wanted(Part::Remote) || far)
            .then(|| remote::remote(cli, resolved, wanted(Part::Engine) || wanted(Part::Remote))),
        session: None,
    }
}

/// The config file a run with `cli`, looking at `config_path`, read, and
/// `config_error` why it could not.
fn config_file(
    cli: &crate::Cli,
    config_path: Option<&Path>,
    config_error: Option<&Unused>,
) -> ConfigFile {
    if let Some(path) = crate::config_file::named_and_missing(cli) {
        return ConfigFile::Missing(path.to_path_buf());
    }
    match (cli.clean, config_path, config_error) {
        (true, _, _) => ConfigFile::Clean,
        (false, None, _) => ConfigFile::Unnamed,
        (false, Some(path), Some(err)) => ConfigFile::Unreadable {
            path: path.to_path_buf(),
            error: err.error.clone(),
            syntax: err.syntax,
        },
        (false, Some(path), None) if path.exists() => ConfigFile::Read(path.to_path_buf()),
        (false, Some(path), None) => ConfigFile::Absent(path.to_path_buf()),
    }
}

/// Every name the config file at `config_path` writes that view does not
/// read, or none where the file was not read or not used.
fn unknown_names(
    cli: &crate::Cli,
    config_path: Option<&Path>,
    config_error: Option<&Unused>,
) -> Vec<String> {
    if cli.clean || config_error.is_some() {
        return Vec::new();
    }
    view_native::config::ViewConfig::load(config_path).map_or_else(
        |_| Vec::new(),
        |file| {
            file.unknown_names()
                .iter()
                .map(view_native::config::UnknownName::phrase)
                .collect()
        },
    )
}

/// What a session launched with `cli` and `resolved` keeps for
/// `:View doctor`, taken after the attach from what the launch already
/// worked out: the config file it read and why it could not, `ai`, the
/// terminal answer's `caps_source`, and the editor: the program the spawn
/// ran, the file the launch found it at and the attached editor's handshake.
/// The config file's presence and the environment are read here, once, so a
/// report later reads neither.
pub(crate) fn launch(
    cli: &crate::Cli,
    resolved: &ResolvedConfig,
    config: (Option<&Path>, Option<&Unused>),
    ai: Result<view_ai::AiConfig, String>,
    caps_source: CapsSource,
    engine: (PathBuf, Option<PathBuf>, &view_engine::ApiInfo),
) -> Launch {
    let (config_path, config_error) = config;
    let (program, found, api) = engine;
    // a remote spawn runs no editor here: a named one is the far machine's
    let program = match (&cli.remote, &resolved.engine.nvim_bin.value) {
        (Some(_), Some(far)) => far.clone(),
        _ => program,
    };
    let var = |name: &str| std::env::var_os(name);
    Launch {
        file: config_file(cli, config_path, config_error),
        unknown: unknown_names(cli, config_path, config_error),
        resolved: resolved.clone(),
        ai,
        caps_source,
        caps_label: crate::caps_source_label(caps_source, resolved.ui.tier.source),
        caps_variables: deciding_variables(|name| var(name).is_some_and(|v| !v.is_empty())),
        chosen: chosen(resolved, &program),
        program,
        found,
        version: engine_version(api),
        inherited_appname: resolved.inherited_appname().map(str::to_owned),
        home: std::env::home_dir(),
        variables: variables::of_this_process(),
    }
}

/// The version `api`, an editor's handshake, reports.
pub(crate) fn engine_version(api: &view_engine::ApiInfo) -> EngineVersion {
    EngineVersion {
        major: api.version_major,
        minor: api.version_minor,
        patch: api.version_patch,
        prerelease: api.version_prerelease,
    }
}

/// The config keys whose value is a URL, which can carry a credential.
const URL_KEYS: [&str; 1] = ["browser.home"];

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
    let (mut keys, held_notices, modifier_notice) =
        held_rows_apart(resolved, kitty_kbd, ai_config.enabled(), ai_config.fleet());
    let agent = Named::of(ai_config.agent_spec()).shown();
    keys.extend(
        ai_config
            .rows()
            .into_iter()
            .map(|(table, key, value, source)| KeyRow {
                name: format!("{table}.{key}"),
                // the agent's command line can carry a credential, so only
                // what the report may print of it is kept
                value: if (table, key) == ("ai", "agent") {
                    agent.clone()
                } else {
                    value
                },
                source,
                session: false,
            }),
    );
    for row in keys
        .iter_mut()
        .filter(|row| URL_KEYS.contains(&row.name.as_str()))
    {
        row.value = printable_url(&row.value);
    }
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
        .map(|notice| printable_notice(&notice))
        .collect();
    ConfigFacts {
        file,
        keys,
        notices,
        ai_error,
        unknown: Vec::new(),
        keyboard_known: kitty_kbd.is_some(),
    }
}

/// Every key `resolved` holds once collisions are settled, under the
/// profile and desktop modifier `kitty_kbd` decides (`None` where the
/// terminal's answer is not known), with the agent panel's keys counted
/// when `ai` is on and its fleet keys when `fleet` is, then the notice each
/// collision owes, and apart from them the one a `super` modifier the
/// terminal cannot carry owes.
fn held_rows_apart(
    resolved: &ResolvedConfig,
    kitty_kbd: Option<bool>,
    ai: bool,
    fleet: bool,
) -> (Vec<KeyRow>, Vec<String>, Option<String>) {
    let (_, modifier_row, modifier_notice) = view_native::config::profile::modifier_for(
        resolved.desktop_modifier.value,
        kitty_kbd.unwrap_or(false),
    );
    // `mapleader` is the nvim config's, which runs only in the engine, so a
    // key written with `<leader>` is compared as written
    let (held, notices) = resolved.held_rows(kitty_kbd, ai, fleet, None);
    let mut rows: Vec<KeyRow> = held
        .into_iter()
        .map(|(key, value, source)| KeyRow {
            name: format!("{}.{}", key.table, key.key),
            value,
            source,
            session: false,
        })
        .collect();
    rows.push(KeyRow {
        name: MODIFIER_KEY.to_owned(),
        value: modifier_row.to_owned(),
        source: resolved.desktop_modifier.source,
        session: false,
    });
    (rows, notices, modifier_notice.map(str::to_owned))
}

/// `err` on one line: a parse error's position and message, any other
/// error as it prints.
pub(crate) fn config_error_line(err: &NativeConfigError) -> String {
    match err {
        NativeConfigError::ParseFile { source, .. } => {
            parse_error_line(&source.to_string(), source.message())
        }
        err => err.to_string(),
    }
}

/// `err`, why `[ai]` could not be read, on one line the way
/// [`config_error_line`] writes a parse error, so no line of the file is
/// quoted.
pub(crate) fn ai_error_line(err: &view_ai::AiConfigError) -> String {
    match err {
        view_ai::AiConfigError::ParseFile { source, .. } | view_ai::AiConfigError::Toml(source) => {
            parse_error_line(&source.to_string(), source.message())
        }
        err => err.to_string(),
    }
}

/// A TOML parse error printed as `full`, with `message` its own words, on
/// one line: the position from the first line of `full`, the key the line
/// it quotes sets, then the message with any value it quotes taken out.
/// The lines after the first quote the file and point at the column, and
/// a quoted line or value can hold a credential.
fn parse_error_line(full: &str, message: &str) -> String {
    let position = full.lines().next().unwrap_or_default();
    let message: Vec<&str> = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let message = without_values(&message.join(", "));
    match quoted_key(full) {
        Some(key) => format!("{position}: {key}: {message}"),
        None => format!("{position}: {message}"),
    }
}

/// The key the line a TOML parse error quotes (`2 | key = value`) sets.
fn quoted_key(full: &str) -> Option<&str> {
    full.lines().skip(1).find_map(|line| {
        let (number, text) = line.split_once(" | ")?;
        if number.trim().is_empty() || !number.trim().bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let key = text.split_once('=')?.0.trim();
        (!key.is_empty()).then_some(key)
    })
}

/// A serde message with the value it quotes taken out, keeping the kind of
/// value and what was expected: `invalid type: string, expected a boolean`.
fn without_values(message: &str) -> String {
    let Some(expected) = message.rfind(", expected") else {
        return message.to_owned();
    };
    let head = &message[..expected];
    let kept = ["invalid type: ", "invalid value: "]
        .iter()
        .find_map(|prefix| {
            let kind = head.strip_prefix(prefix)?.split(' ').next()?;
            Some(format!("{prefix}{kind}"))
        })
        .or_else(|| {
            head.starts_with("unknown variant")
                .then(|| "unknown variant".to_owned())
        });
    match kept {
        Some(kept) => format!("{kept}{}", &message[expected..]),
        None => message.to_owned(),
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
        tmux: None,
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
        .settle_probe_through_tmux()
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
    let chosen = chosen(resolved, &program);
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

/// Which rule picked `program`, the editor `resolved` has the spawn run.
fn chosen(resolved: &ResolvedConfig, program: &Path) -> Chosen {
    match resolved.engine.nvim_bin.value {
        Some(_) => Chosen::Named(resolved.engine.nvim_bin.source),
        None if program != EngineConfig::default().nvim_bin => Chosen::Bundled,
        None => Chosen::Path,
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
        refused: crate::refused_install(&err),
        error: err.to_string(),
    })?;
    let version = engine_version(&engine.api_info);
    // the version is in hand, and a slow exit is force-killed by shutdown
    // itself, so its outcome changes nothing in the report
    let _ = engine.shutdown();
    Ok(version)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::ffi::OsString;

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

    /// A value of the wrong type is named by its key and the type expected,
    /// and the value itself is never printed, since a key can hold a
    /// credential.
    #[test]
    fn a_wrong_type_names_the_key_and_the_type_and_never_the_value() {
        let dir = ScratchDir::new("doctor-wrong-type").unwrap();
        let path = dir.join("view.toml");
        for (text, kind) in [
            ("[native]\npicker = \"hunter2\"\n", "string"),
            ("[native]\npicker = 4711\n", "integer"),
        ] {
            std::fs::write(&path, text).unwrap();
            let err = view_native::config::ViewConfig::load(Some(&path)).unwrap_err();
            let line = config_error_line(&err);
            assert!(line.contains("picker"), "{line}");
            assert!(
                line.contains(&format!("invalid type: {kind}, expected")),
                "{line}"
            );
            assert!(
                !line.contains("hunter2") && !line.contains("4711"),
                "{line}"
            );
            assert!(!line.contains('\n'), "{line}");
        }
        assert_eq!(
            without_values("unknown variant `hunter2`, expected one of `a`, `b`"),
            "unknown variant, expected one of `a`, `b`"
        );
        assert_eq!(
            without_values("invalid value: integer `-3`, expected u16"),
            "invalid value: integer, expected u16"
        );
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

    /// The production code of `path`, comments and literals blanked.
    fn production(path: &std::path::Path) -> String {
        use view_test_support::rust_source::{blank_non_code, without_test_modules};
        let source = std::fs::read_to_string(path).unwrap();
        blank_non_code(&without_test_modules(&source))
    }

    /// The facts no test can drive: whether libmpv is on this host and
    /// opens is the host loader's answer, and whether the adapter is
    /// installed is read from the platform's cache folder, so each is held
    /// to the call the session makes by reading the doctor's source.
    #[test]
    fn the_facts_no_test_can_drive_call_what_the_session_calls() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let tiles = production(&crates.join("view/src/doctor/facts/tiles.rs"));
        let joined = |code: &str| code.split_whitespace().collect::<String>();
        let tiles = joined(&tiles);
        for call in [
            "crate::media::pane::installed()",
            "crate::media::pane::library_api_version()",
            "view_ai::adapter_is_ready(id)",
            "view_ai::adapter_source(id,crate::ai_worker::bundled_adapters().as_deref()",
        ] {
            assert!(tiles.contains(call), "the doctor does not call {call}");
        }
        let main = production(&crates.join("view/src/main.rs"));
        assert!(main.contains("media::pane::installed()"), "main.rs");
        let pane = production(&crates.join("view/src/media/pane.rs"));
        assert!(pane.contains("library().map(Lib::api_version)"), "pane.rs");
        let worker = production(&crates.join("view/src/ai_worker.rs"));
        assert!(worker.contains("adapter_is_ready("), "ai_worker.rs");
        let worker = joined(&worker);
        for call in [
            "provisioned_from(bundled_adapters().as_deref())",
            "adapter_source(id,bundled_adapters().as_deref())",
        ] {
            assert!(worker.contains(call), "ai_worker.rs does not call {call}");
        }
        let mut deciding = Vec::new();
        for dir in ["view/src", "view-native/src"] {
            let mut stack = vec![crates.join(dir)];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.extension().is_some_and(|ext| ext == "rs")
                        && production(&path).contains("detect::detect(")
                    {
                        deciding.push(path);
                    }
                }
            }
        }
        assert_eq!(deciding.len(), 1, "{deciding:?}");
        assert!(deciding[0].ends_with("view/src/browser.rs"), "{deciding:?}");
    }

    /// The text that stands in for a credential in every planted value.
    const MARKER: &str = "PLANTED-7f3a";

    /// A full report, a `view doctor config` listing and the report a
    /// session prints for the config file `toml` and the environment
    /// `vars`, resolved the way a run resolves them.
    fn printed(toml: &str, vars: &[(&str, String)]) -> [String; 3] {
        printed_reaching(toml, vars, None)
    }

    /// [`printed`], with `remote` the report's Remote facts.
    fn printed_reaching(
        toml: &str,
        vars: &[(&str, String)],
        remote: Option<RemoteFacts>,
    ) -> [String; 3] {
        use view_native::config::{resolve_with, Overrides, ViewConfig};
        let dir = ScratchDir::new("doctor-planted").unwrap();
        let path = dir.join("view.toml");
        std::fs::write(&path, toml).unwrap();
        let env = |name: &str| {
            vars.iter()
                .find(|(set, _)| *set == name)
                .map(|(_, value)| value.clone())
        };
        let os_env = |name: &str| env(name).map(OsString::from);
        let (file, error) = match ViewConfig::load(Some(&path)) {
            Ok(file) => (file, None),
            Err(err) => (ViewConfig::defaults(), Some(err)),
        };
        let resolved = resolve_with(&file, &Overrides::default(), &env);
        let ai = view_ai::AiConfig::resolve_with(Some(&path), false, &env)
            .map_err(|err| ai_error_line(&err));
        let spec = ai.clone().unwrap_or_default().agent_spec().clone();
        let unreadable = ai.as_ref().err().cloned();
        let config_file = match &error {
            Some(err) => ConfigFile::Unreadable {
                path: path.clone(),
                error: config_error_line(err),
                syntax: true,
            },
            None => ConfigFile::Read(path.clone()),
        };
        let nowhere = dir.join("pipewire");
        let machine = Machine {
            var: &os_env,
            home: Some(PathBuf::from("/home/ada")),
            root: false,
            pipewire: &nowhere,
            applications: &nowhere,
        };
        let facts = Facts {
            version: "0.1.0",
            home: machine.home.clone(),
            config: config_facts(config_file.clone(), &resolved, Some(false), ai.clone()),
            engine: None,
            terminal: TerminalFacts {
                asked: Asked::NoTerminal,
                caps: TermCaps::from_probe(false, false, false),
                source: CapsSource::Assumed,
                source_label: "assumed".to_owned(),
                variables: Vec::new(),
                tmux: None,
            },
            agent: Some(tiles::agent(&machine, &spec, unreadable)),
            media: Some(tiles::media(&machine, &resolved, Libmpv::Absent)),
            browser: Some(tiles::browser(&machine, &resolved)),
            variables: variables::variables(&os_env),
            remote,
            session: None,
        };
        let launch = Launch {
            file: config_file,
            resolved,
            ai,
            variables: variables::variables(&os_env),
            ..sample_launch()
        };
        let mut model = view_core::model::Model::new();
        model.ai_enabled = true;
        let session = live(
            &launch,
            &model,
            &[],
            true,
            view_core::native::chords::KeyProfile::Editor,
        );
        let [full, keys] = [None, Some(Part::Config)]
            .map(|part| super::super::render::text(&super::super::rows::report(&facts, part)));
        let live = super::super::render::text(&super::super::rows::report(&session, None));
        [full, keys, live]
    }

    #[test]
    fn a_planted_credential_never_reaches_a_printed_report() {
        let file = format!(
            "[browser]\nhome = \"https://example.com/p?token={MARKER}#{MARKER}\"\n\
             \n[ai]\nagent = [\"my-agent\", \"--api-key\", \"{MARKER}\"]\n"
        );
        let env = [
            ("VIEW_AI_AGENT", format!("my-agent --token {MARKER}")),
            ("VIEW_BROWSER_HOME", format!("https://u:{MARKER}@h/")),
            ("PIPEWIRE_REMOTE", format!("/run/{MARKER}")),
            ("SSH_CONNECTION", format!("10.0.0.1 {MARKER}")),
        ];
        let broken = format!("[ai]\nagent = [\"my-agent\", \"{MARKER}\"\n");
        let wrong_type = format!("[ai]\nagent = {{ key = \"{MARKER}\" }}\n");
        let userinfo = format!("[browser]\nhome = \"https://ada:{MARKER}@example.com/\"\n");
        for (toml, vars) in [
            (file.as_str(), &[][..]),
            (file.as_str(), &env[..]),
            ("", &env[..]),
            (broken.as_str(), &[][..]),
            (wrong_type.as_str(), &[][..]),
            (userinfo.as_str(), &[][..]),
        ] {
            for text in printed(toml, vars) {
                assert!(!text.contains(MARKER), "{toml} {vars:?}:\n{text}");
            }
        }
        let spec = view_engine::process::RemoteSpec::new("ada@mbp")
            .with_ssh_opt(format!("ProxyCommand=ssh -W %h:%p jump --token {MARKER}"))
            .with_ssh_opt(format!("Match exec \"{MARKER}\""));
        let slow = remote::FarAnswer::NoEditor;
        let far = remote::far(
            &spec,
            Chosen::Path,
            Some((slow, std::time::Duration::from_secs(600))),
        );
        let reaching = RemoteFacts {
            client: PathBuf::from("ssh"),
            found: Some(PathBuf::from("/usr/bin/ssh")),
            far: Some(far),
        };
        let [full, ..] = printed_reaching("", &[], Some(reaching));
        assert!(!full.contains(MARKER), "{full}");
        assert!(full.contains("ProxyCommand=..."), "{full}");
        assert_eq!(full.matches("is shown as KEY=...").count(), 1, "{full}");
        let [full, keys, live] = printed(&file, &[]);
        assert!(live.contains("my-agent (and 2 arguments)"), "{live}");
        assert!(full.contains("my-agent (and 2 arguments)"), "{full}");
        assert!(
            keys.contains("https://example.com/p (credentials and query left out)"),
            "{keys}"
        );
    }

    #[test]
    fn a_planted_escape_or_newline_never_reaches_a_printed_report() {
        let file = "[media]\nplayer = \"/opt/\\u001b[31mmpv\\nPROBLEM  forged\"\n\n\
                    [browser]\nbinary = \"/opt/\\u001b]0;title\\u0007chromium\"\n\n\
                    [ai]\nagent = [\"\\u001b[2Jagent\\nPROBLEM  forged\", \"--acp\"]\n";
        let env = [
            ("VIEW_LOG", "/tmp/\u{1b}[31mlog\nPROBLEM  forged".to_owned()),
            ("TERM", "xterm\u{1b}[2J".to_owned()),
        ];
        for text in printed(file, &env) {
            assert!(
                !text.chars().any(|c| c.is_control() && c != '\n'),
                "{text:?}"
            );
            assert!(
                text.lines()
                    .all(|line| !line.trim_start().starts_with("PROBLEM  forged")),
                "{text}"
            );
        }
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
