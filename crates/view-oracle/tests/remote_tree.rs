//! The tree in a remote session, driven through the real `view` binary over
//! the stand-in ssh client (`view_oracle::remote::stub_client`), reached
//! through a `PATH` lead the way `osc52_remote_identity.rs` reaches it.
//!
//! The stand-in (`fake-ssh-far-home`) starts the far editor in a home and
//! working folder of its own, and `--remote` names the far root relative to
//! it, so only the far editor can resolve the root. A tree that scanned
//! this machine's working folder, or any path view resolved itself, shows
//! the local file and never the far ones.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use portable_pty::CommandBuilder;
use view_oracle::{PtySession, QueryPolicy};
use view_test_support::reap::Stray;
use view_test_support::ScratchDir;

/// The destination `--remote` is given, which the stub parses and drops.
const HOST: &str = "view-oracle-tree-stub-host";

/// The line the file `--remote` names holds.
const README_TEXT: &str = "FARREADMETEXT";

/// The line the far file opened from the tree holds.
const FAR_TEXT: &str = "FARBODYTEXT";

/// A file only the local working folder holds.
const LOCAL_ONLY: &str = "local_only.rs";

/// The title of the box a create or delete question is asked in.
const PROMPT: &str = "Confirm";

/// The file the tree creates and then deletes.
const MADE: &str = "made by tree.rs";

/// A `PATH` whose `ssh` is the stand-in client starting the far side in
/// its own home, ahead of the caller's own.
fn stub_ssh_path(home: &std::path::Path) -> std::ffi::OsString {
    let dir = home.join("stub-ssh-bin");
    std::fs::create_dir_all(&dir).unwrap();
    let client = view_oracle::remote::stub_client();
    std::os::unix::fs::symlink(client.with_file_name("fake-ssh-far-home"), dir.join("ssh"))
        .unwrap();
    std::os::unix::fs::symlink(&client, dir.join("fake-ssh")).unwrap();
    let mut joined = std::ffi::OsString::from(dir.as_os_str());
    joined.push(":");
    joined.push(std::env::var_os("PATH").unwrap_or_default());
    joined
}

/// `view` run from `local`, with only the tree and the notifications on.
fn command(paths: &common::ScratchPaths, local: &std::path::Path) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(common::view_bin_path());
    cmd.cwd(local);
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    let config = common::xdg_home(&paths.isolated_home, "XDG_CONFIG_HOME").join("view");
    std::fs::create_dir_all(&config).unwrap();
    let mut text = String::from("[ui]\npanes = \"nvim\"\n\n[native]\n");
    for feature in view_core::native::registry::features() {
        // the create and delete questions are asked through the
        // notifications' prompt
        if !matches!(feature.id, "tree" | "notifications") {
            text.push_str(&format!("{} = false\n", feature.id));
        }
    }
    text.push_str("\n[keys]\nprofile = \"editor\"\n");
    text.push_str("\n[ui.surfaces.tree]\nsize = 70\n");
    std::fs::write(config.join("view.toml"), text).unwrap();
    cmd
}

/// `view --remote <HOST>:<target>` from `local`, its far side starting in
/// `far_home`, with only the tree and the notifications on.
fn spawn(
    paths: &common::ScratchPaths,
    local: &std::path::Path,
    far_home: &std::path::Path,
    target: &str,
) -> PtySession {
    let mut cmd = command(paths, local);
    cmd.env("PATH", stub_ssh_path(&paths.isolated_home));
    cmd.env("VIEW_FAR_HOME", far_home);
    cmd.arg("--remote");
    cmd.arg(format!("{HOST}:{target}"));
    PtySession::spawn_configured_with(cmd, 220, 30, QueryPolicy::AnswerDa1).unwrap()
}

