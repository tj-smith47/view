//! Every nvim this tree starts listens where its socket is removed.
//!
//! nvim unlinks its default socket, `nvim.<pid>.0` in the user's runtime
//! directory, on a clean quit only. An editor a test kills, or one that
//! kills itself, leaves the socket behind, and the runtime directory is a
//! tmpfs with a fixed inode count.
//!
//! The walk reads every `crates/*/{src,tests}/**/*.rs` file for a
//! `Command::new(` or `CommandBuilder::new(` whose argument names `nvim`.
//! A `CommandBuilder` is only ever spawned by the pty funnel, which gives an
//! `nvim` a socket in a `view_engine::SocketDir`; the walk checks that the
//! funnel is the one place that spawns one. A `Command` site passes when the
//! innermost block holding it passes `--listen`, or when [`NO_SOCKET_LEFT`]
//! lists the function holding it with its grounds. The walk sees only a
//! program written at the site: an nvim reached through a variable named
//! otherwise is outside it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use view_test_support::rust_source::{blank_non_code, closing};

/// A function that starts nvim and leaves no socket behind without a
/// directory of its own, as (path under `crates/`, the function, the
/// grounds).
const NO_SOCKET_LEFT: &[(&str, &str, &str)] = &[
    (
        "view-harness/src/fixture.rs",
        "verify_nvim_matches_pin",
        "`--version` prints and exits before nvim starts a server",
    ),
    (
        "view-engine/tests/open_handoff_population.rs",
        "sweep",
        "`--version` prints and exits before nvim starts a server",
    ),
    (
        "view-harness/src/bin/oracle/compat.rs",
        "fixture_nvim_command",
        "its two runs end in `qa!`, which removes the socket, and are killed \
         only at their timeout",
    ),
    (
        "view-harness/tests/user_fixture.rs",
        "the_stall_knob_reaches_a_real_session",
        "runs headless to `qa!`, which removes the socket",
    ),
    (
        "view-oracle/src/compat.rs",
        "probe",
        "`--server` with `--remote-expr` is a client and starts no server",
    ),
    (
        "view-oracle/src/compat.rs",
        "the_probe_client_runs_none_of_the_hosts_startup_commands",
        "the control editor runs headless to `qa!`, which removes the socket",
    ),
    (
        "view-oracle/src/pty.rs",
        "a_pty_spawn_sources_no_plugin_from_the_hosts_search_path",
        "the control editor runs headless to `qa!`, which removes the socket",
    ),
    (
        "view-engine/tests/default_address_link.rs",
        "remote_expr",
        "`--server` with `--remote-expr` is a client and starts no server",
    ),
    (
        "view-engine/tests/env_isolation.rs",
        "every_probed_variable_is_one_getenv_can_report",
        "runs headless to `qa!`, which removes the socket",
    ),
    (
        "view-engine/tests/env_isolation.rs",
        "host_engine",
        "runs headless to `qa!`, which removes the socket",
    ),
    (
        "view-bench/src/remote_ui.rs",
        "start",
        "listens on the socket `server_args` names, in the row's own scratch \
         directory",
    ),
    (
        "view/tests/common/mod.rs",
        "try_remote_expr",
        "`--server` with `--remote-expr` is a client and starts no server",
    ),
    (
        "view/tests/theme_switch_live.rs",
        "remote_expr",
        "`--server` with `--remote-expr` is a client and starts no server",
    ),
];

/// One place that builds a command for nvim.
struct Site {
    line: usize,
    builder: &'static str,
    function: String,
    /// Whether the innermost block holding it passes `--listen`.
    listens: bool,
}

#[test]
fn every_nvim_this_tree_starts_listens_where_its_socket_is_removed() {
    let sources = sources();
    assert!(
        sources.len() > 300,
        "the walk found only {} sources, so it is not looking where the \
         workspace keeps them",
        sources.len()
    );
    let mut unlisted = Vec::new();
    let mut used = vec![0_usize; NO_SOCKET_LEFT.len()];
    let mut spawned = Vec::new();
    let mut builders = 0;
    for (name, text) in &sources {
        let code = blank_non_code(text);
        for (at, function) in calls(&code, "spawn_command(") {
            spawned.push(format!("{name}:{}:{function}", line_of(text, at)));
        }
        for site in nvim_sites(text) {
            if site.builder == "CommandBuilder" {
                builders += 1;
                continue;
            }
            if site.listens {
                continue;
            }
            match NO_SOCKET_LEFT
                .iter()
                .position(|(file, function, _)| name == file && site.function == *function)
            {
                Some(at) => used[at] += 1,
                None => unlisted.push(format!("{name}:{}: in fn {}", site.line, site.function)),
            }
        }
    }
    assert!(
        unlisted.is_empty(),
        "an nvim started without a socket of its own leaves nvim.<pid>.0 in \
         the runtime directory when it is killed; pass `--listen` on a \
         `view_engine::SocketDir`'s socket and hold the directory until the \
         editor is reaped:\n{}",
        unlisted.join("\n")
    );
    let unused: Vec<_> = NO_SOCKET_LEFT
        .iter()
        .zip(&used)
        .filter(|(_, used)| **used == 0)
        .map(|((file, function, _), _)| format!("{file}: {function}"))
        .collect();
    assert!(
        unused.is_empty(),
        "an exemption names no nvim site; remove it:\n{}",
        unused.join("\n")
    );
    assert!(
        builders > 5,
        "the walk found only {builders} pty-hosted nvims"
    );
    assert_eq!(
        spawned,
        vec!["view-oracle/src/pty.rs:".to_string() + &line_of_spawn_in_funnel(&sources) + ":open"],
        "a `CommandBuilder` spawned outside the pty funnel starts its nvim \
         on the default address"
    );
    let funnel = &sources
        .iter()
        .find(|(name, _)| name == "view-oracle/src/pty.rs")
        .unwrap()
        .1;
    let (open, close) = function_body(&blank_non_code(funnel), "open").unwrap();
    assert!(
        funnel[open..close].contains("listen_privately(&mut cmd)"),
        "the pty funnel no longer gives an nvim a socket of its own"
    );
}

#[test]
fn the_walk_reads_each_shape_of_site() {
    let source = r#"
fn bare() {
    let c = std::process::Command::new("nvim").arg("--embed");
}
fn held() {
    let socket = view_engine::SocketDir::create();
    let mut c = Command::new(&cfg.nvim_bin);
    c.arg("--listen").arg(socket.socket());
}
fn unused() {
    let socket = view_engine::SocketDir::create();
    Command::new(NVIM).status();
}
fn hosted() {
    let cmd = portable_pty::CommandBuilder::new("nvim");
}
fn quoted() {
    let text = "Command::new(\"nvim\")";
    // Command::new("nvim")
    let git = Command::new("git");
    let c = MyCommand::new("nvim");
}
fn outer() {
    let run = || {
        Command::new("nvim").status()
    };
}
fn beside() {
    let served = CommandBuilder::new("nvim").args(["--listen", path]);
    let control = || {
        Command::new("nvim").arg("-c").arg("qa!")
    };
}
"#;
    let sites: Vec<(usize, &str, String, bool)> = nvim_sites(source)
        .into_iter()
        .map(|site| (site.line, site.builder, site.function, site.listens))
        .collect();
    assert_eq!(
        sites,
        vec![
            (3, "Command", "bare".to_string(), false),
            (7, "Command", "held".to_string(), true),
            (12, "Command", "unused".to_string(), false),
            (15, "CommandBuilder", "hosted".to_string(), false),
            (25, "Command", "outer".to_string(), false),
            (29, "CommandBuilder", "beside".to_string(), true),
            (31, "Command", "beside".to_string(), false),
        ],
        "every site and only the sites, each in the function holding it"
    );
}

