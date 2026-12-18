//! Live-nvim proof of the three CLI mechanisms the differential corpus
//! cannot express, because each is about what a real child process does
//! with its arguments, environment, and file descriptors rather than about
//! decoding a key script:
//!
//! - `:cq N` really propagates as the child's own exit code, which is what
//!   `Engine::wait_exit` (and `runtime::run`'s `Effect::Quit` mapping) reads.
//! - `--clean` really suppresses a user's own config, the way `nvim --clean`
//!   itself defines the flag -- distinct from `EngineConfig::isolated`,
//!   which this crate reserves for the oracle/measurement matrix.
//! - The stdin relay really lands piped content in nvim's first buffer via
//!   `stdin_fd`, the mechanism `ui_attach_with_stdin_relay` arms.
//! - `view doctor` starts the editor it reports on without running the
//!   user's config, exits with the status its report gives, downloads
//!   and installs no agent adapter, and prints no credential planted in its
//!   config file or environment.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use view_engine::process::{Engine, EngineConfig};
use view_test_support::ScratchDir;

/// A fixture `nvim/init.lua` under its own `XDG_CONFIG_HOME`, so a run that
/// does not pass `--clean` sources it as an ordinary user config would, and
/// a run that does pass `--clean` proves the flag suppressed it -- not that
/// nothing pointed at it in the first place.
///
/// A global variable, not an option: nvim's own option defaults are
/// version-dependent (this pin's `laststatus` default is already `2`, the
/// same value an earlier draft of this fixture tried to distinguish
/// `--clean` with), while a global variable nobody but this file's
/// `init.lua` sets can only exist because that file ran.
fn config_home(name: &str) -> ScratchDir {
    let dir = ScratchDir::new(&format!("cli-live-{name}")).unwrap();
    std::fs::create_dir_all(dir.join("nvim")).unwrap();
    std::fs::write(
        dir.join("nvim").join("init.lua"),
        "vim.g.view_config_probe = 1\n",
    )
    .unwrap();
    dir
}

/// The engine config `view`'s own `--clean` flag produces, per
/// `main::engine_config`: `EngineConfig::default()` plus the bare
/// `--clean` argument, never `EngineConfig::isolated`. Reproduced here
/// rather than calling into the bin crate, which an integration test
/// cannot link against; `main.rs`'s own
/// `clean_appends_only_the_clean_flag_never_isolateds_extra_n_or_hermetic_env`
/// pins that this is what it builds.
fn clean_cfg(config_home: &std::path::Path) -> EngineConfig {
    EngineConfig::default()
        .with_arg("--clean")
        .with_env("XDG_CONFIG_HOME", config_home)
}

fn unclean_cfg(config_home: &std::path::Path) -> EngineConfig {
    EngineConfig::default().with_env("XDG_CONFIG_HOME", config_home)
}

#[test]
fn without_clean_the_fixture_config_is_sourced() {
    let dir = config_home("sanity");
    let engine = Engine::spawn(unclean_cfg(&dir)).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert_eq!(
        engine
            .handle
            .eval_str("exists('g:view_config_probe')")
            .unwrap(),
        "1",
        "the fixture's own init.lua never took effect, so --clean's test below proves nothing"
    );
}

#[test]
fn clean_suppresses_the_users_own_config() {
    let dir = config_home("clean");
    let engine = Engine::spawn(clean_cfg(&dir)).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert_eq!(
        engine
            .handle
            .eval_str("exists('g:view_config_probe')")
            .unwrap(),
        "0",
        "--clean must suppress the fixture's init.lua, and nothing else \
         could have set g:view_config_probe"
    );
}

// `clean_never_carries_isolateds_extra_n_or_hermetic_environment` used to
// live here, re-spelling `main::engine_config`'s `--clean` shape against a
// test-local `clean_cfg` helper this file cannot assert is what production
// actually builds (an integration test cannot link against `main.rs`'s
// private items). `main.rs`'s own
// `clean_appends_only_the_clean_flag_never_isolateds_extra_n_or_hermetic_env`
// asserts the identical shape against the real `engine_config`, so this
// duplicate closed rather than moved.

