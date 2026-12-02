//! Waits for an engine's child to exit away from the thread that holds the
//! [`Engine`](crate::Engine).

use crate::process::attach::Far;
use std::time::{Duration, Instant};

/// How often [`Reaper::reap_by`] asks whether the child has exited. An
/// editor that has closed its connection exits about a millisecond later.
const POLL: Duration = Duration::from_millis(1);

/// A handle on an engine's child that waits for its exit, taken from
/// [`Engine::reaper`](crate::Engine::reaper). `Send`, so the wait runs on
/// a thread of its own while the engine stays where it is.
#[derive(Clone)]
pub struct Reaper(Far);

impl Reaper {
    pub(crate) fn new(far: Far) -> Self {
        Self(far)
    }

    /// Waits until `deadline` for the child to exit, and returns whether it
    /// did. A child still running then is left running.
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::io::Error` if `try_wait` on the child
    /// fails.
    pub fn exited_by(&self, deadline: Instant) -> std::io::Result<bool> {
        loop {
            if self.0.exited()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(POLL);
        }
    }

    /// Waits until `deadline` for the child to exit, and kills and reaps it
    /// if it is still running then. Returns whether it was killed. A server
    /// view did not spawn is killed as
    /// [`Engine::kill_exit`](crate::Engine::kill_exit) kills one, and one it
    /// spares reads as not killed.
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::io::Error` if `try_wait`, `kill` or
    /// `wait` on the child fails.
    pub fn reap_by(&self, deadline: Instant) -> std::io::Result<bool> {
        loop {
            if self.0.exited()?.is_some() {
                return Ok(false);
            }
            if Instant::now() >= deadline {
                return Ok(self.0.kill()?.signalled);
            }
            std::thread::sleep(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn reaper_of(program: &str, args: &[&str]) -> Reaper {
        let child = std::process::Command::new(program)
            .args(args)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        Reaper::new(Far::Child(std::sync::Arc::new(std::sync::Mutex::new(
            child,
        ))))
    }

    fn exits_at_once() -> Reaper {
        if cfg!(windows) {
            reaper_of("cmd", &["/C", "exit 0"])
        } else {
            reaper_of("true", &[])
        }
    }

    fn runs_on() -> Reaper {
        if cfg!(windows) {
            reaper_of("ping", &["-n", "30", "127.0.0.1"])
        } else {
            reaper_of("sleep", &["30"])
        }
    }

    #[test]
    fn a_child_that_exits_in_time_is_reaped_unkilled() {
        let reaper = exits_at_once();
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(30));
        assert!(!reaper.reap_by(deadline).unwrap());
    }

    #[test]
    fn a_child_still_running_at_the_deadline_is_killed_and_reaped() {
        let reaper = runs_on();
        assert!(reaper.reap_by(Instant::now()).unwrap());
        assert!(reaper.0.exited().unwrap().is_some(), "the child is reaped");
    }

    #[test]
    fn a_wait_for_the_exit_reads_an_exit_in_time() {
        let reaper = exits_at_once();
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(30));
        assert!(reaper.exited_by(deadline).unwrap());
    }

    #[test]
    fn a_wait_for_the_exit_leaves_a_child_still_running_at_the_deadline() {
        let reaper = runs_on();
        assert!(!reaper.exited_by(Instant::now()).unwrap());
        assert!(reaper.0.exited().unwrap().is_none(), "the child was spared");
        assert!(reaper.reap_by(Instant::now()).unwrap());
    }
}
