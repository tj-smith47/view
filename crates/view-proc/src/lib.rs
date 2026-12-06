//! One door for every long-lived child this workspace spawns.
//!
//! A `Drop` covers the exits a process chooses and none of the ones it does
//! not: a `SIGKILL`, a harness timeout or a restarted session leaves the
//! child an orphan, and a child wedged past noticing its closed pipes never
//! leaves on its own. Three of them were found reparented to init at 100%
//! CPU for days.
//!
//! A leaf crate rather than a module of the engine: the editor, the agent
//! adapter and the measurement harnesses all spawn children of that shape,
//! and `scripts/audit-deps.sh` forbids most of them an edge to each other.
//! Nothing here depends on any other crate in the workspace, so every one of
//! them may depend on this.
//!
//! [`writer`] lives here for the same reach, so any crate may hand its file
//! writes to a thread of their own, and so does [`spawn_thread`], the door
//! every thread those crates start goes through, and [`output_within`], a
//! short command run to completion within a deadline and ended whole when
//! it outlives it.
#![forbid(unsafe_op_in_unsafe_fn)]

mod bounded;
#[cfg(any(windows, test))]
mod load;
pub mod writer;

pub use bounded::{output_within, output_within_capped, output_within_feeding};

use std::process::{Child, Command};

/// Starts `f` on a thread named `name`. A panic inside `f` ends that thread
/// alone, and its join answers `T::default()`.
///
/// The process's panic hook has written the panic down by the time the
/// thread ends, so a caller reads a panicked worker the way it reads one
/// that found nothing.
///
/// # Errors
///
/// Returns the error the host refused the thread with.
pub fn spawn_thread<T, F>(name: &str, f: F) -> std::io::Result<std::thread::JoinHandle<T>>
where
    T: Default + Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_default()
        })
}

/// Where a refused tie is written down, or nowhere until a process says.
static REPORT: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// Refusals raised before a writer arrived, held until one does.
///
/// Every arm this crate ties with can be refused while the process is still
/// starting up -- the watcher's pipe and its `/bin/sh` are made from the
/// first line of `main` -- so the refusal a session most needs to read is
/// the one raised before any log existed to write it to. Dropped, a host
/// that refuses the tie outright looks exactly like one that ties every
/// child.
static PENDING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// How many of those are kept. Each arm refuses once per process, and a
/// run that reaches this many has already said what a reader needs; a
/// bound is what keeps a refusal in a loop from growing without one.
const PENDING_CAP: usize = 8;

/// How many the bound above turned away.
///
/// A list cut at the bound and flushed without saying so reads as the whole
/// of what a host refused, which is the same silence the holding exists to
/// end. The count goes out as a line of its own behind the held ones.
static DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Hands this crate somewhere to record a tie the host refused.
///
/// Every arm can be refused -- a `prctl` a seccomp profile answers `EPERM`,
/// a host with no `/bin/sh`, a job object an older Windows will not nest --
/// and every refusal leaves that child running and untied rather than
/// unspawned, because an editor with no engine is the worse answer. What
/// makes the trade dangerous is that it is silent: nothing in the process
/// table says which children are tied, so a session running one loose looks
/// exactly like a session running none.
///
/// A handed-over writer rather than a logging dependency: nothing here
/// depends on any other crate in this workspace, which is what lets every
/// crate that spawns depend on this one. The process that has a log gives
/// it one, from `main` and before it spawns; a process that never calls
/// this records nothing, which is what a test binary and a bench driver do.
///
/// The first caller wins, so a second call is a no-op rather than a
/// replacement.
///
/// Whatever was refused before this call is written out here, so the order
/// of the two lines in a `main` decides nothing. What the bound on the
/// holding turned away follows as a line of its own, so a cut list never
/// reads as the whole of it.
pub fn record_refusals_with(report: fn(&str)) {
    // the lock is held across the install so that a refusal racing it is
    // either buffered before the drain below or written straight out after
    // it, never pushed onto a list nothing reads again. A poison is
    // recovered rather than propagated: the held notes are intact whatever
    // panicked beside them, and the list this promises to write out is
    // exactly the one a panicking session most needs read back
    let mut held = PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if REPORT.set(report).is_err() {
        return;
    }
    // the lock is released before the writer runs: a writer that reached
    // back into this crate would otherwise be waiting on itself
    let notes = std::mem::take(&mut *held);
    let dropped = DROPPED.swap(0, std::sync::atomic::Ordering::Relaxed);
    drop(held);
    for note in notes {
        report(&note);
    }
    if dropped > 0 {
        report(&format!(
            "{dropped} more refusals were dropped before the writer was installed"
        ));
    }
}

/// Writes one refusal wherever [`record_refusals_with`] pointed, or holds
/// it for the writer that has not arrived yet.
#[cfg(any(unix, windows))]
fn refused(note: &str) {
    // as in the install above, and for the same reason: a poisoned list
    // still holds every note pushed onto it, and answering a poison by
    // dropping this one loses the refusal rather than the panic
    let mut pending = PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if REPORT.get().is_none() {
        if pending.len() < PENDING_CAP {
            pending.push(note.to_string());
        } else {
            DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        return;
    }
    // released before the writer runs, for the reason the install states
    drop(pending);
    if let Some(report) = REPORT.get() {
        report(note);
    }
}

/// Spawns `command` as a child the operating system ends when this process
/// does.
///
/// | platform | covered | mechanism |
/// |---|---|---|
/// | Linux | yes | `PR_SET_PDEATHSIG`, armed in the child between fork and exec |
/// | macOS, and every other unix | yes | a watcher process reading a pipe only this process holds the other end of; the pipe closes when this process does, however it ended |
/// | Windows | yes | a job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` that each tied child is put in, and `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK` so the children *it* starts are not |
///
/// Every arm ties the one child it was handed and nothing below it. An
/// engine that runs `jobstart`, `:terminal` or `:!start` owns what it
/// starts exactly as bare nvim does, on every platform.
///
/// A spawn rather than a step a caller applies to its own [`Command`]: the
/// parent-death signal names the *thread* that forked the child, so arming
/// it on a thread that returns before the child is wanted kills the child
/// there. This entry point forks where that cannot happen.
///
/// # Errors
///
/// Whatever the spawn reports, plus [`std::io::ErrorKind::Other`] if the
/// thread the fork is handed to could not be reached.
pub fn spawn_tied_to_this_process(command: Command) -> std::io::Result<Child> {
    spawn_tied_with(command, Command::spawn)
}

/// [`spawn_tied_to_this_process`] for a caller whose spawn is more than one
/// call -- a retry, a fixture check -- which must happen on the same thread
/// the fork does.
///
/// A function pointer rather than a closure: it crosses to the thread below,
/// and a spawn worth retrying is a named function rather than a capture.
///
/// # Errors
///
/// As [`spawn_tied_to_this_process`].
pub fn spawn_tied_with(
    mut command: Command,
    spawn: fn(&mut Command) -> std::io::Result<Child>,
) -> std::io::Result<Child> {
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let child = spawn(&mut command)?;
        // after the spawn and not before it, because the pid is what the
        // watcher is told. A kill landing inside that window leaves this
        // one child unwatched, which is the same window the Linux arm's
        // getppid re-check closes and the one thing neither arm can hand to
        // a process that does not exist yet.
        watch_for_this_process_ending(child.id());
        Ok(child)
    }
    #[cfg(windows)]
    {
        let child = spawn(&mut command)?;
        // a refused job leaves this one child running and untied, which is
        // the trade every arm here makes; `tie_spawned_child` is what writes
        // the refusal down, so there is nothing further to do with the
        // answer at this call
        let _tied = tie_spawned_child(child.id());
        Ok(child)
    }
    #[cfg(not(any(unix, windows)))]
    {
        spawn(&mut command)
    }
    #[cfg(target_os = "linux")]
    {
        let Some(anchor) = anchor() else {
            refused("no thread to fork from: this child runs untied");
            return spawn(&mut command);
        };
        arm_parent_death_at_spawn(&mut command);
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        let gone = || std::io::Error::other("the thread that forks tied children is gone");
        anchor
            .send((command, spawn, reply_tx))
            .map_err(|_| gone())?;
        reply_rx.recv().map_err(|_| gone())?
    }
}

