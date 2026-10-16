//! Scaffolding shared by every integration test binary in this crate that
//! spawns a real `view` process: locating the `view` binary, isolating a
//! spawned `view` process's `XDG_*_HOME` from the host's real nvim config,
//! and a scratch-file/isolated-home pair that cleans itself up on drop,
//! plus the wall-clock budget a timing test holds a startup sequence to
//! ([`startup_budget`], over the workspace-shared
//! [`view_test_support::HostBudget`]) and the walk over every source in the
//! workspace that holds test code ([`workspace_test_sources`]), which the
//! source-text pins in this directory read the population through.
//!
//! Compiled separately into each of those binaries, so a helper only one of
//! them needs reads as dead code in the other: `dead_code` is allowed here
//! for that reason alone, never because an unused helper is acceptable.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Locates the `view` binary next to this crate's own target directory,
/// always invoking `cargo build -p view` first to guarantee it reflects
/// the current source tree.
///
/// `view` is a bin-only crate with no library target, so Cargo's
/// `CARGO_BIN_EXE_<name>` mechanism is unavailable: Cargo only sets that
/// variable for binaries reachable via a package's own dependency graph, and
/// it refuses to add a lib-less crate as a dependency at all (confirmed by
/// attempting exactly that: `cargo add view -p view-oracle --dev` succeeds
/// but emits "ignoring invalid dependency `view` which is missing a lib
/// target", and `env!("CARGO_BIN_EXE_view")` then fails to compile). Falls
/// back to locating the workspace `target/<profile>/view` executable
/// directly.
///
/// The build call is unconditional, not gated on `!path.exists()`: an
/// existence check only proves *some* binary was built once before, not
/// that it reflects the source this test process just compiled against.
/// A stale binary left over from an earlier build (e.g. one taken while
/// iterating on `crates/view` itself with `git stash`) previously produced
/// a false RED or a false GREEN under a direct `cargo test -p
/// view-oracle`, indistinguishable from a real pass/fail until someone
/// noticed the binary's mtime predated the source. `cargo build` is a
/// no-op (a fast up-to-date check, not a recompile) when the binary is
/// already current, so paying for the invocation once is cheap insurance
/// against exactly that class of false result.
///
/// Built once per test process, not once per spawn. The source cannot
/// change under a running test binary, so every call after the first can
/// only re-confirm what the first proved -- and the cargo invocation that
/// re-confirms it takes the workspace build-directory lock, which on a
/// host running other cargo work blocks for as long as that work holds it.
/// A spawn helper that pays that inside a caller's timing window measures
/// the neighbours instead of view.
pub fn view_bin_path() -> PathBuf {
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BUILT.get_or_init(|| built_bin("view", "view", &[])).clone()
}

