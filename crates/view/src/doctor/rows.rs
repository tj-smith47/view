//! The report a set of facts reads as: one section per thing view depends
//! on, each row with its verdict and, where something is wrong, the line
//! that fixes it.

use std::path::Path;

use view_core::config::Source;
use view_core::native::registry;
use view_tui::tiers::CapsSource;

use super::facts::{
    Asked, Chosen, ConfigFile, EngineFacts, Facts, FarFacts, KeyRow, StartFailure, State, Takeover,
    TerminalFacts, ENGINE_PIN, MODIFIER_KEY,
};
use super::{Part, Report, Row, Section, Seen, Verdict};
use crate::remote_target::{local_line, local_word};

mod agent;
mod remote;
mod tiles;
mod tmux;
mod variables;

/// What the row of a notice that names no remedy says to do about it,
/// after the notice itself.
const NOTICE_HINT: &str = "change or remove the setting it names";

/// What the level row says to do when the level may be wrong.
const TIER_HINT: &str =
    "if the level is wrong, name it with --tier full, --tier standard or --tier basic";

/// What the Try line under a session's report names, the checks a session
/// leaves to the report run from a shell.
pub(crate) const WHAT_A_SHELL_CHECKS: &str =
    "the player, the browser and the agent's adapter, checked from a shell:";

/// [`WHAT_A_SHELL_CHECKS`] for a remote session, which plays nothing and
/// runs no agent: the browser alone is left to check on this machine.
pub(crate) const WHAT_A_SHELL_CHECKS_REMOTE: &str =
    "the browser, checked from a shell on this machine:";

/// What the Try line under a session's report inside tmux names: whether
/// tmux passes a copy on, which a session leaves to the report run from a
/// shell.
pub(crate) const WHAT_TMUX_LEAVES_TO_A_SHELL: &str =
    "whether tmux passes a copy on, checked from a shell:";

/// The report `facts` read as, narrowed to `part` when one is named. The
/// config section lists every key when it is the one named, and the keys a
/// layer set otherwise.
pub(crate) fn report(facts: &Facts, part: Option<Part>) -> Report {
    let wanted = |section: Part| part.is_none_or(|named| named == section);
    let mut sections = Vec::new();
    if wanted(Part::Config) {
        sections.push(config(facts, part == Some(Part::Config)));
    }
    if wanted(Part::Engine) {
        if let Some(engine) = &facts.engine {
            sections.push(engine_section(facts, engine));
        } else if let Some(far) = far(facts) {
            sections.push(remote::engine(facts, far));
        }
    }
    if wanted(Part::Terminal) {
        sections.push(terminal(&facts.terminal));
    }
    if wanted(Part::Features) {
        sections.push(features(facts));
    }
    if wanted(Part::Ai) {
        if let Some(agent) = &facts.agent {
            sections.push(agent::section(facts, agent));
        } else if let Some(session) = &facts.session {
            sections.push(agent::live_section(facts, session));
        }
    }
    if wanted(Part::Media) {
        if let Some(media) = &facts.media {
            sections.push(tiles::media(facts, media));
        } else if let Some(far) = far(facts) {
            sections.push(remote::media(far));
        }
    }
    if let Some(browser) = facts.browser.as_ref().filter(|_| wanted(Part::Browser)) {
        sections.push(tiles::browser(facts, browser));
    }
    if let Some(remote) = facts.remote.as_ref().filter(|_| wanted(Part::Remote)) {
        sections.push(remote::section(facts, remote));
    }
    if wanted(Part::Variables) {
        let problems: Vec<&Row> = sections
            .iter()
            .flat_map(|section| &section.rows)
            .filter(|row| row.verdict == Some(Verdict::Problem))
            .collect();
        let named = |name: &str| problems.iter().any(|row| names(row, name));
        let section = variables::section(facts, part == Some(Part::Variables), &named);
        sections.push(section);
    }
    if part.is_none() {
        sections.push(try_section(facts));
    }
    if far(facts).is_some_and(|far| far.hidden) {
        say_hidden_options_once(&mut sections);
    }
    Report {
        title: format!("view {} doctor", facts.version),
        sections,
    }
}

/// The sentence under the first section printing a line with an ssh option
/// shown as `KEY=...`.
const HIDDEN_OPTION: &str =
    "an --ssh-opt that runs a command is shown as KEY=..., so put your own value there";

/// Notes [`HIDDEN_OPTION`] under the first of `sections` printing a line
/// that carries a hidden ssh option.
fn say_hidden_options_once(sections: &mut [Section]) {
    let carries = |section: &Section| {
        section.rows.iter().any(|row| {
            row.command
                .as_deref()
                .is_some_and(|line| line.contains("=..."))
        })
    };
    if let Some(section) = sections.iter_mut().find(|section| carries(section)) {
        section.note = Some(match section.note.take() {
            Some(note) => format!("{note}; {HIDDEN_OPTION}"),
            None => HIDDEN_OPTION.to_owned(),
        });
    }
}

/// The machine `--remote` names, in a report taken before a session.
fn far(facts: &Facts) -> Option<&FarFacts> {
    facts.remote.as_ref().and_then(|remote| remote.far.as_ref())
}

/// The host the session runs its editor on: the running session's, or the
/// one `--remote` names.
fn remote_host(facts: &Facts) -> Option<&str> {
    match &facts.session {
        Some(session) => session.remote.as_deref(),
        None => far(facts).map(|far| far.host.as_str()),
    }
}

/// Whether `row` names the variable `name` as a word of its own.
fn names(row: &Row, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    [Some(&row.value), row.hint.as_ref(), row.command.as_ref()]
        .into_iter()
        .flatten()
        .any(|text| {
            text.match_indices(name).any(|(at, _)| {
                !text[..at].chars().next_back().is_some_and(word)
                    && !text[at + name.len()..].chars().next().is_some_and(word)
            })
        })
}

/// A row observed with `verdict`, carrying no source and no hint.
fn row(verdict: Verdict, label: impl Into<String>, value: impl Into<String>) -> Row {
    let value = value.into();
    view_core::voice::assert_doctor(&value);
    Row {
        label: label.into(),
        value,
        source: None,
        hint: None,
        command: None,
        verdict: Some(verdict),
        seen: Seen::Observed,
    }
}

impl Row {
    /// The row with `source` after its value.
    fn from(self, source: impl Into<String>) -> Self {
        Self {
            source: Some(source.into()),
            ..self
        }
    }

    /// The row with `hint` under it.
    fn hinted(self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        view_core::voice::assert_doctor(&hint);
        Self {
            hint: Some(hint),
            ..self
        }
    }

    /// The row with `command` under its hint.
    fn run(self, command: impl Into<String>) -> Self {
        Self {
            command: Some(command.into()),
            ..self
        }
    }

    /// The row seen as `seen`.
    fn seen(self, seen: Seen) -> Self {
        Self { seen, ..self }
    }
}

/// `path` with the home directory written `~`. A home that is the root or
/// empty rewrites nothing, since every path would read as under it.
fn tilde(path: &Path, home: Option<&Path>) -> String {
    let home = home.filter(|home| home.parent().is_some());
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => after_tilde(&rest.display().to_string(), cfg!(windows)),
        None => path.display().to_string(),
    }
}

/// `rest`, a path below the home directory, written after `~`. On Windows
/// the separator after `~` is `\` unless `rest` is itself written with
/// `/`, so a native path reads `~\AppData\Local` throughout and a file in
/// the home directory reads `~\nvim.exe`.
fn after_tilde(rest: &str, windows: bool) -> String {
    let separator = if windows && !rest.contains('/') {
        '\\'
    } else {
        '/'
    };
    format!("~{separator}{rest}")
}

/// The line that runs `editor`, a command already quoted for the shell,
/// under the profile `appname`. A POSIX shell sets the variable for that
/// one command. PowerShell has no such form, so its line sets the
/// variable, runs the editor and removes the variable again.
fn profile_line(appname: &str, editor: &str, windows: bool) -> String {
    if windows {
        format!(
            "$env:NVIM_APPNAME = {}; {editor}; Remove-Item Env:NVIM_APPNAME",
            view_core::path::powershell_string(appname)
        )
    } else {
        format!(
            "NVIM_APPNAME={} {editor}",
            view_core::path::shell_word(appname)
        )
    }
}

/// `path` as one word of a command line a person types. Elsewhere it is
/// written as [`tilde`] writes it, its leading `~` left for a POSIX shell
/// to expand. On Windows it is written whole and quoted for PowerShell,
/// which hands a program a `~` unexpanded.
fn path_arg(path: &Path, home: Option<&Path>) -> String {
    if cfg!(windows) {
        return local_word(&path.display().to_string());
    }
    let path = tilde(path, home);
    match path.strip_prefix("~/") {
        Some(rest) => format!("~/{}", local_word(rest)),
        None if path == "~" => path,
        None => local_word(&path),
    }
}

/// The line that removes the environment variable `name` for the rest of
/// the shell a person types into: PowerShell's on Windows, a POSIX shell's
/// elsewhere.
fn unset_line(name: &str) -> String {
    if cfg!(windows) {
        format!("Remove-Item Env:{name}")
    } else {
        format!("unset {name}")
    }
}

/// The word a row prints for the layer that answered `name`: the variable
/// itself when the environment did, and `default` when no layer did.
fn layer(name: &str, source: Source) -> String {
    let variable = || {
        view_native::config::keys()
            .iter()
            .find(|key| format!("{}.{}", key.table, key.key) == name)
            .map(view_native::config::env_name)
    };
    match source {
        Source::Env => variable().unwrap_or_else(|| source.label().to_owned()),
        Source::Derived => "default".to_owned(),
        source => source.label().to_owned(),
    }
}

/// The word a row prints for the layer that answered `key`, or `this
/// session` where a `:View` command has set it since the launch.
fn answered(key: &KeyRow) -> String {
    if key.session {
        "this session".to_owned()
    } else {
        layer(&key.name, key.source)
    }
}