/// Spawns a child meant to outlive this process: it leads a session and a
/// process group of its own, so a terminal that closes signals nothing to
/// it, its standard streams are the null device, and it is not tied. A
/// thread of this process reaps it if it exits first.
///
/// # Errors
///
/// Whatever the spawn reports, or the host's refusal of the reaping thread,
/// in which case the child has been killed.
#[cfg(unix)]
pub fn spawn_detached(mut command: Command) -> std::io::Result<Detached> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is one raw syscall, async-signal-safe, and touches no
    // allocator or lock, which is what `pre_exec` requires between `fork`
    // and `exec`. The forked child leads no process group yet, so it cannot
    // be refused.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let detached = Detached {
        pid: child.id(),
        reaped: std::sync::Arc::default(),
    };
    let reaped = std::sync::Arc::clone(&detached.reaped);
    let pid = detached.raw_pid();
    let reaper = move || {
        let exited = pid.is_some_and(exited_unreaped_blocking);
        let mut flag = reaped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *flag = true;
        // the reap runs under the lock only once the child has exited, so a
        // kill never waits on a running child and never follows the reap
        let held = exited.then_some(flag);
        let _ = wait(&mut child);
        drop(held);
    };
    if let Err(err) = spawn_thread("view-detached-reaper", reaper) {
        let _ = detached.kill_group();
        return Err(err);
    }
    Ok(detached)
}

/// A child [`spawn_detached`] started.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct Detached {
    pid: u32,
    /// Set by the reaping thread before it reaps the child.
    reaped: std::sync::Arc<std::sync::Mutex<bool>>,
}

#[cfg(unix)]
impl Detached {
    /// The child's pid, which is also its process group's id.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Sends `SIGKILL` to the child's process group, the child and every
    /// process it started that stayed in its group, and returns whether it
    /// did. Once the child has been reaped nothing is sent, since its pid
    /// may name another process by then.
    ///
    /// # Errors
    ///
    /// What the kernel refuses with.
    pub fn kill_group(&self) -> std::io::Result<bool> {
        let reaped = self
            .reaped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pid) = self.raw_pid().filter(|_| !*reaped) else {
            return Ok(false);
        };
        rustix::process::kill_process_group(pid, rustix::process::Signal::KILL)?;
        Ok(true)
    }

    fn raw_pid(&self) -> Option<rustix::process::Pid> {
        i32::try_from(self.pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
    }
}

/// Blocks until the child `pid` has exited, leaving it unreaped, and says
/// whether it saw the exit.
#[cfg(unix)]
fn exited_unreaped_blocking(pid: rustix::process::Pid) -> bool {
    use rustix::process::{waitid, WaitId, WaitIdOptions};
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        ) {
            Err(rustix::io::Errno::INTR) => {}
            waited => return waited.is_ok(),
        }
    }
}

/// Builds what a tied spawn needs, so that the first spawn does not.
///
/// Optional, and idempotent. A process that never calls it gets the same
/// machinery from its first tied spawn, built on that spawn's own thread.
///
/// Call it from `main`, before the process starts any thread that spawns.
/// Off Linux the tie is a watcher process, so the first tied spawn forks a
/// `/bin/sh` -- and the first tied spawn is the engine, whose own cost is
/// the one the startup budget measures.
///
/// The pipe that watcher reads is made here, on the calling thread, and
/// only the fork goes to a thread of its own. `std::io::pipe` is two calls
/// where there is no `pipe2` -- the pair, then the `FD_CLOEXEC` -- and a
/// fork landing between them inherits the write end and holds the pipe open
/// for the life of the session, which is a watcher that never reads EOF and
/// never fires. Made from `main` there is no second thread in existence to
/// fork; made on a thread it would run beside whatever `main` does next,
/// and what `main` does next is fork (the ssh probe, the clipboard helper).
///
/// On unix it also restores the default action for `SIGCHLD`, which the
/// process that started this one may have left ignored, since `exec` keeps
/// an ignored signal ignored. With `SIGCHLD` ignored the kernel reaps every
/// child as it exits, a wait on one fails, and its pid is free for another
/// process while the `Child` still names it.
pub fn prepare_to_tie_children() {
    #[cfg(unix)]
    // SAFETY: `signal` with `SIG_DFL` installs no handler, so no code of
    // this process runs in signal context because of it, and `SIGCHLD` is
    // a valid signal number on every unix.
    #[allow(unsafe_code)]
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = WATCHER_IN.get_or_init(|| start_watcher(fork_on_a_thread));
    }
    #[cfg(target_os = "linux")]
    {
        let _ = anchor();
    }
    #[cfg(windows)]
    {
        let _ = killing_job();
    }
}

/// Whether a process with `pid` is running. A process this one may not
/// signal or open still runs, so it reads as running.
#[cfg(unix)]
#[must_use]
pub fn pid_running(pid: u32) -> bool {
    use rustix::process::{test_kill_process, Pid};

    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return false;
    };
    match test_kill_process(pid) {
        Ok(()) => true,
        Err(err) => err == rustix::io::Errno::PERM,
    }
}

/// Whether a process with `pid` is running. A process this one may not
/// signal or open still runs, so it reads as running.
#[cfg(windows)]
#[must_use]
pub fn pid_running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: the handle is checked before use and closed on the one path
    // that opened it; `code` outlives the call that writes it.
    #[allow(unsafe_code)]
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let read = GetExitCodeProcess(process, &raw mut code) != 0;
        CloseHandle(process);
        !read || code == STILL_ACTIVE.cast_unsigned()
    }
}