/// `--remote host:app/README.far` names a file relative to the far
/// working folder, so the tree lists the folder holding it, titled with the
/// host and that folder as the far editor resolved it. A file created and
/// deleted from the tree is created and deleted there, and `<CR>` on a far
/// entry opens it in the far editor at its far path.
#[test]
fn the_tree_in_a_remote_session_lists_the_far_side() {
    if !view_oracle::remote::stub_available() {
        return;
    }
    let paths = common::ScratchPaths::new("remote-tree");
    let local = paths.isolated_home.join("local");
    let far_home = paths.isolated_home.join("far-home");
    let far = far_home.join("app");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::create_dir_all(far.join("src")).unwrap();
    std::fs::write(local.join(LOCAL_ONLY), "local\n").unwrap();
    std::fs::write(far.join("README.far"), format!("{README_TEXT}\n")).unwrap();
    std::fs::write(far.join("src").join("far_only.rs"), format!("{FAR_TEXT}\n")).unwrap();
    let far = far.canonicalize().unwrap();

    let mut session = spawn(&paths, &local, &far_home, "app/README.far");
    assert!(
        session.wait_for(README_TEXT, Duration::from_secs(20)),
        "the far editor never showed the file --remote named; screen:\n{}",
        session.screen()
    );

    session.send(b"\\e").unwrap();
    // the title sits in the top border, a space on either side
    let title = format!(" {HOST}:{} ", far.display());
    assert!(
        session.wait_for_screen(Duration::from_secs(20), |screen| {
            let text = screen.contents();
            text.contains(&title) && common::in_a_box(&text, "README.far")
        }),
        "the tree never listed the far root under {title:?}; screen:\n{}",
        session.screen()
    );
    assert!(
        !session.screen().contains(LOCAL_ONLY),
        "the tree listed this machine's working folder; screen:\n{}",
        session.screen()
    );

    // beside README.far, the second row, so at the far root
    session.send(b"\x1b[Ba").unwrap();
    assert!(
        session.wait_for(PROMPT, Duration::from_secs(20)),
        "the create prompt never opened; screen:\n{}",
        session.screen()
    );
    session.send(format!("{MADE}\r").as_bytes()).unwrap();
    assert!(
        session.wait_for_screen(Duration::from_secs(20), |screen| {
            let text = screen.contents();
            !text.contains(PROMPT) && common::in_a_box(&text, MADE)
        }),
        "the created file never appeared in the tree; screen:\n{}",
        session.screen()
    );
    assert!(far.join(MADE).is_file(), "not created on the far side");
    assert!(!local.join(MADE).exists(), "created in the local folder");

    // the rescan keeps the cursor on the second row, which is the new file
    session.send(b"d").unwrap();
    assert!(
        session.wait_for(PROMPT, Duration::from_secs(20)),
        "the delete confirm never opened; screen:\n{}",
        session.screen()
    );
    session.send(b"y").unwrap();
    assert!(
        session.wait_for_screen(Duration::from_secs(20), |screen| {
            let text = screen.contents();
            !text.contains(PROMPT)
                && !common::in_a_box(&text, MADE)
                && common::in_a_box(&text, "README.far")
        }),
        "the deleted file stayed in the tree; screen:\n{}",
        session.screen()
    );
    assert!(!far.join(MADE).exists(), "not deleted on the far side");
    assert!(!local.join(MADE).exists(), "created in the local folder");

    // folders lead, so `src` is the first row and its file the next one
    // once it is open
    session.send(b"\x1b[A\r").unwrap();
    assert!(
        session.wait_for("far_only.rs", Duration::from_secs(20)),
        "the far folder never opened; screen:\n{}",
        session.screen()
    );
    session.send(b"\x1b[B\r").unwrap();
    assert!(
        session.wait_for(FAR_TEXT, Duration::from_secs(20)),
        "the far file never opened at its far path; screen:\n{}",
        session.screen()
    );

    session.send(b"\x1b:qa!\r").unwrap();
    assert!(
        session
            .wait_for_exit(view_test_support::host_deadline(Duration::from_secs(20)))
            .is_some(),
        "view never exited; screen:\n{}",
        session.screen()
    );
}

/// A file relative to the far login folder roots the tree at the folder
/// holding it, and a `:cd` in the far editor, before the tree first opens
/// and again while it is closed, never moves it: the far side starts in a
/// folder whose `other/app` would be listed if the path were taken from
/// wherever the editor stands now.
#[test]
fn the_remote_tree_stays_on_the_folder_named_after_a_cd() {
    if !view_oracle::remote::stub_available() {
        return;
    }
    let paths = common::ScratchPaths::new("remote-tree-cd");
    let local = paths.isolated_home.join("local");
    let far_home = paths.isolated_home.join("far-home");
    let far = far_home.join("app");
    let other = far_home.join("other");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::create_dir_all(&far).unwrap();
    std::fs::create_dir_all(other.join("app")).unwrap();
    std::fs::write(far.join("README.far"), format!("{README_TEXT}\n")).unwrap();
    std::fs::write(other.join("app").join("DECOY.far"), "decoy\n").unwrap();
    let far = far.canonicalize().unwrap();
    let other = other.canonicalize().unwrap();

    let mut session = spawn(&paths, &local, &far_home, "app/README.far");
    assert!(
        session.wait_for(README_TEXT, Duration::from_secs(20)),
        "the far editor never showed the file --remote named; screen:\n{}",
        session.screen()
    );
    let title = format!(" {HOST}:{} ", far.display());
    let lists_the_folder = |session: &mut PtySession, when: &str| {
        assert!(
            session.wait_for_screen(Duration::from_secs(20), |screen| {
                let text = screen.contents();
                text.contains(&title) && common::in_a_box(&text, "README.far")
            }),
            "{when}: the tree never listed {title:?}; screen:\n{}",
            session.screen()
        );
        assert!(
            !session.screen().contains("DECOY.far"),
            "{when}: the tree listed the folder the far editor moved to; screen:\n{}",
            session.screen()
        );
    };

    session
        .send(format!("\x1b:cd {}\r", other.display()).as_bytes())
        .unwrap();
    session.send(b"\\e").unwrap();
    lists_the_folder(&mut session, "first open after a :cd");

    session.send(b"\x1b").unwrap();
    assert!(
        session.wait_for_screen(Duration::from_secs(20), |screen| {
            !screen.contents().contains(&title)
        }),
        "the tree never closed; screen:\n{}",
        session.screen()
    );
    session
        .send(format!("\x1b:cd {}\r", other.join("app").display()).as_bytes())
        .unwrap();
    session.send(b"\\e").unwrap();
    lists_the_folder(&mut session, "reopened after a second :cd");

    session.send(b"\x1b:qa!\r").unwrap();
    assert!(
        session
            .wait_for_exit(view_test_support::host_deadline(Duration::from_secs(20)))
            .is_some(),
        "view never exited; screen:\n{}",
        session.screen()
    );
}

