//! The release archive's producer, asserted against the consumer that reads
//! it back.
//!
//! `scripts/package-bundle.sh` plants the layout and
//! [`view_engine::BundledEngine::resolve_from`] resolves it. Nothing else
//! makes the two agree, and a disagreement is silent: the released binary
//! starts, finds no engine beside itself, and falls back to whatever `nvim`
//! the machine happens to carry. So the producer is run for real here and
//! the consumer is asked what it sees.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[cfg(unix)]
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use view_engine::process::BundledEngine;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("the workspace root sits two levels above this crate")
}

fn package_bundle(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(view_test_support::bash_program())
        .arg("scripts/package-bundle.sh")
        .args(args)
        .current_dir(root)
        .output()
        .expect("bash runs the packaging script")
}

/// The engine prefix the pinned nvim tarball unpacks to, in miniature: the
/// binary under `bin/`, the runtime under `share/nvim/runtime`, the
/// treesitter parsers under `lib/nvim/parser`.
fn plant_engine_prefix(prefix: &Path) {
    let exe = std::env::consts::EXE_SUFFIX;
    std::fs::create_dir_all(prefix.join("bin")).expect("engine bin dir");
    std::fs::create_dir_all(prefix.join("share").join("nvim").join("runtime"))
        .expect("engine runtime dir");
    std::fs::create_dir_all(prefix.join("lib").join("nvim").join("parser"))
        .expect("engine parser dir");
    std::fs::write(prefix.join("bin").join(format!("nvim{exe}")), b"").expect("engine binary");
    std::fs::write(
        prefix
            .join("share")
            .join("nvim")
            .join("runtime")
            .join("filetype.lua"),
        b"",
    )
    .expect("a runtime file");
    std::fs::write(
        prefix.join("lib").join("nvim").join("parser").join("c.so"),
        b"",
    )
    .expect("a parser");
}