/// Whether a process with `pid` is running. With no way to ask, every pid
/// reads as running.
#[cfg(not(any(unix, windows)))]
#[must_use]
pub fn pid_running(_pid: u32) -> bool {
    true
}

/// This host's load, or `None` where it cannot be read: the 1-minute load
/// average on unix, and on Windows, which publishes none, the share of
/// their time the processors spent busy since this process last asked,
/// times their count.
///
/// The Windows reading is on the load average's scale up to the processor
/// count and stops there, since it counts nothing that waits for a
/// processor. The first one a process takes waits a tenth of a second to
/// have a span to read over.
#[must_use]
pub fn host_load() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/loadavg")
            .ok()?
            .split_ascii_whitespace()
            .next()?
            .parse()
            .ok()
    }
    // read in-process: off Linux the standard library marks a new pipe
    // close-on-exec only after creating it, so a child another thread
    // spawns meanwhile can hold a reader's pipe open until that child ends
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let mut load = [0.0_f64; 1];
        #[allow(unsafe_code)]
        // SAFETY: the pointer and the count of one describe `load`, which
        // outlives the call
        let read = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
        (read == 1).then_some(load[0])
    }
    #[cfg(windows)]
    {
        load::host_load()
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// The pid of the process at the other end of `socket`, a connected Unix
/// stream socket, as the kernel recorded it at `connect` or `listen`, so a
/// listener that is stopped or hung is named as well. `None` when the
/// kernel refuses, for a descriptor that is no such socket, and on every
/// unix target but Linux, macOS, iOS and FreeBSD, which have no call that
/// reads it.
#[cfg(unix)]
pub fn peer_pid(socket: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
    #[cfg(target_os = "linux")]
    let pid = rustix::net::sockopt::socket_peercred(socket)
        .ok()
        .map(|cred| cred.pid.as_raw_pid());
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let pid = {
        use std::os::fd::AsRawFd;
        let mut pid: libc::pid_t = 0;
        let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::pid_t>()).ok()?;
        // SAFETY: `pid` and `len` outlive the call that writes them, and
        // `len` names the size of `pid`.
        #[allow(unsafe_code)]
        let read = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &raw mut len,
            )
        };
        (read == 0).then_some(pid)
    };
    #[cfg(target_os = "freebsd")]
    let pid = {
        use std::os::fd::AsRawFd;
        // `SOL_LOCAL`, which the libc crate does not export on FreeBSD
        const SOL_LOCAL: libc::c_int = 0;
        let mut cred = std::mem::MaybeUninit::<libc::xucred>::zeroed();
        let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::xucred>()).ok()?;
        // SAFETY: `cred` and `len` outlive the call that writes them, and
        // `len` names the size of `cred`. An all-zero `xucred` is a valid
        // value, and `cr_pid` is the union member `LOCAL_PEERCRED` writes.
        #[allow(unsafe_code)]
        unsafe {
            let read = libc::getsockopt(
                socket.as_raw_fd(),
                SOL_LOCAL,
                libc::LOCAL_PEERCRED,
                cred.as_mut_ptr().cast(),
                &raw mut len,
            );
            let cred = cred.assume_init();
            (read == 0 && cred.cr_version == libc::XUCRED_VERSION)
                .then_some(cred.cr_pid__c_anonymous_union.cr_pid)
        }
    };
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    )))]
    let pid: Option<i32> = {
        let _ = socket;
        None
    };
    pid.and_then(|pid| u32::try_from(pid).ok())
}

/// Sends `SIGKILL` to `pid`, a process this one did not spawn and so cannot
/// reap, if `still_ours` answers that the pid still names the process the
/// caller means. Returns whether the signal was sent. Init and this
/// process are refused before anything else.
///
/// On Linux the process is held by a pidfd from before `still_ours` runs
/// until the signal, so a pid reused in between is never signalled. On
/// other unix targets the pid is signalled after `still_ours` answers, and
/// a process that exits in between, and whose pid is taken by another
/// process in that window, is the one signalled.
///
/// # Errors
///
/// What the kernel refuses with, and `Unsupported` off unix.
#[cfg(unix)]
pub fn kill_pid(pid: u32, still_ours: impl FnOnce() -> bool) -> std::io::Result<bool> {
    use rustix::process::{Pid, Signal};

    let pid = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .filter(|pid| !pid.is_init() && *pid != rustix::process::getpid())
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    #[cfg(target_os = "linux")]
    let held = match rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::SRCH) => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    if !still_ours() {
        return Ok(false);
    }
    #[cfg(target_os = "linux")]
    let sent = rustix::process::pidfd_send_signal(&held, Signal::KILL);
    #[cfg(not(target_os = "linux"))]
    let sent = rustix::process::kill_process(pid, Signal::KILL);
    sent.map(|()| true).map_err(std::io::Error::from)
}

/// Sends `SIGKILL` to `pid`. Off unix no process view did not spawn is ever
/// signalled.
///
/// # Errors
///
/// Always `Unsupported`.
#[cfg(not(unix))]
pub fn kill_pid(_pid: u32, _still_ours: impl FnOnce() -> bool) -> std::io::Result<bool> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// Whether `child` has exited, leaving it unreaped: until a later wait on
/// `child` reaps it, its pid, and the process group it leads on unix, name
/// it and no other process. A signal sent to either after this answers
/// `true` reaches no process that took the pid over.
///
/// On Windows a [`Child`] holds its process handle until it is dropped, and
/// the pid is not reused while a handle is open, so the ordinary
/// [`Child::try_wait`] answers.
///
/// # Errors
///
/// Whatever the wait reports.
pub fn exited_unreaped(child: &mut Child) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};

        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        waitid(WaitId::Pid(Pid::from_child(child)), options)
            .map(|status| status.is_some())
            .map_err(std::io::Error::from)
    }
    #[cfg(not(unix))]
    {
        child.try_wait().map(|status| status.is_some())
    }
}

/// [`Child::wait`], for a child spawned tied: once the child is reaped, the
/// tie forgets it.
///
/// Off Linux the tie is a watcher process that keeps a record of every
/// tied child it saw running. A record is dropped only when its child is
/// reaped through here or [`try_wait`], so a session that reaps a tied
/// child any other way leaves that record with the watcher until it ends.
/// Any other child may be waited on through here too: a pid the watcher
/// holds no record of is no change to it.
///
/// # Errors
///
/// Whatever the wait reports.
pub fn wait(child: &mut Child) -> std::io::Result<std::process::ExitStatus> {
    let status = child.wait()?;
    forget_reaped(child.id());
    Ok(status)
}

/// [`Child::try_wait`], for a child spawned tied: once the child is reaped,
/// the tie forgets it, as [`wait`] does.
///
/// # Errors
///
/// Whatever the wait reports.
pub fn try_wait(child: &mut Child) -> std::io::Result<Option<std::process::ExitStatus>> {
    let status = child.try_wait()?;
    if status.is_some() {
        forget_reaped(child.id());
    }
    Ok(status)
}

