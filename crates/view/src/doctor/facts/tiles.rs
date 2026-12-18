//! What `view doctor` asks about the agent, the media player and the
//! browser, each through the function the tile or the session decides the
//! same thing with, on inputs a test can hand it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use view_ai::{AdapterSource, AgentSpec, ProvisionError, RuntimePresence};
use view_native::browser::detect::Detection;
use view_native::config::ResolvedConfig;

/// What a fact is asked of: the environment, the home directory and the
/// user this process runs as, and where a system-wide PipeWire server
/// listens.
pub(crate) struct Machine<'a> {
    /// The environment, read one variable at a time.
    pub(crate) var: &'a dyn Fn(&str) -> Option<OsString>,
    /// The home directory.
    pub(crate) home: Option<PathBuf>,
    /// Whether this process runs as root.
    pub(crate) root: bool,
    /// The folder a system-wide PipeWire server puts its socket in.
    pub(crate) pipewire: &'a Path,
    /// The folder macOS installs applications in for every user.
    pub(crate) applications: &'a Path,
}

impl Machine<'_> {
    /// The program `program` names, found the way a spawn finds it, or
    /// `None`.
    pub(crate) fn locate(&self, program: &Path) -> Option<PathBuf> {
        let path_var = (self.var)("PATH");
        let path_ext = (self.var)("PATHEXT");
        crate::on_path::locate(program, path_var.as_deref(), path_ext.as_deref())
    }
}

/// The agent the `[ai]` table names, kept only as far as a report may
/// print it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Named {
    /// An adapter id that is a plain word.
    Id(String),
    /// A value written where an id goes that is no plain word. It can be a
    /// command line or a credential, so it is not kept.
    Unprintable,
    /// A command line: its program and how many arguments follow it. The
    /// arguments can carry a credential, so they are not kept.
    CommandLine {
        /// The program.
        program: String,
        /// How many arguments follow it.
        arguments: usize,
    },
}

/// The longest id a report prints.
const LONGEST_ID: usize = 64;

impl Named {
    /// What a report may keep of `spec`.
    pub(crate) fn of(spec: &AgentSpec) -> Self {
        match spec {
            AgentSpec::Id(id)
                if !id.is_empty()
                    && id.len() <= LONGEST_ID
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) =>
            {
                Self::Id(id.clone())
            }
            AgentSpec::Id(_) => Self::Unprintable,
            AgentSpec::Command(argv) => Self::CommandLine {
                program: argv.first().cloned().unwrap_or_default(),
                arguments: argv.len().saturating_sub(1),
            },
        }
    }

    /// The agent as a report prints it: an id, or a command line's program
    /// and the count of its arguments.
    pub(crate) fn shown(&self) -> String {
        match self {
            Self::Id(id) => id.clone(),
            Self::Unprintable => "a value that is no agent name".to_owned(),
            Self::CommandLine {
                program,
                arguments: 0,
            } => program.clone(),
            Self::CommandLine {
                program,
                arguments: 1,
            } => format!("{program} (and 1 argument)"),
            Self::CommandLine { program, arguments } => {
                format!("{program} (and {arguments} arguments)")
            }
        }
    }
}

/// `url` as a report prints it: without the user and password before its
/// host, its query and its fragment, any of which can carry a credential.
/// A value with no `://` is printed whole when it is a plain word such as
/// `about:blank`, and as `set` otherwise.
pub(crate) fn printable_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        let plain = url
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.'));
        return if plain {
            url.to_owned()
        } else {
            "set".to_owned()
        };
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(end);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let path = after.split(['?', '#']).next().unwrap_or_default();
    let mut shown = format!("{scheme}://{host}{path}");
    if authority.contains('@') || path.len() < after.len() {
        shown.push_str(" (credentials and query left out)");
    }
    shown
}