/// The row for key `name`, or `None` where the facts carry none.
fn key<'a>(facts: &'a Facts, name: &str) -> Option<&'a KeyRow> {
    facts.config.keys.iter().find(|row| row.name == name)
}

/// The config file, the keys a layer set (every key when `every`), and the
/// notices the resolution owes.
fn config(facts: &Facts, every: bool) -> Section {
    let home = facts.home.as_deref();
    let config = &facts.config;
    let mut rows = vec![file_row(&config.file, home)];
    if let Some(error) = &config.ai_error {
        rows.push(row(Verdict::Problem, "[ai]", "could not be read").hinted(error.clone()));
    }
    rows.extend(config.unknown.iter().map(|name| {
        row(Verdict::Problem, "unknown name", name.clone())
            .hinted("view skips this name and uses the rest of view.toml: correct or remove it")
    }));
    let listed: Vec<&KeyRow> = config
        .keys
        .iter()
        .filter(|key| {
            every || key.source != Source::Derived || key.session || key.name == MODIFIER_KEY
        })
        .collect();
    rows.extend(listed.iter().map(|key| {
        let key_row =
            row(Verdict::Ok, key.name.clone(), key_value(&key.value, home)).from(answered(key));
        if key.name == MODIFIER_KEY && !config.keyboard_known {
            key_row.seen(Seen::Predicted)
        } else {
            key_row
        }
    }));
    rows.extend(config.notices.iter().map(|notice| {
        // a notice in the shell-line shape carries no remedy of its own
        let hint = if notice.starts_with("view: ") {
            format!("{}; {NOTICE_HINT}", view_core::voice::clause(notice))
        } else {
            view_core::voice::clause(notice)
        };
        row(Verdict::Warn, "notice", "").hinted(hint)
    }));
    let folded = config.keys.len() - listed.len();
    let note = (folded > 0).then(|| {
        let (keys, are, defaults) = if folded == 1 {
            ("key", "is", "its default")
        } else {
            ("keys", "are", "their defaults")
        };
        format!("{folded} other {keys} {are} at {defaults}: view doctor config lists them")
    });
    Section {
        title: Part::Config.title().to_owned(),
        rows,
        note,
    }
}

/// A key's value as the report prints it: a path under the home folder is
/// written with `~`, as every other row writes one.
fn key_value(value: &str, home: Option<&Path>) -> String {
    let path = Path::new(value);
    if path.is_absolute() {
        tilde(path, home)
    } else {
        value.to_owned()
    }
}

/// The row saying which config file was read.
fn file_row(file: &ConfigFile, home: Option<&Path>) -> Row {
    match file {
        ConfigFile::Clean => row(Verdict::Ok, "file", "none").from("--clean"),
        ConfigFile::Unnamed => row(Verdict::Note, "file", "none")
            .hinted("this system has no place view looks for one: name one with --config"),
        ConfigFile::Absent(path) => row(
            Verdict::Ok,
            "file",
            format!("{} (not there)", tilde(path, home)),
        ),
        ConfigFile::Missing(path) => row(
            Verdict::Problem,
            "file",
            format!("{} (not there)", tilde(path, home)),
        )
        .from("--config")
        .hinted("a session refuses to start on a --config file that is not there: name a file that exists, or leave --config out"),
        ConfigFile::Read(path) => row(Verdict::Ok, "file", tilde(path, home)),
        ConfigFile::Unreadable {
            path,
            error,
            syntax,
        } => {
            let until = if *syntax { "that line is" } else { "it is" };
            row(Verdict::Problem, "file", tilde(path, home)).hinted(format!(
                "{error}. view ignores the whole file until {until} fixed"
            ))
        }
    }
}

/// The editor, its version against the pin, the `nvim` on `PATH` it is
/// not, its profile and the layout a session would attach with.
fn engine_section(facts: &Facts, engine: &EngineFacts) -> Section {
    let home = facts.home.as_deref();
    let chosen_by = match engine.chosen {
        Chosen::Bundled => "bundled".to_owned(),
        Chosen::Named(source) => layer("engine.nvim_bin", source),
        Chosen::Path => "PATH".to_owned(),
    };
    let program = tilde(&engine.program, home);
    let remote = facts.session.as_ref().and_then(|s| s.remote.as_deref());
    let mut rows = vec![match (&engine.found, remote) {
        // the far machine's paths are its own, so no `~` stands for this
        // machine's home in them
        (_, Some(host)) => row(
            Verdict::Ok,
            "editor",
            format!("{} on {host}", engine.program.display()),
        )
        .from(chosen_by),
        (Some(path), None) => row(Verdict::Ok, "editor", tilde(path, home)).from(chosen_by),
        (None, None) => missing_editor(facts, engine, &program).from(chosen_by),
    }];
    rows.extend(
        engine
            .version
            .as_ref()
            .map(|version| version_row(engine.chosen, version, &path_arg(&engine.program, home))),
    );
    if let Some(path) = engine
        .path_nvim
        .as_ref()
        .filter(|path| engine.chosen != Chosen::Path && engine.found.as_ref() != Some(*path))
    {
        rows.push(
            row(
                Verdict::Note,
                "nvim on PATH",
                format!("{}, not used", tilde(path, home)),
            )
            .hinted("to run this one:")
            .run(format!("view --nvim-bin {}", path_arg(path, home))),
        );
    }
    // a remote editor runs under the far machine's own `NVIM_APPNAME`
    // unless a layer named one, which is sent along
    if let Some(profile) = key(facts, "engine.appname")
        .filter(|profile| remote.is_none() || profile.source != Source::Derived)
    {
        rows.push(profile_row(profile, engine.inherited_appname.as_deref()));
    }
    if let Some(host) = facts.session.as_ref().and_then(|s| s.remote.as_ref()) {
        rows.push(row(Verdict::Ok, "host", host.clone()));
    }
    rows.extend(layout_row(facts));
    Section {
        title: Part::Engine.title().to_owned(),
        rows,
        note: None,
    }
}

/// The layout the running session attached with, or the one a session
/// would attach with.
fn layout_row(facts: &Facts) -> Option<Row> {
    if let Some(session) = &facts.session {
        let layout = if session.multigrid {
            "multigrid"
        } else {
            "single grid"
        };
        return Some(row(Verdict::Ok, "layout", layout));
    }
    let grid = key(facts, "engine.single_grid")?;
    let layout = if grid.value == "true" {
        "single grid"
    } else {
        "multigrid"
    };
    Some(
        row(Verdict::Ok, "layout", layout)
            .from(answered(grid))
            .seen(Seen::Predicted),
    )
}

/// The problem row for an editor that is not there, saying what to do by
/// what chose it.
fn missing_editor(facts: &Facts, engine: &EngineFacts, program: &str) -> Row {
    let pin = ENGINE_PIN.trim();
    let missing = row(Verdict::Problem, "editor", format!("{program} not found"));
    let (names, what) = if view_core::native::open::names_a_path(&engine.program) {
        ("names a file that is not there", "the path")
    } else {
        ("names no program on PATH", "the name")
    };
    match engine.chosen {
        Chosen::Named(Source::Flag) => missing
            .hinted(format!(
                "--nvim-bin {names}; correct {what}, or leave it out to run nvim from PATH:"
            ))
            .run("view doctor"),
        Chosen::Named(Source::Env) => {
            let variable = layer("engine.nvim_bin", Source::Env);
            missing
                .hinted(format!(
                    "{variable} {names}; correct {what}, or unset it to run nvim from PATH:"
                ))
                .run(unset_line(&variable))
        }
        Chosen::Named(Source::File) => {
            let file = match &facts.config.file {
                ConfigFile::Read(path) => format!(" in {}", tilde(path, facts.home.as_deref())),
                _ => String::new(),
            };
            missing.hinted(format!(
                "[engine] nvim_bin{file} {names}; correct {what}, or remove the line to run \
                 nvim from PATH"
            ))
        }
        Chosen::Bundled => missing
            .hinted(
                "the editor view ships beside itself is missing; reinstall view, or run nvim \
                 from PATH:",
            )
            .run("view --nvim-bin nvim"),
        Chosen::Path | Chosen::Named(_) => missing.hinted(format!(
            "no editor ships beside view and there is no nvim on PATH; install nvim {pin} \
             and put it on PATH, or name an editor with --nvim-bin"
        )),
    }
}

/// The row for the version the editor `chosen` picked reported, or why it
/// reported none, `program` being the editor as a word of a command line.
fn version_row(
    chosen: Chosen,
    version: &Result<super::facts::EngineVersion, StartFailure>,
    program: &str,
) -> Row {
    let pin = ENGINE_PIN.trim();
    match version {
        Ok(version) if version.to_string() == pin => row(
            Verdict::Ok,
            "version",
            format!("{version}, the version this release is tested with"),
        ),
        Ok(version) => {
            let dev = if version.prerelease {
                "a development build is a version of its own; "
            } else {
                ""
            };
            let other = |verdict: Verdict, advice: String| {
                row(verdict, "version", version.to_string()).hinted(format!("{dev}{advice}"))
            };
            match chosen {
                Chosen::Named(_) => other(
                    Verdict::Note,
                    format!("view is tested with {pin}, and this editor is the one you named"),
                ),
                Chosen::Path => other(
                    Verdict::Warn,
                    format!(
                        "view is tested with {pin}: install that version, or name an editor \
                         of it with --nvim-bin"
                    ),
                ),
                Chosen::Bundled => other(
                    Verdict::Warn,
                    format!("view ships {pin} beside itself: reinstall view to put it back"),
                ),
            }
        }
        Err(failure) if failure.refused => {
            row(Verdict::Problem, "version", "not started").hinted(failure.error.clone())
        }
        Err(failure) => {
            let value = if failure.timed_out {
                "the editor did not answer"
            } else {
                "could not be started"
            };
            row(Verdict::Problem, "version", value)
                .hinted(format!(
                    "{}; see whether it starts on its own:",
                    failure.error
                ))
                .run(local_line(&[program.to_owned(), "--version".to_owned()]))
        }
    }
}

