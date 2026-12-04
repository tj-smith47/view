//! Guards that end the editors a test starts on every exit path, a failed
//! assertion included: [`ChildGuard`] for a child of the test, [`Stray`]
//! for a process that is no child of it (a server `:restart` started, a
//! session server a launch script left running), and [`StrayLedger`] for
//! the processes a re-executed copy of the test binary started, which the
//! parent ends even when it has to kill that copy.
//!
//! A pid outlives its process only as a number, so a guard signals one only
//! while [`command_line`] still holds the marker it was given, a socket path
//! or scratch directory no other process names.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The variable naming the file a [`Stray`] or [`ChildGuard`] made in a
/// re-executed copy records its pid in, for the parent's [`StrayLedger`].
pub const STRAYS_VAR: &str = "VIEW_TEST_STRAYS";

/// The command line `pid` runs, its arguments joined by spaces, or `None`
/// once no process holds it.
#[must_use]
pub fn command_line(pid: u32) -> Option<String> {
    if let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        return (!raw.is_empty()).then(|| String::from_utf8_lossy(&raw).replace('\0', " "));
    }
    let out = Command::new("ps")
        .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !line.is_empty()).then_some(line)
}

/// Every pid whose command line holds `marker`, in ascending order, this
/// process's own excluded.
#[must_use]
pub fn holders(marker: &str) -> Vec<u32> {
    let own = std::process::id();
    let mut held: Vec<u32> = match std::fs::read_dir("/proc") {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .filter(|&pid| command_line(pid).is_some_and(|line| line.contains(marker)))
            .collect(),
        // one read of the whole table: a `ps` per pid forks hundreds of
        // times on every guard's drop
        Err(_) => Command::new("ps")
            .args(["-ax", "-ww", "-o", "pid=,command="])
            .stderr(Stdio::null())
            .output()
            .map(|out| table_holders(&String::from_utf8_lossy(&out.stdout), marker))
            .unwrap_or_default(),
    };
    held.retain(|&pid| pid != own);
    held.sort_unstable();
    held
}

/// The pids of a `ps -o pid=,command=` table whose command holds `marker`.
fn table_holders(table: &str, marker: &str) -> Vec<u32> {
    table
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(' ')?;
            command.contains(marker).then(|| pid.parse().ok())?
        })
        .collect()
}

/// Kills `pid` while its command line still holds `marker`, and with no
/// pid every process whose command line holds it, returning the pids it
/// signalled. An empty marker, which a disarmed guard carries, names
/// nothing.
fn end_if_still(pid: Option<u32>, marker: &str) -> Vec<u32> {
    if marker.is_empty() {
        return Vec::new();
    }
    let pids = match pid {
        Some(pid) => vec![pid],
        None => holders(marker),
    };
    pids.into_iter()
        .filter(|&pid| command_line(pid).is_some_and(|line| line.contains(marker)))
        .inspect(|pid| {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        })
        .collect()
}

/// Appends `pid` and `marker` to the file [`STRAYS_VAR`] names, when set.
/// Pid 0 stands for every process holding the marker.
fn record(pid: u32, marker: &str) {
    let Some(file) = std::env::var_os(STRAYS_VAR) else {
        return;
    };
    if let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(out, "{pid} {}", marker.replace('\n', " "));
    }
}

