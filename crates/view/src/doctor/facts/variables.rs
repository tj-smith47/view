//! The environment variables view reads, and which of them this process
//! carries.

use std::ffi::OsString;

use view_tui::tiers::Fallback;

/// What a report may print of a variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shows {
    /// Its value: a single path, a word or a number, none of which carries
    /// a credential.
    Value,
    /// The folders it lists, a search path such as `PATH`.
    Dirs,
    /// The folders `TERMINFO_DIRS` lists, split as the key reader splits
    /// it: on `:` on every platform, with empty members left out.
    TerminfoDirs,
    /// Whether it is set and nothing more: a config key's variable, whose
    /// resolved value the Config section prints, every name the hand list
    /// does not mark as plain, and every variable that can carry a list, a
    /// command line, a URL or a credential.
    SetOnly,
    /// Whether it is set, printed only when it is: a variable view sets for
    /// a process it starts, or one its own tests and benchmarks read.
    Internal,
}

/// A variable view reads, written by hand: what a report may print of it,
/// and whether every login carries it, so that the short report leaves it
/// out.
type Other = (&'static str, Shows, bool);

/// The variables view reads besides the config keys' and the terminal
/// register's, and the register's names whose value is a plain word, in the
/// order a person looks for them. Where a name is also a config key's or the
/// register's, this list decides what a report prints of it.
const OTHER_VARIABLES: [Other; 43] = [
    ("HOME", Shows::Value, true),
    ("PATH", Shows::Dirs, true),
    ("PATHEXT", Shows::SetOnly, false),
    ("USER", Shows::Value, true),
    ("LOGNAME", Shows::Value, true),
    ("USERPROFILE", Shows::Value, true),
    ("APPDATA", Shows::Value, false),
    ("LOCALAPPDATA", Shows::Value, false),
    ("TMPDIR", Shows::Value, false),
    ("TMP", Shows::Value, false),
    ("TEMP", Shows::Value, false),
    ("XDG_CONFIG_HOME", Shows::Value, false),
    ("XDG_STATE_HOME", Shows::Value, false),
    ("XDG_CACHE_HOME", Shows::Value, false),
    ("XDG_RUNTIME_DIR", Shows::Value, false),
    ("XDG_CURRENT_DESKTOP", Shows::Value, false),
    ("NVIM_APPNAME", Shows::Value, false),
    ("NVIM_LISTEN_ADDRESS", Shows::Value, false),
    ("TERM", Shows::Value, true),
    ("TERM_PROGRAM", Shows::Value, false),
    ("TERMINFO", Shows::Value, false),
    ("TERMINFO_DIRS", Shows::TerminfoDirs, false),
    ("COLORTERM", Shows::Value, false),
    ("TMUX", Shows::SetOnly, false),
    ("TMUX_PANE", Shows::Value, false),
    ("LANG", Shows::Value, true),
    ("LC_ALL", Shows::Value, false),
    ("LC_CTYPE", Shows::Value, false),
    ("SSH_CONNECTION", Shows::SetOnly, false),
    ("SSH_TTY", Shows::Value, false),
    ("DISPLAY", Shows::Value, false),
    ("WAYLAND_DISPLAY", Shows::Value, false),
    ("HYPRLAND_INSTANCE_SIGNATURE", Shows::SetOnly, false),
    ("SWAYSOCK", Shows::Value, false),
    ("I3SOCK", Shows::Value, false),
    ("PIPEWIRE_REMOTE", Shows::SetOnly, false),
    ("PIPEWIRE_RUNTIME_DIR", Shows::Value, false),
    ("LD_LIBRARY_PATH", Shows::Dirs, false),
    ("VIEW_LOG", Shows::Value, false),
    ("VIEW_REDRAW_LOG", Shows::Value, false),
    ("VIEW_REMOTE_ROOT", Shows::Internal, false),
    ("VIEW_BENCH_TAP_FD", Shows::Internal, false),
    ("VIEW_LIVE_STUB_FPS", Shows::Internal, false),
];

/// A variable view reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Variable {
    /// Its name.
    pub(crate) name: String,
    /// What a report may print of it.
    pub(crate) shows: Shows,
    /// Whether every login carries it.
    pub(crate) everyday: bool,
}