#[test]
fn cq_propagates_as_the_childs_own_exit_code() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    // `command`, not `input`/`feed_keys`: those two queue typeahead and
    // return before nvim has actually run it, which raced `wait_exit`'s own
    // `qa!` below into exiting the process first with code 0 on an earlier
    // run of this test. `command("cq 3")` runs synchronously and never
    // answers because the process exits mid-request, so its own `Err` is
    // the barrier: it only returns once the exit has genuinely already
    // happened.
    let barrier = engine.handle.command("cq 3");
    assert!(
        barrier.is_err(),
        "cq 3 must end the connection without a reply, got {barrier:?}"
    );
    let info = engine.wait_exit();
    assert_eq!(
        info.code,
        Some(3),
        ":cq 3 must reach the caller as the child's real exit status, \
         which runtime::run's Effect::Quit mapping and this process's own \
         exit code both read verbatim"
    );
    assert!(!info.by_signal, "a normal :cq exit is not a signal death");
}

#[cfg(unix)]
#[test]
fn piped_stdin_lands_in_the_first_buffer_via_the_relay_fd() {
    use std::os::fd::AsFd;

    // A regular file rather than an actual OS pipe: what `with_stdin_relay`
    // dup2s onto the child's fd 3 is any readable descriptor, and a file
    // exercises the identical dup2 path `ls | view -` would without this
    // crate depending on a pipe-construction crate just for a test.
    let dir = ScratchDir::new("cli-live-stdin-relay").unwrap();
    let content = dir.join("stdin.txt");
    std::fs::write(
        &content,
        "hello from the pipe
",
    )
    .unwrap();
    let source = std::fs::File::open(&content).unwrap();

    let cfg = EngineConfig::isolated()
        .with_arg("-")
        .with_stdin_relay(source.as_fd().try_clone_to_owned().unwrap());
    let mut engine = Engine::spawn(cfg).unwrap();
    engine
        .handle
        .ui_attach_with_stdin_relay(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    assert_eq!(
        engine.handle.eval_str("getline(1)").unwrap(),
        "hello from the pipe",
        "the relayed fd's content must land in buffer 1, the way nvim's \
         own ui-startup-stdin documents stdin_fd behaving"
    );
    let _ = engine.wait_exit();
}

/// How long a `view doctor` run may take: a terminal-less run asks no
/// terminal, and the editor's handshake is bounded by its own timeout.
#[cfg(unix)]
const DOCTOR_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// `view doctor` with `args` after it, in `home` with no terminal.
#[cfg(unix)]
fn doctor(home: &ScratchDir, args: &[&str]) -> std::process::Output {
    doctor_with(home, args, &[])
}

/// Whether `report` has a `version` row, and it is no problem: the
/// version an editor reports depends on the host's editor, and a row of
/// another version is a warning or a note.
#[cfg(unix)]
fn has_a_working_version_row(report: &str) -> bool {
    report.lines().any(|line| {
        let mut words = line.split_whitespace();
        let mark = words.next();
        words.next() == Some("version") && mark.is_some_and(|mark| mark != "PROBLEM")
    })
}

/// `view doctor` with `args` after it, in `home` with no terminal and
/// each of `vars` set.
#[cfg(unix)]
fn doctor_with(
    home: &ScratchDir,
    args: &[&str],
    vars: &[(&str, &std::ffi::OsStr)],
) -> std::process::Output {
    let args: Vec<&std::ffi::OsStr> = std::iter::once("doctor")
        .chain(args.iter().copied())
        .map(std::ffi::OsStr::new)
        .collect();
    common::run_view_with(home, None, &args, DOCTOR_BUDGET, vars)
}

/// This process's `PATH` with the committed folder holding stand-in `node`
/// and `npm` in front of it, so the agent's runtime is found whatever the
/// host carries.
#[cfg(unix)]
fn path_with_a_runtime() -> std::ffi::OsString {
    let runtime = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures/doctor-runtime");
    let host = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(runtime).chain(std::env::split_paths(&host))).unwrap()
}