/// The profile row: the `NVIM_APPNAME` the editor runs under and the layer
/// that set it, or the variable it is inherited from.
fn profile_row(profile: &KeyRow, inherited: Option<&str>) -> Row {
    match (profile.source, inherited) {
        (Source::Derived, Some(_)) => {
            row(Verdict::Ok, "profile", profile.value.clone()).from("NVIM_APPNAME")
        }
        (Source::Derived, None) => row(
            Verdict::Ok,
            "profile",
            format!("{} (NVIM_APPNAME is unset)", profile.value),
        ),
        (source, _) => {
            row(Verdict::Ok, "profile", profile.value.clone()).from(layer(&profile.name, source))
        }
    }
}

/// The level and where it came from, one row per capability the register
/// lists, how pictures show and the cell size.
fn terminal(terminal: &TerminalFacts) -> Section {
    // under tmux the editor's rule decides pictures from tmux's clients too
    let clients = terminal.tmux.as_ref().and_then(tmux::clients_read);
    let caps = &terminal.caps.with_tmux_clients(clients);
    let overridden = terminal.source == CapsSource::Override;
    let predicted = !overridden && terminal.asked != Asked::Answered;
    let seen = if predicted {
        Seen::Predicted
    } else {
        Seen::Observed
    };
    let level = row(
        Verdict::Ok,
        "level",
        format!("{:?}", caps.tier).to_lowercase(),
    );
    let level = match &terminal.asked {
        _ if overridden => level.from(terminal.source_label.clone()),
        Asked::NoTerminal => Row {
            verdict: Some(Verdict::Note),
            ..level
                .hinted("this run has no terminal to ask; run view doctor in the terminal you use")
        },
        Asked::Failed(error) => Row {
            verdict: Some(Verdict::Warn),
            ..level.hinted(format!("asking the terminal failed: {error}; {TIER_HINT}"))
        },
        Asked::Answered if terminal.source == CapsSource::Assumed => Row {
            verdict: Some(Verdict::Warn),
            ..level
                .from(terminal.source_label.clone())
                .hinted(format!("this terminal cannot be asked here; {TIER_HINT}"))
        },
        Asked::Answered => level.from(terminal.source_label.clone()),
    };
    let mut rows = vec![level.seen(seen)];
    let decided_by = |capability: &str| {
        terminal
            .variables
            .iter()
            .find(|(name, _)| name == capability)
            .map(|(_, variable)| variable.clone())
    };
    rows.extend(view_tui::tiers::register().iter().map(|entry| {
        let mut value = (entry.read)(caps).to_string();
        if entry.capability == "kitty_graphics" && caps.tmux.answered {
            value.push_str(", answered through tmux");
        }
        let capability = row(Verdict::Ok, entry.capability, value).seen(seen);
        match decided_by(entry.capability).filter(|_| terminal.source == CapsSource::Assumed) {
            Some(variable) => capability.from(variable),
            None => capability,
        }
    }));
    let tmux_pictures = terminal
        .tmux
        .as_ref()
        .and_then(|tmux| tmux::pictures_row(tmux, caps));
    rows.push(if caps.kitty_graphics || caps.picture_files {
        row(Verdict::Ok, "pictures and video", "pixels").seen(seen)
    } else {
        row(Verdict::Note, "pictures and video", "half blocks")
            .hinted(
                "a terminal that speaks the kitty graphics protocol shows pictures and video \
                 as pixels",
            )
            .seen(seen)
    });
    let cell = caps.cell_px.map_or_else(
        || "not reported".to_owned(),
        |(width, height)| format!("{width}x{height} pixels"),
    );
    rows.push(row(Verdict::Ok, "cell size", cell).seen(seen));
    rows.extend(terminal.tmux.as_ref().map(tmux::row_for));
    rows.extend(tmux_pictures);
    rows.extend(
        terminal
            .tmux
            .as_ref()
            .and_then(|tmux| tmux::focus_row(tmux, caps)),
    );
    Section {
        title: Part::Terminal.title().to_owned(),
        rows,
        note: None,
    }
}

/// Each native feature, on or off and which layer said so, and the line
/// that gives a feature back to the user's plugins under them.
fn features(facts: &Facts) -> Section {
    let session = facts.session.as_ref().filter(|session| session.handed_over);
    let seen = if session.is_some() {
        Seen::Observed
    } else {
        Seen::Predicted
    };
    let mut rows = Vec::new();
    for feature in registry::features() {
        let Some(key) = key(facts, &format!("native.{}", feature.id)) else {
            continue;
        };
        let mut value = if key.value == "true" { "on" } else { "off" }.to_owned();
        // the one feature whose derived answer is another key's
        if feature.id == "tabline" && key.source == Source::Derived {
            value.push_str(" (follows ui.panes)");
        }
        if let Some(taken) = session.and_then(|s| s.taken.iter().find(|t| t.feature == feature.id))
        {
            value.push_str(&took(taken));
        }
        rows.push(
            row(Verdict::Ok, feature.id, value)
                .from(answered(key))
                .seen(seen),
        );
    }
    let note = registry::features()
        .first()
        .filter(|_| !rows.is_empty())
        .map(|feature| {
            format!(
                "to give a feature back to your plugins, write native.<name> = false at the \
                 top of view.toml, above any [table] line, for example {}",
                feature.off_switch
            )
        });
    Section {
        title: Part::Features.title().to_owned(),
        rows,
        note,
    }
}

/// What `taken` took, as it follows a feature's `on`.
fn took(taken: &Takeover) -> String {
    let mut out = String::new();
    if taken.drawing {
        out.push_str(", view draws it");
    }
    if !taken.keys.is_empty() {
        out.push_str(&format!(", took your {}", taken.keys.join(", ")));
    }
    out
}

