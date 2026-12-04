//! What a view's first engine spawn removes from the runtime directory:
//! every socket directory of a view that is gone, and every default-address
//! socket an editor that is gone left behind.
//!
//! The sweep runs once per process, so the case runs in a re-executed copy of
//! this binary with a runtime directory of its own.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::net::UnixListener;
use std::path::Path;

/// Set on the re-executed copy that spawns the engine.
const SPAWNER: &str = "VIEW_ENGINE_SOCKET_SWEEP_SPAWNER";

/// The re-executed half: one engine spawned and dropped under the runtime
/// directory its parent planted. A no-op in an ordinary run.
#[test]
fn the_spawning_view() {
    if std::env::var_os(SPAWNER).is_none() {
        return;
    }
    let engine = view_engine::process::Engine::spawn(
        view_engine::process::EngineConfig::isolated().with_isolated_sockets(false),
    )
    .unwrap();
    drop(engine);
}

/// A socket file at `path` with no server behind it, the way a killed
/// editor leaves one.
fn dead_socket(path: &Path) {
    drop(UnixListener::bind(path).unwrap());
}

/// A socket at `path` with a server behind it that nobody can see: the
/// listener is held by this process while its pid stands for a dead one in
/// the name, the way an editor in another pid namespace looks.
fn answering_socket(path: &Path) -> UnixListener {
    UnixListener::bind(path).unwrap()
}

/// A directory at `path` with `mode`.
fn dir(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Runs one view's first spawn in a re-executed copy of this binary with
/// `env` set and `unset` removed.
fn spawn_one_view(env: &[(&str, &Path)], unset: &[&str]) {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "the_spawning_view", "--nocapture"])
        .env(SPAWNER, "1");
    for (name, value) in env {
        cmd.env(name, value);
    }
    for name in unset {
        cmd.env_remove(name);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "the spawning view failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_views_first_spawn_removes_what_dead_views_and_editors_left() {
    let scratch = view_test_support::ScratchDir::for_sockets("sweep").unwrap();
    let runtime = scratch.path().join("rt");
    let views = runtime.join("view");
    dir(&runtime, 0o700);
    dir(&views, 0o700);

    let dead = view_test_support::unholdable_pid();
    let dead_view = views.join(format!("{dead}.0"));
    std::fs::create_dir(&dead_view).unwrap();
    dead_socket(&dead_view.join("nvim.sock"));
    let dead_view_link = runtime.join(format!("nvim.{dead}.5"));
    std::os::unix::fs::symlink(dead_view.join("nvim.sock"), &dead_view_link).unwrap();
    let answering_view = views.join(format!("{dead}.1"));
    std::fs::create_dir(&answering_view).unwrap();
    let _view_server = answering_socket(&answering_view.join("nvim.sock"));
    let dead_editor = runtime.join(format!("nvim.{dead}.0"));
    dead_socket(&dead_editor);
    let padded = runtime.join(format!("nvim.{dead}.07"));
    dead_socket(&padded);
    let answering_editor = runtime.join(format!("nvim.{dead}.3"));
    let _editor_server = answering_socket(&answering_editor);
    let live_editor = runtime.join(format!("nvim.{}.0", std::process::id()));
    dead_socket(&live_editor);
    let not_a_socket = runtime.join(format!("nvim.{dead}.1"));
    std::fs::write(&not_a_socket, b"").unwrap();
    let a_directory = runtime.join(format!("nvim.{dead}.2"));
    std::fs::create_dir(&a_directory).unwrap();
    let not_numbered = runtime.join(format!("nvim.{dead}.x"));
    dead_socket(&not_numbered);
    let elsewhere = scratch.path().join("elsewhere");
    dir(&elsewhere, 0o700);
    let target = elsewhere.join("real.sock");
    dead_socket(&target);
    let link = runtime.join(format!("nvim.{dead}.4"));
    std::os::unix::fs::symlink(&target, &link).unwrap();

    spawn_one_view(&[("XDG_RUNTIME_DIR", &runtime)], &[]);

    assert!(!dead_view.exists(), "a dead view's {dead_view:?} survived");
    assert!(
        dead_view_link.symlink_metadata().is_err(),
        "a dead view's default-address link survived"
    );
    assert!(
        answering_view.exists(),
        "a view directory whose socket a server answers on was removed"
    );
    assert!(
        !dead_editor.exists(),
        "a dead editor's {dead_editor:?} survived"
    );
    assert!(!padded.exists(), "a dead editor's {padded:?} survived");
    assert!(
        answering_editor.exists(),
        "a socket a server answers on was removed"
    );
    assert!(live_editor.exists(), "a live pid's socket was removed");
    assert!(
        not_a_socket.exists(),
        "a file that is no socket was removed"
    );
    assert!(
        a_directory.exists(),
        "a directory named like a socket was removed"
    );
    assert!(
        not_numbered.exists(),
        "a socket nvim does not name that way was removed"
    );
    assert!(
        link.symlink_metadata().is_ok() && target.exists(),
        "a symlink to a socket, or the socket it names, was removed"
    );
    let left: Vec<_> = std::fs::read_dir(&views)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| *name != *answering_view.file_name().unwrap())
        .collect();
    assert!(left.is_empty(), "the spawning view left {left:?}");
}