/// `notice` as a report prints it: each word holding a URL or an address
/// with a user in it is printed as [`printable_url`] prints it, since a
/// notice quotes the value it could not use.
pub(crate) fn printable_notice(notice: &str) -> String {
    notice
        .split(' ')
        .map(|word| {
            let inner = word.trim_matches(|c| matches!(c, '"' | '\''));
            if inner.contains("://") || inner.contains('@') {
                word.replace(inner, &printable_url(inner))
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The adapter an agent named by id runs through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Adapter {
    /// This build has no adapter by that id.
    Unknown,
    /// This build pins the adapter.
    Pinned {
        /// The npm package the adapter is.
        package: &'static str,
        /// The pinned version of that package.
        version: &'static str,
        /// Whether it is already downloaded and installed on this machine.
        ready: bool,
        /// Where a session would take its tarball from, or why that could
        /// not be told.
        source: Result<AdapterSource, SourceFailure>,
    },
}

/// Why the doctor could not tell where a pinned adapter comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SourceFailure {
    /// The tarball bundled with this install is refused.
    Refused {
        /// The bundled tarball.
        path: PathBuf,
        /// What is wrong with it, without its contents.
        reason: String,
    },
    /// No cache folder can be found to unpack the adapter into.
    NoCacheFolder,
    /// Anything else, in provisioning's own words.
    Other(String),
}

impl SourceFailure {
    /// The failure `err` is.
    fn of(err: ProvisionError) -> Self {
        match err {
            ProvisionError::BundledRefused { path, reason } => Self::Refused { path, reason },
            ProvisionError::NoCacheDir => Self::NoCacheFolder,
            other => Self::Other(other.to_string()),
        }
    }
}

/// The agent the `[ai]` table names and what it needs to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentFacts {
    /// The agent, by adapter id or as a command line.
    pub(crate) named: Named,
    /// The adapter of an agent named by id, or `None` for a command line.
    pub(crate) adapter: Option<Adapter>,
    /// The file a command line's program resolves to, or `None` where none
    /// is found or the agent is named by id.
    pub(crate) program: Option<PathBuf>,
    /// Where `node` and `npm` are.
    pub(crate) runtime: RuntimePresence,
    /// Why `[ai]` could not be read, where it could not. A session then
    /// runs the default agent.
    pub(crate) unreadable: Option<String>,
}

/// The agent `spec` names on `machine`: its adapter, read without
/// downloading or installing anything, or its command's program, and where
/// `node` and `npm` are. `unreadable` is why `[ai]` could not be read.
pub(crate) fn agent(machine: &Machine, spec: &AgentSpec, unreadable: Option<String>) -> AgentFacts {
    let (adapter, program) = match spec {
        AgentSpec::Id(id) => {
            let adapter = match (view_ai::pinned_package(id), view_ai::pinned_version(id)) {
                (Some(package), Some(version)) => Adapter::Pinned {
                    package,
                    version,
                    ready: view_ai::adapter_is_ready(id),
                    source: view_ai::adapter_source(
                        id,
                        crate::ai_worker::bundled_adapters().as_deref(),
                    )
                    .map_err(SourceFailure::of),
                },
                _ => Adapter::Unknown,
            };
            (Some(adapter), None)
        }
        AgentSpec::Command(argv) => (
            None,
            argv.first().and_then(|p| machine.locate(Path::new(p))),
        ),
    };
    AgentFacts {
        named: Named::of(spec),
        adapter,
        program,
        runtime: view_ai::runtime_presence(),
        unreadable,
    }
}

/// libmpv, the library the in-pane player is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Libmpv {
    /// Not on this host.
    Absent,
    /// Opened, speaking this client API version.
    Opened {
        /// The major component.
        major: u64,
        /// The minor component.
        minor: u64,
    },
    /// On this host and could not be opened, with the loader's reason.
    Unopenable(String),
}

impl Libmpv {
    /// libmpv on this host: looked for the way a session looks for it, and
    /// opened the way the tile's first run opens it.
    pub(crate) fn on_this_host() -> Self {
        if !crate::media::pane::installed() {
            return Self::Absent;
        }
        match crate::media::pane::library_api_version() {
            Ok((major, minor)) => Self::Opened { major, minor },
            Err(why) => Self::Unopenable(why),
        }
    }
}

/// The media player and what it would play through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MediaFacts {
    /// The file `[media] player` resolves to, or `None` where a start would
    /// find no program.
    pub(crate) player: Option<PathBuf>,
    /// libmpv.
    pub(crate) libmpv: Libmpv,
    /// Whether media a session opens ends up playing in a tile.
    pub(crate) in_tile: bool,
    /// The sound outputs the player is told to try, or `None` for the
    /// player's own order.
    pub(crate) sound: Option<String>,
    /// Whether `[media] audio_output` names the outputs, where `auto` leaves
    /// them to view.
    pub(crate) sound_named: bool,
}