/// The commands that tell view's part in a fault from the config's and the
/// editor's, each under what it tells apart.
fn try_section(facts: &Facts) -> Section {
    let home = facts.home.as_deref();
    let suggestion = |what: &str, command: String| Row {
        verdict: None,
        ..row(Verdict::Ok, what, "").run(command)
    };
    let remote = remote_host(facts);
    let named = |chosen: Chosen| chosen == Chosen::Named(Source::Flag);
    // a far machine's paths are its own, so no `~` stands for this
    // machine's home in them
    let nvim_bin = match (far(facts), &facts.engine) {
        (Some(far), _) => named(far.chosen).then(|| local_word(&far.editor)),
        (None, Some(engine)) if remote.is_some() => {
            named(engine.chosen).then(|| local_word(&engine.program.display().to_string()))
        }
        (None, Some(engine)) => named(engine.chosen).then(|| path_arg(&engine.program, home)),
        (None, None) => None,
    };
    let flags = format!(
        "{}{}",
        far(facts).map_or("", |far| far.flags.as_str()),
        nvim_bin.map_or_else(String::new, |bin| format!(" --nvim-bin {bin}"))
    );
    // a remote session's faults are told apart on the same machine
    let on_host = |command: &str| match remote {
        Some(host) => format!("{command} --remote {}{flags}", local_word(host)),
        None => format!("{command}{flags}"),
    };
    let mut rows = vec![suggestion(
        "view without your config:",
        on_host("view --clean"),
    )];
    if let Some(found) = facts
        .engine
        .as_ref()
        .and_then(|e| e.found.as_ref())
        .filter(|_| remote.is_none())
    {
        let editor = local_line(&[path_arg(found, home)]);
        let command = match key(facts, "engine.appname") {
            Some(profile) if profile.value != "nvim" => {
                profile_line(&profile.value, &editor, cfg!(windows))
            }
            _ => editor,
        };
        rows.push(suggestion("your config without view:", command));
    }
    rows.push(suggestion(
        "if a window is drawn in the wrong place (docs/multigrid.md):",
        on_host("view --single-grid"),
    ));
    match (&facts.session, remote) {
        (Some(_), Some(_)) => rows.push(suggestion(
            WHAT_A_SHELL_CHECKS_REMOTE,
            "view doctor browser".to_owned(),
        )),
        (Some(_), None) => rows.push(suggestion(WHAT_A_SHELL_CHECKS, "view doctor".to_owned())),
        (None, _) => {}
    }
    let in_tmux = facts
        .variables
        .iter()
        .any(|variable| variable.name == "TMUX" && variable.state != State::Unset);
    if facts.session.is_some() && in_tmux {
        rows.push(suggestion(
            WHAT_TMUX_LEAVES_TO_A_SHELL,
            "view doctor terminal".to_owned(),
        ));
    }
    Section {
        title: "Try".to_owned(),
        rows,
        note: None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::PathBuf;

    use clap::Parser;
    use view_core::config::Source;
    use view_core::model::TermCaps;
    use view_core::native::registry;
    use view_tui::tiers::CapsSource;

    use super::super::facts::{
        config_facts, Adapter, AgentFacts, Asked, Chosen, ConfigFacts, ConfigFile, EngineFacts,
        EngineVersion, KeyRow, Libmpv, MediaFacts, Named, RemoteFacts, Shows, StartFailure, State,
        TerminalFacts, TmuxAnswer, TmuxClient, TmuxFacts, VariableFacts,
    };
    use super::super::render::text;
    use super::super::{Row, Seen, Verdict};
    use super::*;

    fn key(name: &str, value: &str, source: Source) -> KeyRow {
        KeyRow {
            name: name.to_owned(),
            value: value.to_owned(),
            source,
            session: false,
        }
    }

    const HOME: &str = "/home/ada";

    fn under_home(rest: &str) -> PathBuf {
        PathBuf::from(HOME).join(rest)
    }

    /// A home folder as a person on this platform has one. A key's value
    /// is shortened only when it is an absolute path, and on Windows that
    /// takes a drive letter.
    #[cfg(windows)]
    const NATIVE_HOME: &str = r"C:\Users\ada";
    #[cfg(not(windows))]
    const NATIVE_HOME: &str = HOME;

    /// `parts` under [`NATIVE_HOME`], joined with the platform's separator.
    fn under_native_home(parts: &[&str]) -> PathBuf {
        parts
            .iter()
            .fold(PathBuf::from(NATIVE_HOME), |path, part| path.join(part))
    }

    fn version(major: u64, minor: u64, patch: u64) -> EngineVersion {
        EngineVersion {
            major,
            minor,
            patch: Some(patch),
            prerelease: false,
        }
    }

    fn caps() -> TermCaps {
        TermCaps::from_probe(true, true, true)
            .with_unicode_boxes(true)
            .with_cell_px(Some((10, 20)))
    }

    /// A machine with a release bundle under the home directory, a config
    /// file setting one key and a variable setting another, in a terminal
    /// that answered and shows no pixels.
    pub(crate) fn sample() -> Facts {
        use Source::{Derived, Env, File};
        let bundled = under_home(".local/view/libexec/view/nvim");
        Facts {
            version: "0.1.0",
            home: Some(PathBuf::from(HOME)),
            config: ConfigFacts {
                file: ConfigFile::Read(under_home(".config/view/view.toml")),
                keys: vec![
                    key("ui.panes", "tiles", File),
                    key("ui.theme", "auto", Derived),
                    key("engine.nvim_bin", "bundled", Derived),
                    key("engine.appname", "nvim", Derived),
                    key("engine.single_grid", "false", Derived),
                    key("native.picker", "true", Derived),
                    key("native.tree", "false", Env),
                    key("native.statusline", "true", Derived),
                    key("native.notifications", "true", Derived),
                    key("native.palette", "true", Derived),
                    key("native.tabline", "true", Derived),
                    key(
                        "keys.desktop_modifier",
                        "super (kitty keyboard protocol)",
                        Derived,
                    ),
                    key("media.enabled", "true", Derived),
                    key("media.player", "mpv", Derived),
                    key("media.mode", "auto", Derived),
                    key("media.audio_output", "auto", Derived),
                    key("browser.enabled", "true", Derived),
                    key("browser.binary", "searched", Derived),
                    key("browser.profile", "ephemeral", Derived),
                    key("ai.enabled", "true", Derived),
                    key("ai.agent", "claude-code", Derived),
                ],
                notices: Vec::new(),
                ai_error: None,
                unknown: Vec::new(),
                keyboard_known: true,
            },
            engine: Some(EngineFacts {
                chosen: Chosen::Bundled,
                program: bundled.clone(),
                found: Some(bundled),
                version: Some(Ok(version(0, 12, 4))),
                path_nvim: Some(PathBuf::from("/usr/bin/nvim")),
                inherited_appname: None,
            }),
            terminal: TerminalFacts {
                asked: Asked::Answered,
                caps: caps(),
                source: CapsSource::Probed,
                source_label: "probed".to_owned(),
                variables: vec![("truecolor".to_owned(), "COLORTERM".to_owned())],
                tmux: None,
            },
            agent: Some(AgentFacts {
                named: Named::Id("claude-code".to_owned()),
                adapter: Some(Adapter::Pinned {
                    package: "claude-agent-acp",
                    version: "0.81.2",
                    ready: false,
                    source: Ok(view_ai::AdapterSource::Downloaded),
                }),
                program: None,
                runtime: view_ai::RuntimePresence::new(
                    Some(PathBuf::from("/usr/bin/node")),
                    Some(PathBuf::from("/usr/bin/npm")),
                ),
                unreadable: None,
            }),
            media: Some(MediaFacts {
                player: Some(PathBuf::from("/usr/bin/mpv")),
                libmpv: Libmpv::Opened { major: 2, minor: 5 },
                in_tile: true,
                sound: Some("pulse,alsa,oss,jack,sndio,sdl,openal".to_owned()),
                sound_named: false,
            }),
            browser: Some(view_native::browser::detect::Detection::Found {
                path: PathBuf::from("/usr/bin/chromium"),
                confinement: None,
            }),
            variables: vec![
                VariableFacts {
                    name: "HOME".to_owned(),
                    shows: Shows::Value,
                    everyday: true,
                    state: State::Value(HOME.to_owned()),
                },
                VariableFacts {
                    name: "TERM".to_owned(),
                    shows: Shows::Value,
                    everyday: true,
                    state: State::Value("xterm-kitty".to_owned()),
                },
                VariableFacts {
                    name: "VIEW_LOG".to_owned(),
                    shows: Shows::Value,
                    everyday: false,
                    state: State::Value(format!("{HOME}/view.log")),
                },
            ],
            remote: Some(RemoteFacts {
                client: PathBuf::from("ssh"),
                found: Some(PathBuf::from("/usr/bin/ssh")),
                far: None,
            }),
            session: None,
        }
    }

    fn with_engine(chosen: Chosen, found: Option<&str>, at: Option<EngineVersion>) -> Facts {
        let mut facts = sample();
        let program = PathBuf::from(found.unwrap_or("nvim"));
        facts.engine = Some(EngineFacts {
            chosen,
            program: program.clone(),
            found: found.map(PathBuf::from),
            version: at.map(Ok),
            path_nvim: Some(PathBuf::from("/usr/bin/nvim")),
            inherited_appname: None,
        });
        facts
    }

    pub(super) fn section<'a>(report: &'a Report, title: &str) -> &'a [Row] {
        &report
            .sections
            .iter()
            .find(|section| section.title == title)
            .unwrap_or_else(|| panic!("no {title} section in {report:#?}"))
            .rows
    }

    pub(super) fn labelled<'a>(rows: &'a [Row], label: &str) -> &'a Row {
        rows.iter()
            .find(|row| row.label == label)
            .unwrap_or_else(|| panic!("no {label} row in {rows:#?}"))
    }

    /// The config facts a clean run resolves, with every key at its
    /// default.
    fn clean_config() -> ConfigFacts {
        let cli = crate::Cli::parse_from(["view", "--clean"]);
        let resolved =
            crate::resolve_session_config(&cli, &view_native::config::ViewConfig::defaults());
        config_facts(
            ConfigFile::Clean,
            &resolved,
            Some(false),
            Ok(view_ai::AiConfig::default()),
        )
    }

    fn registry_names() -> Vec<String> {
        view_native::config::keys()
            .iter()
            .map(|key| format!("{}.{}", key.table, key.key))
            .collect()
    }

    #[test]
    fn a_path_under_home_prints_with_a_tilde_unless_home_is_the_root_or_empty() {
        let home = Path::new(HOME);
        assert_eq!(tilde(&under_home("bin/agent"), Some(home)), "~/bin/agent");
        assert_eq!(tilde(home, Some(home)), "~");
        assert_eq!(tilde(Path::new("/usr/bin/mpv"), Some(home)), "/usr/bin/mpv");
        for home in ["/", ""] {
            assert_eq!(
                tilde(Path::new("/usr/bin/mpv"), Some(Path::new(home))),
                "/usr/bin/mpv",
                "{home:?}"
            );
        }
    }

    #[test]
    fn the_config_section_lists_every_registry_key() {
        let mut facts = sample();
        facts.config = clean_config();
        let report = report(&facts, Some(Part::Config));
        let rows = section(&report, "Config");
        for name in registry_names() {
            labelled(rows, &name);
        }
        assert_eq!(report.sections.len(), 1, "{report:#?}");
        assert_eq!(report.sections[0].note, None, "{report:#?}");
    }

    #[test]
    fn a_key_naming_a_path_under_the_home_folder_writes_it_with_a_tilde() {
        let mut facts = sample();
        facts.home = Some(PathBuf::from(NATIVE_HOME));
        let bin = under_native_home(&[".cache", "nvim", "bin", "nvim"]);
        let elsewhere = "/opt/nvim/bin/nvim";
        facts.config.keys = vec![
            key("engine.nvim_bin", &bin.display().to_string(), Source::Flag),
            key("media.player", elsewhere, Source::File),
            key("ui.panes", "tiles", Source::File),
        ];
        let report = report(&facts, Some(Part::Config));
        let rows = section(&report, "Config");
        // `C:\Users\ada\.cache\nvim\bin\nvim` strips to `.cache\nvim\bin\nvim`,
        // which holds no `/`, so `after_tilde` joins it to `~` with `\`
        let expected = if cfg!(windows) {
            r"~\.cache\nvim\bin\nvim"
        } else {
            "~/.cache/nvim/bin/nvim"
        };
        assert_eq!(labelled(rows, "engine.nvim_bin").value, expected);
        assert_eq!(labelled(rows, "media.player").value, elsewhere);
        assert_eq!(labelled(rows, "ui.panes").value, "tiles");
    }

    #[test]
    fn a_key_at_its_default_is_counted_and_not_listed() {
        let mut facts = sample();
        facts.config = clean_config();
        let total = facts.config.keys.len();
        assert_eq!(total, registry_names().len());
        let report = report(&facts, None);
        let rows = section(&report, "Config");
        let keys: Vec<&Row> = rows
            .iter()
            .filter(|row| registry_names().contains(&row.label))
            .collect();
        // the modifier is listed whatever layer answered it, since its
        // derived answer is what the terminal said
        assert_eq!(
            keys.iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            ["keys.desktop_modifier"]
        );
        let note = report.sections[0].note.clone().unwrap();
        assert!(
            note.starts_with(&format!("{} other keys are at their defaults", total - 1)),
            "{note}"
        );
        assert!(note.contains("view doctor config"), "{note}");
    }

    #[test]
    fn a_key_any_layer_set_is_never_folded_into_the_count() {
        for source in [Source::Flag, Source::Env, Source::File] {
            let mut facts = sample();
            facts.config = clean_config();
            let total = facts.config.keys.len();
            let at = facts
                .config
                .keys
                .iter()
                .position(|row| row.name == "ui.theme")
                .unwrap();
            facts.config.keys[at].source = source;
            let report = report(&facts, None);
            let row = labelled(section(&report, "Config"), "ui.theme");
            assert!(row.source.is_some(), "{row:?}");
            let note = report.sections[0].note.clone().unwrap();
            assert!(
                note.starts_with(&format!("{} other keys", total - 2)),
                "{source:?}: {note}"
            );
        }
        let facts = sample();
        let report = report(&facts, None);
        let rows = section(&report, "Config");
        assert_eq!(
            labelled(rows, "native.tree").source.as_deref(),
            Some("VIEW_NATIVE_TREE")
        );
        assert_eq!(
            labelled(rows, "ui.panes").source.as_deref(),
            Some("config file")
        );
    }

    #[test]
    fn the_terminal_section_has_a_row_for_every_register_entry() {
        let report = report(&sample(), None);
        let rows = section(&report, "Terminal");
        for entry in view_tui::tiers::register() {
            let row = labelled(rows, entry.capability);
            assert_eq!(
                row.value,
                (entry.read)(&caps()).to_string(),
                "{}",
                entry.capability
            );
        }
    }

    #[test]
    fn the_features_section_names_every_feature_and_its_off_switch() {
        let report = report(&sample(), None);
        let features = report
            .sections
            .iter()
            .find(|section| section.title == "Features")
            .unwrap();
        assert_eq!(
            features.note.as_deref(),
            Some(
                "to give a feature back to your plugins, write native.<name> = false at the \
                 top of view.toml, above any [table] line, for example native.picker = false"
            )
        );
        for feature in registry::features() {
            let row = labelled(&features.rows, feature.id);
            assert_eq!(row.hint, None, "{row:?}");
            assert!(
                row.value.starts_with("on") || row.value.starts_with("off"),
                "{row:?}"
            );
        }
        assert_eq!(
            labelled(&features.rows, "tree").source.as_deref(),
            Some("VIEW_NATIVE_TREE")
        );
        assert_eq!(
            labelled(&features.rows, "tabline").value,
            "on (follows ui.panes)"
        );
    }

    #[test]
    fn a_standalone_report_marks_what_a_session_would_decide_as_predicted() {
        let report = report(&sample(), None);
        let engine = section(&report, "Engine");
        assert_eq!(labelled(engine, "layout").seen, Seen::Predicted);
        assert_eq!(labelled(engine, "editor").seen, Seen::Observed);
        assert_eq!(labelled(engine, "version").seen, Seen::Observed);
        for row in section(&report, "Features") {
            assert_eq!(row.seen, Seen::Predicted, "{row:?}");
        }
        for row in section(&report, "Terminal") {
            assert_eq!(row.seen, Seen::Observed, "{row:?}");
        }
    }

    /// [`sample`] run with no terminal on any descriptor, `COLORTERM`
    /// unset and `LANG` the one locale variable set.
    fn no_terminal() -> Facts {
        let mut facts = sample();
        facts.terminal = TerminalFacts {
            asked: Asked::NoTerminal,
            caps: TermCaps::from_probe(false, false, false).with_unicode_boxes(true),
            source: CapsSource::Assumed,
            source_label: "assumed".to_owned(),
            variables: vec![("unicode_boxes".to_owned(), "LANG".to_owned())],
            tmux: None,
        };
        facts.config.keyboard_known = false;
        facts
    }

    #[test]
    fn with_no_terminal_the_section_is_predicted_and_names_only_a_variable_that_was_set() {
        let report = report(&no_terminal(), None);
        let terminal = section(&report, "Terminal");
        for row in terminal {
            assert_eq!(row.seen, Seen::Predicted, "{row:?}");
            let source = row.source.as_deref();
            assert!(
                source.is_none() || (row.label == "unicode_boxes" && source == Some("LANG")),
                "{row:?}"
            );
        }
        let level = labelled(terminal, "level");
        assert_eq!(level.verdict, Some(Verdict::Note));
        assert_eq!(
            level.hint.as_deref(),
            Some("this run has no terminal to ask; run view doctor in the terminal you use")
        );
        let printed = text(&report);
        for never in ["no answer", "assumed", "LC_ALL", "COLORTERM"] {
            assert!(!printed.contains(never), "{never}: {printed}");
        }
    }

    #[test]
    fn a_terminal_that_could_not_be_asked_says_why() {
        let mut facts = no_terminal();
        facts.terminal.asked = Asked::Failed("Bad file descriptor (os error 9)".to_owned());
        let report = report(&facts, None);
        let level = labelled(section(&report, "Terminal"), "level");
        assert_eq!(level.verdict, Some(Verdict::Warn));
        let hint = level.hint.as_deref().unwrap();
        assert!(
            hint.starts_with("asking the terminal failed: Bad file descriptor (os error 9);"),
            "{hint}"
        );
        assert!(!hint.contains("no terminal"), "{hint}");
    }

    #[test]
    fn an_unasked_terminal_leaves_the_modifier_predicted_and_owes_no_notice() {
        let file = view_native::config::ViewConfig::from_toml_str(
            "[keys]\ndesktop_modifier = \"super\"\n",
        )
        .unwrap();
        let resolved = view_native::config::resolve_with(
            &file,
            &view_native::config::Overrides::default(),
            &|_| None,
        );
        let unasked = config_facts(
            ConfigFile::Clean,
            &resolved,
            None,
            Ok(view_ai::AiConfig::default()),
        );
        assert!(!unasked.keyboard_known);
        assert_eq!(unasked.notices, Vec::<String>::new());
        let mut facts = no_terminal();
        facts.config = unasked;
        let report = report(&facts, None);
        let modifier = labelled(section(&report, "Config"), MODIFIER_KEY);
        assert_eq!(modifier.seen, Seen::Predicted, "{modifier:?}");
        assert!(
            report.rows().all(|row| row.label != "notice"),
            "{report:#?}"
        );
        let asked = config_facts(
            ConfigFile::Clean,
            &resolved,
            Some(false),
            Ok(view_ai::AiConfig::default()),
        );
        assert!(asked.keyboard_known);
        assert_eq!(asked.notices.len(), 1, "{:?}", asked.notices);
    }

    #[test]
    fn a_path_engine_of_another_version_is_a_warning() {
        let facts = with_engine(Chosen::Path, Some("/usr/bin/nvim"), Some(version(0, 11, 5)));
        let report = report(&facts, None);
        let row = labelled(section(&report, "Engine"), "version");
        assert_eq!(row.verdict, Some(Verdict::Warn));
        assert_eq!(row.value, "v0.11.5");
        assert!(row.hint.as_deref().unwrap().contains("v0.12.4"), "{row:?}");
        assert_eq!(super::super::exit_code(&report), 0);
    }

    #[test]
    fn a_named_engine_of_another_version_is_a_note() {
        let facts = with_engine(
            Chosen::Named(Source::Flag),
            Some("/opt/nvim/bin/nvim"),
            Some(version(0, 13, 0)),
        );
        let report = report(&facts, None);
        let rows = section(&report, "Engine");
        let row = labelled(rows, "version");
        assert_eq!(row.verdict, Some(Verdict::Note));
        assert!(row.hint.as_deref().unwrap().contains("v0.12.4"), "{row:?}");
        assert_eq!(labelled(rows, "editor").source.as_deref(), Some("flag"));
        assert_eq!(
            labelled(rows, "nvim on PATH").value,
            "/usr/bin/nvim, not used"
        );
    }

    #[test]
    fn the_pinned_version_is_ok_and_says_so() {
        let report = report(&sample(), None);
        let row = labelled(section(&report, "Engine"), "version");
        assert_eq!(row.verdict, Some(Verdict::Ok));
        assert_eq!(
            row.value,
            "v0.12.4, the version this release is tested with"
        );
    }

    /// The editor row for a missing `program` that `chosen` picked.
    fn missing(chosen: Chosen, program: &str) -> Row {
        let mut facts = with_engine(chosen, None, None);
        facts.engine = facts.engine.map(|engine| EngineFacts {
            program: PathBuf::from(program),
            ..engine
        });
        let report = report(&facts, None);
        let rows = section(&report, "Engine");
        assert!(rows.iter().all(|row| row.label != "version"), "{rows:#?}");
        assert_eq!(super::super::exit_code(&report), 1);
        labelled(rows, "editor").clone()
    }

    #[test]
    fn a_missing_editor_says_what_to_do_by_what_chose_it() {
        let flag = missing(Chosen::Named(Source::Flag), "/nonexistent");
        assert_eq!(flag.verdict, Some(Verdict::Problem));
        assert_eq!(flag.value, "/nonexistent not found");
        assert_eq!(flag.source.as_deref(), Some("flag"));
        assert_eq!(
            flag.hint.as_deref(),
            Some(
                "--nvim-bin names a file that is not there; correct the path, or leave it out \
                 to run nvim from PATH:"
            )
        );
        assert_eq!(flag.command.as_deref(), Some("view doctor"));
        let bare = missing(Chosen::Named(Source::Flag), "nvim-nightly");
        assert!(
            bare.hint
                .as_deref()
                .unwrap()
                .starts_with("--nvim-bin names no program on PATH;"),
            "{bare:?}"
        );
        let env = missing(Chosen::Named(Source::Env), "/opt/nvim");
        assert!(
            env.hint
                .as_deref()
                .unwrap()
                .starts_with("VIEW_ENGINE_NVIM_BIN names a file that is not there;"),
            "{env:?}"
        );
        assert_eq!(
            env.command.as_deref(),
            Some(cfg_str(
                "unset VIEW_ENGINE_NVIM_BIN",
                "Remove-Item Env:VIEW_ENGINE_NVIM_BIN"
            ))
        );
        let file = missing(Chosen::Named(Source::File), "/opt/nvim");
        assert!(
            file.hint.as_deref().unwrap().starts_with(
                "[engine] nvim_bin in ~/.config/view/view.toml names a file that is not there;"
            ),
            "{file:?}"
        );
        assert_eq!(file.command, None);
        let bundled = missing(Chosen::Bundled, "/b/libexec/view/nvim");
        assert_eq!(bundled.command.as_deref(), Some("view --nvim-bin nvim"));
        let path = missing(Chosen::Path, "nvim");
        assert!(
            path.hint
                .as_deref()
                .unwrap()
                .contains("install nvim v0.12.4 and put it on PATH"),
            "{path:?}"
        );
        for row in [flag, bare, env, file, bundled, path] {
            let hint = row.hint.unwrap();
            assert!(!hint.contains("failed to spawn"), "{hint}");
        }
    }

    /// The version row of [`sample`] when its editor failed as `failure`.
    fn failed_start(timed_out: bool, error: &str) -> Row {
        let mut facts = sample();
        if let Some(engine) = facts.engine.as_mut() {
            engine.version = Some(Err(StartFailure {
                timed_out,
                refused: false,
                error: error.to_owned(),
            }));
        }
        let report = report(&facts, None);
        labelled(section(&report, "Engine"), "version").clone()
    }

    #[test]
    fn an_editor_that_gave_no_version_says_whether_it_timed_out_or_never_started() {
        let silent = failed_start(true, "no response to nvim_get_api_info within 5s");
        assert_eq!(silent.verdict, Some(Verdict::Problem));
        assert_eq!(silent.value, "the editor did not answer");
        let closed = failed_start(false, "the connection to the editor closed");
        assert_eq!(closed.value, "could not be started");
        assert_eq!(
            closed.hint.as_deref(),
            Some("the connection to the editor closed; see whether it starts on its own:")
        );
        assert_eq!(
            closed.command.as_deref(),
            Some(as_printed_here("~/.local/view/libexec/view/nvim --version").as_str())
        );
    }

    /// An install folder the editor cannot read is a problem the refusal
    /// itself explains, with no command to try: the editor would start on
    /// its own and fail inside.
    #[test]
    fn an_install_folder_the_editor_cannot_read_is_a_problem_named_by_the_refusal() {
        let said = "view cannot start its editor from D:\\Tools [x64]: the name holds `[`";
        let mut facts = sample();
        if let Some(engine) = facts.engine.as_mut() {
            engine.version = Some(Err(StartFailure {
                timed_out: false,
                refused: true,
                error: said.to_owned(),
            }));
        }
        let report = report(&facts, None);
        let row = labelled(section(&report, "Engine"), "version");
        assert_eq!(row.verdict, Some(Verdict::Problem));
        assert_eq!(row.value, "not started");
        assert_eq!(row.hint.as_deref(), Some(said));
        assert_eq!(row.command, None);
    }

    #[test]
    fn a_development_build_is_another_version_and_says_so() {
        let dev = EngineVersion {
            prerelease: true,
            ..version(0, 12, 4)
        };
        let facts = with_engine(Chosen::Path, Some("/usr/bin/nvim"), Some(dev));
        let report = report(&facts, None);
        let row = labelled(section(&report, "Engine"), "version");
        assert_eq!(row.verdict, Some(Verdict::Warn));
        assert_eq!(row.value, "v0.12.4-dev");
        assert!(
            row.hint
                .as_deref()
                .unwrap()
                .starts_with("a development build"),
            "{row:?}"
        );
    }

    #[test]
    fn the_profile_row_names_nvim_appname() {
        let profile = |facts: &Facts| {
            let report = report(facts, None);
            let row = labelled(section(&report, "Engine"), "profile").clone();
            (row.value, row.source)
        };
        assert_eq!(
            profile(&sample()),
            ("nvim (NVIM_APPNAME is unset)".to_owned(), None)
        );
        let mut inherited = sample();
        if let Some(engine) = inherited.engine.as_mut() {
            engine.inherited_appname = Some("work".to_owned());
        }
        let at = inherited
            .config
            .keys
            .iter()
            .position(|row| row.name == "engine.appname")
            .unwrap();
        inherited.config.keys[at].value = "work".to_owned();
        assert_eq!(
            profile(&inherited),
            ("work".to_owned(), Some("NVIM_APPNAME".to_owned()))
        );
        inherited.config.keys[at].source = Source::Flag;
        assert_eq!(
            profile(&inherited),
            ("work".to_owned(), Some("flag".to_owned()))
        );
    }

    #[test]
    fn the_nvim_on_path_note_prints_the_command_that_runs_it() {
        let report = report(&sample(), None);
        let row = labelled(section(&report, "Engine"), "nvim on PATH");
        assert_eq!(row.hint.as_deref(), Some("to run this one:"));
        assert_eq!(
            row.command.as_deref(),
            Some("view --nvim-bin /usr/bin/nvim")
        );
    }

    #[test]
    fn an_unreadable_config_file_is_a_problem_with_its_reason() {
        let mut facts = sample();
        facts.config.file = ConfigFile::Unreadable {
            path: under_home(".config/view/view.toml"),
            error: "TOML parse error at line 3, column 7: invalid string".to_owned(),
            syntax: true,
        };
        let report = report(&facts, None);
        let row = labelled(section(&report, "Config"), "file");
        assert_eq!(row.verdict, Some(Verdict::Problem));
        assert_eq!(row.value, "~/.config/view/view.toml");
        assert!(
            row.hint.as_deref().unwrap().contains("line 3, column 7"),
            "{row:?}"
        );
    }

    #[test]
    fn a_notice_is_a_warning_with_its_sentence() {
        let mut facts = sample();
        facts.config.notices = vec![
            "view: [media] mode = loud is not auto, pane or window. It answers from the \
             layer below it this session"
                .to_owned(),
        ];
        let report = report(&facts, None);
        let row = labelled(section(&report, "Config"), "notice");
        assert_eq!(row.verdict, Some(Verdict::Warn));
        assert_eq!(
            row.hint.as_deref(),
            Some(
                "[media] mode = loud is not auto, pane or window; it answers from the layer \
                 below it this session; change or remove the setting it names"
            )
        );
        let mut remedied = sample();
        remedied.config.notices = vec![
            "The pill names your tabpages this session, because [native] tabline_shows is \
             neither \"tabs\" nor \"buffers\". Set [native] tabline_shows to \"tabs\" or \
             \"buffers\"."
                .to_owned(),
        ];
        let remedied = super::report(&remedied, None);
        let row = labelled(section(&remedied, "Config"), "notice");
        assert_eq!(
            row.hint.as_deref(),
            Some(
                "the pill names your tabpages this session, because [native] tabline_shows is \
                 neither \"tabs\" nor \"buffers\"; set [native] tabline_shows to \"tabs\" or \
                 \"buffers\""
            ),
            "a notice that ends on its own remedy is given no second one"
        );
        let printed = text(&report);
        let hint_lines: Vec<&str> = printed
            .lines()
            .skip_while(|line| !line.starts_with("  warn     notice"))
            .skip(1)
            .take_while(|line| line.starts_with("         "))
            .collect();
        for line in hint_lines {
            assert!(line.chars().count() <= 80, "{line}");
        }
    }

    /// Every way a row can come out other than ok, at once.
    fn everything_wrong() -> Vec<Facts> {
        let mut config = sample();
        config.config.file = ConfigFile::Unreadable {
            path: PathBuf::from("/etc/view.toml"),
            error: "bad".to_owned(),
            syntax: false,
        };
        config.config.ai_error = Some("bad [ai]".to_owned());
        config.config.notices = vec!["view: a notice was raised".to_owned()];
        config.terminal = TerminalFacts {
            asked: Asked::Answered,
            caps: TermCaps::from_probe(false, false, false),
            source: CapsSource::Assumed,
            source_label: "assumed".to_owned(),
            variables: Vec::new(),
            tmux: Some(TmuxFacts {
                answer: TmuxAnswer::NoAnswer,
                display_clipboard: None,
                over_ssh: false,
                pane_set: true,
                own_tty: None,
            }),
        };
        let mut unasked = no_terminal();
        unasked.config.file = ConfigFile::Unnamed;
        let mut failed = no_terminal();
        failed.terminal.asked = Asked::Failed("closed".to_owned());
        let mut silent = sample();
        if let Some(engine) = silent.engine.as_mut() {
            engine.version = Some(Err(StartFailure {
                timed_out: false,
                refused: false,
                error: "closed".to_owned(),
            }));
        }
        let in_tmux = |version: &str, clipboard: &str, terminal: &str, takes_copy| {
            let mut facts = sample();
            facts.terminal.tmux = Some(TmuxFacts {
                answer: TmuxAnswer::Answered {
                    version: version.to_owned(),
                    clipboard: clipboard.to_owned(),
                    pane_tty: String::new(),
                    receiver: String::new(),
                    clients: vec![TmuxClient {
                        tty: String::new(),
                        terminal: terminal.to_owned(),
                        takes_copy: Some(takes_copy),
                        termtype: String::new(),
                        session: String::new(),
                        pictures: crate::doctor::facts::NO_PICTURES,
                    }],
                    passthrough: String::new(),
                    focus_events: "on".to_owned(),
                    session: String::new(),
                },
                display_clipboard: Some(false),
                over_ssh: false,
                pane_set: true,
                own_tty: None,
            });
            facts
        };
        vec![
            config,
            unasked,
            failed,
            silent,
            in_tmux("3.7c", "external", "xterm-256color", true),
            in_tmux("3.7c", "on", "vt100", false),
            in_tmux("3.1c", "external", "xterm-256color", true),
            in_tmux("", "on", "vt100", false),
            with_engine(Chosen::Path, None, None),
            with_engine(Chosen::Named(Source::Flag), None, None),
            with_engine(Chosen::Named(Source::Env), None, None),
            with_engine(Chosen::Named(Source::File), None, None),
            with_engine(Chosen::Bundled, None, None),
            with_engine(Chosen::Bundled, Some("/b/nvim"), Some(version(0, 1, 0))),
            with_engine(Chosen::Path, Some("/b/nvim"), Some(version(0, 1, 0))),
            with_engine(
                Chosen::Named(Source::Env),
                Some("/b/nvim"),
                Some(version(0, 1, 0)),
            ),
        ]
    }

    #[test]
    fn each_row_that_is_not_ok_carries_a_hint() {
        let mut verdicts = Vec::new();
        for facts in everything_wrong() {
            let report = report(&facts, None);
            for row in report.rows() {
                if row.verdict.is_some_and(|verdict| verdict != Verdict::Ok) {
                    verdicts.extend(row.verdict);
                    let hint = row.hint.as_deref().unwrap_or_default();
                    assert!(!hint.is_empty(), "{row:?}");
                }
                if row.hint.as_deref().is_some_and(|hint| hint.ends_with(':')) {
                    assert!(row.command.is_some(), "{row:?}");
                }
            }
        }
        for verdict in [Verdict::Note, Verdict::Warn, Verdict::Problem] {
            assert!(verdicts.contains(&verdict), "no {verdict:?} row was graded");
        }
    }

    #[test]
    fn no_ok_row_of_a_healthy_report_carries_a_hint() {
        let report = report(&sample(), None);
        for section in &report.sections {
            for row in &section.rows {
                if row.hint.is_some() {
                    assert!(
                        row.verdict.is_none_or(|verdict| verdict > Verdict::Ok),
                        "{}: {row:?}",
                        section.title
                    );
                }
            }
        }
    }

    #[test]
    fn a_config_file_that_is_not_there_says_so_beside_its_path() {
        let mut facts = sample();
        facts.config.file = ConfigFile::Absent(under_home(".config/view/view.toml"));
        let report = report(&facts, None);
        let row = labelled(section(&report, "Config"), "file");
        assert_eq!(row.value, "~/.config/view/view.toml (not there)");
        assert_eq!(row.source, None, "{row:?}");
        assert_eq!(row.hint, None, "{row:?}");
    }

    #[test]
    fn a_config_file_the_flag_names_and_is_not_there_is_a_problem() {
        let mut facts = sample();
        facts.home = Some(PathBuf::from(NATIVE_HOME));
        facts.config.file = ConfigFile::Missing(under_native_home(&["veiw.toml"]));
        let report = report(&facts, None);
        let row = labelled(section(&report, "Config"), "file");
        let expected = if cfg!(windows) {
            r"~\veiw.toml (not there)"
        } else {
            "~/veiw.toml (not there)"
        };
        assert_eq!(row.value, expected);
        assert_eq!(row.verdict, Some(Verdict::Problem));
        assert_eq!(row.source.as_deref(), Some("--config"));
    }

    #[test]
    fn every_name_view_skips_is_a_problem_row_of_its_own() {
        let mut facts = sample();
        facts.config.unknown = vec![
            "[natve] (did you mean [native]?)".to_owned(),
            "colour".to_owned(),
        ];
        let report = report(&facts, Some(Part::Config));
        let rows: Vec<&Row> = section(&report, "Config")
            .iter()
            .filter(|row| row.label == "unknown name")
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].value, "[natve] (did you mean [native]?)");
        assert!(rows.iter().all(|row| row.verdict == Some(Verdict::Problem)));
    }

    #[test]
    fn an_unparseable_config_file_says_the_whole_file_is_ignored() {
        let mut facts = sample();
        facts.config.file = ConfigFile::Unreadable {
            path: under_home(".config/view/view.toml"),
            error: "TOML parse error at line 2, column 9: invalid string".to_owned(),
            syntax: true,
        };
        let report = report(&facts, None);
        let row = labelled(section(&report, "Config"), "file");
        assert_eq!(
            row.hint.as_deref(),
            Some(
                "TOML parse error at line 2, column 9: invalid string. view ignores the \
                 whole file until that line is fixed"
            )
        );
        assert_eq!(row.source, None, "{row:?}");
    }

    #[test]
    fn a_key_at_its_derived_value_reads_default() {
        let report = report(&sample(), None);
        let rows = section(&report, "Config");
        assert_eq!(
            labelled(rows, "keys.desktop_modifier").source.as_deref(),
            Some("default")
        );
        let features = section(&report, "Features");
        assert_eq!(
            labelled(features, "picker").source.as_deref(),
            Some("default")
        );
    }

    #[test]
    fn a_section_word_prints_that_section_alone() {
        for part in Part::ALL {
            let report = report(&sample(), Some(part));
            let titles: Vec<&str> = report.sections.iter().map(|s| s.title.as_str()).collect();
            assert_eq!(titles, [part.title()], "{part:?}");
        }
    }

    /// [`sample`] as a session reports it: the editor it attached, two
    /// features that took something and two agent sessions, one of them
    /// ready.
    pub(super) fn session_sample() -> Facts {
        use super::super::facts::{AgentSession, SessionFacts, Takeover};
        use view_core::native::ai_registry::SessionState;
        let mut facts = sample();
        facts.engine = facts.engine.map(|engine| EngineFacts {
            path_nvim: None,
            ..engine
        });
        facts.agent = None;
        facts.media = None;
        facts.browser = None;
        facts.remote = None;
        facts.session = Some(SessionFacts {
            remote: None,
            ai_enabled: true,
            multigrid: true,
            handed_over: true,
            taken: vec![
                Takeover {
                    feature: "picker",
                    drawing: false,
                    keys: vec!["<leader>ff".to_owned(), "<leader>fg".to_owned()],
                },
                Takeover {
                    feature: "statusline",
                    drawing: true,
                    keys: Vec::new(),
                },
            ],
            agents: vec![
                AgentSession {
                    number: 1,
                    state: SessionState::Active,
                    protocol: Some(1),
                    pending_edits: 2,
                },
                AgentSession {
                    number: 2,
                    state: SessionState::Trusted,
                    protocol: None,
                    pending_edits: 0,
                },
            ],
        });
        facts
    }

    #[test]
    fn the_live_report_marks_takeovers_and_the_session_as_observed() {
        let report = report(&session_sample(), None);
        let features = section(&report, "Features");
        for row in features {
            assert_eq!(row.seen, Seen::Observed, "{row:?}");
        }
        assert_eq!(
            labelled(features, "picker").value,
            "on, took your <leader>ff, <leader>fg"
        );
        assert_eq!(labelled(features, "statusline").value, "on, view draws it");
        assert_eq!(labelled(features, "palette").value, "on");
        let engine = section(&report, "Engine");
        let layout = labelled(engine, "layout");
        assert_eq!(
            (layout.value.as_str(), layout.seen),
            ("multigrid", Seen::Observed)
        );
        for row in section(&report, "Terminal") {
            assert_eq!(row.seen, Seen::Observed, "{row:?}");
        }
        let ai = section(&report, "AI");
        assert_eq!(
            labelled(ai, "session 1").value,
            "running, agreed ACP version 1, 2 edits wait for review"
        );
        assert_eq!(labelled(ai, "session 2").value, "not started");
        assert!(ai.iter().all(|row| row.seen == Seen::Observed), "{ai:?}");
        assert!(
            report
                .sections
                .iter()
                .all(|s| s.title != "Media" && s.title != "Browser"),
            "{report:#?}"
        );
        let shell = labelled(section(&report, "Try"), WHAT_A_SHELL_CHECKS);
        assert_eq!(shell.command.as_deref(), Some("view doctor"));

        let mut early = session_sample();
        if let Some(session) = early.session.as_mut() {
            session.handed_over = false;
        }
        let report = super::report(&early, None);
        for row in section(&report, "Features") {
            assert_eq!(row.seen, Seen::Predicted, "{row:?}");
        }
    }

    #[test]
    fn a_remote_session_reports_its_host_and_that_the_agent_is_off() {
        let mut facts = session_sample();
        if let Some(session) = facts.session.as_mut() {
            session.remote = Some("ada@mbp".to_owned());
        }
        facts.engine = facts.engine.map(|engine| EngineFacts {
            chosen: Chosen::Path,
            program: PathBuf::from("nvim"),
            found: Some(PathBuf::from("nvim")),
            inherited_appname: Some("work".to_owned()),
            ..engine
        });
        let report = report(&facts, None);
        let engine = section(&report, "Engine");
        let editor = labelled(engine, "editor");
        assert_eq!(
            (editor.value.as_str(), editor.source.as_deref()),
            ("nvim on ada@mbp", Some("PATH"))
        );
        assert!(
            engine.iter().all(|row| row.label != "profile"),
            "this machine's NVIM_APPNAME does not reach the far editor: {engine:?}"
        );
        let commands: Vec<&str> = section(&report, "Try")
            .iter()
            .filter_map(|row| row.command.as_deref())
            .collect();
        assert_eq!(
            commands,
            [
                "view --clean --remote ada@mbp",
                "view --single-grid --remote ada@mbp",
                "view doctor browser"
            ]
        );
        let host = labelled(section(&report, "Engine"), "host");
        assert_eq!(
            (host.value.as_str(), host.seen),
            ("ada@mbp", Seen::Observed)
        );
        let ai = section(&report, "AI");
        let agent = labelled(ai, "agent");
        assert_eq!(
            (agent.value.as_str(), agent.verdict),
            (
                "off in a remote session: the files are on ada@mbp",
                Some(Verdict::Ok)
            )
        );
        assert!(
            ai.iter().all(|row| !row.label.starts_with("session")),
            "{ai:?}"
        );
        assert!(
            section(&report, "Try")
                .iter()
                .all(|row| row.label != "your config without view:"),
            "the editor on this machine is not the one the session runs"
        );
    }

    /// A local editor named with --nvim-bin stays on every Try line, and
    /// every path a printed command carries is one word of the shell a
    /// person types into: keeping its `~` for a POSIX shell, and whole for
    /// PowerShell, which expands no `~` in a program's argument.
    #[test]
    fn the_try_lines_keep_a_named_editor_and_quote_every_path() {
        let mut facts = sample();
        let editor = under_home("my bin/nvim");
        let quoted = if cfg!(windows) {
            format!("'{}'", editor.display())
        } else {
            "~/'my bin/nvim'".to_owned()
        };
        let run = if cfg!(windows) {
            format!("& {quoted}")
        } else {
            quoted.clone()
        };
        facts.engine = facts.engine.map(|engine| EngineFacts {
            chosen: Chosen::Named(Source::Flag),
            program: editor.clone(),
            found: Some(editor),
            ..engine
        });
        let commands: Vec<String> = section(&report(&facts, None), "Try")
            .iter()
            .filter_map(|row| row.command.clone())
            .collect();
        assert_eq!(
            commands,
            [
                format!("view --clean --nvim-bin {quoted}"),
                run,
                format!("view --single-grid --nvim-bin {quoted}")
            ]
        );
        let home = Some(Path::new(HOME));
        assert_eq!(path_arg(Path::new(HOME), home), cfg_str("~", HOME));
        assert_eq!(path_arg(Path::new("/opt/a;b"), home), "'/opt/a;b'");
    }

    /// The profile line quotes the name on both shells' terms, and the
    /// PowerShell one, which cannot set a variable for one command alone,
    /// removes it once the editor has left.
    #[test]
    fn the_profile_line_quotes_the_name_and_leaves_no_variable_behind() {
        let editor = r"C:\tools\nvim.exe";
        assert_eq!(
            profile_line("lazyvim", editor, true),
            r"$env:NVIM_APPNAME = 'lazyvim'; C:\tools\nvim.exe; Remove-Item Env:NVIM_APPNAME"
        );
        assert_eq!(
            profile_line("it's", editor, true),
            r"$env:NVIM_APPNAME = 'it''s'; C:\tools\nvim.exe; Remove-Item Env:NVIM_APPNAME"
        );
        assert_eq!(
            profile_line("lazyvim", "~/bin/nvim", false),
            "NVIM_APPNAME=lazyvim ~/bin/nvim"
        );
        assert_eq!(
            profile_line("it's", "~/bin/nvim", false),
            r"NVIM_APPNAME='it'\''s' ~/bin/nvim"
        );
    }

    /// The Try section prints the profile line for a profile that is not
    /// the default one, in the shell a person types into here.
    #[test]
    fn a_named_profile_reaches_the_line_that_runs_the_editor_alone() {
        let mut facts = sample();
        for row in &mut facts.config.keys {
            if row.name == "engine.appname" {
                row.value = "lazyvim".to_owned();
            }
        }
        let commands: Vec<String> = section(&report(&facts, None), "Try")
            .iter()
            .filter(|row| row.label == "your config without view:")
            .filter_map(|row| row.command.clone())
            .collect();
        let editor = facts.engine.as_ref().and_then(|e| e.found.clone()).unwrap();
        let home = Some(Path::new(HOME));
        assert_eq!(
            commands,
            [profile_line(
                "lazyvim",
                &path_arg(&editor, home),
                cfg!(windows)
            )]
        );
        assert!(commands[0].contains(cfg_str("=lazyvim ", "= 'lazyvim'; ")));
    }

    /// A Windows path below the home directory is written with `\` after
    /// the `~`, a file in the home directory itself included.
    #[test]
    fn a_path_under_the_home_keeps_one_separator_throughout() {
        assert_eq!(after_tilde("nvim.exe", true), r"~\nvim.exe");
        assert_eq!(after_tilde(r"AppData\Local", true), r"~\AppData\Local");
        assert_eq!(after_tilde("a/b", true), "~/a/b");
        assert_eq!(after_tilde("nvim", false), "~/nvim");
        assert_eq!(after_tilde(r"odd\name", false), r"~/odd\name");
    }

    /// `text`, written for a POSIX shell, as the report prints it here: on
    /// Windows a command names the bundled editor by its whole path, since
    /// PowerShell hands a program a `~` unexpanded, and a file in the home
    /// directory itself is written `~\view.log`.
    fn as_printed_here(text: &str) -> String {
        let bundled = "~/.local/view/libexec/view/nvim";
        if cfg!(windows) {
            let whole = under_home(".local/view/libexec/view/nvim");
            text.replace(
                &format!("    {bundled}\n"),
                &format!("    {}\n", whole.display()),
            )
            .replace(
                &format!("{bundled} --version"),
                &format!("{} --version", whole.display()),
            )
            .replace("~/view.log", r"~\view.log")
        } else {
            text.to_owned()
        }
    }

    /// `unix` where this test runs on unix, `windows` where it runs on
    /// Windows.
    fn cfg_str<'a>(unix: &'a str, windows: &'a str) -> &'a str {
        if cfg!(windows) {
            windows
        } else {
            unix
        }
    }

    #[test]
    fn a_live_report_for_fixed_facts_prints_as_pinned() {
        assert_eq!(
            text(&report(&session_sample(), None)),
            as_printed_here(SESSION_SAMPLE)
        );
    }

    #[test]
    fn a_report_for_fixed_facts_prints_as_pinned() {
        let printed = text(&report(&sample(), None));
        assert_eq!(printed, as_printed_here(SAMPLE));
        // the example in the features note is a line a person writes, so it
        // stands whole on a line of its own
        assert!(
            printed
                .lines()
                .any(|line| line.trim() == "native.picker = false"),
            "{printed}"
        );
        let mut clean = sample();
        clean.config.file = ConfigFile::Clean;
        let report = report(&clean, Some(Part::Config));
        let file = labelled(section(&report, "Config"), "file");
        assert_eq!(
            (file.value.as_str(), file.source.as_deref()),
            ("none", Some("--clean"))
        );
    }

    /// [`session_sample`] as it prints.
    const SESSION_SAMPLE: &str = r#"view 0.1.0 doctor