/// Puts an already-running child in the job object that ends what it holds
/// when this process ends, for a caller whose child cannot go through
/// [`spawn_tied_to_this_process`] -- a `tokio::process` spawn, which builds
/// and owns its own pipes.
///
/// `false` where the job could not be made, the child could not be opened,
/// or it could not be put in the job (a nested job an older Windows
/// refuses), which leaves that one child untied rather than unspawned.
///
/// A pid and not a handle, as on every other platform. Windows recycles a
/// pid only once the last handle to the process has closed, and the caller
/// is holding one -- it is the child it just spawned -- so the pid names
/// that child and no other for as long as the caller can make this call.
///
/// Windows has no stable way to hand a job to a child at creation on this
/// toolchain -- `CommandExt::raw_attribute`, which carries
/// `PROC_THREAD_ATTRIBUTE_JOB_LIST`, is unstable -- so the child is
/// assigned once it is running. What that leaves open is the window the
/// unix arms leave too: a kill landing between the spawn and the tie leaves
/// this one child loose, and a process the child starts inside that window
/// is outside the job. [`spawn_tied_in_own_job`] closes the second half by
/// spawning suspended.
///
/// The refusal is written down through [`record_refusals_with`] here rather
/// than at the call site: a caller of this function is a crate that spawns,
/// which is a crate with no logger of its own, and the three shapes a
/// refusal takes are known here and nowhere else.
/// The answer is still `#[must_use]`, for a caller that can do more with it
/// than run on.
#[cfg(windows)]
#[must_use]
pub fn tie_spawned_child(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    let Some(job) = killing_job() else {
        refused("no job object: this host refused to make one, so every tied child runs untied");
        return false;
    };
    // SAFETY: `job` is a job handle this process created and never closed,
    // and the handle opened below is checked before it is passed on and
    // closed on both paths out. The two rights asked for are the two
    // `AssignProcessToJobObject` documents needing.
    #[allow(unsafe_code)]
    unsafe {
        let child = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
        if child.is_null() {
            refused(&format!("pid {pid} runs untied: it could not be opened"));
            return false;
        }
        let tied = AssignProcessToJobObject(std::ptr::with_exposed_provenance_mut(job), child) != 0;
        CloseHandle(child);
        if !tied {
            refused(&format!("pid {pid} runs untied: the job object refused it"));
        }
        tied
    }
}

/// What one spawn hands to the thread below, and where the answer goes.
#[cfg(target_os = "linux")]
type Fork = (
    Command,
    fn(&mut Command) -> std::io::Result<Child>,
    std::sync::mpsc::SyncSender<std::io::Result<Child>>,
);

/// The thread every tied fork is made from, created on the first spawn and
/// never joined.
///
/// `PR_SET_PDEATHSIG` names the thread that forked the child, not the
/// process: the signal is delivered when *that thread* exits, whether or not
/// the process behind it is still running (`prctl(2)`). view spawns its
/// engine from a short-lived background attach thread, and arming the signal
/// there killed every engine the moment the attach finished -- the session
/// then restarted against the swap file the dead child had left and painted
/// `E305` instead of a buffer. A thread that lives as long as the process is
/// what makes "when the parent thread exits" mean "when this process ends".
///
/// `None` where the thread could not be created, which leaves the signal
/// unarmed rather than armed against the caller's own thread: a child that
/// can be orphaned is the defect this closes, and a child killed the moment
/// its caller's thread returns is a worse one.
#[cfg(target_os = "linux")]
fn anchor() -> Option<&'static std::sync::mpsc::SyncSender<Fork>> {
    static ANCHOR: std::sync::OnceLock<Option<std::sync::mpsc::SyncSender<Fork>>> =
        std::sync::OnceLock::new();
    ANCHOR
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Fork>(0);
            spawn_thread("view-proc-fork", move || {
                while let Ok((mut command, spawn, reply)) = rx.recv() {
                    let _ = reply.send(spawn(&mut command));
                }
            })
            .ok()
            .map(|_| tx)
        })
        .as_ref()
}

/// Adds the `pre_exec` closure that arms the parent-death signal, reading
/// the parent pid here rather than in the child so the child has a value to
/// compare its own `getppid` against.
#[cfg(target_os = "linux")]
fn arm_parent_death_at_spawn(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    let parent = rustix::process::getpid().as_raw_pid();
    // SAFETY: `arm_parent_death` calls only `prctl` and `getppid`, both raw
    // syscalls with no allocator and no lock behind them -- the constraint
    // `pre_exec` imposes on code running between `fork` and `exec` in the
    // child.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(move || arm_parent_death(parent));
    }
}

/// Asks the kernel to `SIGKILL` this child when its parent thread exits,
/// then refuses the exec if the parent it was armed against is already gone.
///
/// The refusal closes the fork/exec race: a parent that died between the
/// fork and the `prctl` leaves a child whose signal will never fire, and a
/// child that never execs is one nothing has to reap.
///
/// A `prctl` the host refuses (a seccomp profile answering `EPERM` or
/// `ENOSYS`) leaves the child unarmed rather than unspawned: an editor with
/// no engine is a worse answer than an engine that can be orphaned.
#[cfg(target_os = "linux")]
fn arm_parent_death(expected: rustix::process::RawPid) -> std::io::Result<()> {
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL));
    let parent = rustix::process::getppid().map(rustix::process::Pid::as_raw_pid);
    if parent != Some(expected) {
        return Err(std::io::Error::from_raw_os_error(
            rustix::io::Errno::SRCH.raw_os_error(),
        ));
    }
    Ok(())
}

/// The program the watcher process runs.
///
/// It reads pids, one per line, and records the identity the process table
/// reports for each. When the pipe it reads closes -- which is what this
/// process ending does, whatever ended it, `SIGKILL` included -- it kills
/// whichever of them are still there.
///
/// The identity is what makes that safe. A pid this process has already
/// waited on is free for the kernel to hand to somebody else, and a session
/// that restarts its engine frees one such pid per restart; killing the
/// list blind would eventually kill a stranger. Two fields answer that, and
/// they answer different halves of it:
///
/// - the parent, read while the process that wrote the line is still alive.
///   A pid already recycled by the time this reads it belongs to somebody
///   whose parent is not `$PPID`, and the line is dropped. Once `$PPID` is
///   gone the check is dropped instead of failed: a tied child outlives its
///   parent by exactly the moment this exists for, and by then it has been
///   reparented.
/// - the start time, compared again before the kill. `ps` reports the second
///   a process started, so a pid whose start time still matches the one
///   recorded is the same process and no other.
///
/// The window neither closes: a pid recycled *after* this read and before
/// the kill, into a process that started in the same second the recorded
/// one did. Reaching it takes a reaped child, a full turn of the pid space
/// and a one-second collision, in that order.
///
/// A line `-<pid>` says this process has reaped that pid, and the record
/// for it is dropped, so the records held stay as many as the tied children
/// still running. The record goes only where the process table no longer
/// shows the start time it holds: a second forget for a reaped pid can
/// arrive after the pid has gone to another tied child, and that child's
/// own record stays.
///
/// After each line it writes the line and the number of records it holds
/// to its standard output. The tie points that at `/dev/null`.
///
/// It ignores the signals a terminal sends its foreground group: a Ctrl-C
/// reaches this process and the editor above it at once, and a watcher that
/// died of it would leave the rest of that session untied.
///
/// It closes every descriptor past its standard three before it reads. Off
/// Linux the standard library marks a new pipe close-on-exec only after
/// creating it, so a pipe another thread opens while the watcher is forked
/// can reach the watcher open, and a read on that pipe would wait for this
/// process to end.
#[cfg(all(unix, not(target_os = "linux")))]
const WATCHER: &str = r#"
trap '' INT TERM HUP QUIT
for fd in /dev/fd/*; do
  fd=${fd##*/}
  case $fd in
    (0|1|2|*[!0-9]*) ;;
    (*) eval "exec $fd>&-" 2>/dev/null ;;
  esac
