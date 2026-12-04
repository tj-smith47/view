//! A theme switcher retunes every running editor by looping over nvim's
//! default server addresses, `nvim.*.0` in the runtime directory, and an
//! engine view starts is reached there too, for as long as it runs.
//!
//! The socket directory is picked from this process's environment, so each
//! case runs in a re-executed copy of this binary with a runtime directory of
//! its own.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use view_engine::process::{Engine, EngineConfig};

/// Set on the re-executed copy to the case it runs.
const CASE: &str = "VIEW_ENGINE_DEFAULT_LINK_CASE";

/// How long `nvim --server` gets to answer before it is killed.
const CLIENT_BUDGET: Duration = Duration::from_secs(10);

/// The re-executed half. A no-op in an ordinary run.
#[test]
fn the_linked_view() {
    let Some(case) = std::env::var_os(CASE) else {
        return;
    };
    match case.to_str() {
        Some("stop") => reached_then(|engine| drop(engine.shutdown())),
        Some("kill") => reached_then(|engine| {
            kill(engine.pid());
            drop(engine);
        }),
        Some("fallback") => no_link_under_the_fallback(),
        Some("isolated") => no_link_for_an_isolated_engine(),
        other => panic!("no case {other:?}"),
    }
}

/// An isolated engine that asks for the link the view binary's own engine
/// gets, with its socket in the runtime directory as that engine's is.
fn linked() -> EngineConfig {
    EngineConfig::isolated()
        .with_default_address_link(true)
        .with_isolated_sockets(false)
}

/// Starts an engine, asks it for its pid through the one default address a
/// switcher's glob finds, ends it with `end`, and checks the address is gone.
fn reached_then(end: impl FnOnce(Engine)) {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let engine = Engine::spawn(linked()).unwrap();
    let found = default_addresses(&runtime);
    let [address] = &found[..] else {
        panic!("a switcher's glob found {found:?} for one engine");
    };
    assert_eq!(
        remote_expr(address, "getpid()").trim(),
        engine.pid().to_string(),
        "the engine at {address:?} is not the one view started"
    );
    end(engine);
    assert!(
        address.symlink_metadata().is_err(),
        "{address:?} outlived its engine"
    );
}

/// nvim's fallback puts each default address in a directory of its own, so
/// no name view could make there is one a switcher's glob of the runtime
/// directory finds.
fn no_link_under_the_fallback() {
    let tmp = PathBuf::from(std::env::var_os("TMPDIR").unwrap());
    let root = tmp.join("nvim.view-link");
    let engine = Engine::spawn(linked()).unwrap();
    let mut links = Vec::new();
    for entry in std::fs::read_dir(&root).unwrap().flatten() {
        let kind = entry.file_type().unwrap();
        if kind.is_symlink() {
            links.push(entry.path());
        } else if kind.is_dir() && entry.file_name() != "view" {
            for inner in std::fs::read_dir(entry.path()).unwrap().flatten() {
                if inner.file_type().unwrap().is_symlink() {
                    links.push(inner.path());
                }
            }
        }
    }
    drop(engine);
    assert!(
        links.is_empty(),
        "links were made under the fallback: {links:?}"
    );
}

/// An isolated engine is a test's, which a person's theme switcher has no
/// business reaching, so it leaves no default address behind it and puts
/// nothing in the runtime directory.
fn no_link_for_an_isolated_engine() {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let found = default_addresses(&runtime);
    let written: Vec<_> = std::fs::read_dir(&runtime)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    drop(engine);
    assert!(
        written.is_empty(),
        "an isolated engine wrote {written:?} into the runtime directory"
    );
    assert!(
        found.is_empty(),
        "an isolated engine is reached at {found:?}"
    );
}

/// What a switcher's `$XDG_RUNTIME_DIR/nvim.*.0` matches.
fn default_addresses(runtime: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(runtime)
        .unwrap()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("nvim.") && name.ends_with(".0")
        })
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// Runs `nvim --server address --remote-expr expr` and returns what it
/// printed. Killed and reaped at [`CLIENT_BUDGET`].
fn remote_expr(address: &Path, expr: &str) -> String {
    let mut child = Command::new(EngineConfig::default().nvim_bin)
        .arg("--server")
        .arg(address)
        .args(["--remote-expr", expr])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the nvim client starts");
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        let _ = tx.send(out);
    });
    let answer = rx.recv_timeout(view_test_support::host_deadline(CLIENT_BUDGET));
    // a child that already exited is unreaped, so its pid is still its own
    let _ = child.kill();
    let status = child.wait().expect("the nvim client is reaped");
    let out = answer.unwrap_or_else(|_| panic!("`nvim --server {address:?}` did not answer"));
    assert!(
        status.success(),
        "`{expr}` over {address:?} failed: {status}"
    );
    out
}

fn kill(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
}

/// A runtime directory only this user can enter, as a login's is.
fn private_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// Runs `case` in a re-executed copy of this binary with `env` set and
/// `unset` removed.
fn run_case(case: &str, env: &[(&str, &Path)], unset: &[&str]) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "the_linked_view", "--nocapture"])
        .env(CASE, case);
    for (name, value) in env {
        cmd.env(name, value);
    }
    for name in unset {
        cmd.env_remove(name);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "the {case} case failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_switcher_reaches_an_engine_at_its_default_address_until_a_clean_stop() {
    let scratch = view_test_support::ScratchDir::for_sockets("link-stop").unwrap();
    let runtime = scratch.path().join("rt");
    private_dir(&runtime);
    run_case("stop", &[("XDG_RUNTIME_DIR", &runtime)], &[]);
}

#[test]
fn a_killed_engines_default_address_is_gone_once_it_is_dropped() {
    let scratch = view_test_support::ScratchDir::for_sockets("link-kill").unwrap();
    let runtime = scratch.path().join("rt");
    private_dir(&runtime);
    run_case("kill", &[("XDG_RUNTIME_DIR", &runtime)], &[]);
}

#[test]
fn an_isolated_engine_gets_no_default_address() {
    let scratch = view_test_support::ScratchDir::for_sockets("link-isolated").unwrap();
    let runtime = scratch.path().join("rt");
    private_dir(&runtime);
    run_case("isolated", &[("XDG_RUNTIME_DIR", &runtime)], &[]);
}

#[test]
fn no_default_address_is_linked_under_nvims_fallback() {
    let scratch = view_test_support::ScratchDir::for_sockets("link-fallback").unwrap();
    let tmp = scratch.path().join("tmp");
    private_dir(&tmp.join("nvim.view-link"));
    run_case(
        "fallback",
        &[("TMPDIR", &tmp), ("USER", Path::new("view-link"))],
        &["XDG_RUNTIME_DIR"],
    );
}