Config
  ok       file                   ~/.config/view/view.toml
  ok       ui.panes               tiles                            config file
  ok       native.tree            false                            VIEW_NATIVE_TREE
  ok       keys.desktop_modifier  super (kitty keyboard protocol)  default
           18 other keys are at their defaults: view doctor config lists them

Engine
  ok       editor   ~/.local/view/libexec/view/nvim  bundled
  ok       version  v0.12.4, the version this release is tested with
  ok       profile  nvim (NVIM_APPNAME is unset)
  ok       layout   multigrid

Terminal
  ok       level               full  probed
  ok       sync                true
  ok       truecolor           true
  ok       kitty_kbd           true
  ok       unicode_boxes       true
  ok       kitty_graphics      false
  ok       picture_files       false
  note     pictures and video  half blocks
           a terminal that speaks the kitty graphics protocol shows pictures and
           video as pixels
  ok       cell size           10x20 pixels

Features
  ok       picker         on, took your <leader>ff, <leader>fg  default
  ok       tree           off                                   VIEW_NATIVE_TREE
  ok       statusline     on, view draws it                     default
  ok       notifications  on                                    default
  ok       palette        on                                    default
  ok       tabline        on (follows ui.panes)                 default
           to give a feature back to your plugins, write native.<name> = false
           at the top of view.toml, above any [table] line, for example
           native.picker = false