done
count=0
record() {
  set -- "$1" $(ps -o ppid=,lstart= -p "$1" 2>/dev/null)
  [ "$#" -gt 2 ] || return 0
  if [ "$2" != "$PPID" ] && kill -0 "$PPID" 2>/dev/null; then
    return 0
  fi
  count=$((count + 1))
  eval "pid$count=\$1"
  shift 2
  eval "started$count=\"\$*\""
}
forget() {
  gone=$1
  looked=
  i=1
  while [ "$i" -le "$count" ]; do
    eval "p=\$pid$i; s=\$started$i"
    if [ "$p" = "$gone" ]; then
      if [ -z "$looked" ]; then
        set -- $(ps -o lstart= -p "$gone" 2>/dev/null)
        now="$*"
        looked=1
      fi
      if [ "$s" != "$now" ]; then
        eval "pid$i=\$pid$count; started$i=\$started$count"
        count=$((count - 1))
        continue
      fi
    fi
    i=$((i + 1))
  done
}
while IFS= read -r line; do
  case $line in
    (-*[!0-9]*|-) ;;
    (-*) forget "${line#-}" ;;
    (''|*[!0-9]*) ;;
    (*) record "$line" ;;
  esac
  printf '%s %s\n' "$line" "$count"
done
seen=0
while [ "$seen" -lt "$count" ]; do
  seen=$((seen + 1))
  eval "pid=\$pid$seen; started=\$started$seen"
  set -- $(ps -o lstart= -p "$pid" 2>/dev/null)
  if [ "$#" -gt 0 ] && [ "$*" = "$started" ]; then
    kill -9 "$pid" 2>/dev/null
  fi
done
exit 0
"#;

/// Tells the watcher to end `pid` when this process ends, starting the
/// watcher if this is the first tied spawn.
///
/// Every failure it can meet -- a host with no `/bin/sh`, a pipe the kernel
/// refused, a watcher already gone -- leaves this child running and untied
/// and is written down rather than raised. An editor that will not start is
/// a worse answer than a child that can be orphaned, which is the same trade
/// the Linux arm makes with a refused `prctl`.
#[cfg(all(unix, not(target_os = "linux")))]
fn watch_for_this_process_ending(pid: u32) {
    use std::io::Write;

    let Some(pipe) = watcher() else {
        refused(&format!("pid {pid} runs untied: this host has no watcher"));
        return;
    };
    let Ok(mut pipe) = pipe.lock() else {
        refused(&format!(
            "pid {pid} runs untied: the watcher's pipe is held by a panicked thread"
        ));
        return;
    };
    if writeln!(pipe, "{pid}").is_err() {
        refused(&format!(
            "pid {pid} runs untied: the watcher is gone from the other end of its pipe"
        ));
    }
}

/// Tells the watcher, where one runs, that `pid` has been reaped. A
/// watcher that is not there, or a pipe it no longer reads, leaves a record
/// it would have dropped, which costs it one look at the process table
/// when this process ends.
fn forget_reaped(pid: u32) {
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        use std::io::Write;

        if let Some(Ok(mut pipe)) = WATCHER_IN.get().and_then(Option::as_ref).map(|p| p.lock()) {
            let _ = writeln!(pipe, "-{pid}");
        }
    }
    #[cfg(not(all(unix, not(target_os = "linux"))))]
    let _ = pid;
}

/// The pipe the watcher reads, kept for the life of the process.
///
/// A static and never a value a caller holds: the pipe closing is the whole
/// mechanism, so the write end has to outlive every other thing in this
/// process and close exactly when the process does. Statics are not
/// dropped, so the kernel closing it at exit is what the watcher sees.
///
/// The read end reaches only the watcher: it is moved into the spawn as
/// that child's standard input, and the write end carries `FD_CLOEXEC`
/// (every pipe `std::io::pipe` makes does), so no child spawned afterwards
/// holds the pipe open against this process's own ending.
#[cfg(all(unix, not(target_os = "linux")))]
static WATCHER_IN: std::sync::OnceLock<Option<std::sync::Mutex<std::io::PipeWriter>>> =
    std::sync::OnceLock::new();

/// The write end, built here when nothing called
/// [`prepare_to_tie_children`] first -- a test binary, a bench or oracle
/// driver, anything whose `main` is not view's.
///
/// What that costs is stated rather than closed: the pipe is made on
/// whichever thread reached the first tied spawn, and a binary that never
/// calls the entry point above is one that already has threads running
/// (libtest runs its cases on them). Where there is no `pipe2` the pair and
/// its `FD_CLOEXEC` are two calls, so a fork by another of those threads
/// landing between them inherits the write end, and a write end nothing
/// closes is a pipe that never reads EOF and a watcher that never fires.
/// The window is those two calls and not the whole watcher start -- the
/// fork of `/bin/sh` below happens after the descriptor is already
/// close-on-exec -- and closing it entirely takes the call from `main` that
/// [`prepare_to_tie_children`] is.
#[cfg(all(unix, not(target_os = "linux")))]
fn watcher() -> Option<&'static std::sync::Mutex<std::io::PipeWriter>> {
    WATCHER_IN.get_or_init(|| start_watcher(fork_here)).as_ref()
}

/// Makes the pipe on the calling thread, then hands the read end to `fork`.
///
/// The split is the whole point: the pipe is the half that cannot be moved
/// off a thread that may fork, and the `/bin/sh` is the half worth moving
/// off the first tied spawn.
#[cfg(all(unix, not(target_os = "linux")))]
fn start_watcher(fork: fn(std::io::PipeReader)) -> Option<std::sync::Mutex<std::io::PipeWriter>> {
    let Ok((reader, writer)) = std::io::pipe() else {
        refused("no watcher: this host refused the pipe one reads, so tied children run untied");
        return None;
    };
    fork(reader);
    Some(std::sync::Mutex::new(writer))
}