/// Builds `bin` from `package` with `features` in the profile this test
/// binary was built in, and returns its path. The profile is passed to
/// cargo as well as read back, so a release test run builds and runs a
/// release binary.
pub fn built_bin(package: &str, bin: &str, features: &[&str]) -> PathBuf {
    let release = !cfg!(debug_assertions);
    let mut args = vec!["build", "-p", package, "--bin", bin];
    if release {
        args.push("--release");
    }
    let features = features.join(",");
    if !features.is_empty() {
        args.extend(["--features", features.as_str()]);
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = std::process::Command::new(cargo)
        .args(&args)
        .status()
        .expect("failed to invoke cargo build");
    assert!(status.success(), "cargo {args:?} failed");
    view_oracle::target_root()
        .join(if release { "release" } else { "debug" })
        .join(bin)
}

/// Returns the workspace `target/view-oracle-scratch` directory, creating
/// it, as the one place this crate's tests write scratch state.
///
/// Never `std::env::temp_dir()`: the system temp dir is world-writable and
/// every scratch name here is predictable (a label plus this process's pid),
/// so an unrelated process can pre-create one of these paths as a symlink
/// and have a test write through it -- which matters most for the one
/// scratch file that gets marked executable and then run as the engine
/// binary. A checkout's own build tree is the only directory the test
/// already owns outright.
pub fn scratch_root() -> PathBuf {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root.pop(); // crates/
    root.pop(); // workspace root
    let root = root.join("target").join("view-oracle-scratch");
    std::fs::create_dir_all(&root).expect("failed to create the scratch root");
    root
}

/// Points every `XDG_*_HOME` var `cmd` sees at a subdirectory of `home`
/// AND plants a `view.toml` there turning every native feature off,
/// isolating the spawned process both from the host's real nvim config and
/// from view's own default-on chrome: a dashboard plugin, a custom keymap
/// on a bare "i", or a statusline row view itself paints would otherwise
/// make a typed-text assertion nondeterministic.
///
/// The name carries the config half deliberately. Writing files is not what
/// "isolate XDG" says, and a caller reading only the name would take the
/// all-off `view.toml` for the absent-config default
/// (`NativeConfig::load`'s documented "full experience"), which is what
/// [`isolate_xdg_first_launch`] actually leaves in place.
///
/// Only the four directories: the environment variables that redirect an
/// editor's configuration from outside them are dropped by
/// `PtySession::spawn_configured` for every pty spawn in the tree, this
/// one included, so that no caller has to remember a list to stay
/// hermetic.
pub fn isolate_xdg_native_off(cmd: &mut portable_pty::CommandBuilder, home: &Path) {
    isolate_xdg_native_off_except(cmd, home, &[]);
}

/// [`isolate_xdg_native_off`] with the features `keep` names left on.
///
/// The `[native]` switches now decide the `ext_*` set the session attaches,
/// so the all-off baseline hands nvim back the message area and the command
/// line -- which is what a test asserting nvim-drawn screen content wants,
/// and the opposite of what a test asserting view's *own* message surface
/// needs. `keep = ["notifications"]` is the second case.
pub fn isolate_xdg_native_off_except(
    cmd: &mut portable_pty::CommandBuilder,
    home: &Path,
    keep: &[&str],
) {
    isolate_xdg_first_launch(cmd, home);
    disable_native_features_except(home, keep);
}

/// The whole planted config a first-launch session reads: the window look
/// and nothing else.
///
/// Every parity and bench leg compares view's screen against bare nvim's,
/// and tiles put a frame around each window that nvim draws nothing for, so
/// a leg run under them would compare a framed screen to an unframed one
/// and fail for a reason it never set out to measure. A leg that wants
/// tiles asks for them with `VIEW_UI_PANES`, which outranks the file.
pub const PLANTED_LOOK_MODE: &str = "[ui]\npanes = \"nvim\"\n";

/// Writes [`PLANTED_LOOK_MODE`] into `home`'s isolated config directory,
/// replacing whatever is there.
pub fn plant_look_mode(home: &Path) {
    plant_view_config(home, PLANTED_LOOK_MODE);
}

/// Writes `text` as the isolated session's whole `view.toml`.
fn plant_view_config(home: &Path, text: &str) {
    let dir = xdg_home(home, "XDG_CONFIG_HOME").join("view");
    std::fs::create_dir_all(&dir).expect("the isolated config home must be creatable");
    std::fs::write(dir.join("view.toml"), text).expect("the isolated view.toml must be writable");
}

/// [`isolate_xdg_native_off`] with no `[native]` block, so the session runs
/// the feature defaults a user gets.
///
/// Two subjects want that. One is what a first launch does: reading the
/// config, taking the superseded surfaces over, claiming the feature keys
/// and introducing all of it once. The other is any test whose screen is
/// the one view really paints, chrome included.
pub fn isolate_xdg_first_launch(cmd: &mut portable_pty::CommandBuilder, home: &Path) {
    for (var, dir) in xdg_first_launch_env(home) {
        cmd.env(var, dir);
    }
    plant_look_mode(home);
}

/// [`isolate_xdg_first_launch`] for a test that hand-rolls its own pty and
/// so spawns through [`std::process::Command`] rather than the pty
/// funnel's builder.
pub fn isolate_xdg_first_launch_process(cmd: &mut std::process::Command, home: &Path) {
    for (var, dir) in xdg_first_launch_env(home) {
        cmd.env(var, dir);
    }
    plant_look_mode(home);
}

/// The `XDG_*_HOME` variables an isolated child's `stdpath()` roots resolve
/// from, each paired with its directory under `home`.
///
/// One list behind both spawn shapes: a root named in only one of them is a
/// child reading the operator's own configuration on whichever path spawned
/// it.
pub fn xdg_first_launch_env(home: &Path) -> [(&'static str, PathBuf); 4] {
    [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ]
    .map(|var| (var, xdg_home(home, var)))
}

/// `home`'s subdirectory for the `XDG_*_HOME` variable named `var`. One
/// derivation for both the environment `isolate_xdg_native_off` sets and
/// the files planted under those directories, so a session never reads a
/// config from a directory it was not pointed at.
///
/// Public because a test that plants its own file under one of those
/// directories -- or reads back a file the spawned process wrote to one --
/// must derive the path the same single way, not spell it out a second
/// time beside a definition it would silently diverge from.
pub fn xdg_home(home: &Path, var: &str) -> PathBuf {
    home.join(var.to_lowercase())
}

/// Copies the committed nvim configuration `fixture` names into `home`'s
/// isolated config directory, so the session started against that home
/// sources it and nothing of the operator's own.
///
/// A committed fixture rather than a config written here: what a test
/// spawns has to be readable beside the assertion it exists for, and a
/// startup config is the whole subject of the tests that plant one.
pub fn plant_nvim_config(home: &Path, fixture: &str) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(fixture)
        .join("nvim")
        .join("init.lua");
    let dir = xdg_home(home, "XDG_CONFIG_HOME").join("nvim");
    std::fs::create_dir_all(&dir).expect("the isolated config home must be creatable");
    std::fs::copy(&source, dir.join("init.lua")).expect("the committed fixture must be readable");
}

/// The pinned `nvim` spawned against the config planted in `home`, ready for
/// the caller's own arguments and spawn.
///
/// `-n` alone, never `--clean`: a leg that plants an `init.lua` is measuring
/// what that config makes nvim draw, and `--clean` -- which
/// `EngineConfig::isolated`'s argument list carries -- would make this child
/// read no config at all, so the two sessions would be comparing two
/// colourschemes rather than two implementations. What keeps the child off
/// the operator's own files is [`isolate_xdg_first_launch`]'s redirected
/// `XDG_*_HOME` roots, which is the mechanism either way.
///
/// `-n` itself buys an embedded child nothing until a UI attaches; here the
/// child owns the terminal, so it reaches the `no_swap_file` branch and the
/// flag means what it says.
pub fn reference_nvim(home: &Path) -> portable_pty::CommandBuilder {
    let cfg = view_engine::EngineConfig::default();
    let mut cmd = portable_pty::CommandBuilder::new(&cfg.nvim_bin);
    cmd.arg("-n");
    isolate_xdg_first_launch(&mut cmd, home);
    cmd
}

/// Writes a `view.toml` under `home` that switches every native feature
/// off.
///
/// A native takeover stops nvim drawing a surface so view can draw it
/// itself, which is a deliberate divergence from what nvim alone paints. A
/// test that asserts screen content is asserting the nvim-owned surfaces,
/// so it would otherwise fail on the takeover -- for a reason it never set
/// out to measure -- the day any feature ships one. Generated from the
/// registry rather than written out here, so a feature added later is
/// switched off by the same call instead of quietly defaulting on.
pub fn disable_native_features(home: &Path) {
    disable_native_features_except(home, &[]);
}

/// [`disable_native_features`] with the features `keep` names written `true`
/// instead. Still generated from the registry, so a feature added later is
/// switched off by the same call unless a caller names it.
pub fn disable_native_features_except(home: &Path, keep: &[&str]) {
    let mut text = String::from(PLANTED_LOOK_MODE);
    text.push_str("\n[native]\n");
    for feature in view_core::native::registry::features() {
        text.push_str(feature.id);
        text.push_str(if keep.contains(&feature.id) {
            " = true\n"
        } else {
            " = false\n"
        });
    }
    // `[native]` off has no bearing on `[keys] profile`: a headless CI host
    // still derives `KeyProfile::Desktop` (no display marker), so an
    // "every native feature off" plant still registered all 47 desktop
    // chords through the modifier/profile path `[native]` does not gate.
    // The isolation this helper promises -- no view-owned key survives --
    // needs the editor profile said explicitly.
    text.push_str("\n[keys]\nprofile = \"editor\"\n");
    plant_view_config(home, &text);
}

#[test]
fn the_planted_isolation_config_names_the_look_mode() {
    let paths = ScratchPaths::new("look-mode");
    let planted = xdg_home(&paths.isolated_home, "XDG_CONFIG_HOME")
        .join("view")
        .join("view.toml");

    plant_look_mode(&paths.isolated_home);
    assert_eq!(
        std::fs::read_to_string(&planted).ok().as_deref(),
        Some(PLANTED_LOOK_MODE),
        "a first launch plants the look mode and nothing else"
    );

    disable_native_features(&paths.isolated_home);
    let with_native = std::fs::read_to_string(&planted).unwrap_or_default();
    assert!(
        with_native.starts_with(PLANTED_LOOK_MODE),
        "a native-off session keeps the look mode:\n{with_native}"
    );
    assert!(
        with_native.contains("[native]"),
        "a native-off session still switches the features off:\n{with_native}"
    );
}

static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

/// A scratch file and an isolated `XDG_*_HOME` directory, both removed on
/// drop. Disambiguated by an atomic counter, not just the test process's
/// pid: multiple tests in the same integration-test binary can spawn a
/// session concurrently, so pid alone would collide.
pub struct ScratchPaths {
    pub scratch: PathBuf,
    pub isolated_home: PathBuf,
}

impl ScratchPaths {
    /// `label` names the calling test binary (e.g. `"smoke"`,
    /// `"driver-legs"`) so scratch paths from different binaries never
    /// collide on disk even when run concurrently.
    pub fn new(label: &str) -> Self {
        let pid = std::process::id();
        let id = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
        let root = scratch_root();
        let scratch = root.join(format!("{label}-{pid}-{id}.txt"));
        let isolated_home = root.join(format!("{label}-home-{pid}-{id}"));
        std::fs::create_dir_all(&isolated_home).unwrap();
        Self {
            scratch,
            isolated_home,
        }
    }
}

impl Drop for ScratchPaths {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.scratch);
        let _ = std::fs::remove_dir_all(&self.isolated_home);
    }
}