/// Every nvim site in `text`.
fn nvim_sites(text: &str) -> Vec<Site> {
    let code = blank_non_code(text);
    let mut sites = Vec::new();
    for builder in ["CommandBuilder", "Command"] {
        let call = format!("{builder}::new(");
        let mut from = 0;
        while let Some(at) = code.get(from..).and_then(|rest| rest.find(&call)) {
            let at = from + at;
            from = at + call.len();
            let before = code[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let open = at + call.len() - 1;
            let Some(close) = closing(&code, open) else {
                continue;
            };
            if !text[open..close].to_lowercase().contains("nvim") {
                continue;
            }
            let function =
                enclosing_function(&code, at).map_or_else(String::new, |(name, ..)| name);
            let body = enclosing_block(&code, at).map_or("", |(open, close)| &text[open..close]);
            sites.push(Site {
                line: line_of(text, at),
                builder: if builder == "Command" {
                    "Command"
                } else {
                    "CommandBuilder"
                },
                function,
                listens: body.contains("\"--listen\""),
            });
        }
    }
    sites.sort_by_key(|site| site.line);
    sites
}

/// Every offset of `call` in blanked `code`, with the function holding it.
fn calls(code: &str, call: &str) -> Vec<(usize, String)> {
    code.match_indices(call)
        .map(|(at, _)| {
            let function = enclosing_function(code, at).map(|(name, ..)| name);
            (at, function.unwrap_or_default())
        })
        .collect()
}

/// The innermost function whose body holds `at`, as (name, body open, body
/// close).
fn enclosing_function(code: &str, at: usize) -> Option<(String, usize, usize)> {
    let mut found = None;
    for (start, _) in code.match_indices("fn ") {
        if start >= at {
            break;
        }
        if code[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let name: String = code[start + 3..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        if let Some((open, close)) = body_after(code, start) {
            if open < at && at < close {
                found = Some((name, open, close));
            }
        }
    }
    found
}

/// The innermost brace pair in blanked `code` that holds `at`.
fn enclosing_block(code: &str, at: usize) -> Option<(usize, usize)> {
    let mut depth = 0usize;
    for (offset, byte) in code.as_bytes()[..at].iter().enumerate().rev() {
        match byte {
            b'}' => depth += 1,
            b'{' if depth == 0 => return Some((offset, closing(code, offset)?)),
            b'{' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The body of the function named `name` in blanked `code`.
fn function_body(code: &str, name: &str) -> Option<(usize, usize)> {
    let start = code.find(&format!("fn {name}("))?;
    body_after(code, start)
}

/// The braces of the body of the function whose `fn` is at `start`: the
/// first `{` outside the signature's brackets, or `None` for a declaration
/// that has none.
fn body_after(code: &str, start: usize) -> Option<(usize, usize)> {
    let mut depth = 0usize;
    for (offset, byte) in code.bytes().enumerate().skip(start) {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => return None,
            b'{' if depth == 0 => return Some((offset, closing(code, offset)?)),
            _ => {}
        }
    }
    None
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

fn line_of_spawn_in_funnel(sources: &[(String, String)]) -> String {
    let (_, text) = sources
        .iter()
        .find(|(name, _)| name == "view-oracle/src/pty.rs")
        .unwrap();
    let at = blank_non_code(text).find("spawn_command(").unwrap();
    line_of(text, at).to_string()
}

/// Every `.rs` file under `crates/*/src` and `crates/*/tests`, as (path
/// under `crates/`, contents).
fn sources() -> Vec<(String, String)> {
    let crates = view_oracle::workspace_root().join("crates");
    let mut files = Vec::new();
    for member in std::fs::read_dir(&crates).unwrap() {
        let member = member.unwrap().path();
        for dir in ["src", "tests"] {
            collect(&member.join(dir), &mut files);
        }
    }
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let name = path
                .strip_prefix(&crates)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (name, std::fs::read_to_string(&path).unwrap())
        })
        .collect()
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// What puts a socket in a directory a test names: a bind, or a child handed
/// an address to listen on or a runtime directory to put its socket in. A
/// quoted token counts only as a string literal in code.
const SOCKET_TOKENS: &[&str] = &[
    "UnixListener::bind(",
    "net::bind(",
    "\"--listen\"",
    "\"XDG_RUNTIME_DIR\"",
    "\"NVIM_LISTEN_ADDRESS\"",
    "\"TMPDIR\"",
];

/// What roots a directory under the temp directory, where macOS spends
/// about 50 of a socket path's 104 bytes before the test's own names.
const TEMP_ROOTS: &[&str] = &["ScratchDir::new(", "ScratchDir::resolved(", "temp_dir()"];

/// A function that puts a socket under a temp-directory root and fits
/// on every platform, as (path under `crates/`, the function, the grounds).
const SHORT_UNDER_TEMP: &[(&str, &str, &str)] = &[
    (
        "view/src/dvr/branch.rs",
        "crashed_swap",
        "its socket is a `view_engine::SocketDir` in the runtime directory, and \
         the scratch holds the swap file",
    ),
    (
        "view/tests/lifecycle_live.rs",
        "launch",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config, state and the edited files",
    ),
    (
        "view/tests/focus_live.rs",
        "launch",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config, state and the focus log",
    ),
    (
        "view/tests/theme_switch_live.rs",
        "launch",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config and state",
    ),
    (
        "view/tests/media_pane.rs",
        "an_audio_file_opens_in_the_tile_and_q_leaves_no_player",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config, state and the audio file",
    ),
    (
        "view/tests/media_pane.rs",
        "a_video_opens_in_the_tile_in_half_blocks_and_q_leaves_no_player",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config, state and the video file",
    ),
    (
        "view/tests/media_pane.rs",
        "a_windowed_tile_plays_on_through_a_typed_restart_and_detach",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config, state and the audio file",
    ),
    (
        "view/tests/media_pane.rs",
        "esc_then_typing_in_a_windowed_tile_types_into_the_code_and_q_from_it_reflows",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config, state and the audio file",
    ),
    (
        "view/tests/media_pane.rs",
        "played_saying_no_device",
        "the engine's socket is in the runtime directory, a socket scratch of \
         its own, and the home scratch holds config, state and the audio file",
    ),
    (
        "view/tests/media_pane.rs",
        "the_tile_reads_none_of_the_users_mpv_config",
        "the engine's socket and the config's IPC path are in the runtime \
         directory, a socket scratch of its own, and the home scratch holds \
         config, state and the audio file",
    ),
];

/// Every test function in `text` (all of it when `whole`) that puts a
/// socket somewhere and roots a directory under the temp directory. A
/// function puts a socket when it holds a [`SOCKET_TOKENS`] site or calls a
/// function that does: one of the same file, or one `helpers` names. A
/// function `exempt` names puts no socket in a directory it roots, and
/// neither do its callers through it.
fn sockets_under_temp(
    text: &str,
    whole: bool,
    exempt: &[&str],
    helpers: &[String],
) -> Vec<(usize, String)> {
    socket_functions(text, whole, exempt, helpers)
        .into_iter()
        .filter(|(_, _, rooted, _)| *rooted)
        .map(|(line, name, ..)| (line, name))
        .collect()
}

/// Every function [`sockets_under_temp`] reads as putting a socket
/// somewhere, as (line, name, whether it roots a directory under the
/// temp directory, whether it takes `self`).
///
/// A function that takes `self` is followed where it is called as a method
/// (`.name(`) or by path (`Type::name(`), and any other where it is called
/// by name or path. A helper `helpers` names with a leading `.` is a method.
fn socket_functions(
    text: &str,
    whole: bool,
    exempt: &[&str],
    helpers: &[String],
) -> Vec<(usize, String, bool, bool)> {
    let code = blank_non_code(text);
    let tests = if whole {
        vec![(0, code.len())]
    } else {
        test_regions(&code)
    };
    let mut functions = Vec::new();
    for (start, _) in code.match_indices("fn ") {
        if code[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let name: String = code[start + 3..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let in_test = tests
            .iter()
            .any(|&(open, close)| open <= start && start < close);
        if let (false, true, Some((open, close))) =
            (name.is_empty(), in_test, body_after(&code, start))
        {
            let method = takes_self(&code[start..open]);
            functions.push((name, start, open, close, method));
        }
    }
    let holds = |open: usize, close: usize, token: &str| {
        if token.starts_with('"') {
            text[open..close]
                .match_indices(token)
                .any(|(at, _)| code.as_bytes()[open + at] == b'"')
        } else {
            code[open..close].contains(token)
        }
    };
    let calls = |open: usize, close: usize, name: &str| {
        let call = format!("{name}(");
        if let Some(method) = name.strip_prefix('.') {
            return code[open..close].contains(&call)
                || code[open..close].contains(&format!("::{method}("));
        }
        code[open..close].match_indices(&call).any(|(at, _)| {
            !code[..open + at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
                && !code[..open + at].ends_with("fn ")
        })
    };
    let live = |name: &str| !exempt.contains(&name);
    let mut sockets: Vec<bool> = functions
        .iter()
        .map(|(name, _, open, close, _)| {
            live(name)
                && (SOCKET_TOKENS.iter().any(|t| holds(*open, *close, t))
                    || helpers.iter().any(|helper| calls(*open, *close, helper)))
        })
        .collect();
    loop {
        let more: Vec<usize> = (0..functions.len())
            .filter(|&i| !sockets[i] && live(&functions[i].0))
            .filter(|&i| {
                let (_, _, open, close, _) = functions[i];
                functions
                    .iter()
                    .zip(&sockets)
                    .any(|((name, .., method), socket)| {
                        *socket && calls(open, close, &call_name(name, *method))
                    })
            })
            .collect();
        if more.is_empty() {
            break;
        }
        for i in more {
            sockets[i] = true;
        }
    }
    functions
        .iter()
        .zip(&sockets)
        .filter(|(_, socket)| **socket)
        .map(|((name, start, open, close, method), _)| {
            let rooted = TEMP_ROOTS.iter().any(|t| code[*open..*close].contains(t));
            (line_of(text, *start), name.clone(), rooted, *method)
        })
        .collect()
}

/// Whether the signature in blanked `signature`, from `fn` to its body,
/// takes `self` first.
fn takes_self(signature: &str) -> bool {
    signature.split_once('(').is_some_and(|(_, params)| {
        let first = params.trim_start();
        let first = first.strip_prefix('&').unwrap_or(first).trim_start();
        let first = first
            .strip_prefix('\'')
            .map_or(first, |rest| {
                rest.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
            })
            .trim_start();
        let first = first.strip_prefix("mut ").unwrap_or(first).trim_start();
        first
            .strip_prefix("self")
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

/// How a call to the function `name` is spelled: `.name` for a method.
fn call_name(name: &str, method: bool) -> String {
    if method {
        format!(".{name}")
    } else {
        name.to_owned()
    }
}

/// The functions that put a socket somewhere from outside the file that
/// calls them, for each crate's tests: the modules under that crate's
/// `tests/` directories (`tests/common/` and its kind), the test-only code
/// of every file under its `src/` (all of each [`test_module_files`]
/// names), and `view-test-support`, which every crate's tests may call.
/// Keyed by the crate's directory under `crates/`, and spelled as
/// [`call_name`] spells a call. A function [`SHORT_UNDER_TEMP`] exempts in
/// its own file is no helper.
fn socket_helpers(sources: &[(String, String)]) -> Vec<(String, Vec<String>)> {
    let test_modules = test_module_files(sources);
    let names = |files: &[&(String, String)], helpers: &[String]| -> Vec<String> {
        files
            .iter()
            .flat_map(|(file, text)| {
                let exempt: Vec<&str> = SHORT_UNDER_TEMP
                    .iter()
                    .filter(|(name, ..)| name == file)
                    .map(|(_, function, _)| *function)
                    .collect();
                let whole = !file.contains("/src/")
                    || file.starts_with("view-test-support/")
                    || test_modules.contains(file);
                socket_functions(text, whole, &exempt, helpers)
            })
            .map(|(_, name, _, method)| call_name(&name, method))
            .collect()
    };
    let support: Vec<&(String, String)> = sources
        .iter()
        .filter(|(name, _)| name.starts_with("view-test-support/src/"))
        .collect();
    let support = names(&support, &[]);
    let mut crates: Vec<&str> = sources
        .iter()
        .filter_map(|(name, _)| name.split('/').next())
        .collect();
    crates.dedup();
    crates
        .into_iter()
        .map(|member| {
            let modules: Vec<&(String, String)> = sources
                .iter()
                .filter(|(name, _)| {
                    let rest = name.strip_prefix(member);
                    rest.and_then(|rest| rest.strip_prefix("/tests/"))
                        .is_some_and(|rest| rest.contains('/'))
                        || rest.is_some_and(|rest| rest.starts_with("/src/"))
                })
                .collect();
            let mut helpers = names(&modules, &support);
            helpers.extend(support.iter().cloned());
            (member.to_owned(), helpers)
        })
        .collect()
}

/// What a `#[cfg(...)]` naming `test` gates in blanked `code`: the body of
/// a module or an `impl`, or a whole function from its `fn`.
fn test_regions(code: &str) -> Vec<(usize, usize)> {
    test_items(code)
        .into_iter()
        .filter_map(|start| {
            let item = &code[start..];
            if item.starts_with("mod ") || item.starts_with("impl") {
                body_after(code, start)
            } else if item.starts_with("fn ") {
                body_after(code, start).map(|(_, close)| (start - 1, close))
            } else {
                None
            }
        })
        .collect()
}

/// Each item a `#[cfg(...)]` naming `test` gates in blanked `code`: where
/// the item starts past its further attributes and its visibility.
fn test_items(code: &str) -> Vec<usize> {
    code.match_indices("#[cfg(")
        .filter_map(|(at, _)| {
            let close = closing(code, at + 5)?;
            if !names_test(&code[at + 5..=close]) {
                return None;
            }
            let mut item = code[close..].trim_start_matches([')', ']', ' ', '\n']);
            while item.starts_with("#[") {
                let open = code.len() - item.len();
                item = code[closing(code, open + 1)? + 1..].trim_start();
            }
            if let Some(rest) = item.strip_prefix("pub") {
                item = match rest.strip_prefix('(') {
                    Some(_) => code[closing(code, code.len() - rest.len())? + 1..].trim_start(),
                    None => rest.trim_start(),
                };
            }
            Some(code.len() - item.len())
        })
        .collect()
}

/// The `src` files that hold test-only code from their first line: each
/// file a `mod name;` declares where a `cfg` naming `test` stands anywhere
/// in its attribute run, or where the declaration sits inside test-only
/// code. It is `name.rs` or a file under `name/` in the declaring file's
/// module directory below the inline modules around the declaration, or the
/// file its `#[path = "..."]` names from the same place.
fn test_module_files(sources: &[(String, String)]) -> Vec<String> {
    let mut files = Vec::new();
    let mut modules = Vec::new();
    for (file, text) in sources.iter().filter(|(name, _)| name.contains("/src/")) {
        let code = blank_non_code(text);
        let dir = file.rsplit_once('/').map_or("", |(dir, _)| dir);
        let regions = test_regions(&code);
        let attributes: Vec<(usize, usize)> = code
            .match_indices("#[")
            .filter_map(|(open, _)| Some((open, closing(&code, open + 1)?)))
            .collect();
        let mut inline = Vec::new();
        let mut declared = Vec::new();
        for (at, _) in code.match_indices("mod ") {
            let before = code[..at].bytes().next_back();
            if before.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
                continue;
            }
            let rest = code[at + 4..].trim_start();
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if name.is_empty() {
                continue;
            }
            let after = rest[name.len()..].trim_start();
            if after.starts_with('{') {
                if let Some(close) = closing(&code, code.len() - after.len()) {
                    inline.push((name, code.len() - after.len(), close));
                }
            } else if after.starts_with(';') {
                declared.push((at, name));
            }
        }
        for (at, name) in declared {
            let mut head = code[..at].trim_end();
            if let Some(open) = head.rfind("pub") {
                let tail = head[open + 3..].trim();
                if tail.is_empty() || (tail.starts_with('(') && tail.ends_with(')')) {
                    head = code[..open].trim_end();
                }
            }
            let mut run = Vec::new();
            while let Some(&(open, close)) = attributes
                .iter()
                .find(|&&(_, close)| close + 1 == head.len())
            {
                run.push((open, close));
                head = code[..open].trim_end();
            }
            let gated = run.iter().any(|&(open, close)| {
                code[open..].starts_with("#[cfg(") && names_test(&code[open + 5..=close])
            }) || regions
                .iter()
                .any(|&(open, close)| open <= at && at < close);
            if !gated {
                continue;
            }
            let mut chain: Vec<&(String, usize, usize)> = inline
                .iter()
                .filter(|(_, open, close)| *open < at && at < *close)
                .collect();
            chain.sort_by_key(|(_, open, _)| *open);
            let within: String = chain.iter().map(|(name, ..)| format!("/{name}")).collect();
            let path = run.iter().find_map(|&(open, _)| {
                let attribute = code[open + 2..].trim_start().strip_prefix("path")?;
                attribute.trim_start().strip_prefix('=')?;
                let quote = open + text[open..].find('"')?;
                let end = quote + 1 + text[quote + 1..].find('"')?;
                Some(text[quote + 1..end].to_owned())
            });
            match path {
                Some(path) if within.is_empty() => files.push(folded(&format!("{dir}/{path}"))),
                Some(path) => files.push(folded(&format!("{}{within}/{path}", module_dir(file)))),
                None => modules.push(format!("{}{within}/{name}", module_dir(file))),
            }
        }
    }
    sources
        .iter()
        .map(|(name, _)| name)
        .filter(|name| {
            files.contains(name)
                || modules.iter().any(|module| {
                    name.strip_prefix(module.as_str())
                        .is_some_and(|rest| rest == ".rs" || rest.starts_with('/'))
                })
        })
        .cloned()
        .collect()
}

/// `path` with each `.` dropped and each `..` taking the component before
/// it, which is the file the OS opens where every directory on the way
/// exists.
fn folded(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// The directory the modules `file` declares out of line are kept in: its
/// own directory for a crate root or a `mod.rs`, else one named after it.
fn module_dir(file: &str) -> String {
    let (dir, stem) = file.rsplit_once('/').unwrap_or(("", file));
    let stem = stem.trim_end_matches(".rs");
    if matches!(stem, "mod" | "lib" | "main") || dir.ends_with("/src/bin") {
        dir.to_owned()
    } else {
        format!("{dir}/{stem}")
    }
}

/// Whether the blanked `cfg` predicate `predicate` holds `test` outside a
/// `not(...)`, so that what it gates is compiled for the tests only.
fn names_test(predicate: &str) -> bool {
    let mut rest = predicate.to_owned();
    while let Some(at) = rest.find("not(") {
        let Some(close) = closing(&rest, at + 3) else {
            break;
        };
        rest.replace_range(at..=close, "");
    }
    rest.contains("test")
}

/// macOS holds a socket path to 104 bytes and its `TMPDIR` spends about 50,
/// so a socket a test puts a few directories down a temp-directory
/// scratch fails to bind there and nowhere else.
#[test]
fn every_socket_a_test_puts_in_a_scratch_directory_has_a_short_root() {
    let (found, used) = long_rooted_sockets(&sources());
    assert!(
        found.is_empty(),
        "a socket under a temp-directory scratch outgrows macOS's 104-byte \
         socket path; root it with `view_test_support::ScratchDir::for_sockets`:\n{}",
        found.join("\n")
    );
    let unused: Vec<_> = SHORT_UNDER_TEMP
        .iter()
        .zip(&used)
        .filter(|(_, used)| **used == 0)
        .map(|((file, function, _), _)| format!("{file}: {function}"))
        .collect();
    assert!(
        unused.is_empty(),
        "an exemption names no such function; remove it:\n{}",
        unused.join("\n")
    );
}

/// Each test function of `sources` that puts a socket under a
/// temp-directory root, as `file:line: fn name`, and how many times
/// each [`SHORT_UNDER_TEMP`] row matched one.
fn long_rooted_sockets(sources: &[(String, String)]) -> (Vec<String>, Vec<usize>) {
    let mut found = Vec::new();
    let mut used = vec![0_usize; SHORT_UNDER_TEMP.len()];
    let helpers = socket_helpers(sources);
    let test_modules = test_module_files(sources);
    for (name, text) in sources {
        let helpers = helpers
            .iter()
            .find(|(member, _)| name.split('/').next() == Some(member))
            .map_or(&[][..], |(_, helpers)| &helpers[..]);
        let exempt: Vec<&str> = SHORT_UNDER_TEMP
            .iter()
            .filter(|(file, ..)| name == file)
            .map(|(_, function, _)| *function)
            .collect();
        let whole = name.contains("/tests/") || test_modules.contains(name);
        for (_, function) in sockets_under_temp(text, whole, &[], helpers) {
            for (at, (file, f, _)) in SHORT_UNDER_TEMP.iter().enumerate() {
                used[at] += usize::from(name == file && function == *f);
            }
        }
        for (line, function) in sockets_under_temp(text, whole, &exempt, helpers) {
            found.push(format!("{name}:{line}: fn {function}"));
        }
    }
    (found, used)
}

#[test]
fn the_socket_walk_reads_a_test_module_kept_in_its_own_file() {
    let file = |name: &str, text: &str| (name.to_owned(), text.to_owned());
    let binds = "{ let scratch = ScratchDir::new(\"x\"); \
                 drop(UnixListener::bind(scratch.path()).unwrap()); }";
    let sources = [
        file(
            "x/src/lib.rs",
            "#[cfg(test)]\nmod testenv;\n\
             #[cfg(all(test, unix))]\n#[path = \"probes/far.rs\"]\npub(crate) mod far;\n\
             #[cfg(not(test))]\nmod production;\n\
             mod plain;\n\
             #[cfg(test)]\nmod inline { fn named_like_a_file() {} }\n\
             #[path = \"away.rs\"]\n#[cfg(test)]\nmod first;\n\
             #[cfg(test)]\nmod nest {\npub(super) mod deep;\npub(crate) mod helper;\n\
             #[path = \"near.rs\"]\nmod near;\n}\n\
             mod outer { mod inner; }\n\
             #[cfg(test)]\nmod climb {\n#[path = \"../sib/up.rs\"]\nmod up;\n}\n\
             #[cfg(test)]\n#[path = \"./sib/../sib/top.rs\"]\nmod top;\n\
             #[cfg(test)]\nmod two_up {\n#[path = \"../../src/two/lib_inline.rs\"]\nmod env;\n}",
        ),
        file(
            "x/src/hang.rs",
            "pub fn production() {}\n\
             #[cfg(test)]\nmod tests;\n\
             #[cfg(test)]\nmod by_helper {\n\
                 fn through_testenv() { let scratch = ScratchDir::new(\"x\"); \
                 crate::testenv::bind_env(scratch.path()); }\n\
                 fn through_nested() { let scratch = ScratchDir::new(\"x\"); \
                 crate::nest::helper::bind_nested(scratch.path()); }\n\
             }",
        ),
        file(
            "x/src/hang/tests.rs",
            &format!(
                "fn in_the_module_file() {binds}\n\
                 #[cfg(test)]\nmod two_up {{\n#[path = \"../../two/tests_inline.rs\"]\nmod env;\n}}\n\
                 #[cfg(test)]\n#[path = \"../../src/two/top.rs\"]\nmod two_top;"
            ),
        ),
        file("x/src/hang/tests/deeper.rs", &format!("fn under_the_module_directory() {binds}")),
        file(
            "x/src/testenv.rs",
            "pub(crate) fn bind_env(dir: &Path) -> UnixListener { UnixListener::bind(dir).unwrap() }",
        ),
        file("x/src/probes/far.rs", &format!("fn at_its_path() {binds}")),
        file("x/src/production.rs", &format!("fn not_test_only() {binds}")),
        file("x/src/plain.rs", &format!("fn ungated() {binds}")),
        file("x/src/inline.rs", &format!("fn no_module_declares() {binds}")),
        file("x/src/hang/tests_too.rs", &format!("fn named_like_the_module() {binds}")),
        file("x/src/away.rs", &format!("fn path_before_cfg() {binds}")),
        file("x/src/nest/deep.rs", &format!("fn in_an_inline_test_module() {binds}")),
        file(
            "x/src/nest/helper.rs",
            "pub(crate) fn bind_nested(dir: &Path) -> UnixListener { UnixListener::bind(dir).unwrap() }",
        ),
        file("x/src/nest/near.rs", &format!("fn at_a_path_in_an_inline_test_module() {binds}")),
        file("x/src/outer/inner.rs", &format!("fn in_an_ungated_inline_module() {binds}")),
        file("x/src/sib/up.rs", &format!("fn climbed_out_of_an_inline_test_module() {binds}")),
        file("x/src/sib/top.rs", &format!("fn at_a_path_through_dot_and_dot_dot() {binds}")),
        file(
            "x/src/two/lib_inline.rs",
            &format!("fn two_levels_up_from_an_inline_module_in_lib() {binds}"),
        ),
        file(
            "x/src/hang/two/tests_inline.rs",
            &format!("fn two_levels_up_from_an_inline_module_in_a_module_file() {binds}"),
        ),
        file("x/src/two/top.rs", &format!("fn two_levels_up_from_a_module_file() {binds}")),
    ];
    assert_eq!(
        test_module_files(&sources),
        [
            "x/src/hang/tests.rs",
            "x/src/hang/tests/deeper.rs",
            "x/src/testenv.rs",
            "x/src/probes/far.rs",
            "x/src/away.rs",
            "x/src/nest/deep.rs",
            "x/src/nest/helper.rs",
            "x/src/nest/near.rs",
            "x/src/sib/up.rs",
            "x/src/sib/top.rs",
            "x/src/two/lib_inline.rs",
            "x/src/hang/two/tests_inline.rs",
            "x/src/two/top.rs"
        ],
        "the files a module gated on `test` is kept in, and only those"
    );
    let (found, _) = long_rooted_sockets(&sources);
    assert_eq!(
        found,
        [
            "x/src/hang.rs:6: fn through_testenv",
            "x/src/hang.rs:7: fn through_nested",
            "x/src/hang/tests.rs:1: fn in_the_module_file",
            "x/src/hang/tests/deeper.rs:1: fn under_the_module_directory",
            "x/src/probes/far.rs:1: fn at_its_path",
            "x/src/away.rs:1: fn path_before_cfg",
            "x/src/nest/deep.rs:1: fn in_an_inline_test_module",
            "x/src/nest/near.rs:1: fn at_a_path_in_an_inline_test_module",
            "x/src/sib/up.rs:1: fn climbed_out_of_an_inline_test_module",
            "x/src/sib/top.rs:1: fn at_a_path_through_dot_and_dot_dot",
            "x/src/two/lib_inline.rs:1: fn two_levels_up_from_an_inline_module_in_lib",
            "x/src/hang/two/tests_inline.rs:1: fn two_levels_up_from_an_inline_module_in_a_module_file",
            "x/src/two/top.rs:1: fn two_levels_up_from_a_module_file"
        ],
        "a test in a test module's own file, or one calling a helper there, and only those"
    );
}

#[test]
fn the_socket_walk_reads_each_shape_of_site() {
    let source = r#"
fn plant(path: &Path) {
    drop(UnixListener::bind(path).unwrap());
}
fn rooted_long() {
    let scratch = ScratchDir::new("x");
    plant(&scratch.join("a.sock"));
}
fn rooted_short() {
    let scratch = ScratchDir::for_sockets("x");
    plant(&scratch.join("a.sock"));
}
fn runtime() {
    let scratch = ScratchDir::resolved("x");
    cmd.env("XDG_RUNTIME_DIR", &*scratch);
}
fn editor_tmpdir() {
    let scratch = ScratchDir::new("x");
    cmd.env("TMPDIR", scratch.path());
}
fn quoted() {
    let scratch = ScratchDir::new("x");
    let text = "UnixListener::bind(";
    // cmd.arg("--listen")
    other.plant(&scratch);
}
fn through_a_caller() {
    let dir = ScratchDir::new("y");
    rooted_short();
}
"#;
    let found: Vec<String> = sockets_under_temp(source, true, &[], &[])
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(
        found,
        [
            "rooted_long",
            "runtime",
            "editor_tmpdir",
            "through_a_caller"
        ],
        "every function that puts a socket under a temp root, and only those"
    );
}

#[test]
fn the_socket_walk_follows_a_method_of_the_same_file() {
    let source = r#"
struct Plant;
impl Plant {
    fn bind_in(&self, dir: &Path) {
        drop(UnixListener::bind(dir).unwrap());
    }
}
fn plant(path: &Path) {
    drop(UnixListener::bind(path).unwrap());
}
fn by_method() {
    let scratch = ScratchDir::new("x");
    Plant.bind_in(scratch.path());
}
fn by_path() {
    let scratch = ScratchDir::new("x");
    Plant::bind_in(&Plant, scratch.path());
}
fn a_method_named_like_a_function() {
    let scratch = ScratchDir::new("x");
    other.plant(scratch.path());
}
"#;
    let found: Vec<String> = sockets_under_temp(source, true, &[], &[])
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(
        found,
        ["by_method", "by_path"],
        "a call to a method that puts a socket, and only those"
    );
}

#[test]
fn the_socket_walk_reads_test_only_code_in_a_source_file() {
    let source = r#"
fn production() {
    let scratch = ScratchDir::new("x");
    drop(UnixListener::bind(scratch.path()).unwrap());
}
#[cfg(not(test))]
fn production_too() {
    let scratch = ScratchDir::new("x");
    drop(UnixListener::bind(scratch.path()).unwrap());
}
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn test_only_function() {
    let scratch = ScratchDir::new("x");
    drop(UnixListener::bind(scratch.path()).unwrap());
}
#[cfg(test)]
impl Plant {
    fn test_only_method(&self) {
        let scratch = ScratchDir::new("x");
        drop(UnixListener::bind(scratch.path()).unwrap());
    }
}
#[cfg(all(test, unix))]
mod tests {
    fn in_a_test_module() {
        let scratch = ScratchDir::new("x");
        drop(UnixListener::bind(scratch.path()).unwrap());
    }
}
"#;
    let found: Vec<String> = sockets_under_temp(source, false, &[], &[])
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(
        found,
        ["test_only_function", "test_only_method", "in_a_test_module"],
        "the test-only code of a source file, and nothing else in it"
    );
}

#[test]
fn the_socket_walk_follows_a_call_into_a_helper_of_another_file() {
    let file = |name: &str, text: &str| (name.to_owned(), text.to_owned());
    let sources = [
        file(
            "view-test-support/src/lib.rs",
            "pub fn listening_child(dir: &Path) { cmd.arg(\"--listen\"); }\n\
             impl ScratchDir {\n\
                 pub fn bind_probe(&self) { UnixListener::bind(self.path()).unwrap(); }\n\
             }",
        ),
        file(
            "x/tests/common/mod.rs",
            "pub fn listener_in(dir: &Path) { UnixListener::bind(dir).unwrap(); }\n\
             pub fn through_support(dir: &Path) { view_test_support::listening_child(dir); }\n\
             pub struct Plant;\n\
             impl Plant {\n\
                 pub fn bind_in(&self, dir: &Path) { UnixListener::bind(dir).unwrap(); }\n\
             }",
        ),
        file(
            "x/tests/common/plants.rs",
            "pub fn bind_nested(dir: &Path) { UnixListener::bind(dir).unwrap(); }",
        ),
        file(
            "x/src/handle.rs",
            "pub fn production() {}\n\
             #[cfg(test)]\n\
             pub(crate) mod plants {\n\
                 pub(crate) fn bind_src(dir: &Path) { UnixListener::bind(dir).unwrap(); }\n\
             }\n\
             #[cfg(test)]\n\
             pub(crate) fn bind_src_fn(dir: &Path) { UnixListener::bind(dir).unwrap(); }",
        ),
        file("x/tests/a.rs", "fn quiet() {}"),
    ];
    let helpers = socket_helpers(&sources);
    let (_, helpers) = helpers.iter().find(|(member, _)| member == "x").unwrap();
    let source = r#"
fn by_common() {
    let scratch = ScratchDir::new("x");
    let _l = common::listener_in(scratch.path());
}
fn by_support() {
    let scratch = ScratchDir::new("x");
    view_test_support::listening_child(scratch.path());
}
fn by_common_through_support() {
    let scratch = ScratchDir::new("x");
    common::through_support(scratch.path());
}
fn by_common_method() {
    let scratch = ScratchDir::new("x");
    let _l = common::Plant.bind_in(scratch.path());
}
fn by_support_method() {
    let scratch = ScratchDir::new("x");
    let _l = scratch.bind_probe();
}
fn by_nested() {
    let scratch = ScratchDir::new("x");
    let _l = common::plants::bind_nested(scratch.path());
}
fn by_src_module() {
    let scratch = ScratchDir::new("x");
    let _l = crate::handle::plants::bind_src(scratch.path());
}
fn by_src_function() {
    let scratch = ScratchDir::new("x");
    let _l = crate::handle::bind_src_fn(scratch.path());
}
fn short() {
    let scratch = ScratchDir::for_sockets("x");
    common::listener_in(scratch.path());
}
fn a_method_named_like_a_helper() {
    let scratch = ScratchDir::new("x");
    other.listener_in(scratch.path());
}
"#;
    let found: Vec<String> = sockets_under_temp(source, true, &[], helpers)
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(
        found,
        [
            "by_common",
            "by_support",
            "by_common_through_support",
            "by_common_method",
            "by_support_method",
            "by_nested",
            "by_src_module",
            "by_src_function"
        ],
        "a socket put by a helper of another file, and only those"
    );
}

/// What starts an editor that is no child of the test, as written in test
/// code: a typed `:restart`, whose server the old one starts, a detachable
/// session, whose server outlives view, and the calls that start a server
/// detached or on the far side of a launch.
const UNPARENTED_STARTS: &[&str] = &[
    "command(\"restart",
    "issue(\"restart",
    "stop_after(\"restart",
    "stop_after(\"noautocmd restart",
    ":restart",
    "| restart\"",
    "\"--detachable\"",
    "\"--session\"",
    "spawn_detached(",
    "spawn_server(",
    "launch_remote(",
];

/// The guards that end such an editor on every exit path, a failed
/// assertion included.
const REAPING_GUARDS: &[&str] = &[
    "Stray::holding(",
    "Stray::holding_dir(",
    "Stray::new(",
    "StrayLedger::new(",
    "ServerGuard::new(",
];

/// A file holding an [`UNPARENTED_STARTS`] site whose function binds no
/// [`REAPING_GUARDS`] guard, as (path under `crates/`, a token the file holds that the
/// grounds rest on, the grounds): an editor ended by a guard of the file's
/// own, or a site that starts no editor.
const DECLARED_STARTS: &[(&str, &str, &str)] = &[
    (
        "view/src/main.rs",
        "Cli::parse_from(",
        "parses the session flags and starts nothing",
    ),
    (
        "view/src/sessions.rs",
        "parse_from(",
        "parses the session flags and starts nothing",
    ),
    (
        "view-core/src/native/submit_hold/commands.rs",
        "fn a_replacing_command_is_read_with_its_abbreviations(",
        "reads the text of a typed line in a crate that starts no process",
    ),
    (
        "view-core/src/native/submit_hold/replace.rs",
        "fn keys_typed_behind_each_replacing_command_reach_the_next_editor_whole(",
        "reads the text of a typed line in a crate that starts no process",
    ),
    (
        "view-proc/src/lib.rs",
        "Command::new(\"sleep\")",
        "detaches a `sleep` or a shell, which the test kills itself",
    ),
    (
        "view-bench/src/scenarios/reattach.rs",
        "fn the_session_flag_stands_ahead_of_the_file_operand(",
        "asserts the arguments a bench session's spec carries and starts nothing",
    ),
    (
        "view-harness/src/bin/bench/taps_rows.rs",
        "fn only_the_detachable_row_types_its_input_over_a_session(",
        "asserts the arguments a bench session's spec carries and starts nothing",
    ),
];

#[test]
fn every_test_starting_an_editor_it_does_not_parent_reaps_it() {
    let mut unreaped_sites = Vec::new();
    let mut used = vec![0_usize; DECLARED_STARTS.len()];
    let sources = common::workspace_test_sources();
    let holders = guard_holders(&sources);
    for (name, text) in sources {
        if name == SELF_SOURCE {
            continue;
        }
        let sites = unreaped(&name, &text, &holders);
        if sites.is_empty() {
            continue;
        }
        match DECLARED_STARTS.iter().position(|(file, ..)| *file == name) {
            Some(at) if text.contains(DECLARED_STARTS[at].1) => used[at] += 1,
            _ => unreaped_sites.extend(sites),
        }
    }
    assert!(
        unreaped_sites.is_empty(),
        "a function naming a start of an editor the test does not parent \
         (a restart, a detachable or session launch, a detached or remote \
         spawn) binds no reaping guard in its own body; bind a \
         `view_test_support::reap::Stray::holding` on the editor's socket, \
         or `Stray::holding_dir` on its runtime directory, before the \
         start:\n{}",
        unreaped_sites.join("\n")
    );
    let unused: Vec<_> = DECLARED_STARTS
        .iter()
        .zip(&used)
        .filter(|(_, used)| **used == 0)
        .map(|((file, guard, _), _)| format!("{file}: {guard}"))
        .collect();
    assert!(
        unused.is_empty(),
        "a declared start names a file with no unparented start, or a token \
         the file no longer holds; remove it:\n{}",
        unused.join("\n")
    );
}

#[test]
fn the_reaping_rule_reads_a_planted_site() {
    let bare = "fn t() {\n    let _ = engine.handle.command(\"restart\");\n}\n";
    assert_eq!(
        unreaped("planted.rs", bare, &[]),
        ["planted.rs:2: command(\"restart"]
    );
    let guarded = format!(
        "fn t() {{\n    let _g = Stray::holding(sock);\n{}",
        &bare[9..]
    );
    assert!(unreaped("planted.rs", &guarded, &[]).is_empty());
    let guarded_elsewhere = format!("fn g() {{\n    let _g = Stray::holding(sock);\n}}\n{bare}");
    assert_eq!(
        unreaped("planted.rs", &guarded_elsewhere, &[]),
        ["planted.rs:5: command(\"restart"]
    );
    let held = guard_holders(&[("held.rs".to_owned(), guarded_elsewhere.clone())]);
    assert_eq!(held, ["g"]);
    let through_a_holder = bare.replace("    let _ =", "    g();\n    let _ =");
    assert!(unreaped("planted.rs", &through_a_holder, &held).is_empty());
    let through_a_helper = format!(
        "fn h() {{\n    g();\n}}\n{}",
        bare.replace("    let _ =", "    h();\n    let _ =")
    );
    assert!(unreaped("planted.rs", &through_a_helper, &held).is_empty());
    let held_type = "struct Launch {\n    _servers: Stray,\n}\n";
    let held = guard_holders(&[("held.rs".to_owned(), held_type.to_owned())]);
    assert_eq!(held, ["Launch"]);
    let method = format!("impl Launch {{\n{bare}}}\n");
    assert!(unreaped("planted.rs", &method, &held).is_empty());
    let unrelated = "// a `:restart` in a comment\nrecovery::restart_engine(a);\n";
    assert!(unreaped("planted.rs", unrelated, &[]).is_empty());
}

/// Every `Stray::if_started` guard per file, as (path under `crates/`, how
/// many, the grounds): a guard whose drop proves nothing, since the test
/// never sees its process running, so its marker is checked by no run.
const UNPROVEN_GUARDS: &[(&str, usize, &str)] = &[
    (
        "view-engine/src/sessions.rs",
        2,
        "a refused spawn starts no server, and the one a failed attach \
         started is killed inside the spawn",
    ),
    (
        "view/tests/common/sessions.rs",
        2,
        "a launch with no session, or a refused one, starts no server; \
         both directory guards are proven against each running server a \
         session pid file names",
    ),
    (
        "view/tests/sessions_live.rs",
        1,
        "every refusal is of a launch that starts no server",
    ),
    (
        "view-test-support/src/reap.rs",
        1,
        "the test of the guard itself",
    ),
];

#[test]
fn every_guard_left_unproven_is_declared_with_its_grounds() {
    let mut found: Vec<(String, usize)> = common::workspace_test_sources()
        .into_iter()
        .filter(|(name, _)| name != SELF_SOURCE)
        .map(|(name, text)| (name, blank_non_code(&text).matches(".if_started()").count()))
        .filter(|(_, count)| *count > 0)
        .collect();
    found.sort();
    let mut declared: Vec<(String, usize)> = UNPROVEN_GUARDS
        .iter()
        .map(|(file, count, _)| ((*file).to_owned(), *count))
        .collect();
    declared.sort();
    assert_eq!(
        found, declared,
        "a reaping guard made with `if_started` fails no run when its marker \
         names nothing; call `held` or `assert_held` where its process runs, \
         or declare the file's count in UNPROVEN_GUARDS with the grounds"
    );
}

/// The guard types a struct's field can hold.
const GUARD_TYPES: &[&str] = &["Stray", "StrayLedger", "ServerGuard"];

/// Every name in `sources` that holds a [`REAPING_GUARDS`] guard itself: a
/// struct with a field of a [`GUARD_TYPES`] type, and a function whose body
/// binds a guard, recorded by its `impl`'s type where it has one, since a
/// method's own name (`new`) says nothing of its type.
fn guard_holders(sources: &[(String, String)]) -> Vec<String> {
    let mut names = Vec::new();
    for (_, text) in sources {
        let code = blank_non_code(text);
        names.extend(functions(&code).into_iter().filter_map(|(named, body)| {
            REAPING_GUARDS
                .iter()
                .any(|guard| body.contains(guard))
                .then_some(named)
        }));
        for (start, _) in code.match_indices("struct ") {
            let named: String = code[start + 7..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if let Some((open, close)) = body_after(&code, start) {
                if GUARD_TYPES
                    .iter()
                    .any(|ty| holds_word(&code[open..close], ty))
                {
                    names.push(named);
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// `holders`, with every function of blanked `code` that names one, and
/// every function naming one of those, added: a helper of the same file
/// that calls a guarding helper holds its guard too.
fn file_holders(code: &str, holders: &[String]) -> Vec<String> {
    let functions = functions(code);
    let mut names = holders.to_vec();
    loop {
        let before = names.len();
        for (named, body) in &functions {
            if !names.contains(named) && names.iter().any(|held| holds_word(body, held)) {
                names.push(named.clone());
            }
        }
        if names.len() == before {
            return names;
        }
    }
}

/// Every function of blanked `code` with a body, as (its `impl`'s type, or
/// its own name outside one, its signature and body).
fn functions(code: &str) -> Vec<(String, &str)> {
    code.match_indices("fn ")
        .filter_map(|(start, _)| {
            let (_, close) = body_after(code, start)?;
            let named = impl_type(code, start).unwrap_or_else(|| {
                code[start + 3..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect()
            });
            (!named.is_empty()).then_some((named, &code[start..close]))
        })
        .collect()
}

/// The type of the innermost `impl` block in blanked `code` holding `at`.
fn impl_type(code: &str, at: usize) -> Option<String> {
    code.match_indices("impl")
        // an item's `impl` opens its line; one in a signature is a type
        .filter(|(start, _)| {
            let line = code[..*start].rfind('\n').map_or(0, |n| n + 1);
            *start < at && code[line..*start].trim().is_empty()
        })
        .filter_map(|(start, _)| {
            let (open, close) = body_after(code, start)?;
            (open < at && at < close).then_some((start, open))
        })
        .last()
        .map(|(start, open)| {
            let head = &code[start + 4..open];
            let ty = head.rsplit(" for ").next().unwrap_or(head).trim_start();
            let ty = ty.strip_prefix('<').map_or(ty, |rest| {
                rest.split_once('>')
                    .map_or(rest, |(_, after)| after)
                    .trim_start()
            });
            ty.chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect()
        })
}

/// Whether `code` holds `word` with no identifier character on either side.
fn holds_word(code: &str, word: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    code.match_indices(word).any(|(at, _)| {
        !code[..at].chars().next_back().is_some_and(ident)
            && !code[at + word.len()..].chars().next().is_some_and(ident)
    })
}

/// Every [`UNPARENTED_STARTS`] site in the test code `text` of `name` whose
/// innermost enclosing function neither binds a [`REAPING_GUARDS`] guard
/// nor names one of `holders` ([`guard_holders`]), or a function of this
/// file that does, in its signature or body, and sits in no `impl` of one,
/// as `name:line: token`. A token after `//` on its line is a comment's.
fn unreaped(name: &str, text: &str, holders: &[String]) -> Vec<String> {
    let code = blank_non_code(text);
    let holders = file_holders(&code, holders);
    let in_holder_impl = |at: usize| impl_type(&code, at).is_some_and(|ty| holders.contains(&ty));
    let guarded = |at: usize| {
        enclosing_function(&code, at).is_some_and(|(_, open, close)| {
            // the signature counts: a fixture passed in holds its guard
            let head = code[..open].rfind("fn ").unwrap_or(open);
            let body = &code[head..close];
            REAPING_GUARDS.iter().any(|guard| body.contains(guard))
                || holders.iter().any(|h| holds_word(body, h))
        }) || in_holder_impl(at)
    };
    let mut sites: Vec<(usize, &str)> = UNPARENTED_STARTS
        .iter()
        .flat_map(|token| text.match_indices(token).map(|(at, _)| (at, *token)))
        .filter(|(at, token)| {
            let word = token.ends_with(|c: char| c.is_alphanumeric());
            let next = text[at + token.len()..].chars().next();
            !(word && next.is_some_and(|c| c.is_alphanumeric() || c == '_'))
        })
        .filter(|(at, _)| {
            let line_start = text[..*at].rfind('\n').map_or(0, |n| n + 1);
            !text[line_start..*at].contains("//")
        })
        .filter(|(at, _)| !guarded(*at))
        .collect();
    sites.sort_unstable();
    sites
        .into_iter()
        .map(|(at, token)| format!("{name}:{}: {token}", line_of(text, at)))
        .collect()
}

/// This file, which quotes every token the walks above look for.
const SELF_SOURCE: &str = "view-oracle/tests/nvim_sockets.rs";

/// What writes into the runtime directory from test code: a socket
/// directory made there, and an engine told to put its socket there.
const RUNTIME_WRITES: &[&str] = &["SocketDir::create()", "with_isolated_sockets(false)"];

/// A file that writes into the runtime directory from test code and hands
/// none of its processes a scratch `XDG_RUNTIME_DIR`, as (path under
/// `crates/`, the grounds).
const RUNTIME_WRITERS: &[(&str, &str)] = &[];

#[test]
fn every_test_writing_into_the_runtime_directory_runs_under_a_scratch_one() {
    let mut unscratched = Vec::new();
    let mut used = vec![0_usize; RUNTIME_WRITERS.len()];
    for (name, text) in common::workspace_test_sources() {
        if name == SELF_SOURCE {
            continue;
        }
        let sites = runtime_writes(&name, &text);
        if sites.is_empty() {
            continue;
        }
        match RUNTIME_WRITERS.iter().position(|(file, _)| *file == name) {
            Some(at) => used[at] += 1,
            None => unscratched.extend(sites),
        }
    }
    assert!(
        unscratched.is_empty(),
        "a test file that makes a socket directory in the runtime directory \
         (`SocketDir::create()`, `with_isolated_sockets(false)`, or an \
         `Engine::spawn` of an inline `EngineConfig::default()`) sets no \
         scratch `XDG_RUNTIME_DIR`, so it writes into the directory every \
         editor of the person running it shares; use \
         `view_engine::SocketDir::isolated` or `EngineConfig::isolated`, or \
         re-execute the test with a scratch `XDG_RUNTIME_DIR`:\n{}",
        unscratched.join("\n")
    );
    let unused: Vec<_> = RUNTIME_WRITERS
        .iter()
        .zip(&used)
        .filter(|(_, used)| **used == 0)
        .map(|((file, _), _)| (*file).to_string())
        .collect();
    assert!(
        unused.is_empty(),
        "a runtime writer names a file that writes nothing there; remove \
         it:\n{}",
        unused.join("\n")
    );
}

#[test]
fn the_runtime_rule_reads_a_planted_site() {
    let bare =
        "fn t() {\n    let e = Engine::spawn(\n        EngineConfig::default(),\n    );\n}\n";
    assert_eq!(
        runtime_writes("planted.rs", bare),
        ["planted.rs:2: Engine::spawn(EngineConfig::default())"]
    );
    let isolated = bare.replace("default()", "default().with_isolated_sockets(true)");
    assert!(runtime_writes("planted.rs", &isolated).is_empty());
    let remote = bare.replace("default()", "default().with_remote(spec)");
    assert!(runtime_writes("planted.rs", &remote).is_empty());
    let made = "fn t() {\n    let s = SocketDir::create();\n}\n";
    assert_eq!(
        runtime_writes("planted.rs", made),
        ["planted.rs:2: SocketDir::create()"]
    );
    let scratch = format!("{made}fn p() {{ c.env(\"XDG_RUNTIME_DIR\", rt); }}\n");
    assert!(runtime_writes("planted.rs", &scratch).is_empty());
    let tuple = format!("{made}const E: (&str, &str) = (\"XDG_RUNTIME_DIR\", \"/r\");\n");
    assert!(runtime_writes("planted.rs", &tuple).is_empty());
    let read = format!("{made}fn p() {{ std::env::var(\"XDG_RUNTIME_DIR\"); }}\n");
    assert_eq!(
        runtime_writes("planted.rs", &read),
        ["planted.rs:2: SocketDir::create()"]
    );
}

/// Every place in the test code `text` of `name` that writes into the
/// runtime directory, as `name:line: what`: a [`RUNTIME_WRITES`] token, or a
/// local `Engine::spawn` of `EngineConfig::default()` left to that
/// placement. None when the file sets `XDG_RUNTIME_DIR` for a process,
/// through `.env("XDG_RUNTIME_DIR", ..)` or a `("XDG_RUNTIME_DIR", ..)` pair,
/// which a re-executed copy of the test inherits; a read of it counts for
/// nothing.
fn runtime_writes(name: &str, text: &str) -> Vec<String> {
    let code = blank_non_code(text);
    let key = "\"XDG_RUNTIME_DIR\"";
    let scratch = text.match_indices(key).any(|(at, _)| {
        code.as_bytes().get(at) == Some(&b'"')
            && code[..at].trim_end().ends_with('(')
            && code[at + key.len()..].trim_start().starts_with(',')
    });
    if scratch {
        return Vec::new();
    }
    let mut sites: Vec<(usize, String)> = RUNTIME_WRITES
        .iter()
        .flat_map(|token| {
            code.match_indices(token)
                .map(|(at, _)| (at, (*token).to_string()))
        })
        .collect();
    for (at, _) in code.match_indices("Engine::spawn(") {
        let open = at + "Engine::spawn".len();
        let Some(close) = closing(&code, open) else {
            continue;
        };
        let arg = &code[open..close];
        if arg.contains("EngineConfig::default()")
            && !arg.contains("with_isolated_sockets(true)")
            && !arg.contains("with_remote(")
        {
            sites.push((at, "Engine::spawn(EngineConfig::default())".to_string()));
        }
    }
    sites.sort();
    sites
        .into_iter()
        .map(|(at, what)| format!("{name}:{}: {what}", line_of(text, at)))
        .collect()
}