#[cfg(unix)]
#[test]
fn view_doctor_prints_every_section_and_exits_zero_on_a_working_setup() {
    let home = ScratchDir::for_sockets("doctor-working").unwrap();
    let path = path_with_a_runtime();
    let out = doctor_with(&home, &[], &[("PATH", &path)]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for title in [
        "Config",
        "Engine",
        "Terminal",
        "Features",
        "AI",
        "Media",
        "Browser",
        "Variables",
        "Try",
    ] {
        assert!(said.contains(&format!("\n{title}\n")), "no {title}: {said}");
    }
    assert!(has_a_working_version_row(&said), "{said}");
    assert!(said.trim_end().ends_with(" 0 problems"), "{said}");
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn view_doctor_exits_one_when_the_named_editor_is_missing() {
    let home = ScratchDir::for_sockets("doctor-missing").unwrap();
    let missing = home.join("no-such-nvim");
    let out = doctor(&home, &["--nvim-bin", missing.to_str().unwrap()]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("PROBLEM  editor"), "{said}");
    let words = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("--nvim-bin names a file that is not there;"),
        "{said}"
    );
    assert!(said.contains("\n             view doctor\n"), "{said}");
    assert!(
        said.trim_end().ends_with(" problem (Engine: editor)"),
        "{said}"
    );
}

#[cfg(unix)]
#[test]
fn view_doctor_never_runs_the_users_config() {
    let home = ScratchDir::for_sockets("doctor-config").unwrap();
    let marker = home.join("init-ran");
    let config = home.join("config");
    std::fs::create_dir_all(config.join("nvim")).unwrap();
    std::fs::write(
        config.join("nvim").join("init.lua"),
        format!(
            "vim.fn.writefile({{'ran'}}, {:?})\n",
            marker.to_str().unwrap()
        ),
    )
    .unwrap();
    let out = doctor(&home, &["engine"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(has_a_working_version_row(&said), "{said}");
    assert!(!said.contains("\nConfig\n"), "{said}");
    assert!(
        !marker.exists(),
        "view doctor ran the user's init.lua: {said}"
    );
    // the same config does run under a session's attach, so its absence
    // above is the doctor's doing
    let engine = Engine::spawn(
        EngineConfig::default()
            .with_env("XDG_CONFIG_HOME", &config)
            .with_isolated_sockets(true),
    )
    .unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert_eq!(engine.handle.eval_str("1").unwrap(), "1");
    assert!(
        marker.exists(),
        "the fixture's init.lua never ran under an attach"
    );
}

#[cfg(unix)]
#[test]
fn view_doctor_refuses_a_word_that_names_no_section() {
    let home = ScratchDir::for_sockets("doctor-word").unwrap();
    let out = doctor(&home, &["plugins"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("`plugins` names no section of view doctor"),
        "{err}"
    );
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
}

#[cfg(unix)]
#[test]
fn view_doctor_config_lists_every_key() {
    let home = ScratchDir::for_sockets("doctor-keys").unwrap();
    let out = doctor(&home, &["config"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    for key in view_native::config::keys() {
        let name = format!("{}.{}", key.table, key.key);
        assert!(
            said.lines()
                .any(|line| line.split_whitespace().nth(1) == Some(&name)),
            "{name} is not listed: {said}"
        );
    }
    assert!(!said.contains("\nEngine\n"), "{said}");
}

#[cfg(unix)]
#[test]
fn view_doctor_with_no_terminal_says_so_and_asks_nothing() {
    let home = ScratchDir::for_sockets("doctor-no-terminal").unwrap();
    let out = doctor(&home, &["terminal"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    let words = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("this run has no terminal to ask; run view doctor in the terminal you use"),
        "{said}"
    );
    assert!(!said.contains('\x1b'), "{said:?}");
    for never in ["no answer", "assumed"] {
        assert!(!said.contains(never), "{never}: {said}");
    }
}

/// The sections `view doctor <word>` prints, and nothing else beside them.
#[cfg(unix)]
fn sections(report: &str) -> Vec<&str> {
    report
        .lines()
        .filter(|line| line.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
        .collect()
}

#[cfg(unix)]
#[test]
fn view_doctor_ai_downloads_and_installs_nothing() {
    let home = ScratchDir::for_sockets("doctor-agent").unwrap();
    let out = doctor(&home, &["ai"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(sections(&said), ["AI"], "{said}");
    assert!(
        said.contains(&format!(
            "view speaks ACP version {}",
            view_ai::PROTOCOL_VERSION
        )),
        "{said}"
    );
    assert!(
        said.lines()
            .any(|line| line.contains(" adapter ") && line.ends_with("fetched on first use")),
        "{said}"
    );
    // the run's cache home is where the adapter would be downloaded to
    let cached: Vec<_> = std::fs::read_dir(home.join("cache"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(cached.is_empty(), "view doctor wrote {cached:?}");
}

#[cfg(unix)]
#[test]
fn view_doctor_ai_on_an_unreadable_ai_table_is_a_problem() {
    let home = ScratchDir::for_sockets("doctor-ai-broken").unwrap();
    std::fs::create_dir_all(home.join("config/view")).unwrap();
    std::fs::write(
        home.join("config/view/view.toml"),
        "[ai]\nfleet = \"often\"\n",
    )
    .unwrap();
    let out = doctor(&home, &["ai"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert_eq!(sections(&said), ["AI"], "{said}");
    let first = said.lines().nth(3).unwrap_or_default();
    assert!(first.starts_with("  PROBLEM  [ai]"), "{said}");
    let words = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("; until it is fixed, view uses the default agent"),
        "{said}"
    );
}

/// The text that stands in for a credential in every planted value.
#[cfg(unix)]
const MARKER: &str = "PLANTED-c41e";

#[cfg(unix)]
#[test]
fn view_doctor_never_prints_a_planted_credential() {
    let home = ScratchDir::for_sockets("doctor-secret").unwrap();
    std::fs::create_dir_all(home.join("config/view")).unwrap();
    std::fs::write(
        home.join("config/view/view.toml"),
        format!(
            "[browser]\nhome = \"https://example.com/?token={MARKER}\"\n\n\
             [ai]\nagent = [\"my-agent\", \"--api-key\", \"{MARKER}\"]\n"
        ),
    )
    .unwrap();
    let agent = format!("my-agent --token {MARKER}");
    let home_url = format!("https://ada:{MARKER}@example.com/");
    let from_variables: [(&str, &std::ffi::OsStr); 2] = [
        ("VIEW_AI_AGENT", agent.as_ref()),
        ("VIEW_BROWSER_HOME", home_url.as_ref()),
    ];
    for vars in [&[][..], &from_variables[..]] {
        for args in [&[][..], &["config"][..], &["ai"][..], &["variables"][..]] {
            let out = doctor_with(&home, args, vars);
            let said = String::from_utf8_lossy(&out.stdout);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                !said.contains(MARKER) && !err.contains(MARKER),
                "{args:?} {vars:?}:\n{said}{err}"
            );
        }
    }
    let out = doctor_with(&home, &["ai"], &[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("my-agent not found"), "{said}");
}

#[cfg(unix)]
#[test]
fn view_doctor_media_and_browser_print_their_sections_with_no_problem() {
    for (word, title, first) in [
        ("media", "Media", "player"),
        ("browser", "Browser", "browser"),
    ] {
        let home = ScratchDir::for_sockets("doctor-tiles").unwrap();
        let out = doctor(&home, &[word]);
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert_eq!(sections(&said), [title], "{said}");
        assert!(
            said.lines()
                .any(|line| line.split_whitespace().nth(1) == Some(first)),
            "{said}"
        );
        assert!(!said.contains('\x1b'), "{said:?}");
    }
}

/// This process's `PATH` with the committed folder `fixture` in front of
/// it, so the `tmux` the doctor runs is the stand-in it holds.
#[cfg(unix)]
fn path_with_tmux(fixture: &str) -> std::ffi::OsString {
    let stand_in = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures")
        .join(fixture);
    let host = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(stand_in).chain(std::env::split_paths(&host))).unwrap()
}

/// The `tmux` row of `report` and the lines under it, up to the next row.
#[cfg(unix)]
fn tmux_row(report: &str) -> Vec<&str> {
    let mut lines = report
        .lines()
        .skip_while(|line| line.split_whitespace().nth(1) != Some("tmux"));
    let mut row: Vec<&str> = lines.next().into_iter().collect();
    row.extend(lines.take_while(|line| line.starts_with("         ")));
    row
}

#[cfg(unix)]
#[test]
fn view_doctor_inside_tmux_3_2_or_later_says_a_copy_goes_through_tmux_at_its_default_setting() {
    let home = ScratchDir::for_sockets("doctor-tmux-external").unwrap();
    let path = path_with_tmux("doctor-tmux-external");
    let tmux = std::ffi::OsStr::new("/tmp/tmux-1000/default,4242,0");
    let pane = std::ffi::OsStr::new("%0");
    let out = doctor_with(
        &home,
        &["terminal"],
        &[("PATH", &path), ("TMUX", tmux), ("TMUX_PANE", pane)],
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    let row = tmux_row(&said);
    assert_eq!(
        row,
        ["  ok       tmux                a copy goes through tmux 3.7c"],
        "{said}"
    );
    let pictures: Vec<&str> = said
        .lines()
        .skip_while(|line| !line.contains(" tmux pictures "))
        .collect();
    assert!(
        pictures.first().is_some_and(
            |line| line.starts_with("  note ") && line.ends_with("allow-passthrough is off")
        ),
        "{said}"
    );
    assert!(
        pictures
            .iter()
            .any(|line| line.trim() == "tmux set -g allow-passthrough on"),
        "{said}"
    );
    let no_pane = doctor_with(&home, &["terminal"], &[("PATH", &path), ("TMUX", tmux)]);
    let said = String::from_utf8_lossy(&no_pane.stdout);
    assert!(
        tmux_row(&said).first().is_some_and(
            |line| line.starts_with("  note ") && line.ends_with("TMUX_PANE is not set")
        ),
        "{said}"
    );
    let outside = doctor_with(&home, &["terminal"], &[("PATH", &path)]);
    let said = String::from_utf8_lossy(&outside.stdout);
    assert!(tmux_row(&said).is_empty(), "{said}");
}

#[cfg(unix)]
#[test]
fn view_doctor_inside_an_older_tmux_that_keeps_a_copy_names_the_line_that_fixes_it() {
    let home = ScratchDir::for_sockets("doctor-tmux-old").unwrap();
    let path = path_with_tmux("doctor-tmux-old");
    let tmux = std::ffi::OsStr::new("/tmp/tmux-1000/default,4242,0");
    let pane = std::ffi::OsStr::new("%0");
    let out = doctor_with(
        &home,
        &["terminal"],
        &[("PATH", &path), ("TMUX", tmux), ("TMUX_PANE", pane)],
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    let row = tmux_row(&said);
    // warn or note turns on whether this host opens a display's clipboard,
    // which the row tests decide
    assert!(
        row.first()
            .is_some_and(|line| line.ends_with("tmux 3.1c, set-clipboard is external")),
        "{said}"
    );
    assert!(
        row.iter()
            .any(|line| line.trim() == "tmux set -s set-clipboard on"),
        "{said}"
    );
}

#[cfg(unix)]
#[test]
fn view_doctor_inside_a_tmux_that_never_answers_says_so_and_ends() {
    let home = ScratchDir::for_sockets("doctor-tmux-silent").unwrap();
    let path = path_with_tmux("doctor-tmux-silent");
    let tmux = std::ffi::OsStr::new("/tmp/tmux-1000/default,4242,0");
    let pane = std::ffi::OsStr::new("%0");
    let out = doctor_with(
        &home,
        &["terminal"],
        &[("PATH", &path), ("TMUX", tmux), ("TMUX_PANE", pane)],
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    let row = tmux_row(&said);
    assert!(
        row.first().is_some_and(
            |line| line.starts_with("  note ") && line.ends_with("no answer in 2 seconds")
        ),
        "{said}"
    );
    assert!(
        row.iter()
            .any(|line| line.trim() == "tmux show -sv set-clipboard"),
        "{said}"
    );
}

#[cfg(unix)]
#[test]
fn view_doctor_variables_lists_every_config_variable() {
    let home = ScratchDir::for_sockets("doctor-variables").unwrap();
    let out = doctor(&home, &["variables"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    assert_eq!(sections(&said), ["Variables"], "{said}");
    let row = |name: &str| {
        said.lines()
            .find(|line| line.split_whitespace().nth(1) == Some(name))
            .map(str::to_owned)
    };
    for name in common::view_variables() {
        // the run starts with no config variable set
        let line = row(&name).unwrap_or_else(|| panic!("{name} is not listed: {said}"));
        assert!(line.ends_with(" not set"), "{line}");
    }
    // the home directory is printed whole, since every `~` stands for it
    let home_row = row("HOME").unwrap();
    assert!(
        home_row.ends_with(&format!(" {}", home.path().display())),
        "{home_row}"
    );
    assert!(row("VIEW_LOG").is_some(), "{said}");
}
