//! Keys typed as soon as a view started in a pty shows the file reach the
//! file, first key included.
//!
//! The first key is the one a start-up fault takes: an error nvim raises
//! while it starts stands behind a prompt, and the prompt ends on the next
//! key whatever it was. A launch on a machine with no git is one that
//! raised an error of view's own making, from the bridge's branch read.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use common::view_command_with;
use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// The file the session opens, in its own working folder.
const EDITED: &str = "note.txt";

/// What is typed into it.
const TYPED: &str = "hello from the keyboard";

/// How long a launch may take to show the file, and a `:wq` to end it.
const BUDGET: Duration = Duration::from_secs(20);

/// Where this host's nvim lives, read off the test's own `PATH`.
fn host_nvim() -> PathBuf {
    let name = format!("nvim{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
        .expect("nvim is on this host's PATH")
}

/// A `PATH` that holds no git: the system's own folders on Windows, which
/// a child needs for the shell, and one empty folder everywhere else.
fn path_without_git(home: &ScratchDir) -> OsString {
    if cfg!(windows) {
        let root = PathBuf::from(std::env::var_os("SYSTEMROOT").unwrap());
        std::env::join_paths([root.join("System32"), root]).unwrap()
    } else {
        let empty = home.join("no-programs");
        std::fs::create_dir_all(&empty).unwrap();
        empty.into_os_string()
    }
}

/// Types [`TYPED`] and `:wq` into `session` and returns what the file in
/// `home` holds once view has quit, with its line ending as `\n`.
fn type_and_save(session: &mut PtySession, home: &ScratchDir) -> String {
    session
        .send(format!("i{TYPED}\x1b:wq\r").as_bytes())
        .unwrap();
    let status = session.wait_for_exit(host_deadline(BUDGET));
    let screen = session.screen();
    let status =
        status.unwrap_or_else(|| panic!("view did not quit on :wq; the screen:\n{screen}"));
    assert!(
        status.success(),
        "view quit with {status:?}; the screen:\n{screen}"
    );
    std::fs::read_to_string(home.join(EDITED))
        .unwrap_or_else(|err| panic!("{EDITED} was not written ({err}); the screen:\n{screen}"))
        .replace("\r\n", "\n")
}

/// A config that writes what nvim said during the session to `out` as the
/// session ends.
fn init_recording_messages(out: &std::path::Path) -> String {
    format!(
        "vim.api.nvim_create_autocmd('VimLeavePre', {{ callback = function()\n  \
         vim.fn.writefile(vim.split(vim.fn.execute('messages'), '\\n'), [[{}]])\nend }})\n",
        out.display()
    )
}

#[test]
fn a_launch_on_a_machine_with_no_git_raises_nothing_and_takes_the_keys_typed_at_once() {
    let home = ScratchDir::new("typed-at-launch").unwrap();
    let init = home.join("init.lua");
    let said = home.join("messages.txt");
    std::fs::write(&init, init_recording_messages(&said)).unwrap();
    let nvim = host_nvim();
    let mut cmd = view_command_with(&home, &init, &["--nvim-bin", nvim.to_str().unwrap()]);
    cmd.arg(EDITED);
    cmd.env("PATH", path_without_git(&home));
    let mut session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    assert!(
        session.wait_for(EDITED, host_deadline(BUDGET)),
        "nothing naming {EDITED} was drawn; the screen:\n{}",
        session.screen()
    );
    let before = session.screen();

    let held = type_and_save(&mut session, &home);

    assert_eq!(
        held,
        format!("{TYPED}\n"),
        "the file does not hold what was typed; the screen when typing began:\n{before}"
    );
    let said = std::fs::read_to_string(&said).unwrap();
    assert!(
        !said.contains("'git'"),
        "the launch raised a message about git:\n{said}"
    );
}

/// The keys go in while view shows its own first frame and the editor has
/// not started: a stand-in holds the editor back, and the frame the wait
/// reads carries no line of the editor's.
#[cfg(windows)]
#[test]
fn keys_typed_before_a_slow_editor_starts_reach_the_file() {
    let home = ScratchDir::new("typed-early").unwrap();
    let init = home.join("init.lua");
    std::fs::write(&init, "").unwrap();
    let slow = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures/nvim-delayed.cmd");
    let mut cmd = view_command_with(&home, &init, &["--nvim-bin", slow.to_str().unwrap()]);
    cmd.arg(EDITED);
    cmd.env("VIEW_TEST_REAL_NVIM", host_nvim());
    let mut session = PtySession::spawn_configured(cmd, COLS, ROWS).unwrap();
    // nvim's own marker for a line past the end of the file, which only
    // the editor's first frame puts on screen
    let early = session.wait_for_screen(host_deadline(BUDGET), |screen| {
        view_oracle::startup_shell_visible(screen) && !screen.contents().contains('~')
    });
    assert!(
        early,
        "the editor's frame was up before view's own could be read; the screen:\n{}",
        session.screen()
    );

    let held = type_and_save(&mut session, &home);

    assert_eq!(held, format!("{TYPED}\n"));
}
