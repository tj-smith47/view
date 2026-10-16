//! A process started with `SIGCHLD` ignored still waits on its own children
//! once it has prepared the tie.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// Set on the re-executed copy of this binary that was started with
/// `SIGCHLD` ignored. Absent in an ordinary run, where [`the_started_view`]
/// is a no-op.
const STARTED_IGNORING: &str = "VIEW_PROC_SIGCHLD_IGNORED";

/// The line the re-executed copy writes with what its wait answered.
const MARKER: &str = "sigchld wait: ";

/// The re-executed half: prepares the tie as `main` does, then waits on a
/// child that exits with 7.
#[test]
fn the_started_view() {
    if std::env::var_os(STARTED_IGNORING).is_none() {
        return;
    }
    view_proc::prepare_to_tie_children();
    let answer = Command::new("sh")
        .args(["-c", "exit 7"])
        .status()
        .map(|status| format!("{:?}", status.code()))
        .unwrap_or_else(|err| format!("failed: {err}"));
    eprintln!("{MARKER}{answer}");
}

/// A parent that left `SIGCHLD` ignored would have the kernel reap the
/// child before its wait, which then fails while the pid is free.
#[test]
fn a_child_is_waited_on_when_this_process_was_started_ignoring_sigchld() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["the_started_view", "--exact", "--nocapture"])
        .env(STARTED_IGNORING, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // SAFETY: `signal` is async-signal-safe, which is what `pre_exec` asks
    // of the code it runs between fork and exec.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    }
    let mut copy = command.spawn().unwrap();
    let answer = BufReader::new(copy.stderr.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix(MARKER).map(str::to_owned));
    copy.wait().unwrap();

    assert_eq!(answer.as_deref(), Some("Some(7)"));
}
