//! `pid_running` on the platform the suite runs on.

use std::process::{Command, Stdio};

use view_proc::pid_running;

#[test]
fn this_process_is_running() {
    assert!(pid_running(std::process::id()));
}

#[test]
fn a_child_that_has_exited_is_not_running() -> std::io::Result<()> {
    // The test binary itself, asked only to list its tests, is the one
    // short-lived program every platform is sure to have.
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--list")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = child.id();
    child.wait()?;
    assert!(
        !pid_running(pid),
        "pid {pid} read as running after its exit"
    );
    drop(child);
    assert!(!pid_running(pid), "pid {pid} read as running once released");
    Ok(())
}

#[test]
fn pid_zero_is_not_a_running_process() {
    assert!(!pid_running(0));
}

/// An exit seen through `exited_unreaped` leaves the child waitable, so its
/// pid is still its own, and the wait that follows reaps it. Unix only: a
/// Windows `Child` holds its process handle, which keeps the pid reserved
/// whatever was waited on.
#[cfg(unix)]
#[test]
fn an_exit_seen_unreaped_leaves_the_child_to_its_own_wait() -> std::io::Result<()> {
    use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};

    let mut child = Command::new(std::env::current_exe()?)
        .arg("--list")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = Pid::from_child(&child);
    // blocks until the exit and leaves the child unreaped
    waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
    )?;

    assert!(
        view_proc::exited_unreaped(&mut child)?,
        "an exited child read as still running"
    );
    // asked of the kernel and not of `child`, which remembers a status it
    // collected and would answer the same either way
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
    assert!(
        waitid(WaitId::Pid(pid), options).is_ok_and(|s| s.is_some()),
        "the child was reaped when its exit was seen, so its pid was free \
         for another process to take"
    );
    assert!(
        child.try_wait()?.is_some_and(|status| status.success()),
        "the wait after the exit was seen found no status to collect"
    );
    Ok(())
}