/// Every variable view reads, sorted by name: each config key's, each
/// variable the terminal register falls back on, and [`OTHER_VARIABLES`],
/// which decides what is printed of a name it lists. Any other name shows
/// only whether it is set.
pub(crate) fn every_variable() -> Vec<Variable> {
    let keys = view_native::config::keys()
        .iter()
        .map(view_native::config::env_name);
    let terminal = view_tui::tiers::register()
        .iter()
        .filter_map(|entry| match entry.fallback {
            Fallback::EnvHint { var, .. } => Some(var),
            _ => None,
        })
        .flat_map(|vars| vars.split('/'))
        .map(str::to_owned);
    let others = OTHER_VARIABLES
        .iter()
        .map(|&(name, shows, everyday)| Variable {
            name: name.to_owned(),
            shows,
            everyday,
        });
    let mut every: Vec<Variable> = others
        .chain(keys.chain(terminal).map(|name| Variable {
            name,
            shows: Shows::SetOnly,
            everyday: false,
        }))
        .collect();
    // a stable sort keeps the hand list's row first among rows of one name,
    // and the dedup keeps the first
    every.sort_by(|a, b| a.name.cmp(&b.name));
    every.dedup_by(|later, first| later.name == first.name);
    every
}

/// Whether a variable is set, and its value where a report may print it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum State {
    /// Not set, or set to nothing.
    Unset,
    /// Set, to a value a report does not print.
    Set,
    /// Set to this value.
    Value(String),
    /// Set to a search path listing these folders.
    Dirs(Vec<String>),
    /// A `VIEW_` name nothing reads, set, with the read name nearest to it.
    Unread(Option<String>),
}

/// One variable and how this process carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VariableFacts {
    /// The variable.
    pub(crate) name: String,
    /// What a report may print of it.
    pub(crate) shows: Shows,
    /// Whether every login carries it.
    pub(crate) everyday: bool,
    /// Whether it is set.
    pub(crate) state: State,
}

/// Every variable view reads, as `lookup` answers it. The value of a
/// variable that shows only whether it is set is never kept.
pub(crate) fn variables(lookup: &dyn Fn(&str) -> Option<OsString>) -> Vec<VariableFacts> {
    every_variable()
        .into_iter()
        .map(|variable| {
            let value = lookup(&variable.name).filter(|value| !value.is_empty());
            let state = match (value, variable.shows) {
                (None, _) => State::Unset,
                (Some(value), Shows::Value) => State::Value(value.to_string_lossy().into_owned()),
                (Some(value), Shows::Dirs) => State::Dirs(
                    std::env::split_paths(&value)
                        .map(|dir| dir.to_string_lossy().into_owned())
                        .collect(),
                ),
                (Some(value), Shows::TerminfoDirs) => State::Dirs(
                    view_tui::split_terminfo_dirs(&value)
                        .map(|dir| dir.to_string_lossy().into_owned())
                        .collect(),
                ),
                (Some(_), Shows::SetOnly | Shows::Internal) => State::Set,
            };
            VariableFacts {
                name: variable.name,
                shows: variable.shows,
                everyday: variable.everyday,
                state,
            }
        })
        .collect()
}

/// Every variable view reads, as this process carries it, then each
/// `VIEW_` name it carries that nothing reads.
pub(crate) fn of_this_process() -> Vec<VariableFacts> {
    let mut gathered = variables(&|name| std::env::var_os(name));
    gathered.extend(unread(std::env::vars_os().map(|(name, _)| name)));
    gathered
}