/// The player `resolved` names on `machine`, found the way a start finds
/// it, where media ends up playing with `libmpv`, and the sound outputs
/// the player would try.
pub(crate) fn media(machine: &Machine, resolved: &ResolvedConfig, libmpv: Libmpv) -> MediaFacts {
    let named = Path::new(&resolved.media.player);
    let path_var = (machine.var)("PATH");
    let path_ext = (machine.var)("PATHEXT");
    let missing = crate::media::player_missing(named, path_var.as_deref(), path_ext.as_deref());
    let player = (!missing).then(|| machine.locate(named).unwrap_or_else(|| named.to_path_buf()));
    // a library that is there and cannot be opened turns the tile off for
    // the session once its first run says so
    let opened = matches!(libmpv, Libmpv::Opened { .. });
    let outputs = resolved.media.named_audio_output();
    MediaFacts {
        player,
        in_tile: resolved.media.mode.plays_in_tile(opened, named),
        libmpv,
        sound: crate::media::pane::audio_outputs(&[], outputs, machine.var, machine.pipewire),
        sound_named: outputs.is_some(),
    }
}

/// The browser the tile would drive on `machine` with `resolved`'s
/// `[browser] binary`.
pub(crate) fn browser(machine: &Machine, resolved: &ResolvedConfig) -> Detection {
    let path_var = (machine.var)("PATH");
    crate::browser::detection_in(
        resolved.browser.binary.as_deref().map(Path::new),
        path_var.as_deref(),
        machine.applications,
        machine.home.as_deref(),
        machine.root,
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::collections::HashMap;

    use view_core::native::open::MediaMode;
    use view_native::config::{resolve_with, Overrides, ViewConfig};
    use view_test_support::ScratchDir;

    use super::*;

    /// The committed folder of programs tests find on a `PATH`.
    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-fixtures")
    }

    /// The config a file holding `toml` resolves to, with no flag and no
    /// variable set.
    fn resolved(toml: &str) -> ResolvedConfig {
        let file = ViewConfig::from_toml_str(toml).unwrap();
        resolve_with(&file, &Overrides::default(), &|_| None)
    }

    /// A machine whose environment is `vars` and nothing else, whose
    /// system folders (PipeWire's, the applications) are all `nowhere`.
    fn machine<'a>(
        var: &'a dyn Fn(&str) -> Option<OsString>,
        root: bool,
        nowhere: &'a Path,
    ) -> Machine<'a> {
        Machine {
            var,
            home: Some(PathBuf::from("/home/ada")),
            root,
            pipewire: nowhere,
            applications: nowhere,
        }
    }

    fn environment(vars: &[(&str, &Path)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.as_os_str().to_owned()))
            .collect();
        move |name| vars.get(name).cloned()
    }

    #[test]
    fn a_source_failure_keeps_which_failure_it_was() {
        let path = PathBuf::from("/opt/view/libexec/view/adapters/a.tgz");
        assert_eq!(
            SourceFailure::of(ProvisionError::BundledRefused {
                path: path.clone(),
                reason: "could not be read".to_owned(),
            }),
            SourceFailure::Refused {
                path,
                reason: "could not be read".to_owned(),
            }
        );
        assert_eq!(
            SourceFailure::of(ProvisionError::NoCacheDir),
            SourceFailure::NoCacheFolder
        );
        let unknown = ProvisionError::UnknownAdapter {
            id: "gemini".to_owned(),
        };
        let words = unknown.to_string();
        assert_eq!(SourceFailure::of(unknown), SourceFailure::Other(words));
    }

    #[test]
    fn the_doctor_finds_the_player_the_way_a_start_does() {
        let empty = ScratchDir::new("doctor-player-path").unwrap();
        let fixtures = fixtures();
        let stand_in = fixtures.join("fake-mpv");
        let cases: [(&str, &Path, bool); 4] = [
            ("fake-mpv", &fixtures, true),
            ("fake-mpv", empty.path(), false),
            (stand_in.to_str().unwrap(), empty.path(), true),
            ("/nonexistent/mpv", &fixtures, false),
        ];
        let nowhere = empty.path().join("pipewire");
        for (player, path, found) in cases {
            let var = environment(&[("PATH", path)]);
            let machine = machine(&var, false, &nowhere);
            let facts = media(
                &machine,
                &resolved(&format!("[media]\nplayer = {player:?}\n")),
                Libmpv::Absent,
            );
            let missing =
                crate::media::player_missing(Path::new(player), Some(path.as_os_str()), None);
            assert_eq!(facts.player.is_none(), missing, "{player} on {path:?}");
            assert_eq!(facts.player.is_some(), found, "{player} on {path:?}");
            if found {
                assert_eq!(
                    facts.player.as_deref(),
                    Some(stand_in.as_path()),
                    "{player}"
                );
            }
        }
    }

    #[test]
    fn media_plays_in_a_tile_only_with_a_library_that_opens() {
        let empty = ScratchDir::new("doctor-in-tile").unwrap();
        let var = environment(&[("PATH", empty.path())]);
        let nowhere = empty.path().join("pipewire");
        let machine = machine(&var, false, &nowhere);
        for mode in ["auto", "pane", "handoff"] {
            for player in ["mpv", "vlc"] {
                for libmpv in [
                    Libmpv::Absent,
                    Libmpv::Opened { major: 2, minor: 5 },
                    Libmpv::Unopenable("bad ELF".to_owned()),
                ] {
                    let config =
                        resolved(&format!("[media]\nmode = {mode:?}\nplayer = {player:?}\n"));
                    // a session starts from the file check and turns the tile
                    // off when the first run cannot open the library
                    let session_ends_with = matches!(libmpv, Libmpv::Opened { .. });
                    let expected: MediaMode = config.media.mode;
                    let facts = media(&machine, &config, libmpv.clone());
                    assert_eq!(
                        facts.in_tile,
                        expected.plays_in_tile(session_ends_with, Path::new(player)),
                        "{mode} {player} {libmpv:?}"
                    );
                    if !matches!(libmpv, Libmpv::Opened { .. }) {
                        assert!(!facts.in_tile, "{mode} {player} {libmpv:?}");
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_doctor_tries_the_sound_outputs_a_run_tries() {
        let runtime = ScratchDir::for_sockets("doctor-sound").unwrap();
        let nowhere = runtime.path().join("system");
        let silent = environment(&[]);
        let answered = environment(&[("XDG_RUNTIME_DIR", runtime.path())]);
        let _server =
            std::os::unix::net::UnixListener::bind(runtime.path().join("pipewire-0")).unwrap();
        type Lookup<'a> = &'a dyn Fn(&str) -> Option<OsString>;
        let cases: [(Lookup, &str, bool); 4] = [
            (&silent, "auto", false),
            (&answered, "auto", false),
            (&silent, "alsa", true),
            (&answered, "alsa", true),
        ];
        for (var, written, named) in cases {
            let machine = machine(var, false, &nowhere);
            let config = resolved(&format!("[media]\naudio_output = {written:?}\n"));
            let facts = media(&machine, &config, Libmpv::Absent);
            assert_eq!(
                facts.sound,
                crate::media::pane::audio_outputs(
                    &[],
                    config.media.named_audio_output(),
                    var,
                    &nowhere
                ),
                "{written}"
            );
            assert_eq!(facts.sound_named, named, "{written}");
        }
        if cfg!(not(target_os = "macos")) {
            let quiet = machine(&silent, false, &nowhere);
            let facts = media(&quiet, &resolved(""), Libmpv::Absent);
            assert!(facts
                .sound
                .is_some_and(|outputs| outputs.starts_with("pulse")));
            let served = machine(&answered, false, &nowhere);
            assert_eq!(media(&served, &resolved(""), Libmpv::Absent).sound, None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_tile_and_the_doctor_ask_for_the_browser_the_same_way() {
        let empty = ScratchDir::new("doctor-browser").unwrap();
        let nowhere = empty.path().join("pipewire");
        let stand_in = fixtures().join("fake-mpv");
        let stand_in = stand_in.to_str().unwrap();
        let cases: [(String, bool, bool); 4] = [
            (format!("[browser]\nbinary = {stand_in:?}\n"), false, true),
            (
                "[browser]\nbinary = \"/nonexistent/chromium\"\n".to_owned(),
                false,
                false,
            ),
            (String::new(), false, false),
            (format!("[browser]\nbinary = {stand_in:?}\n"), true, false),
        ];
        let var = environment(&[("PATH", empty.path())]);
        for (toml, root, found) in cases {
            let config = resolved(&toml);
            let machine = machine(&var, root, &nowhere);
            let doctor = browser(&machine, &config);
            let tile = crate::browser::detection_in(
                config.browser.binary.as_deref().map(Path::new),
                Some(empty.path().as_os_str()),
                machine.applications,
                machine.home.as_deref(),
                root,
            );
            assert_eq!(doctor, tile, "{toml} root {root}");
            assert_eq!(
                matches!(doctor, Detection::Found { .. }),
                found,
                "{toml} root {root}: {doctor:?}"
            );
            if !found {
                assert_eq!(
                    crate::browser::unavailable_notice(&doctor),
                    crate::browser::unavailable_notice(&tile)
                );
            }
        }
    }

    #[test]
    fn a_command_line_is_kept_as_its_program_and_a_count() {
        let spec = AgentSpec::Command(vec![
            "my-agent".to_owned(),
            "--api-key".to_owned(),
            "sk-SECRET".to_owned(),
        ]);
        let named = Named::of(&spec);
        assert_eq!(
            named,
            Named::CommandLine {
                program: "my-agent".to_owned(),
                arguments: 2
            }
        );
        assert_eq!(named.shown(), "my-agent (and 2 arguments)");
        assert_eq!(
            Named::of(&AgentSpec::Id("claude-code".to_owned())),
            Named::Id("claude-code".to_owned())
        );
        for written in ["my-agent --token sk-SECRET", "[\"x\",\"sk-SECRET\"]", ""] {
            assert_eq!(
                Named::of(&AgentSpec::Id(written.to_owned())),
                Named::Unprintable,
                "{written}"
            );
        }
    }

    #[test]
    fn a_url_prints_without_its_credentials_or_query() {
        assert_eq!(printable_url("about:blank"), "about:blank");
        assert_eq!(
            printable_url("https://example.com/docs"),
            "https://example.com/docs"
        );
        assert_eq!(
            printable_url("https://ada:s3cret@example.com:8443/p?token=s3cret#s3cret"),
            "https://example.com:8443/p (credentials and query left out)"
        );
        assert_eq!(printable_url("not a url with s3cret"), "set");
    }
}