/// view-tui's `PROBE_DEADLINE`: how long the capability probe's first
/// window -- the one that runs before the first frame paints -- waits for
/// replies that a silent terminal never sends.
///
/// Re-declared rather than imported. This crate takes no dependency on
/// view-tui (see the crate's module doc, and the crossterm/ratatui reach
/// rows in `scripts/audit-deps.sh` that such an edge would trip), so the
/// copy is held against the definition by
/// `the_probe_constant_copies_still_match_view_tuis_own` in this crate's
/// `timing_bounds` suite instead of by the type system.
pub const PROBE_DEADLINE: Duration = Duration::from_millis(50);

/// view-tui's `PROBE_HARD_CAP`: the total the capability probe may wait for
/// the DA1 fence, measured from the query write, so it subsumes
/// [`PROBE_DEADLINE`] rather than following it.
///
/// A terminal that answers ends both windows early; a pty that answers
/// nothing spends all of this, the part past the first window behind the
/// engine attach. Copied for the same reason [`PROBE_DEADLINE`] is, and held
/// by the same pin.
pub const PROBE_HARD_CAP: Duration = Duration::from_millis(400);

/// The wall-clock bound a pty startup sequence gets on a host with nothing
/// else to do, and the bound this crate asserted before any load reading
/// existed.
///
/// Kept as the anchor rather than replaced: [`startup_budget`] widens only
/// what the host is being asked to do, so an idle host -- and a host that
/// publishes no load at all -- still asserts exactly this.
pub const FLAT_STARTUP_BOUND: Duration = Duration::from_secs(3);