/// Forks the watcher on the calling thread.
#[cfg(all(unix, not(target_os = "linux")))]
fn fork_here(reader: std::io::PipeReader) {
    let started = Command::new("/bin/sh")
        .arg("-c")
        .arg(WATCHER)
        .stdin(std::process::Stdio::from(reader))
        // never the terminal this process paints to: a watcher holding the
        // pty open outlives the session on screen by the length of its own
        // wait, and the session below it reads no hangup
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if started.is_err() {
        refused("no watcher: this host would not run /bin/sh, so tied children run untied");
    }
}

/// Forks the watcher on a thread of its own, so the cost lands beside
/// whatever the caller does next rather than inside the first tied spawn.
#[cfg(all(unix, not(target_os = "linux")))]
fn fork_on_a_thread(reader: std::io::PipeReader) {
    let started = spawn_thread("view-proc-watcher", move || fork_here(reader));
    if started.is_err() {
        refused("no watcher: this process could not start the thread that forks it");
    }
}

/// The job object every tied child is put in, created on the first tie and
/// never closed.
///
/// The handle is deliberately never closed. It is the only handle to the
/// job, so the job stays open exactly as long as this process does and
/// closes when the kernel closes what the process held -- whether the
/// process left by its own exit or by a `TerminateProcess` that ran no
/// code at all. Closing it is what kills what it holds.
///
/// Carried as a `usize` because a raw handle is a pointer, which a static
/// may not hold across threads, and this one is read from every thread that
/// spawns.
#[cfg(windows)]
fn killing_job() -> Option<usize> {
    static JOB: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *JOB.get_or_init(create_killing_job)
}

/// Creates the job and sets it to kill what it holds when it closes, and to
/// let what its members spawn out of it. `None` where either was refused,
/// which leaves the children untied rather than unspawned.
///
/// This process is *not* a member. A job holding the editor holds every
/// child of it that ever runs -- a `git`, a clipboard helper, and every
/// process the engine starts for `jobstart`, `:terminal` or `:!start` --
/// which is a scope no other platform's arm has and which bare nvim does
/// not have either. `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK` says the same
/// thing one level down, for what a tied child starts itself: the engine's
/// own children are its business, exactly as they are under
/// `PR_SET_PDEATHSIG`. That half is not observable through nvim, which puts
/// every child it spawns in a job of libuv's own that closes with it -- a
/// `jobstart` child goes with a terminated bare nvim on Windows too -- so
/// the flag states the scope rather than changing what nvim does.
#[cfg(windows)]
fn create_killing_job() -> Option<usize> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    };

    let Ok(size) = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()) else {
        return None;
    };
    // SAFETY: both calls are made with the arguments their documented
    // contracts ask for -- a zeroed limit structure of the size passed
    // beside it, and a handle this function created -- and the first result
    // is checked before the second call reads it.
    #[allow(unsafe_code)]
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size,
        ) == 0
        {
            CloseHandle(job);
            return None;
        }
        Some(job.expose_provenance())
    }
}

/// A job object holding one child and every process that child starts, so
/// the child can be ended whole: the Windows counterpart of signalling a
/// process group.
///
/// The child keeps its place in this process's own job, which the new job
/// nests under, so it still ends when this process does. The job does not
/// allow breakaway, so what the child starts stays in both.
#[cfg(windows)]
pub struct ChildJob(usize);

#[cfg(windows)]
impl ChildJob {
    /// Puts `child` in a job of its own. `None` where the job could not be
    /// made or the child could not be put in it, which is written down
    /// through [`record_refusals_with`] and leaves the child alone.
    ///
    /// A child already running can have started a process before this call,
    /// and that process is outside the job. [`spawn_tied_in_own_job`]
    /// assigns before the child runs anything.
    #[must_use]
    pub fn holding(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

        // SAFETY: the job handle is checked before use and closed on the
        // path that does not keep it, and the process handle is the
        // `Child`'s own, open for as long as the borrow lasts.
        #[allow(unsafe_code)]
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                refused(&format!(
                    "pid {} cannot be ended whole: no job object",
                    child.id()
                ));
                return None;
            }
            if AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
                CloseHandle(job);
                refused(&format!(
                    "pid {} cannot be ended whole: the job object refused it",
                    child.id()
                ));
                return None;
            }
            Some(Self(job.expose_provenance()))
        }
    }

    /// Ends every process in the job with exit code 1, the code
    /// [`Child::kill`] leaves. `false` where the job refused.
    #[must_use]
    pub fn terminate(&self) -> bool {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;

        // SAFETY: the handle is this value's own and is closed only by its
        // drop.
        #[allow(unsafe_code)]
        unsafe {
            TerminateJobObject(std::ptr::with_exposed_provenance_mut(self.0), 1) != 0
        }
    }
}

#[cfg(windows)]
impl Drop for ChildJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;

        // SAFETY: the handle is this value's own and nothing uses it after
        // this.
        #[allow(unsafe_code)]
        unsafe {
            CloseHandle(std::ptr::with_exposed_provenance_mut(self.0));
        }
    }
}

/// [`spawn_tied_to_this_process`] for a child that is ended whole: the child
/// is put in this process's killing job and then in a [`ChildJob`] of its
/// own before it runs a single instruction, so every process it ever starts
/// is in both.
///
/// The child is created suspended and resumed once both assignments are
/// made. A refused assignment is written down and the child still runs,
/// with `None` in place of the job, as every tie here trades.
///
/// The creation flags are this function's: whatever `command` carried is
/// replaced.
///
/// # Errors
///
/// Whatever the spawn reports, or the reason the child could not be
/// resumed, in which case it has been terminated and reaped.
#[cfg(windows)]
pub fn spawn_tied_in_own_job(mut command: Command) -> std::io::Result<(Child, Option<ChildJob>)> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    command.creation_flags(CREATE_SUSPENDED);
    let mut child = command.spawn()?;
    // the killing job first: a job nests only under the one its member is
    // already in, so the order is what makes the player's job a child of it
    let _tied = tie_spawned_child(child.id());
    let job = ChildJob::holding(&child);
    if let Err(err) = resume_threads_of(child.id()) {
        // a child left suspended never exits, and whatever waits on it
        // waits forever
        let _ = child.kill();
        let _ = wait(&mut child);
        return Err(err);
    }
    Ok((child, job))
}