AI
  ok       agent      claude-code  default
  ok       session 1  running, agreed ACP version 1, 2 edits wait for review
  ok       session 2  not started
  ok       protocol   view speaks ACP version 1

Variables
  ok       VIEW_LOG  ~/view.log
           view doctor variables lists every variable view reads

Try
  view without your config:
    view --clean
  your config without view:
    ~/.local/view/libexec/view/nvim
  if a window is drawn in the wrong place (docs/multigrid.md):
    view --single-grid
  the player, the browser and the agent's adapter, checked from a shell:
    view doctor

0 warnings, 0 problems
"#;

    /// [`sample`] as it prints.
    const SAMPLE: &str = r#"view 0.1.0 doctor

Config
  ok       file                   ~/.config/view/view.toml
  ok       ui.panes               tiles                            config file
  ok       native.tree            false                            VIEW_NATIVE_TREE
  ok       keys.desktop_modifier  super (kitty keyboard protocol)  default
           18 other keys are at their defaults: view doctor config lists them

Engine
  ok       editor        ~/.local/view/libexec/view/nvim  bundled
  ok       version       v0.12.4, the version this release is tested with
  note     nvim on PATH  /usr/bin/nvim, not used
           to run this one:
             view --nvim-bin /usr/bin/nvim
  ok       profile       nvim (NVIM_APPNAME is unset)
  ok       layout        multigrid                        default  predicted