/// The wall clock a pty startup sequence may take, given that the sequence's
/// own constants sum to `fixed`.
///
/// The sequence is what these tests prove -- the probe goes unanswered, the
/// tier falls back at [`PROBE_DEADLINE`], the engine attaches, a typed
/// character reaches the buffer -- and only the fixed half of that is a
/// claim about view. The rest is a process spawn, an nvim start and a file
/// write, all of which take as long as the host lets them, so
/// [`view_test_support::HostBudget`] scales that half by the contention
/// this run actually started under. The absolute "how fast does view start"
/// claim lives in the bench's `first_paint` rows, which carry load-aware
/// headroom of their own; a restatement of it here would be a second,
/// weaker copy of that gate.
pub fn startup_budget(fixed: Duration) -> view_test_support::HostBudget {
    view_test_support::HostBudget::new(fixed, FLAT_STARTUP_BOUND.saturating_sub(fixed))
}

/// Blocks until the session's `VIEW_LOG` carries `needle`, and returns the
/// instant it was seen.
///
/// For an event the screen cannot carry: a decoder window that makes no
/// difference to what is painted, or a reading the child took before it had
/// anything to paint it into. The budget is [`startup_budget`] over
/// [`PROBE_HARD_CAP`], since what is being waited on is a `view` startup
/// whose one fixed constant is the probe's cap and whose remainder is a
/// process spawn the host takes as long over as its load says.
pub fn wait_for_log_line(path: &Path, needle: &str) -> std::time::Instant {
    let budget = startup_budget(PROBE_HARD_CAP);
    let deadline = std::time::Instant::now() + budget.total();
    loop {
        if std::fs::read_to_string(path).is_ok_and(|log| log.contains(needle)) {
            return std::time::Instant::now();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "view never logged {needle:?} within {budget}; log:\n{}",
            std::fs::read_to_string(path).unwrap_or_default()
        );
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(5)));
    }
}

