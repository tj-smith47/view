//! The picker in a remote session, driven through the real `view` binary
//! over the stand-in ssh client, the way `remote_tree.rs` drives the tree.
//!
//! The stand-in (`fake-ssh-far-home`) starts the far editor in a home and
//! working folder of its own, and `--remote` names the far root relative to
//! it. This machine's working folder holds a decoy file carrying the text
//! the search looks for, so a picker that walked or searched this machine
//! lists the decoy, and one that opened what it found under this machine's
//! folder opens nothing the far editor has.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;
use view_oracle::{PtySession, QueryPolicy};

/// The destination `--remote` is given, which the stub parses and drops.
const HOST: &str = "view-oracle-picker-stub-host";

/// The line the file `--remote` names holds.
const README_TEXT: &str = "FARREADMETEXT";

/// The text the search looks for, held by the far file and the decoy.
const NEEDLE: &str = "PKFARNEEDLE";

/// The far file the picker finds, and the line its match stands on.
const FAR_FILE: &str = "far_pick.rs";

/// A file only this machine's working folder holds.
const DECOY: &str = "decoy_only.rs";

fn budget() -> Duration {
    view_test_support::host_deadline(Duration::from_secs(20))
}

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

/// Asks the far editor for the current buffer's tail and line, and waits
/// for the answer `want` on screen.
fn current_is(session: &mut PtySession, want: &str) -> bool {
    session
        .send(b":echo 'at=' . expand('%:t') . '@' . line('.')\r")
        .unwrap();
    session.wait_for(&format!("at={want}"), budget())
}

/// The Files picker lists the far file and never this machine's decoy,
/// and live grep finds the far text and never the decoy's, and opens the
/// far file at the line it matched on.
#[test]
fn the_picker_in_a_remote_session_searches_the_far_side() {
    if !view_oracle::remote::stub_available() {
        return;
    }
    let paths = common::ScratchPaths::new("remote-picker");
    let local = paths.isolated_home.join("local");
    let far_home = paths.isolated_home.join("far-home");
    let far = far_home.join("app");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::create_dir_all(far.join("src")).unwrap();
    std::fs::write(local.join(DECOY), format!("{NEEDLE} decoy\n")).unwrap();
    std::fs::write(far.join("README.far"), format!("{README_TEXT}\n")).unwrap();
    std::fs::write(
        far.join("src").join(FAR_FILE),
        format!("one\ntwo\nthe {NEEDLE} line\n"),
    )
    .unwrap();

    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    cmd.cwd(&local);
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    let config = common::xdg_home(&paths.isolated_home, "XDG_CONFIG_HOME").join("view");
    std::fs::create_dir_all(&config).unwrap();
    let mut text = String::from("[ui]\npanes = \"nvim\"\n\n[native]\n");
    for feature in view_core::native::registry::features() {
        if feature.id != "picker" {
            text.push_str(&format!("{} = false\n", feature.id));
        }
    }
    text.push_str("\n[keys]\nprofile = \"editor\"\n");
    std::fs::write(config.join("view.toml"), text).unwrap();
    cmd.env("PATH", stub_ssh_path(&paths.isolated_home));
    cmd.env("VIEW_FAR_HOME", &far_home);
    cmd.arg("--remote");
    cmd.arg(format!("{HOST}:app/README.far"));

    let mut session =
        PtySession::spawn_configured_with(cmd, 160, 30, QueryPolicy::AnswerDa1).unwrap();
    assert!(
        session.wait_for(README_TEXT, budget()),
        "the far editor never showed the file --remote named; screen:\n{}",
        session.screen()
    );

    session.send(b"\x1b:View picker files\r").unwrap();
    assert!(
        session.wait_for_screen(budget(), |screen| {
            let text = screen.contents();
            text.contains(&format!("src/{FAR_FILE}")) && common::in_a_box(&text, "README.far")
        }),
        "the Files picker never listed the far files; screen:\n{}",
        session.screen()
    );
    assert!(
        !session.screen().contains(DECOY),
        "the Files picker listed this machine's folder; screen:\n{}",
        session.screen()
    );
    session.send(b"far_pick").unwrap();
    assert!(
        session.wait_for_screen(budget(), |screen| {
            let text = screen.contents();
            text.contains(&format!("src/{FAR_FILE}")) && !common::in_a_box(&text, "README.far")
        }),
        "the query never narrowed the far files; screen:\n{}",
        session.screen()
    );
    session.send(b"\r").unwrap();
    assert!(
        current_is(&mut session, &format!("{FAR_FILE}@1")),
        "the far file never opened from the Files picker; screen:\n{}",
        session.screen()
    );

    session.send(b"\x1b:View picker grep\r").unwrap();
    session.send(NEEDLE.as_bytes()).unwrap();
    let far_match = format!("src/{FAR_FILE}:3:");
    assert!(
        session.wait_for(&far_match, budget()),
        "live grep never found the far text; screen:\n{}",
        session.screen()
    );
    assert!(
        !session.screen().contains(DECOY),
        "live grep searched this machine's folder; screen:\n{}",
        session.screen()
    );
    session.send(b"\r").unwrap();
    assert!(
        current_is(&mut session, &format!("{FAR_FILE}@3")),
        "the far match never opened on its line; screen:\n{}",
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