#[test]
fn the_archive_layout_matches_what_the_binary_resolves() {
    let root = repo_root();
    let scratch = view_test_support::ScratchDir::new("release-layout").expect("scratch dir");
    let prefix = scratch.join("engine-prefix");
    plant_engine_prefix(&prefix);
    let editor = scratch.join("view-under-test");
    std::fs::write(&editor, b"").expect("a stand-in for the built editor");

    let bundle = scratch.join("bundle");
    let out = Command::new(view_test_support::bash_program())
        .arg("scripts/package-bundle.sh")
        .args([
            "stage",
            current_target(),
            &view_test_support::bash_arg(&editor),
        ])
        .arg(view_test_support::bash_arg(&bundle))
        .env("VIEW_ENGINE_PREFIX", view_test_support::bash_arg(&prefix))
        .current_dir(&root)
        .output()
        .expect("bash runs the packaging script");
    assert!(
        out.status.success(),
        "the packaging script failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let exe = bundle
        .join("bin")
        .join(format!("view{}", std::env::consts::EXE_SUFFIX));
    // Asserted before resolving, because `resolve_from` never stats the
    // executable it is handed: it only walks up from that path. Without
    // this, a packaging that put the editor somewhere other than `bin/`
    // would still resolve against the path this test constructed, and the
    // producer half of the layout would go unchecked.
    assert!(
        exe.is_file(),
        "scripts/package-bundle.sh planted no editor at bin/, so the archive \
         has nothing at the path its engine is resolved relative to; \
         planted: {:?}",
        walk(&bundle)
    );
    let resolved = BundledEngine::resolve_from(&exe);
    assert!(
        resolved.is_some(),
        "the archive scripts/package-bundle.sh plants is not the one the \
         editor resolves beside itself, so a released binary spawns whatever \
         nvim the machine happens to carry; planted: {:?}",
        walk(&bundle)
    );

    // Lifted out of the engine's own prefix, nvim derives no parser
    // directory from its argv[0]; the packaging moves the parsers onto the
    // runtime directory so runtimepath finds them instead. A layout that
    // resolves but highlights nothing passes the check above on its own.
    let engine = resolved.expect("the assertion above holds");
    assert!(
        engine.runtime.join("parser").join("c.so").is_file(),
        "the bundled engine's treesitter parsers are not on the runtime \
         directory, so every highlight silently degrades"
    );
}

/// A Windows bundle carries the engine's `.dll` and `.exe` siblings and no
/// other file the engine keeps under `bin/`, since the installed-layout
/// check refuses any other file there. The branch is chosen by the target,
/// so every host stages it.
#[test]
fn a_windows_bundle_stages_only_the_engines_dll_and_exe_siblings() {
    let root = repo_root();
    let scratch = view_test_support::ScratchDir::new("release-layout-win").expect("scratch dir");
    let prefix = scratch.join("engine-prefix");
    plant_engine_prefix(&prefix);
    for name in ["nvim.exe", "libuv.dll", "win32yank.exe", "notes.txt"] {
        std::fs::write(prefix.join("bin").join(name), b"").expect("an engine file");
    }
    let editor = scratch.join("view-under-test");
    std::fs::write(&editor, b"").expect("a stand-in for the built editor");
    let bundle = scratch.join("bundle");
    let out = Command::new(view_test_support::bash_program())
        .arg("scripts/package-bundle.sh")
        .args([
            "stage",
            "x86_64-pc-windows-msvc",
            &view_test_support::bash_arg(&editor),
        ])
        .arg(view_test_support::bash_arg(&bundle))
        .env("VIEW_ENGINE_PREFIX", view_test_support::bash_arg(&prefix))
        .current_dir(&root)
        .output()
        .expect("bash runs the packaging script");
    assert!(
        out.status.success(),
        "the packaging script failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut staged: Vec<String> = std::fs::read_dir(bundle.join("libexec").join("view"))
        .expect("the engine folder")
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    staged.sort();
    assert_eq!(staged, ["libuv.dll", "nvim.exe", "win32yank.exe"]);
}

/// The packaging copies the adapter tarball it is handed into the folder the
/// released binary looks in, under the name the binary looks for. The binary
/// is asked through the same two calls `ai_worker::bundled_adapters` makes.
#[test]
fn the_bundle_carries_the_adapter_where_the_binary_looks_for_it() {
    let root = repo_root();
    let scratch = view_test_support::ScratchDir::new("release-adapter").expect("scratch dir");
    let prefix = scratch.join("engine-prefix");
    plant_engine_prefix(&prefix);
    let editor = scratch.join("view-under-test");
    std::fs::write(&editor, b"").expect("a stand-in for the built editor");
    let fetched = scratch.join("fetched");
    std::fs::create_dir_all(&fetched).expect("the fetch folder");
    let name = view_ai::bundled_tarball("claude-code", Path::new(""))
        .expect("this build pins claude-code");
    let tarball = fetched.join(&name);
    std::fs::copy(
        root.join("scripts/test-fixtures/adapter-stand-in.tgz"),
        &tarball,
    )
    .expect("the committed stand-in");

    let bundle = scratch.join("bundle");
    let out = Command::new(view_test_support::bash_program())
        .arg("scripts/package-bundle.sh")
        .args([
            "stage",
            current_target(),
            &view_test_support::bash_arg(&editor),
        ])
        .arg(view_test_support::bash_arg(&bundle))
        .env("VIEW_ENGINE_PREFIX", view_test_support::bash_arg(&prefix))
        .env(
            "VIEW_ADAPTER_TARBALL",
            view_test_support::bash_arg(&tarball),
        )
        .current_dir(&root)
        .output()
        .expect("bash runs the packaging script");
    assert!(
        out.status.success(),
        "the packaging script failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let exe = bundle
        .join("bin")
        .join(format!("view{}", std::env::consts::EXE_SUFFIX));
    let looks_in = BundledEngine::libexec_from(&exe)
        .expect("the editor sits two folders under the prefix")
        .join(view_ai::BUNDLED_ADAPTERS);
    let looks_for = view_ai::bundled_tarball("claude-code", &looks_in).expect("pinned");
    assert_eq!(
        std::fs::read(&looks_for).ok(),
        std::fs::read(&tarball).ok(),
        "scripts/package-bundle.sh did not put the adapter tarball at {}, \
         where the released binary looks for it; planted: {:?}",
        looks_for.display(),
        walk(&bundle)
    );
}

/// The packaging keeps the name the adapter tarball is handed under, since
/// the name is view-fetch-adapter's to decide, and the release workflow asks
/// the staged binary's `view doctor ai` for `bundled with this install`.
/// That check is what catches a tarball under a name the binary never reads:
/// staged under another name, the real binary finds no bundle at all. Moved
/// to the bundled name, the same binary reads the file and names it (the
/// stand-in fails the pin's check, so it is refused there).
#[cfg(unix)]
#[test]
fn a_tarball_staged_under_another_name_fails_the_release_check() {
    let root = repo_root();
    let scratch =
        view_test_support::ScratchDir::for_sockets("release-adapter-name").expect("scratch dir");
    let prefix = scratch.join("engine-prefix");
    plant_engine_prefix(&prefix);
    let fetched = scratch.join("fetched");
    std::fs::create_dir_all(&fetched).expect("the fetch folder");
    let wrong = fetched.join("adapter.tgz");
    std::fs::copy(
        root.join("scripts/test-fixtures/adapter-stand-in.tgz"),
        &wrong,
    )
    .expect("the committed stand-in");
    let bundle = scratch.join("bundle");
    let out = Command::new(view_test_support::bash_program())
        .arg("scripts/package-bundle.sh")
        .args(["stage", current_target(), env!("CARGO_BIN_EXE_view")])
        .arg(&bundle)
        .env("VIEW_ENGINE_PREFIX", &prefix)
        .env("VIEW_ADAPTER_TARBALL", &wrong)
        .current_dir(&root)
        .output()
        .expect("bash runs the packaging script");
    assert!(
        out.status.success(),
        "the packaging script failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let adapters = bundle.join("libexec/view").join(view_ai::BUNDLED_ADAPTERS);
    let staged = adapters.join("adapter.tgz");
    assert!(staged.is_file(), "planted: {:?}", walk(&bundle));

    let release_check = || {
        let home = view_test_support::ScratchDir::for_sockets("release-doctor").unwrap();
        let out = common::run_program_with(
            &bundle.join("bin/view"),
            &home,
            &["doctor".as_ref(), "ai".as_ref()],
            std::time::Duration::from_secs(30),
            &[],
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let report = release_check();
    assert!(!report.contains("bundled with this install"), "{report}");
    assert!(!report.contains("refused"), "{report}");
    assert!(report.contains("fetched on first use"), "{report}");

    let named = view_ai::bundled_tarball("claude-code", &adapters).expect("pinned");
    std::fs::rename(&staged, &named).expect("the tarball moved to the bundled name");
    let report = release_check();
    assert!(
        report.contains("the bundled tarball is refused"),
        "{report}"
    );
    assert!(
        report.contains(&named.file_name().unwrap().to_string_lossy().into_owned()),
        "{report}"
    );
}

#[test]
fn a_bundle_staged_without_an_adapter_says_so() {
    let root = repo_root();
    let scratch = view_test_support::ScratchDir::new("release-no-adapter").expect("scratch dir");
    let prefix = scratch.join("engine-prefix");
    plant_engine_prefix(&prefix);
    let editor = scratch.join("view-under-test");
    std::fs::write(&editor, b"").expect("a stand-in for the built editor");
    let stage = |bundle: &Path, tarball: Option<&Path>| {
        let mut command = Command::new(view_test_support::bash_program());
        command
            .arg("scripts/package-bundle.sh")
            .args([
                "stage",
                current_target(),
                &view_test_support::bash_arg(&editor),
            ])
            .arg(view_test_support::bash_arg(bundle))
            .env("VIEW_ENGINE_PREFIX", view_test_support::bash_arg(&prefix))
            .env_remove("VIEW_ADAPTER_TARBALL")
            .current_dir(&root);
        if let Some(tarball) = tarball {
            command.env("VIEW_ADAPTER_TARBALL", view_test_support::bash_arg(tarball));
        }
        command.output().expect("bash runs the packaging script")
    };

    let unset = stage(&scratch.join("unset"), None);
    assert!(unset.status.success(), "{unset:?}");
    let said = String::from_utf8_lossy(&unset.stderr);
    assert!(said.contains("carries no agent adapter"), "{said}");
    assert!(!scratch.join("unset/libexec/view/adapters").exists());

    let missing = stage(&scratch.join("missing"), Some(&scratch.join("nowhere.tgz")));
    assert!(!missing.status.success(), "{missing:?}");
    let said = String::from_utf8_lossy(&missing.stderr);
    assert!(
        said.contains("PACKAGE FAIL") && said.contains("nowhere.tgz"),
        "{said}"
    );
}

/// Every target the release builds for has to have an engine to bundle. The
/// two lists live apart by necessity (a target triple is a Rust concept, an
/// engine asset name is neovim's), so the only thing keeping them in step is
/// asking the packaging for each one.
#[test]
fn every_platform_artifact_carries_a_bundled_engine() {
    let root = repo_root();
    let targets = configured_targets(&root);
    assert!(
        targets.len() >= 3,
        "the release config named {} targets, which is fewer than the three \
         platforms the editor supports",
        targets.len()
    );
    for target in &targets {
        let out = package_bundle(&root, &["asset", target]);
        assert!(
            out.status.success(),
            "no pinned engine asset for release target {target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout).trim().is_empty(),
            "the engine asset for release target {target} is empty"
        );
    }
}

/// The release targets, read from the release config rather than repeated:
/// the entries under `defaults.targets`, which is the one list a Rust
/// workspace does not carry on its own.
fn configured_targets(root: &Path) -> Vec<String> {
    let config = std::fs::read_to_string(root.join(".anodizer.yaml"))
        .expect("the release config sits at the workspace root");
    let mut targets = Vec::new();
    let mut inside = false;
    for line in config.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if line.trim_end() == "  targets:" {
            inside = true;
            continue;
        }
        if inside {
            match line.strip_prefix("    - ") {
                Some(target) => targets.push(target.trim().to_string()),
                None => inside = false,
            }
        }
    }
    targets
}

/// The triple this test host would itself be released for, so the staging it
/// drives takes the same branch a real release takes on this platform.
fn current_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", _) => "x86_64-pc-windows-msvc",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", _) => "aarch64-apple-darwin",
        (_, "aarch64") => "aarch64-unknown-linux-gnu",
        _ => "x86_64-unknown-linux-gnu",
    }
}

/// The planted tree, for a failure message that says what was there instead
/// of only that nothing resolved.
fn walk(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            if let Ok(rel) = path.strip_prefix(root) {
                found.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    found.sort();
    found
}