/// Every source in the workspace that holds test code, as
/// (path under `crates/`, the test-code part of its contents).
///
/// A `crates/*/tests/**/*.rs` or `crates/*/benches/**/*.rs` file is test
/// code outright -- a bench harness is compiled by `cargo` and runs on this
/// host under the same rules, so a scratch directory it leaks leaks the
/// same way. A `src` file is test code only inside its inline
/// `#[cfg(test)]` modules ([`test_region`]): the walk can miss a test
/// helper written outside a module, and can never flag a production line
/// for comparing an elapsed time to a literal, which is a thing production
/// code is entitled to do.
pub fn workspace_test_sources() -> Vec<(String, String)> {
    let crates = crates_root();
    let mut found = Vec::new();
    let mut members: Vec<PathBuf> = std::fs::read_dir(&crates)
        .expect("the workspace's crates directory must be readable")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    members.sort();
    for member in members {
        for dir in ["tests", "benches"] {
            for source in rust_sources(&member.join(dir)) {
                found.push(named(&crates, &source, false));
            }
        }
        for source in rust_sources(&member.join("src")) {
            let whole_file_is_a_test_module = is_test_module_file(&source);
            found.push(named(&crates, &source, !whole_file_is_a_test_module));
        }
    }
    assert!(
        found.len() > 100,
        "the walk found only {} sources, so it is not looking where the \
         workspace keeps them and would pass by finding nothing",
        found.len()
    );
    found
}

/// Whether a `src` file is a test module outright rather than a source
/// file with one at the bottom.
///
/// `src/thing/tests.rs` is the other half of `#[cfg(test)] mod tests;` and
/// carries no attribute of its own, so reading it from a `#[cfg(test)]`
/// onwards reads none of it.
fn is_test_module_file(source: &Path) -> bool {
    source.file_stem().is_some_and(|stem| stem == "tests")
        || source
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == "tests")
}