/// Fails when `pid` is running and its command line lacks `marker`: a
/// guard whose marker names nothing would end nothing and fail no test.
fn assert_marks(pid: u32, marker: &str) {
    // a guard made while a failure unwinds must not panic a second time
    if std::thread::panicking() {
        return;
    }
    // a child whose exec is still in flight shows its parent's command
    // line for a moment after the spawn returns
    let deadline =
        std::time::Instant::now() + crate::host_deadline(std::time::Duration::from_secs(2));
    while let Some(line) = command_line(pid) {
        if line.contains(marker) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the guard's marker {marker:?} is not in the command line of pid {pid}: {line:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A process the test started that is no child of it, killed on drop while
/// its command line still holds the marker.
///
/// A guard made by [`Self::holding`] or [`Self::holding_dir`] fails the test
/// at its drop when its marker never matched a running process, at a call
/// to [`Self::held`] or [`Self::assert_held`] or at the drop itself, unless
/// [`Self::if_started`] declared that the test may never see it running.
#[derive(Debug)]
pub struct Stray {
    pid: Option<u32>,
    marker: String,
    matched: std::cell::Cell<bool>,
}

impl Stray {
    /// Guards `pid`, which runs with `marker` in its command line.
    ///
    /// # Panics
    ///
    /// When `pid` is running and its command line lacks `marker`.
    #[must_use]
    pub fn new(pid: u32, marker: impl Into<String>) -> Self {
        let marker = marker.into();
        assert_marks(pid, &marker);
        record(pid, &marker);
        Self {
            pid: Some(pid),
            marker,
            matched: std::cell::Cell::new(true),
        }
    }

    /// Guards every process whose command line holds `marker` when the
    /// guard drops, whatever its pid: the server a `:restart` starts takes
    /// the socket of the one it replaces, and is guarded from before it
    /// exists by a guard on that socket.
    #[must_use]
    pub fn holding(marker: impl Into<String>) -> Self {
        let marker = marker.into();
        record(0, &marker);
        Self {
            pid: None,
            marker,
            matched: std::cell::Cell::new(false),
        }
    }

    /// [`Self::holding`] on every process naming a path under `dir`: the
    /// marker carries the trailing separator, so a sibling directory whose
    /// name extends `dir`'s is no match.
    #[must_use]
    pub fn holding_dir(dir: &Path) -> Self {
        let mut marker = dir.display().to_string();
        if !marker.ends_with(std::path::MAIN_SEPARATOR) {
            marker.push(std::path::MAIN_SEPARATOR);
        }
        Self::holding(marker)
    }

    /// The guard for a process the test may never see running, such as a
    /// server a refused spawn must not leave behind. Nothing proves its
    /// marker, so its drop fails nothing.
    #[must_use]
    pub fn if_started(self) -> Self {
        self.matched.set(true);
        self
    }

    /// Waits for a running process whose command line holds the marker,
    /// and returns the pids holding it. Called where the guarded process
    /// has to exist, which proves the marker names it.
    ///
    /// # Panics
    ///
    /// When no process holds the marker within the host's deadline.
    pub fn assert_held(&self) -> Vec<u32> {
        let deadline =
            std::time::Instant::now() + crate::host_deadline(std::time::Duration::from_secs(10));
        loop {
            let held = self.held();
            if !held.is_empty() {
                return held;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no running process holds the guard's marker {:?}",
                self.marker
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The running pids holding the marker, from one look at the process
    /// table, which proves the marker when there is one. Called where the
    /// guarded process is running on every path the test passes along.
    pub fn held(&self) -> Vec<u32> {
        let held = match self.pid {
            Some(pid) if command_line(pid).is_some_and(|line| line.contains(&self.marker)) => {
                vec![pid]
            }
            Some(_) => Vec::new(),
            None => holders(&self.marker),
        };
        if !held.is_empty() {
            self.matched.set(true);
        }
        held
    }

    /// Signals nothing on drop: called once the test saw the process end,
    /// since its pid is then free for another process to take.
    pub fn disarm(&mut self) {
        self.pid = None;
        self.marker.clear();
    }

    /// The guarded pid, `None` for a guard made by [`Self::holding`].
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }
}

impl Drop for Stray {
    fn drop(&mut self) {
        if !end_if_still(self.pid, &self.marker).is_empty() {
            self.matched.set(true);
        }
        if !self.marker.is_empty() && !std::thread::panicking() {
            assert!(
                self.matched.get(),
                "the guard's marker {:?} never matched a running process; \
                 call `assert_held` where the process it guards is running",
                self.marker
            );
        }
    }
}

/// A child of the test, killed and waited for on drop.
#[derive(Debug)]
pub struct ChildGuard(Child);

impl ChildGuard {
    /// Guards `child`, which runs with `marker` in its command line; the
    /// marker reaches a parent's [`StrayLedger`] only.
    ///
    /// # Panics
    ///
    /// When the child is running and its command line lacks `marker`.
    #[must_use]
    pub fn new(child: Child, marker: impl AsRef<str>) -> Self {
        // made first, so the refusal below kills and reaps the child
        let guard = Self(child);
        assert_marks(guard.id(), marker.as_ref());
        record(guard.id(), marker.as_ref());
        guard
    }

    /// The guarded child.
    pub fn child(&mut self) -> &mut Child {
        &mut self.0
    }

    /// The guarded child's pid.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The record of every [`Stray`] and [`ChildGuard`] a re-executed copy of
/// the test binary made, each ended on drop while its command line still
/// holds its marker: a copy the parent killed ran no drop of its own.
#[derive(Debug)]
pub struct StrayLedger {
    file: PathBuf,
}

impl StrayLedger {
    /// A ledger kept in `dir`, handed to a copy through [`Self::env`].
    #[must_use]
    pub fn new(dir: &Path) -> Self {
        Self {
            file: dir.join("strays"),
        }
    }

    /// The variable and value a re-executed copy is started with.
    #[must_use]
    pub fn env(&self) -> (&'static str, &Path) {
        (STRAYS_VAR, &self.file)
    }

    /// The pids recorded so far, 0 for a [`Stray::holding`] guard.
    #[must_use]
    pub fn pids(&self) -> Vec<u32> {
        self.entries().into_iter().map(|(pid, _)| pid).collect()
    }

    fn entries(&self) -> Vec<(u32, String)> {
        std::fs::read_to_string(&self.file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (pid, marker) = line.split_once(' ')?;
                Some((pid.parse().ok()?, marker.to_owned()))
            })
            .collect()
    }
}

impl Drop for StrayLedger {
    fn drop(&mut self) {
        for (pid, marker) in self.entries() {
            let _ = end_if_still((pid != 0).then_some(pid), &marker);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// A `sleep 30` child, once its command line shows the exec happened.
    fn sleeper() -> Child {
        let child = Command::new("sleep").arg("30").spawn().unwrap();
        let deadline =
            std::time::Instant::now() + crate::host_deadline(std::time::Duration::from_secs(5));
        while !command_line(child.id()).is_some_and(|line| line.contains("sleep 30")) {
            assert!(std::time::Instant::now() < deadline, "sleep never ran");
            std::thread::yield_now();
        }
        child
    }

    #[test]
    fn a_stray_is_killed_on_drop_while_it_holds_its_marker() {
        let mut child = sleeper();
        assert!(end_if_still(Some(child.id()), "/view/no-such-marker").is_empty());
        assert!(
            child.try_wait().unwrap().is_none(),
            "a foreign pid was killed"
        );
        drop(Stray::new(child.id(), "sleep 30"));
        let status = child.wait().unwrap();
        assert!(!status.success(), "the stray was not killed: {status:?}");
    }

    /// The message a panic in `act` carried, `None` when it returned.
    fn panic_of(act: impl FnOnce()) -> Option<String> {
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(act)).err()?;
        err.downcast_ref::<String>().cloned()
    }

    #[test]
    fn a_guard_on_a_running_pid_its_marker_misses_fails_at_once() {
        let mut child = sleeper();
        let why = panic_of(|| drop(Stray::new(child.id(), "/view/no-such-marker")));
        assert!(
            why.as_deref()
                .is_some_and(|why| why.contains("/view/no-such-marker") && why.contains("sleep 30")),
            "{why:?}"
        );
        let refused = sleeper();
        let id = refused.id();
        let why = panic_of(|| drop(ChildGuard::new(refused, "/view/no-such-marker")));
        assert!(
            why.as_deref()
                .is_some_and(|why| why.contains("/view/no-such-marker")),
            "{why:?}"
        );
        assert!(
            command_line(id).is_none(),
            "a refused child guard left its child"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "a refused stray killed its pid"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_holding_guard_whose_marker_never_matched_fails_at_its_drop() {
        let scratch = crate::ScratchDir::new("reap-unmatched").unwrap();
        let why = panic_of(|| drop(Stray::holding_dir(scratch.path())));
        assert!(
            why.as_deref()
                .is_some_and(|why| why.contains("never matched a running process")),
            "{why:?}"
        );
        drop(Stray::holding_dir(scratch.path()).if_started());
        let guard = Stray::holding_dir(scratch.path());
        let marker = scratch.path().join("held").display().to_string();
        let mut child = Command::new("sh")
            .args(["-c", "read line", &marker])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        assert_eq!(guard.assert_held(), [child.id()]);
        let _ = child.kill();
        let _ = child.wait();
        drop(guard);
    }

    #[test]
    fn a_guard_on_a_marker_ends_every_holder_and_spares_the_rest() {
        let scratch = crate::ScratchDir::new("reap-holding").unwrap();
        let marker = scratch.path().join("held").display().to_string();
        // a shell blocked on its own read starts no child the guard would
        // leave running
        let held = || {
            Command::new("sh")
                .args(["-c", "read line", &marker])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let mut kept = sleeper();
        let mut holding = [held(), held()];
        let mut ids: Vec<u32> = holding.iter().map(Child::id).collect();
        ids.sort_unstable();
        let deadline =
            std::time::Instant::now() + crate::host_deadline(std::time::Duration::from_secs(5));
        while holders(&marker) != ids {
            assert!(
                std::time::Instant::now() < deadline,
                "the holders never ran"
            );
            std::thread::yield_now();
        }
        drop(Stray::holding(marker.clone()));
        for child in &mut holding {
            assert!(!child.wait().unwrap().success(), "a holder ran on");
        }
        assert!(
            kept.try_wait().unwrap().is_none(),
            "a foreign pid was killed"
        );
        let _ = kept.kill();
        let _ = kept.wait();
    }

    #[test]
    fn a_disarmed_stray_signals_nothing() {
        let mut child = sleeper();
        let mut stray = Stray::new(child.id(), "sleep 30");
        stray.disarm();
        drop(stray);
        assert_eq!(
            terminated(&mut child),
            Some(15),
            "a disarmed guard killed its pid"
        );
    }

    /// The signal `child` died of once sent `SIGTERM`: 15 for a child that
    /// was still running, 9 for one a guard had already killed.
    fn terminated(child: &mut Child) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        let _ = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        child.wait().unwrap().signal()
    }

    #[test]
    fn a_guard_on_a_directory_spares_a_sibling_whose_name_extends_it() {
        let scratch = crate::ScratchDir::new("reap-dir").unwrap();
        let named = |dir: &str| scratch.path().join(dir).join("sock").display().to_string();
        let (inside, sibling) = (named("held"), named("held2"));
        let held = |arg: &str| {
            Command::new("sh")
                .args(["-c", "read line", arg])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let mut ended = held(&inside);
        let mut kept = held(&sibling);
        let deadline =
            std::time::Instant::now() + crate::host_deadline(std::time::Duration::from_secs(5));
        while holders(&inside) != [ended.id()] || holders(&sibling) != [kept.id()] {
            assert!(
                std::time::Instant::now() < deadline,
                "the holders never ran"
            );
            std::thread::yield_now();
        }
        let guard = Stray::holding_dir(&scratch.path().join("held"));
        assert_eq!(
            holders(&guard.marker),
            [ended.id()],
            "the guard's marker names a holder under a sibling directory"
        );
        drop(guard);
        assert!(!ended.wait().unwrap().success(), "the holder ran on");
        assert_eq!(
            terminated(&mut kept),
            Some(15),
            "a holder under a sibling directory was killed"
        );
    }

    #[test]
    fn a_ps_table_yields_the_pids_whose_command_holds_the_marker() {
        let table = "    1 /sbin/launchd\n  402 nvim --listen /r/view/7.0/nvim.sock\n\
                     9001 nvim --listen /r/view/70.0/nvim.sock\n";
        assert_eq!(table_holders(table, "/r/view/7.0/"), [402]);
        assert_eq!(table_holders(table, "nvim"), [402, 9001]);
    }

    #[test]
    fn a_ledger_ends_what_a_copy_recorded_and_spares_the_rest() {
        let scratch = crate::ScratchDir::new("reap-ledger").unwrap();
        let ledger = StrayLedger::new(scratch.path());
        let (_, file) = ledger.env();
        let mut kept = sleeper();
        let mut ended = sleeper();
        std::fs::write(
            file,
            format!(
                "{} /view/not-its-marker\n{} sleep 30\n",
                kept.id(),
                ended.id()
            ),
        )
        .unwrap();
        assert_eq!(ledger.pids(), [kept.id(), ended.id()]);
        drop(ledger);
        assert!(!ended.wait().unwrap().success(), "the recorded pid ran on");
        assert!(
            kept.try_wait().unwrap().is_none(),
            "a foreign pid was killed"
        );
        let _ = kept.kill();
        let _ = kept.wait();
    }
}