/// Each name of `names` that starts `VIEW_` and is read by nothing, in
/// order, beside the read `VIEW_` name nearest to it: within a third of its
/// length in edits, or two edits for a short name.
pub(crate) fn unread(names: impl Iterator<Item = OsString>) -> Vec<VariableFacts> {
    let read: Vec<String> = every_variable()
        .into_iter()
        .map(|variable| variable.name)
        .filter(|name| name.starts_with("VIEW_"))
        .collect();
    let mut unread: Vec<VariableFacts> = names
        .filter_map(|name| name.into_string().ok())
        .filter(|name| name.starts_with("VIEW_") && !read.contains(name))
        .map(|name| {
            let most = (name.chars().count() / 3).max(2);
            let nearest = read
                .iter()
                .map(|candidate| (view_native::config::edits(&name, candidate), candidate))
                .filter(|(distance, _)| *distance <= most)
                .min_by_key(|(distance, _)| *distance)
                .map(|(_, candidate)| candidate.clone());
            VariableFacts {
                name,
                shows: Shows::SetOnly,
                everyday: false,
                state: State::Unread(nearest),
            }
        })
        .collect();
    unread.dedup_by(|later, first| later.name == first.name);
    unread
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use view_test_support::rust_source::{blank_non_code, without_test_modules};

    use super::*;

    /// The words a name carries when its value can be a credential.
    const CREDENTIAL_WORDS: [&str; 7] = [
        "TOKEN",
        "KEY",
        "SECRET",
        "PASS",
        "AUTH",
        "CREDENTIAL",
        "COOKIE",
    ];

    #[test]
    fn a_variable_that_can_carry_a_secret_shows_only_that_it_is_set() {
        let config: BTreeSet<String> = view_native::config::keys()
            .iter()
            .map(view_native::config::env_name)
            .collect();
        for variable in every_variable() {
            let credential = CREDENTIAL_WORDS
                .iter()
                .any(|word| variable.name.contains(word));
            if credential || config.contains(&variable.name) {
                assert_ne!(variable.shows, Shows::Value, "{}", variable.name);
            }
        }
        let gathered = variables(&|_| Some(OsString::from("s3cret")));
        for variable in &gathered {
            let kept = matches!(&variable.state, State::Value(value) if value == "s3cret");
            assert_eq!(kept, variable.shows == Shows::Value, "{variable:?}");
        }
        let agent = gathered
            .iter()
            .find(|variable| variable.name == "VIEW_AI_AGENT")
            .unwrap();
        assert_eq!(agent.state, State::Set);
    }

    /// The folders the `TERMINFO_DIRS` row lists under `value`.
    fn terminfo_dirs(value: &str) -> Vec<String> {
        let gathered = variables(&|name| (name == "TERMINFO_DIRS").then(|| value.into()));
        let row = gathered
            .into_iter()
            .find(|variable| variable.name == "TERMINFO_DIRS")
            .unwrap();
        match row.state {
            State::Dirs(dirs) => dirs,
            state => panic!("{state:?}"),
        }
    }

    /// The folders the key reader searches under `value`.
    fn searched(value: &str) -> Vec<String> {
        view_tui::split_terminfo_dirs(value.as_ref())
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_terminfo_row_lists_the_folders_the_key_reader_searches() {
        assert_eq!(terminfo_dirs("/a:/b"), ["/a", "/b"]);
        assert_eq!(terminfo_dirs("/a:/b"), searched("/a:/b"));
        assert_eq!(terminfo_dirs("/a::/b:"), searched("/a::/b:"));
        assert_eq!(terminfo_dirs("/a::/b:"), ["/a", "/b"]);
    }

    #[cfg(windows)]
    #[test]
    fn the_terminfo_row_splits_on_a_colon_on_windows() {
        assert_eq!(terminfo_dirs(r"\a:\b"), [r"\a", r"\b"]);
        assert_eq!(terminfo_dirs(r"\a:\b"), searched(r"\a:\b"));
        assert_eq!(terminfo_dirs(r"C:\a;D:\b"), ["C", r"\a;D", r"\b"]);
        assert_eq!(terminfo_dirs(r"C:\a;D:\b"), searched(r"C:\a;D:\b"));
    }

    /// Each `VIEW_` name this process carries that no key or hand-listed
    /// variable reads is gathered once, with the read name nearest to it.
    #[test]
    fn a_view_name_nothing_reads_is_gathered_with_the_nearest_name() {
        let names = [
            "VIEW_KEYS_DESKTOP_FOCUS_LEFT",
            "VIEW_LOG",
            "HOME",
            "VIEW_QQQQQQQQQQQQQQQQQQQQ",
        ]
        .map(OsString::from);
        let unread = unread(names.into_iter());
        let found: Vec<(&str, &State)> = unread
            .iter()
            .map(|variable| (variable.name.as_str(), &variable.state))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "VIEW_KEYS_DESKTOP_FOCUS_LEFT",
                    &State::Unread(Some("VIEW_KEYS_DESKTOP_WINDOW_FOCUS_LEFT".to_owned()))
                ),
                ("VIEW_QQQQQQQQQQQQQQQQQQQQ", &State::Unread(None)),
            ]
        );
    }

    #[test]
    fn a_variable_set_to_nothing_reads_unset() {
        let gathered = variables(&|name| (name == "HOME").then(OsString::new));
        assert!(gathered
            .iter()
            .all(|variable| variable.state == State::Unset));
    }

    #[test]
    fn the_list_names_each_variable_once_in_order() {
        let names: Vec<String> = every_variable().into_iter().map(|v| v.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(names, sorted);
        for name in [
            "VIEW_ENGINE_NVIM_BIN",
            "COLORTERM",
            "LANG",
            "LC_ALL",
            "VIEW_LOG",
        ] {
            assert!(names.iter().any(|listed| listed == name), "{name}");
        }
    }

    /// The source directory of each crate the binary is built from: its
    /// own and every `view-*` crate its manifest depends on.
    fn shipped_source_dirs() -> Vec<PathBuf> {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let toml = std::fs::read_to_string(manifest.join("Cargo.toml")).unwrap();
        let dependencies = toml
            .split("\n[dependencies]\n")
            .nth(1)
            .and_then(|rest| rest.split("\n[").next())
            .unwrap();
        let crates = manifest.parent().unwrap();
        let mut dirs = vec![manifest.join("src")];
        dirs.extend(dependencies.lines().filter_map(|line| {
            let name = line.split_whitespace().next()?;
            name.starts_with("view-")
                .then(|| crates.join(name).join("src"))
        }));
        assert!(dirs.len() > 5, "{dirs:?}");
        dirs
    }

    /// Every `.rs` file under `dir` that is production code: a file that is
    /// a test module of its own (`tests.rs`, `*_tests.rs`, anything under a
    /// `tests` folder) is left out.
    fn production_sources(dir: &Path, into: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "tests" {
                    production_sources(&path, into);
                }
            } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
                into.push(path);
            }
        }
    }

    /// `source` with each line that is a `#[cfg(all(test, …))]` attribute
    /// written `#[cfg(test)]`, so a test module gated to one platform is left
    /// out like any other.
    fn gated_tests_as_plain(source: &str) -> String {
        source
            .split_inclusive('\n')
            .map(|line| {
                let attribute = line.trim();
                if attribute.starts_with("#[cfg(all(test,") && attribute.ends_with(")]") {
                    let indent = &line[..line.len() - line.trim_start().len()];
                    format!("{indent}#[cfg(test)]\n")
                } else {
                    line.to_owned()
                }
            })
            .collect()
    }

    /// Each `const NAME: &str = "LITERAL";` in `code`, the text of `source`
    /// with comments and literals blanked, as `(NAME, LITERAL)`.
    fn string_consts(source: &str, code: &str) -> Vec<(String, String)> {
        let mut consts = Vec::new();
        for (at, _) in code.match_indices("const ") {
            let rest = &code[at + "const ".len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let after = rest[name.len()..].trim_start();
            let Some(after) = after.strip_prefix(':') else {
                continue;
            };
            let after = after.trim_start();
            let Some(after) = after
                .strip_prefix("&'static str")
                .or_else(|| after.strip_prefix("&str"))
            else {
                continue;
            };
            let Some(after) = after.trim_start().strip_prefix('=') else {
                continue;
            };
            let after = after.trim_start();
            if after.starts_with('"') {
                let open = code.len() - after.len();
                let literal = &source[open + 1..];
                if let Some(end) = literal.find('"') {
                    consts.push((name, literal[..end].to_owned()));
                }
            }
        }
        consts
    }

    /// The names `source` reads from the environment: the first argument of
    /// each call to `var`, `var_os` or `env_dir`, and the argument of each
    /// call to a one-argument `env` closure, written as a literal or as a
    /// string constant the file declares, and every literal spelling a
    /// `VIEW_` name. A two-argument `env` sets a child's variable and is not read.
    /// Inline test modules, comments and doc comments are not read.
    fn names_read(source: &str) -> Vec<String> {
        let source = without_test_modules(&gated_tests_as_plain(source));
        let code = blank_non_code(&source);
        let literal_at = |open: usize| {
            let rest = &source[open + 1..];
            rest.find('"').map(|end| rest[..end].to_owned())
        };
        let consts = string_consts(&source, &code);
        let mut names = Vec::new();
        for call in ["var(", "var_os(", "env_dir(", "env("] {
            for (at, _) in code.match_indices(call) {
                let before = code[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let after = code[at + call.len()..].trim_start();
                if after.starts_with('"') {
                    let open = code.len() - after.len();
                    let Some(literal) = literal_at(open) else {
                        continue;
                    };
                    let closed = code[open + literal.len() + 2..]
                        .trim_start()
                        .starts_with(')');
                    if call != "env(" || closed {
                        names.push(literal);
                    }
                } else {
                    let argument: String = after
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
                        .collect();
                    let closed = after[argument.len()..].trim_start().starts_with(')');
                    if call == "env(" && !closed {
                        continue;
                    }
                    let name = argument.rsplit("::").next().unwrap_or_default();
                    names.extend(
                        consts
                            .iter()
                            .filter(|(constant, _)| constant == name)
                            .map(|(_, literal)| literal.clone()),
                    );
                }
            }
        }
        for (open, _) in code.match_indices('"') {
            // a variable `env!` or `option_env!` reads is the build's
            if code[..open].trim_end().ends_with("env!(") {
                continue;
            }
            if let Some(literal) = literal_at(open) {
                let spelled = literal.strip_prefix("VIEW_").is_some_and(|rest| {
                    !rest.is_empty()
                        && rest
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                });
                if spelled {
                    names.push(literal);
                }
            }
        }
        names
    }

    #[test]
    fn the_walk_finds_each_way_a_name_is_read() {
        let source = "fn a() { std::env::var_os(\"ONE\"); var( \"TWO\"); env_dir(\"THREE\"); \
                      let x = \"VIEW_FOUR\"; my_var(\"NOT\"); let y = \"VIEW_\"; }\n\
                      // var(\"COMMENTED\")\n\
                      #[cfg(test)]\nmod tests { fn b() { std::env::var(\"TESTED\"); } }\n\
                      #[cfg(all(test, unix))]\nmod unix { fn c() { var(\"GATED\"); } }\n\
                      const B: bool = option_env!(\"VIEW_BUILD\").is_some();\n";
        let mut found = names_read(source);
        found.sort();
        assert_eq!(found, ["ONE", "THREE", "TWO", "VIEW_FOUR"]);
    }

    #[test]
    fn the_walk_follows_a_constant_and_a_one_argument_env_closure() {
        let source = "const LISTEN: &str = \"ADDR\";\n\
                      const OTHER: &str = \"UNUSED\";\n\
                      fn a() { std::env::var_os(LISTEN); let t = env(\"TERMINFO\"); \
                      cmd.env(\"CHILD\", v); command.env( \"SPACED\" , v); }\n";
        let mut found = names_read(source);
        found.sort();
        assert_eq!(found, ["ADDR", "TERMINFO"]);
    }

    #[test]
    fn a_register_name_shows_only_that_it_is_set_unless_the_hand_list_says_otherwise() {
        let listed: BTreeSet<&str> = OTHER_VARIABLES.iter().map(|other| other.0).collect();
        let every = every_variable();
        for entry in view_tui::tiers::register() {
            let Fallback::EnvHint { var, .. } = entry.fallback else {
                continue;
            };
            for name in var.split('/') {
                let shown = every.iter().find(|v| v.name == name).unwrap();
                if !listed.contains(name) {
                    assert_eq!(shown.shows, Shows::SetOnly, "{name}");
                }
            }
        }
        for other in OTHER_VARIABLES {
            let shown = every.iter().find(|v| v.name == other.0).unwrap();
            assert_eq!(shown.shows, other.1, "{}", other.0);
        }
    }

    /// Every name the shipped crates' production code reads by a literal or
    /// a string constant is on the list `view doctor variables` prints. A
    /// name reached only through an array is not found here, which is why
    /// the list's hand-written rows are read with the code they stand for.
    /// The names view reads only through the standard library, each beside
    /// the call that reads it.
    const READ_BY_STD: [(&str, &str); 5] = [
        ("TMPDIR", "std::env::temp_dir on Unix"),
        ("TMP", "std::env::temp_dir on Windows"),
        ("TEMP", "std::env::temp_dir on Windows"),
        ("USERPROFILE", "std::env::home_dir on Windows"),
        ("HOME", "std::env::home_dir on Unix"),
    ];

    /// The names view reads by walking a list of names, each beside the
    /// file under `crates/` whose production code spells the list.
    const READ_THROUGH_A_LIST: [(&str, &str); 8] = [
        (
            "HYPRLAND_INSTANCE_SIGNATURE",
            "view-native/src/config/resolve.rs",
        ),
        ("SWAYSOCK", "view-native/src/config/resolve.rs"),
        ("I3SOCK", "view-native/src/config/resolve.rs"),
        ("LC_ALL", "view-tui/src/tiers.rs"),
        ("LC_CTYPE", "view-tui/src/tiers.rs"),
        ("LANG", "view-tui/src/tiers.rs"),
        ("PIPEWIRE_RUNTIME_DIR", "view/src/media/pane.rs"),
        ("XDG_CACHE_HOME", "view-ai/src/provision.rs"),
    ];

    #[test]
    fn each_name_read_through_a_list_is_still_spelled_there() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for (name, file) in READ_THROUGH_A_LIST {
            let source = std::fs::read_to_string(crates.join(file)).unwrap();
            let production = without_test_modules(&source);
            assert!(
                production.contains(&format!("\"{name}\"")),
                "{file} no longer spells {name}"
            );
        }
    }

    /// Every name the shipped crates' production code reads, each beside a
    /// file that reads it.
    fn names_the_binary_reads() -> Vec<(String, PathBuf)> {
        let mut files = Vec::new();
        for dir in shipped_source_dirs() {
            production_sources(&dir, &mut files);
        }
        let mut read = Vec::new();
        for path in files {
            let source = std::fs::read_to_string(&path).unwrap();
            read.extend(
                names_read(&source)
                    .into_iter()
                    .map(|name| (name, path.clone())),
            );
        }
        read
    }

    /// Every name written by hand on the list is read by the binary's own
    /// code, by the standard library call [`READ_BY_STD`] names or through
    /// a list [`READ_THROUGH_A_LIST`] names, so a row whose read is deleted
    /// goes with it.
    #[test]
    fn every_name_on_the_hand_list_is_read_by_the_binary() {
        let read: BTreeSet<String> = names_the_binary_reads()
            .into_iter()
            .map(|(name, _)| name)
            .chain(READ_BY_STD.iter().map(|(name, _)| (*name).to_owned()))
            .chain(
                READ_THROUGH_A_LIST
                    .iter()
                    .map(|(name, _)| (*name).to_owned()),
            )
            .collect();
        let unread: Vec<&str> = OTHER_VARIABLES
            .iter()
            .map(|other| other.0)
            .filter(|name| !read.contains(*name))
            .collect();
        assert!(unread.is_empty(), "read by nothing: {unread:?}");
    }

    #[test]
    fn every_variable_the_binary_reads_is_on_the_list() {
        let listed: BTreeSet<String> = every_variable().into_iter().map(|v| v.name).collect();
        let missing: BTreeSet<String> = names_the_binary_reads()
            .into_iter()
            .filter(|(name, _)| !listed.contains(name))
            .map(|(name, path)| format!("{name} ({})", path.display()))
            .collect();
        assert!(missing.is_empty(), "not on the list: {missing:#?}");
    }
}