/// Resumes every thread `pid` owns. A process created suspended owns one;
/// any other was put there from outside (a debugger, a scanner), and
/// resuming a thread that is not suspended does nothing.
///
/// `Err` where the threads could not be listed, none was found, or one
/// could not be opened or resumed.
#[cfg(windows)]
fn resume_threads_of(pid: u32) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    let size = u32::try_from(size_of::<THREADENTRY32>()).map_err(std::io::Error::other)?;
    let mut resumed = 0_usize;
    // SAFETY: the snapshot handle is checked before use and closed on the
    // one path that opened it; `entry` is a zeroed structure carrying its
    // own size, as the two walk calls require; each thread handle is
    // checked before use and closed right after the resume.
    #[allow(unsafe_code)]
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size;
        let mut failed = None;
        let mut more = Thread32First(snapshot, &raw mut entry) != 0;
        while more && failed.is_none() {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if thread.is_null() {
                    failed = Some(std::io::Error::last_os_error());
                } else {
                    if ResumeThread(thread) == u32::MAX {
                        failed = Some(std::io::Error::last_os_error());
                    } else {
                        resumed += 1;
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &raw mut entry) != 0;
        }
        CloseHandle(snapshot);
        if let Some(err) = failed {
            return Err(err);
        }
    }
    if resumed == 0 {
        return Err(std::io::Error::other(format!(
            "pid {pid} has no thread to resume"
        )));
    }
    Ok(())
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    /// A unix host always reports its load, so a reading that fails here
    /// would leave every load-scaled bound unscaled with nothing saying so.
    #[cfg(unix)]
    #[test]
    fn a_unix_host_reports_its_load() {
        assert!(super::host_load().is_some_and(|load| load >= 0.0));
    }

    /// A Windows host reports a load between nothing and its processor
    /// count, so a load-scaled bound widens there too.
    #[cfg(windows)]
    #[test]
    fn a_windows_host_reports_its_load() {
        let cpus = std::thread::available_parallelism().unwrap().get();
        let load = super::host_load();
        assert!(
            load.is_some_and(|load| (0.0..=cpus as f64).contains(&load)),
            "{load:?} over {cpus} processors"
        );
    }

    /// Work on every processor moves the reading: one taken after a spell
    /// of it reads at least half the processors busy.
    #[cfg(windows)]
    #[test]
    fn a_reading_taken_after_busy_processors_says_so() {
        let cpus = std::thread::available_parallelism().unwrap().get();
        // the span the next reading covers starts here at the latest
        let _ = super::host_load();
        let until = std::time::Instant::now() + super::load::windows::WINDOW * 5;
        let spinners: Vec<_> = (0..cpus)
            .map(|_| {
                std::thread::spawn(move || {
                    while std::time::Instant::now() < until {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        for spinner in spinners {
            spinner.join().unwrap();
        }
        let load = super::host_load().unwrap();
        assert!(
            load >= cpus as f64 / 2.0,
            "{load} after every one of {cpus} processors was kept busy"
        );
    }

    #[cfg(unix)]
    #[test]
    fn kill_pid_refuses_init_and_this_process() {
        for pid in [1, std::process::id()] {
            let mut asked = false;
            let err = super::kill_pid(pid, || {
                asked = true;
                false
            })
            .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "pid {pid}");
            assert!(!asked, "pid {pid} was considered at all");
        }
    }

    /// The peer of a connected socket is named by its pid where the kernel
    /// records one, and a descriptor that is no socket names none.
    #[cfg(unix)]
    #[test]
    fn the_peer_of_a_connected_socket_is_named_by_its_pid() {
        use std::os::fd::AsFd;
        let (near, _far) = std::os::unix::net::UnixStream::pair().unwrap();
        let expected = cfg!(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        ))
        .then(std::process::id);
        assert_eq!(super::peer_pid(near.as_fd()), expected);
        let file = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(super::peer_pid(file.as_fd()), None);
    }

    #[cfg(unix)]
    #[test]
    fn kill_pid_of_a_reaped_process_signals_nothing() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let mut asked = false;
        let sent = super::kill_pid(pid, || {
            asked = true;
            false
        })
        .unwrap();
        assert!(!sent);
        assert!(
            cfg!(not(target_os = "linux")) || !asked,
            "a pid no process holds was checked"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_detached_child_leads_its_own_session_on_null_stdio_and_is_reaped() {
        use rustix::process::{getsid, kill_process, Pid, Signal};
        let mut sleeper = std::process::Command::new("sleep");
        sleeper.arg("60");
        let pid = super::spawn_detached(sleeper).unwrap().pid();
        let raw = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
        let session = getsid(Some(raw));
        #[cfg(target_os = "linux")]
        let streams: Vec<_> = (0..3)
            .map(|fd| std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok())
            .collect();
        kill_process(raw, Signal::KILL).unwrap();
        assert_eq!(session.unwrap(), raw, "the child shares a session");
        #[cfg(target_os = "linux")]
        for (fd, to) in streams.iter().enumerate() {
            assert_eq!(
                to.as_deref(),
                Some(std::path::Path::new("/dev/null")),
                "fd {fd}"
            );
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while super::pid_running(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "the killed child was never reaped"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// A detached child's group is killed while the child is unreaped, and
    /// nothing is sent once it has been reaped.
    #[cfg(unix)]
    #[test]
    fn a_detached_childs_group_is_killed_until_it_is_reaped() {
        let mut shell = std::process::Command::new("sh");
        shell.args(["-c", "sleep 60 & echo $! > \"$0\"; wait", "/dev/null"]);
        let detached = super::spawn_detached(shell).unwrap();
        assert!(
            detached.kill_group().unwrap(),
            "the group was not signalled"
        );
        let reaped_by = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while super::pid_running(detached.pid()) {
            assert!(
                std::time::Instant::now() < reaped_by,
                "the child was never reaped"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        while !*detached.reaped.lock().unwrap() {
            assert!(
                std::time::Instant::now() < reaped_by,
                "the reap was never marked"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !detached.kill_group().unwrap(),
            "a reaped child's group was signalled"
        );
    }

    use super::{record_refusals_with, refused, PENDING, PENDING_CAP};

    /// What the writer installed below was handed.
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    fn remember(note: &str) {
        if let Ok(mut seen) = SEEN.lock() {
            seen.push(note.to_string());
        }
    }

    fn seen() -> Vec<String> {
        SEEN.lock().unwrap().clone()
    }

    /// Panics while holding the held list, which is the only way to reach
    /// the recovery the two lock sites above make.
    ///
    /// A named function rather than the macro the workspace lints deny in
    /// this crate: the unwrap of an `Err` this returns panics where the
    /// call stands, which is inside the guard.
    fn refuse_to_return() -> Result<(), String> {
        Err(String::from("the thread holding the list is going down"))
    }

    /// A refusal raised before any writer exists reaches the one that
    /// arrives afterwards -- through a poisoned list, and saying how many
    /// the bound turned away.
    ///
    /// The whole of the tie is decided in the first lines of a `main`, and
    /// the watcher's own pipe and `/bin/sh` are made there: a process that
    /// installed its writer one line later than it prepared the tie used to
    /// drop exactly the refusal that says no child of this session is tied.
    /// A panic anywhere beside the list used to drop the same thing a
    /// second way, and a list cut at its bound used to read as the whole of
    /// what the host refused.
    ///
    /// One case and one test binary, because the three statics it reads are
    /// per-process: a second case touching any of them would be deciding
    /// this one's answer from another thread.
    #[test]
    fn a_refusal_raised_before_any_writer_is_installed_is_not_lost() {
        let poisoner = std::thread::spawn(|| {
            let _held = PENDING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            refuse_to_return().unwrap();
        });
        assert!(
            poisoner.join().is_err(),
            "the thread that poisons the held list returned instead"
        );
        assert!(
            PENDING.is_poisoned(),
            "the held list is not poisoned, so the recovery below grades nothing"
        );

        for i in 0..PENDING_CAP + 2 {
            refused(&format!("refused {i}"));
        }
        assert!(
            seen().is_empty(),
            "a refusal reached a writer that had not been installed yet"
        );

        record_refusals_with(remember);

        assert_eq!(
            seen().len(),
            PENDING_CAP + 1,
            "the held refusals did not arrive whole at the writer that \
             installed itself after them, or the line counting the ones \
             the bound turned away is missing"
        );
        assert_eq!(
            seen().first().map(String::as_str),
            Some("refused 0"),
            "the refusals arrived in some order other than the one they \
             were raised in"
        );
        assert_eq!(
            seen().get(PENDING_CAP).map(String::as_str),
            Some("2 more refusals were dropped before the writer was installed"),
            "the flushed list says nothing about the two refusals the bound \
             turned away, so it reads as the whole of what was refused"
        );

        refused("refused after the writer");
        assert_eq!(
            seen().len(),
            PENDING_CAP + 2,
            "a refusal raised after the writer was installed did not reach it"
        );
    }
}

#[cfg(test)]
#[cfg(all(unix, not(target_os = "linux")))]
mod watcher_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{ChildStdout, Stdio};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    /// What the watcher this binary runs writes after each line it reads.
    static ACKS: OnceLock<Mutex<BufReader<ChildStdout>>> = OnceLock::new();

    /// [`fork_here`], with the watcher's standard output kept for a test.
    // the watcher ends when this binary does, which closes its pipe, and is
    // reaped by whatever reaps this binary's orphans, as view's own is
    #[allow(clippy::zombie_processes)]
    fn fork_reporting(reader: std::io::PipeReader) {
        let mut watcher = Command::new("/bin/sh")
            .arg("-c")
            .arg(WATCHER)
            .stdin(Stdio::from(reader))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _ = ACKS.set(Mutex::new(BufReader::new(watcher.stdout.take().unwrap())));
    }

    /// The records the watcher holds once it has read every line written
    /// so far, asked with a forget for pid 0, which names no record.
    fn held() -> usize {
        let pipe = WATCHER_IN.get().and_then(Option::as_ref).unwrap();
        writeln!(pipe.lock().unwrap(), "-0").unwrap();
        let mut acks = ACKS.get().unwrap().lock().unwrap();
        loop {
            let mut line = String::new();
            assert!(acks.read_line(&mut line).unwrap() > 0, "the watcher ended");
            if let Some(held) = line.trim_end().strip_prefix("-0 ") {
                return held.parse().unwrap();
            }
        }
    }

    /// A descriptor the watcher holds past its standard three, such as the
    /// end of a pipe another thread opened while the watcher was forked,
    /// is closed before it reads: a read on that pipe would otherwise wait
    /// for this process to end.
    #[test]
    fn the_watcher_holds_no_descriptor_past_its_standard_three() {
        let mut watcher = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("exec 9>&1 1>&2 2>/dev/null\n{WATCHER}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stray = watcher.stdout.take().unwrap();
        let mut acks = BufReader::new(watcher.stderr.take().unwrap());
        let mut input = watcher.stdin.take().unwrap();
        writeln!(input, "-0").unwrap();
        let mut ack = String::new();
        acks.read_line(&mut ack).unwrap();
        assert_eq!(ack, "-0 0\n", "the watcher did not read its line");

        rustix::io::ioctl_fionbio(&stray, true).unwrap();
        let read = std::io::Read::read(&mut stray, &mut [0; 1]);
        drop(input);
        watcher.wait().unwrap();
        assert!(
            matches!(read, Ok(0)),
            "the watcher still holds a descriptor it was handed: {read:?}"
        );
    }

    /// Set on the re-executed copy of this binary that starts the watcher
    /// itself. Absent in an ordinary run, where [`the_reporting_watcher`]
    /// is a no-op.
    const REPORTING: &str = "VIEW_PROC_REPORTING_WATCHER";

    /// A session that spawns and reaps short tied children, as a git read
    /// on every write does, leaves the watcher holding none of them.
    ///
    /// Every tied spawn in a process shares the one watcher its first
    /// spawn started, and the tests in this binary that spawn tied children
    /// run in any order, so the reporting watcher is started in a copy of
    /// this binary that runs [`the_reporting_watcher`] alone.
    #[test]
    fn the_watcher_holds_only_the_tied_children_still_running() {
        let mut copy = Command::new(std::env::current_exe().unwrap())
            .args([
                "watcher_tests::the_reporting_watcher",
                "--exact",
                "--nocapture",
            ])
            .env(REPORTING, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let read_all = |mut pipe: Box<dyn std::io::Read + Send>| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                text
            })
        };
        let stdout = read_all(Box::new(copy.stdout.take().unwrap()));
        let stderr = read_all(Box::new(copy.stderr.take().unwrap()));
        let mut status = None;
        let ended = crate::bounded::tests::within_the_deadline(|| {
            status = copy.try_wait().unwrap();
            status.is_some()
        });
        if !ended {
            let _ = copy.kill();
            let _ = copy.wait();
        }
        let stdout = stdout.join().unwrap();
        let stderr = stderr.join().unwrap();
        assert!(
            ended,
            "the copy running the reporting watcher did not end in time:\n{stdout}\n{stderr}"
        );
        assert!(
            status.is_some_and(|s| s.success()) && stdout.contains("1 passed"),
            "the copy running the reporting watcher failed or ran no test:\n{stdout}\n{stderr}"
        );
    }

    /// The re-executed half of
    /// [`the_watcher_holds_only_the_tied_children_still_running`].
    #[test]
    fn the_reporting_watcher() {
        if std::env::var_os(REPORTING).is_none() {
            return;
        }
        assert!(
            WATCHER_IN.get().is_none(),
            "another test in this binary started the watcher first, so its \
             acknowledgements go to /dev/null and this test reads none"
        );
        WATCHER_IN.get_or_init(|| start_watcher(fork_reporting));
        for round in 0..40 {
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", "read line"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null());
            let mut child = spawn_tied_to_this_process(command).unwrap();
            assert_eq!(held(), 1, "round {round}: the running child is held");
            // the pid of a reaped child that has gone to this running one:
            // the forget names a pid whose start time still matches
            forget_reaped(child.id());
            assert_eq!(
                held(),
                1,
                "round {round}: a forget for a recycled pid dropped the running child"
            );

            drop(child.stdin.take());
            if round % 2 == 0 {
                wait(&mut child).unwrap();
            } else {
                while try_wait(&mut child).unwrap().is_none() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }

            assert_eq!(held(), 0, "round {round}: the reaped child is held");
        }
    }
}