#[test]
fn a_runtime_directory_others_can_write_is_left_alone() {
    let scratch = view_test_support::ScratchDir::for_sockets("sweep-shared").unwrap();
    let runtime = scratch.path().join("rt");
    dir(&runtime, 0o777);
    let dead_editor = runtime.join(format!("nvim.{}.0", view_test_support::unholdable_pid()));
    dead_socket(&dead_editor);

    spawn_one_view(&[("XDG_RUNTIME_DIR", &runtime)], &[]);

    assert!(
        dead_editor.exists(),
        "a runtime directory others can write was swept"
    );
}

#[test]
fn a_runtime_directory_reached_through_the_users_own_link_is_swept() {
    let scratch = view_test_support::ScratchDir::for_sockets("sweep-linked").unwrap();
    let real = scratch.path().join("real");
    dir(&real, 0o700);
    let linked = scratch.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).unwrap();
    let dead_editor = real.join(format!("nvim.{}.0", view_test_support::unholdable_pid()));
    dead_socket(&dead_editor);

    spawn_one_view(&[("XDG_RUNTIME_DIR", &linked)], &[]);

    assert!(
        !dead_editor.exists(),
        "a dead editor's {dead_editor:?} survived"
    );
}

/// nvim's fallback with no `XDG_RUNTIME_DIR`: `nvim.<user>` under the
/// temporary directory, holding one directory per editor.
#[test]
fn the_fallback_sweep_removes_dead_editors_directories_and_follows_no_link() {
    let scratch = view_test_support::ScratchDir::for_sockets("sweep-fallback").unwrap();
    let tmp = scratch.path().join("tmp");
    let root = tmp.join("nvim.view-sweep");
    dir(&root, 0o700);
    let dead = view_test_support::unholdable_pid();
    let emptied = root.join("realdir");
    std::fs::create_dir(&emptied).unwrap();
    dead_socket(&emptied.join(format!("nvim.{dead}.0")));
    let answering = root.join("answering");
    std::fs::create_dir(&answering).unwrap();
    let answering_socket_path = answering.join(format!("nvim.{dead}.0"));
    let _server = answering_socket(&answering_socket_path);
    let outside = scratch.path().join("outside");
    dir(&outside, 0o700);
    let beyond_link = outside.join(format!("nvim.{dead}.0"));
    dead_socket(&beyond_link);
    std::os::unix::fs::symlink(&outside, root.join("linkdir")).unwrap();
    let at_root = root.join(format!("nvim.{dead}.0"));
    dead_socket(&at_root);

    spawn_one_view(
        &[("TMPDIR", &tmp), ("USER", Path::new("view-sweep"))],
        &["XDG_RUNTIME_DIR"],
    );

    assert!(
        !emptied.exists(),
        "a dead editor's directory {emptied:?} survived"
    );
    assert!(
        answering_socket_path.exists(),
        "a socket a server answers on was removed"
    );
    assert!(
        beyond_link.exists(),
        "the sweep followed a symlinked directory"
    );
    assert!(
        at_root.exists(),
        "a socket where nvim never puts one was removed"
    );
}