/// The far host of a detachable session: `ssh` is the stand-in that also
/// serves `-L` forwards, with a runtime directory and a state home of the
/// far host's own.
struct FarSessions {
    bin: ScratchDir,
    runtime: ScratchDir,
    local_runtime: ScratchDir,
    // declared last, so the far server is stopped after the views
    servers: Stray,
}

impl FarSessions {
    fn new(label: &str) -> Self {
        let bin = ScratchDir::new(&format!("{label}-bin")).unwrap();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures/fake-ssh-forward");
        std::os::unix::fs::symlink(fixture, bin.join("ssh")).unwrap();
        let runtime = ScratchDir::for_sockets(&format!("{label}-far")).unwrap();
        let local_runtime = ScratchDir::for_sockets(&format!("{label}-run")).unwrap();
        // a detached server is no child of the pty and outlives a failed
        // test unless something stops it
        let servers = Stray::holding_dir(runtime.path());
        Self {
            bin,
            runtime,
            local_runtime,
            servers,
        }
    }

    /// `view args` from `local` against this far host.
    fn spawn(
        &self,
        paths: &common::ScratchPaths,
        local: &std::path::Path,
        args: &[&str],
    ) -> PtySession {
        let mut cmd = command(paths, local);
        let mut path = std::ffi::OsString::from(self.bin.path());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        cmd.env("PATH", path);
        cmd.env("XDG_RUNTIME_DIR", self.local_runtime.path());
        cmd.env("FAKE_SSH_FAR_RUNTIME", self.runtime.path());
        cmd.env("FAKE_SSH_FAR_STATE", self.runtime.join("state"));
        cmd.env("FAKE_SSH_FORWARD_PIDS", self.bin.join("forwards"));
        cmd.args(args);
        PtySession::spawn_configured_with(cmd, 220, 30, QueryPolicy::AnswerDa1).unwrap()
    }
}

/// A session started on a folder, detached, and reached again with
/// `--connect` lists the folder its launch named: the reattaching view
/// names no path, and the session's server answers with the one it was
/// started on. The far side starts in a folder holding a decoy, which is
/// what the tree would list if the server answered with its start folder.
#[test]
fn a_reattached_far_session_lists_the_folder_its_launch_named() {
    let paths = common::ScratchPaths::new("remote-tree-connect");
    let local = paths.isolated_home.join("work");
    let app = local.join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("README.far"), format!("{README_TEXT}\n")).unwrap();
    std::fs::write(local.join("DECOY.far"), "decoy\n").unwrap();
    let app = app.canonicalize().unwrap();
    let far = FarSessions::new("rt-connect");

    let target = format!("{HOST}:app/README.far");
    let mut first = far.spawn(&paths, &local, &["--remote", &target, "--session", "work"]);
    assert!(
        first.wait_for(README_TEXT, Duration::from_secs(20)),
        "the far session never showed the file --remote named; screen:\n{}",
        first.screen()
    );
    first.send(b"\x1b:View session detach\r").unwrap();
    assert!(
        first
            .wait_for_exit(view_test_support::host_deadline(Duration::from_secs(20)))
            .is_some(),
        "view never detached; screen:\n{}",
        first.screen()
    );
    far.servers.assert_held();

    let session = format!("{HOST}:work");
    let mut again = far.spawn(&paths, &local, &["--connect", &session]);
    assert!(
        again.wait_for(README_TEXT, Duration::from_secs(20)),
        "the reattach never showed the session's file; screen:\n{}",
        again.screen()
    );
    again.send(b"\\e").unwrap();
    let title = format!(" {HOST}:{} ", app.display());
    assert!(
        again.wait_for_screen(Duration::from_secs(20), |screen| {
            let text = screen.contents();
            text.contains(&title) && common::in_a_box(&text, "README.far")
        }),
        "the reattached tree never listed {title:?}; screen:\n{}",
        again.screen()
    );
    assert!(
        !again.screen().contains("DECOY.far"),
        "the reattached tree listed the server's start folder; screen:\n{}",
        again.screen()
    );

    again.send(b"\x1b:qa!\r").unwrap();
    assert!(
        again
            .wait_for_exit(view_test_support::host_deadline(Duration::from_secs(20)))
            .is_some(),
        "view never exited; screen:\n{}",
        again.screen()
    );
}
