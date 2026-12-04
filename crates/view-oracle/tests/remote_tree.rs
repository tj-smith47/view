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
use view_oracle::{PtySession, QueryPolicy};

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

    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    cmd.cwd(&local);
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
    cmd.env("PATH", stub_ssh_path(&paths.isolated_home));
    cmd.env("VIEW_FAR_HOME", &far_home);
    cmd.arg("--remote");
    cmd.arg(format!("{HOST}:app/README.far"));

    let mut session =
        PtySession::spawn_configured_with(cmd, 220, 30, QueryPolicy::AnswerDa1).unwrap();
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