Terminal
  ok       level               full  probed
  ok       sync                true
  ok       truecolor           true
  ok       kitty_kbd           true
  ok       unicode_boxes       true
  ok       kitty_graphics      false
  ok       picture_files       false
  note     pictures and video  half blocks
           a terminal that speaks the kitty graphics protocol shows pictures and
           video as pixels
  ok       cell size           10x20 pixels

Features
  ok       picker         on                     default           predicted
  ok       tree           off                    VIEW_NATIVE_TREE  predicted
  ok       statusline     on                     default           predicted
  ok       notifications  on                     default           predicted
  ok       palette        on                     default           predicted
  ok       tabline        on (follows ui.panes)  default           predicted
           to give a feature back to your plugins, write native.<name> = false
           at the top of view.toml, above any [table] line, for example
           native.picker = false

AI
  ok       agent     claude-code  default
  note     adapter   claude-agent-acp 0.81.2, fetched on first use
           the first time the agent panel opens (<leader>ai or :View ai toggle),
           view downloads the adapter and installs its packages with npm
  ok       node      /usr/bin/node
  ok       npm       /usr/bin/npm
  ok       protocol  view speaks ACP version 1

Media
  ok       player    /usr/bin/mpv                          default
  ok       libmpv    client API 2.5
  ok       plays in  a tile                                default  predicted
  ok       video     half blocks                                    predicted
  note     sound     pulse,alsa,oss,jack,sndio,sdl,openal  default
           no PipeWire server is running, so the player tries these outputs in
           order; if you hear nothing, name yours in view.toml:
             [media] audio_output = "pulse"

Browser
  ok       browser  /usr/bin/chromium  default
  ok       page     half blocks        predicted
  ok       profile  ephemeral          default

Remote
  ok       ssh  /usr/bin/ssh

Variables
  ok       VIEW_LOG  ~/view.log
           view doctor variables lists every variable view reads

Try
  view without your config:
    view --clean
  your config without view:
    ~/.local/view/libexec/view/nvim
  if a window is drawn in the wrong place (docs/multigrid.md):
    view --single-grid

0 warnings, 0 problems
"#;
}