/// Every `.rs` file at or under `dir`, sorted, or nothing where `dir` does
/// not exist.
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut nested: Vec<PathBuf> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            nested.push(path);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            paths.push(path);
        }
    }
    nested.sort();
    for dir in nested {
        paths.extend(rust_sources(&dir));
    }
    paths.sort();
    paths
}

/// The workspace's `crates` directory.
fn crates_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("this crate sits inside the workspace's crates directory")
        .to_owned()
}

/// The whole of the file [`workspace_test_sources`] listed under `name`,
/// production region included.
///
/// A test resolves a bare constant against the declarations around it, and
/// those can sit above the `#[cfg(test)]` the test region starts at -- read
/// through the test region alone, `MOTION_SLOW` is an unknown identifier
/// rather than the absolute duration it is.
#[must_use]
pub fn whole_source(name: &str) -> String {
    std::fs::read_to_string(crates_root().join(name)).unwrap_or_default()
}

/// `source` as (path under `crates`, contents), keeping only the part after
/// the first `#[cfg(test)]` when `test_region_only`. The elided prefix is
/// replaced by blank lines so reported line numbers stay real.
fn named(crates: &Path, source: &Path, test_region_only: bool) -> (String, String) {
    let name = source
        .strip_prefix(crates)
        .unwrap_or(source)
        .to_string_lossy()
        .replace('\\', "/");
    let text = std::fs::read_to_string(source).expect("a source file must be readable");
    if !test_region_only {
        return (name, text);
    }
    (name, test_region(&text))
}

/// The test code of `text`, with every other byte but a newline turned into
/// a space, so reported line numbers and columns stay real.
///
/// Test code is what [`view_test_support::rust_source::without_test_modules`]
/// blanks, a module gated on `#[cfg(all(test, ...))]` read as one marked
/// `#[cfg(test)]`, and each item or statement a `#[cfg(test)]` stands on
/// outside a module: up to its `;`, its `,` or the end of its block. So a
/// `#[cfg(test)] use` at the top of a file is one line of test code, and the
/// production code after it stays out of the region. An item whose header
/// carries a comma outside brackets (`impl<A, B>`, a `where` clause) is read
/// only up to that comma.
pub fn test_region(text: &str) -> String {
    let marked = compound_test_cfgs_marked(text);
    let production = view_test_support::rust_source::without_test_modules(&marked);
    let mut test: Vec<bool> = marked
        .bytes()
        .zip(production.bytes())
        .map(|(mark, left)| mark != left)
        .collect();
    let code = view_test_support::rust_source::blank_non_code(&marked);
    for (from, to) in test_gated_items(&code) {
        if let Some(span) = test.get_mut(from..to) {
            span.fill(true);
        }
    }
    let kept: Vec<u8> = text
        .bytes()
        .zip(test)
        .map(|(byte, test)| if test || byte == b'\n' { byte } else { b' ' })
        .collect();
    String::from_utf8(kept).unwrap_or_default()
}

/// The spans of blanked `code` that a `#[cfg(test)]` stands on, each from the
/// attribute to the `;` or `,` that ends its item at its own depth, the end
/// of the block it opens, or the brace closing the block it sits in.
fn test_gated_items(code: &str) -> Vec<(usize, usize)> {
    const MARK: &str = "#[cfg(test)]";
    let bytes = code.as_bytes();
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(at) = code.get(from..).and_then(|rest| rest.find(MARK)) {
        let at = from + at;
        from = at + MARK.len();
        let mut depth = 0usize;
        let mut end = code.len();
        for (offset, byte) in bytes.iter().enumerate().skip(from) {
            match byte {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b'{' if depth == 0 => {
                    end = view_test_support::rust_source::closing(code, offset)
                        .map_or(code.len(), |close| close + 1);
                    break;
                }
                b'{' => depth += 1,
                b'}' if depth == 0 => {
                    end = offset;
                    break;
                }
                b'}' => depth -= 1,
                b';' | b',' if depth == 0 => {
                    end = offset + 1;
                    break;
                }
                _ => {}
            }
        }
        spans.push((at, end));
    }
    spans
}

/// `text` with each `#[cfg(all(test, ...))]` written as `#[cfg(test)]`
/// padded to the same length, so every offset still names the same place.
fn compound_test_cfgs_marked(text: &str) -> String {
    const COMPOUND: &str = "#[cfg(all(test,";
    let code = view_test_support::rust_source::blank_non_code(text);
    let mut out = text.to_string();
    let mut from = 0;
    while let Some(at) = code.get(from..).and_then(|rest| rest.find(COMPOUND)) {
        let at = from + at;
        let Some(close) = view_test_support::rust_source::closing(&code, at + 1) else {
            break;
        };
        out.replace_range(
            at..=close,
            &format!("{:<1$}", "#[cfg(test)]", close + 1 - at),
        );
        from = close + 1;
    }
    out
}

/// Whether `needle` stands on `screen`, read through the rows a box wraps
/// it onto as well as on one row.
///
/// A notice wider than the notice column wraps inside its toast, so a
/// sentence a plain `contains` would find on one row is split across the
/// box's interior rows. A box's text on a row is a run between two
/// vertical edges (`│` or `|`), and the rows under it continue the text
/// where a run starts at the same column. Whitespace is left out of the
/// comparison, because a break at a space drops that space and a break
/// inside a word adds none.
pub fn boxed_text_contains(screen: &str, needle: &str) -> bool {
    let squashed = squash(needle);
    screen.lines().any(|line| squash(line).contains(&squashed)) || in_a_box(screen, needle)
}

/// `text` with its whitespace left out.
fn squash(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Whether `needle` stands inside a box on `screen`, on one of its rows or
/// across the rows it wraps onto: the reading of [`boxed_text_contains`]
/// that a line of nvim's own, with no box edge around it, never satisfies.
pub fn in_a_box(screen: &str, needle: &str) -> bool {
    let needle = squash(needle);
    let rows: Vec<Vec<(usize, String)>> = screen
        .lines()
        .map(|line| {
            let cells: Vec<char> = line.chars().collect();
            let edges: Vec<usize> = cells
                .iter()
                .enumerate()
                .filter(|(_, c)| matches!(c, '│' | '|'))
                .map(|(at, _)| at)
                .collect();
            edges
                .windows(2)
                .map(|pair| (pair[0], cells[pair[0] + 1..pair[1]].iter().collect()))
                .collect()
        })
        .collect();
    rows.iter().enumerate().any(|(first, runs)| {
        runs.iter().any(|(edge, text)| {
            let mut joined = squash(text);
            for below in &rows[first + 1..] {
                if joined.contains(&needle) {
                    return true;
                }
                match below.iter().find(|(at, _)| at == edge) {
                    Some((_, more)) => joined.push_str(&squash(more)),
                    None => break,
                }
            }
            joined.contains(&needle)
        })
    })
}

/// Enough `<CR>`s in insert mode to put the next typed character below every
/// toast box standing on `screen`.
///
/// A toast stands in the notice column, which moves off the cursor row, and
/// nothing but a slot timer retires one (spec 7.1, motion rule 5), so a leg
/// that asserts screen text either waits out the whole stack or types below
/// it. Derived from the boxes actually up: a launch that gains a notice
/// would otherwise land the marker back underneath one, and the failure
/// reads as the text never having been typed.
pub fn newlines_below_toasts(screen: &str) -> String {
    let rows: Vec<Vec<char>> = screen.lines().map(|line| line.chars().collect()).collect();
    // each box is as tall as it is drawn, a wrapped notice included, and
    // one more row clears the last of them
    let drawn: usize = rows
        .iter()
        .enumerate()
        .flat_map(|(top, cells)| {
            cells
                .iter()
                .enumerate()
                .filter(|(_, c)| **c == '╭')
                .map(move |(col, _)| (top, col))
        })
        .map(|(top, col)| {
            rows[top..]
                .iter()
                .position(|cells| cells.get(col) == Some(&'╰'))
                .map_or(3, |bottom| bottom + 1)
        })
        .sum();
    "\r".repeat(drawn + 1)
}
