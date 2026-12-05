//! Lending the terminal to another program, and taking it back.
//!
//! While the terminal is lent, nothing in view reads it or writes to it,
//! and the engine's heartbeat is paused: the session is not watching the
//! engine, so its silence in that time is not the engine's.
//!
//! The media tile's player, which keeps the terminal, lives in [`pane`].

mod libmpv;
pub(crate) mod pane;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use view_core::msg::{LoanOutcome, Msg, TerminalLoan};
use view_core::native::open::names_a_path;
use view_engine::heartbeat::HeartbeatWatch;
use view_engine::process::Engine;
use view_tui::terminal::{Term, TermSizeCell, TtySnapshot};

use crate::wake::LoopSender;
#[cfg(windows)]
use view_proc::ChildJob as PlayerJob;

/// How long a player asked to stop is given to exit before it is killed.
const STOP_GRACE: Duration = Duration::from_millis(500);

/// What [`lend`] found, for [`finish`] to put back.
#[derive(Clone, Copy)]
#[must_use = "a loan that is never finished leaves the terminal lent"]
pub(crate) struct Lent {
    /// Whether the heartbeat was armed when the loan began.
    heartbeat_armed: bool,
    /// When the loan began, for a loan that stops this whole process. A
    /// player's loan leaves the loop observing the engine, so it has none.
    stopped_at: Option<Instant>,
}

/// Where a loan stands once [`begin`] returns.
pub(crate) enum Began {
    /// The loan is over, this message reports it, and the session observed
    /// nothing for the time beside it.
    Over(Msg, Duration),
    /// A player holds the terminal until its exit arrives as
    /// [`Msg::TerminalReturned`], which [`end`] answers.
    Playing(Playing),
    /// Nothing was lent.
    Ignored,
}

/// A player running on the lent terminal.
///
/// Dropping it while the player still runs stops the player: politely
/// first, then by force once [`STOP_GRACE`] has passed. Only the process
/// group, or on Windows the job object, this value spawned is ended.
pub(crate) struct Playing {
    child: Arc<Mutex<Child>>,
    /// Disconnects once the player has exited, ahead of its reaping, so a
    /// stop can wait for the exit without taking the reap from the waiter.
    exited: mpsc::Receiver<()>,
    lent: Lent,
    /// The terminal's mode before the player had it, put back when the
    /// player has to be killed.
    before: Option<TtySnapshot>,
    /// The terminal's foreground, given to the player while it runs.
    #[cfg(unix)]
    foreground: Option<foreground::Lent>,
    #[cfg(windows)]
    _interrupts: interrupts::Swallowed,
    /// The job the player and everything it starts run in, which a stop
    /// ends whole.
    job: Option<PlayerJob>,
}

impl Drop for Playing {
    fn drop(&mut self) {
        // held across the signals: the waiter reaps only under this lock,
        // so the pid, and the group it leads, cannot be reused by another
        // process while it is held
        let mut child = lock(&self.child);
        if !matches!(view_proc::try_wait(&mut child), Ok(None)) {
            return;
        }
        crate::vlog::log("loan", "stopping the player");
        ask_to_stop(&mut child, self.job.as_ref());
        if self.exited.recv_timeout(STOP_GRACE) == Err(mpsc::RecvTimeoutError::Timeout) {
            crate::vlog::log("loan", "killing the player");
            kill_player(&mut child, self.job.as_ref());
            let _ = self.exited.recv_timeout(STOP_GRACE);
            // the foreground first: the put-back below is a terminal mode
            // change, which a background group is stopped for
            #[cfg(unix)]
            drop(self.foreground.take());
            // a killed player leaves its raw mode and its screen behind,
            // and view's own restore expects the terminal as it lent it
            if let Some(before) = &self.before {
                before.put_back();
            }
        }
        let _ = view_proc::try_wait(&mut child);
    }
}

/// What ends the player and every process it started, where its pid is not
/// enough. Unix signals the player's process group and needs nothing here.
#[cfg(not(windows))]
enum PlayerJob {}

/// Lends the terminal for `loan`.
///
/// [`TerminalLoan::Shell`] stops this process until the shell's `fg`, and
/// returns with the terminal taken back. [`TerminalLoan::Media`] starts the
/// player and returns while it plays, with `tx` carrying its exit back to
/// the loop.
pub(crate) fn begin(
    loan: TerminalLoan,
    term: &mut Term,
    engine: &mut Engine,
    input: crate::runtime::TermInput<'_>,
    size: &TermSizeCell,
    tx: &LoopSender,
) -> Began {
    match loan {
        TerminalLoan::Shell => {
            if !cfg!(unix) {
                crate::vlog::log("loan", "suspend ignored: no job control here");
                return Began::Ignored;
            }
            let lent = lend_stopped(&engine.heartbeat);
            view_tui::input::set_lent(true);
            // music in the tile stops with the rest of view at `<C-z>` and
            // plays on at `fg`, as it does in mpv run in a shell
            let _ = pane::PlayerSlot::process().hold_for_suspend();
            if let Err(err) = term.suspend_until_continued() {
                crate::vlog::log_with("loan", || format!("suspend failed: {err}"));
            }
            pane::PlayerSlot::process().resume_after_suspend();
            end_input_loan(input);
            let unobserved = finish(&mut engine.heartbeat, lent, size);
            Began::Over(Msg::TerminalReturned(LoanOutcome::Resumed), unobserved)
        }
        TerminalLoan::Media {
            player,
            paths,
            kitty_graphics,
        } => {
            let path_var = std::env::var_os("PATH");
            let path_ext = std::env::var_os("PATHEXT");
            let search = (path_var.as_deref(), path_ext.as_deref());
            let audio = pane::host_audio_outputs(&[]);
            let mut command = player_command(&player, &paths, kitty_graphics, audio.as_deref());
            let started = on_the_terminal(&mut command)
                .map_err(|err| LoanOutcome::PlayerFailed(err.to_string()))
                .and_then(|()| start(term, &engine.heartbeat, command, &player, search, tx));
            match started {
                Ok(Started::Playing(playing)) => Began::Playing(playing),
                Ok(Started::Failed(lent, outcome)) => {
                    end_input_loan(input);
                    let unobserved = finish(&mut engine.heartbeat, lent, size);
                    Began::Over(Msg::TerminalReturned(outcome), unobserved)
                }
                Err(outcome) => Began::Over(Msg::TerminalReturned(outcome), Duration::ZERO),
            }
        }
    }
}

/// Takes the terminal back from a player whose exit has arrived: the
/// screen, then the input, then the heartbeat.
pub(crate) fn end(
    playing: Playing,
    term: &mut Term,
    engine: &mut Engine,
    input: crate::runtime::TermInput<'_>,
    size: &TermSizeCell,
) {
    let lent = give_back(playing, term);
    end_input_loan(input);
    let _ = finish(&mut engine.heartbeat, lent, size);
    crate::vlog::log("loan", "terminal taken back");
}

/// Moves a playing loan onto the engine that replaced the one it paused,
/// so the replacement's heartbeat is paused for the rest of the loan and
/// [`end`] resumes it by its own state.
pub(crate) fn engine_replaced(playing: &mut Playing, heartbeat: &HeartbeatWatch) {
    playing.lent = lend(heartbeat);
}

/// Adds `loan` to the batch held for the running player's exit: its paths
/// join the batch in arrival order, and a path the batch already holds is
/// dropped. A suspend asked for while a player has the terminal is dropped,
/// since the terminal it would hand to the shell is the player's.
pub(crate) fn hold(held: &mut Option<TerminalLoan>, loan: TerminalLoan) {
    let TerminalLoan::Media {
        player,
        paths,
        kitty_graphics,
    } = loan
    else {
        crate::vlog::log("loan", "suspend dropped: a player has the terminal");
        return;
    };
    let batch = held.get_or_insert_with(|| TerminalLoan::Media {
        player,
        paths: Vec::new(),
        kitty_graphics,
    });
    if let TerminalLoan::Media { paths: batch, .. } = batch {
        for path in paths {
            if !batch.contains(&path) {
                batch.push(path);
            }
        }
    }
}

/// Stops the player if it still runs, then takes the screen back.
fn give_back<S: Screen>(playing: Playing, screen: &mut S) -> Lent {
    let lent = playing.lent;
    drop(playing);
    if let Err(err) = screen.take_back() {
        crate::vlog::log_with("loan", || format!("resume failed: {err}"));
    }
    lent
}

/// The terminal a loan hands over and takes back.
trait Screen {
    /// Hands the screen and the input over.
    fn hand_over(&mut self) -> std::io::Result<()>;
    /// Takes the screen back. The input comes back separately.
    fn take_back(&mut self) -> std::io::Result<()>;
}

impl Screen for Term {
    fn hand_over(&mut self) -> std::io::Result<()> {
        self.suspend()?;
        view_tui::input::set_lent(true);
        Ok(())
    }

    fn take_back(&mut self) -> std::io::Result<()> {
        self.resume()
    }
}

/// The video output the full-screen player is told to draw with on a
/// terminal that does or does not speak the kitty graphics protocol:
/// mpv's `kitty`, which draws pixels, or its `tct`, which draws in text
/// cells.
pub(crate) fn video_output(kitty_graphics: bool) -> &'static str {
    if kitty_graphics {
        "kitty"
    } else {
        "tct"
    }
}

/// The player's command line: the video output the terminal can show, the
/// options that keep it to the files it is given, the sound outputs `audio`
/// names where it names any, then every path after `--`, so a file named
/// like an option is still a file.
fn player_command(
    player: &Path,
    paths: &[PathBuf],
    kitty_graphics: bool,
    audio: Option<&str>,
) -> Command {
    let mut command = Command::new(player);
    command
        .arg(format!("--vo={}", video_output(kitty_graphics)))
        .args(
            pane::CONTAINED
                .iter()
                .map(|(name, value)| format!("--{name}={value}")),
        )
        .args(audio.map(|outputs| format!("--ao={outputs}")))
        .arg("--")
        .args(paths);
    command
}

/// Whether `player` is no program a start could run, searched for on
/// `path_var` with `path_ext` when it is a bare name.
pub(crate) fn player_missing(
    player: &Path,
    path_var: Option<&OsStr>,
    path_ext: Option<&OsStr>,
) -> bool {
    match crate::on_path::resolve_program(player, path_var, path_ext) {
        crate::on_path::Presence::Found => false,
        crate::on_path::Presence::Absent => true,
        // a named path is undetermined only when it is no file
        crate::on_path::Presence::Undetermined => names_a_path(player),
    }
}

/// What [`start`] did once the screen was handed over.
enum Started {
    /// The player runs.
    Playing(Playing),
    /// The player did not start, and the screen is back. The loan is for
    /// the caller to finish once the input is back.
    Failed(Lent, LoanOutcome),
}

/// Hands the screen to `command` and starts it, with a waiter that sends
/// its exit on `tx`. `Err` is an outcome reached without lending anything.
fn start<S: Screen>(
    screen: &mut S,
    heartbeat: &HeartbeatWatch,
    command: Command,
    player: &Path,
    (path_var, path_ext): (Option<&OsStr>, Option<&OsStr>),
    tx: &LoopSender,
) -> Result<Started, LoanOutcome> {
    if player_missing(player, path_var, path_ext) {
        return Err(LoanOutcome::PlayerMissing {
            player: player.to_path_buf(),
        });
    }
    if let Err(err) = screen.hand_over() {
        if let Err(back) = screen.take_back() {
            crate::vlog::log_with("loan", || format!("resume failed: {back}"));
        }
        return Err(LoanOutcome::PlayerFailed(err.to_string()));
    }
    let lent = lend(heartbeat);
    match spawn(command, player, lent, tx) {
        Ok(playing) => Ok(Started::Playing(playing)),
        Err(outcome) => {
            if let Err(err) = screen.take_back() {
                crate::vlog::log_with("loan", || format!("resume failed: {err}"));
            }
            Ok(Started::Failed(lent, outcome))
        }
    }
}

/// Spawns the player and the thread that waits for it. On unix a Ctrl-C
/// typed to the player reaches only the player's foreground job. On
/// Windows it reaches view too, and a console handler held while the
/// player runs swallows it.
fn spawn(
    command: Command,
    player: &Path,
    lent: Lent,
    tx: &LoopSender,
) -> Result<Playing, LoanOutcome> {
    #[cfg(windows)]
    let interrupts = interrupts::Swallowed::new();
    let before = TtySnapshot::take();
    let (child, job) = match spawn_player(command) {
        Ok(spawned) => spawned,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(LoanOutcome::PlayerMissing {
                player: player.to_path_buf(),
            })
        }
        Err(err) => return Err(LoanOutcome::PlayerFailed(err.to_string())),
    };
    crate::vlog::log_with("loan", || format!("player started pid={}", child.id()));
    #[cfg(unix)]
    let foreground = foreground::Lent::to(child.id());
    #[cfg(unix)]
    if foreground.is_none() {
        // a player left in the background is stopped by its first read of
        // the terminal, and the waiter continues it, over and over
        crate::vlog::log("loan", "the terminal was not handed to the player");
    }
    let exit = ExitWait::of(&child);
    let child = Arc::new(Mutex::new(child));
    let (exited_tx, exited) = mpsc::channel();
    let waited = Arc::clone(&child);
    let tx = tx.clone();
    let spawned = crate::runtime::spawn_or_log("media-player", move || {
        exit.wait(&waited);
        drop(exited_tx);
        let outcome = match view_proc::wait(&mut lock(&waited)) {
            Ok(status) => LoanOutcome::PlayerExited {
                code: status.code(),
            },
            Err(err) => LoanOutcome::PlayerFailed(err.to_string()),
        };
        let _ = tx.send(Msg::TerminalReturned(outcome));
    });
    let playing = Playing {
        child,
        exited,
        lent,
        before,
        #[cfg(unix)]
        foreground,
        #[cfg(windows)]
        _interrupts: interrupts,
        job,
    };
    if spawned {
        Ok(playing)
    } else {
        // nothing would report the exit, so the player is stopped here
        let mut child = lock(&playing.child);
        kill_player(&mut child, playing.job.as_ref());
        let _ = view_proc::wait(&mut child);
        drop(child);
        drop(playing);
        Err(LoanOutcome::PlayerFailed(
            "no thread to wait for the player on".to_owned(),
        ))
    }
}

/// Spawns the player tied to this process. On Windows the player is in its
/// own job before it runs, so nothing it starts escapes a stop.
fn spawn_player(command: Command) -> std::io::Result<(Child, Option<PlayerJob>)> {
    #[cfg(windows)]
    {
        view_proc::spawn_tied_in_own_job(command)
    }
    #[cfg(not(windows))]
    {
        view_proc::spawn_tied_to_this_process(command).map(|child| (child, None))
    }
}

/// The child, locked whether or not a holder panicked.
fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A wait for a child's exit that leaves the child unreaped, so its pid
/// stays its own until [`Child::wait`] runs.
struct ExitWait {
    #[cfg(unix)]
    pid: u32,
    #[cfg(windows)]
    handle: usize,
}

impl ExitWait {
    fn of(child: &Child) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            Self {
                handle: child.as_raw_handle() as usize,
            }
        }
        #[cfg(unix)]
        {
            Self { pid: child.id() }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = child;
            Self {}
        }
    }

    /// Blocks until the child has exited. An error ends the wait, and the
    /// reap after it reports what happened.
    fn wait(&self, child: &Mutex<Child>) {
        #[cfg(unix)]
        {
            use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
            let Some(pid) = i32::try_from(self.pid).ok().and_then(Pid::from_raw) else {
                return;
            };
            let options = WaitIdOptions::EXITED | WaitIdOptions::STOPPED | WaitIdOptions::NOWAIT;
            loop {
                match waitid(WaitId::Pid(pid), options) {
                    Err(rustix::io::Errno::INTR) => {}
                    // a Ctrl-Z typed to the player stops its whole group, and
                    // no shell holds it as a job to continue, so it is
                    // continued here and the video plays on
                    Ok(Some(status)) if status.stopped() => {
                        let mut child = lock(child);
                        // a stop may have reaped it since, freeing the group id
                        if matches!(view_proc::try_wait(&mut child), Ok(None)) {
                            signal_player(self.pid, rustix::process::Signal::CONT);
                        }
                    }
                    _ => return,
                }
            }
        }
        #[cfg(not(unix))]
        let _ = child;
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
            // SAFETY: the handle is the `Child`'s own, and the `Arc` the
            // waiter holds keeps that `Child` alive across this call
            #[allow(unsafe_code)]
            let _ = unsafe { WaitForSingleObject(self.handle as _, INFINITE) };
        }
    }
}

/// Asks the player to stop the way a terminal's closing would.
fn ask_to_stop(child: &mut Child, job: Option<&PlayerJob>) {
    #[cfg(unix)]
    {
        let _ = job;
        signal_player(child.id(), rustix::process::Signal::TERM);
        // a player stopped by Ctrl-Z acts on the TERM only once continued,
        // and the waiter that would continue it waits on the lock this stop
        // holds. A shell's hangup sends the same pair.
        signal_player(child.id(), rustix::process::Signal::CONT);
    }
    // Windows has no request to stop a console program by, and every other
    // target has only the pid
    #[cfg(not(unix))]
    kill_player(child, job);
}

/// Ends the player and every process it started: its group on unix, its
/// job on Windows.
fn kill_player(child: &mut Child, job: Option<&PlayerJob>) {
    #[cfg(unix)]
    {
        let _ = job;
        signal_player(child.id(), rustix::process::Signal::KILL);
    }
    #[cfg(windows)]
    if !job.is_some_and(PlayerJob::terminate) {
        let _ = child.kill();
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = job;
        let _ = child.kill();
    }
}

/// Sends `signal` to the process group the player leads, so a player that
/// runs as several processes is reached whole. A player that leads no group
/// is signalled alone. The caller keeps the player unreaped, which keeps
/// its pid, and with it the group's id, from naming any other process.
#[cfg(unix)]
fn signal_player(pid: u32, signal: rustix::process::Signal) {
    use rustix::process::{kill_process, kill_process_group, Pid};
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return;
    };
    if kill_process_group(pid, signal).is_err() {
        let _ = kill_process(pid, signal);
    }
}

/// Puts the player's standard streams on the terminal. view's own stderr is
/// redirected to its log, so inheriting would hide the player's messages.
///
/// The player runs as the terminal's foreground job, in a process group of
/// its own, so the keys the terminal turns into signals (Ctrl-C, Ctrl-\,
/// Ctrl-Z) reach the player alone. The engine and the agent share view's
/// group, and an engine sent `SIGINT` exits.
#[cfg(unix)]
fn on_the_terminal(command: &mut Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")?;
    command
        .stdin(tty.try_clone()?)
        .stdout(tty.try_clone()?)
        .stderr(tty)
        .process_group(0);
    // in the child as well as in view, so the player never touches the
    // terminal from the background, where the first touch stops it
    // SAFETY: the hook calls only async-signal-safe functions on the
    // child's own descriptor 0, which is the terminal
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(|| {
            foreground::with_ttou_blocked(|| {
                let _ =
                    rustix::termios::tcsetpgrp(rustix::stdio::stdin(), rustix::process::getpid());
            });
            Ok(())
        });
    }
    Ok(())
}

/// Which process group the terminal sends its keys' signals to.
#[cfg(unix)]
mod foreground {
    use rustix::process::Pid;

    /// The terminal handed to the player's process group, handed back to
    /// view's on drop.
    pub(super) struct Lent {
        tty: std::fs::File,
        own: Pid,
    }

    impl Lent {
        /// Makes the group `player` leads the terminal's foreground job.
        /// `None` when this process has no terminal to hand over.
        pub(super) fn to(player: u32) -> Option<Self> {
            let tty = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/tty")
                .ok()?;
            let own = rustix::process::getpgrp();
            let player = i32::try_from(player).ok().and_then(Pid::from_raw)?;
            with_ttou_blocked(|| rustix::termios::tcsetpgrp(&tty, player)).ok()?;
            Some(Self { tty, own })
        }
    }

    impl Drop for Lent {
        fn drop(&mut self) {
            if let Err(err) = with_ttou_blocked(|| rustix::termios::tcsetpgrp(&self.tty, self.own))
            {
                crate::vlog::log_with("loan", || format!("terminal not taken back: {err}"));
            }
        }
    }

    /// Runs `f` with `SIGTTOU` blocked on this thread: a background group
    /// changing the terminal's foreground is otherwise stopped by it.
    pub(super) fn with_ttou_blocked<T>(f: impl FnOnce() -> T) -> T {
        // SAFETY: both sets are locals this function owns, and the mask is
        // this thread's own, put back before returning
        #[allow(unsafe_code)]
        unsafe {
            let mut block: libc::sigset_t = std::mem::zeroed();
            let mut before: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut block);
            libc::sigaddset(&raw mut block, libc::SIGTTOU);
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const block, &raw mut before);
            let out = f();
            libc::pthread_sigmask(libc::SIG_SETMASK, &raw const before, std::ptr::null_mut());
            out
        }
    }
}

/// The console is inherited, which is the terminal the player draws on.
#[cfg(not(unix))]
fn on_the_terminal(_command: &mut Command) -> std::io::Result<()> {
    Ok(())
}

#[cfg(windows)]
mod interrupts {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::System::Console::{
        SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, PHANDLER_ROUTINE,
    };

    /// Ctrl-C and Ctrl-Break, swallowed while the value lives. The console
    /// delivers them to every process on it, and the default handler ends
    /// view.
    pub(super) struct Swallowed;

    extern "system" fn swallow(ctrl: u32) -> BOOL {
        BOOL::from(ctrl == CTRL_C_EVENT || ctrl == CTRL_BREAK_EVENT)
    }

    const HANDLER: PHANDLER_ROUTINE = Some(swallow);

    impl Swallowed {
        pub(super) fn new() -> Self {
            // SAFETY: `swallow` is a plain function that touches no state
            #[allow(unsafe_code)]
            let _ = unsafe { SetConsoleCtrlHandler(HANDLER, 1) };
            Self
        }
    }

    impl Drop for Swallowed {
        fn drop(&mut self) {
            // SAFETY: removes the handler `new` added
            #[allow(unsafe_code)]
            let _ = unsafe { SetConsoleCtrlHandler(HANDLER, 0) };
        }
    }
}

/// Pauses the heartbeat for a player's loan, through which the loop keeps
/// observing the engine.
pub(crate) fn lend(heartbeat: &HeartbeatWatch) -> Lent {
    let lent = Lent {
        heartbeat_armed: !heartbeat.is_paused(),
        stopped_at: None,
    };
    heartbeat.pause();
    lent
}

/// Pauses the heartbeat for a loan that stops this whole process, so
/// [`finish`] forgives the time it lasted.
pub(crate) fn lend_stopped(heartbeat: &HeartbeatWatch) -> Lent {
    Lent {
        stopped_at: Some(Instant::now()),
        ..lend(heartbeat)
    }
}

/// Takes the terminal's input back, judging a signal the loan left
/// pending while the terminal is still lent.
fn end_input_loan(input: crate::runtime::TermInput<'_>) {
    #[cfg(unix)]
    input.end_loan();
    #[cfg(not(unix))]
    {
        let _ = input;
        view_tui::input::set_lent(false);
    }
}

/// Takes the session back from a loan whose terminal and input are back:
/// the heartbeat when the loan paused it, and the terminal's size, which
/// the borrower may have changed while view was not watching for it.
/// Returns the time nobody observed the engine: how long a loan that
/// stopped the process lasted, and zero for a player's.
pub(crate) fn finish(heartbeat: &mut HeartbeatWatch, lent: Lent, size: &TermSizeCell) -> Duration {
    let unobserved = lent.stopped_at.map_or(Duration::ZERO, |at| at.elapsed());
    if lent.heartbeat_armed {
        heartbeat.resume(unobserved);
    }
    if let Ok((width, height)) = view_tui::terminal::size_now() {
        size.publish(width, height);
    }
    unobserved
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn a_loan_pauses_the_heartbeat_and_its_end_resumes_it() {
        let mut heartbeat = HeartbeatWatch::default();
        heartbeat.resume(Duration::ZERO);
        let lent = lend(&heartbeat);
        assert!(heartbeat.is_paused());
        finish(&mut heartbeat, lent, &TermSizeCell::default());
        assert!(!heartbeat.is_paused());
    }

    /// Every step a loan took of the screen, in order.
    #[derive(Default)]
    struct Recorder(Vec<&'static str>);

    impl Screen for Recorder {
        fn hand_over(&mut self) -> std::io::Result<()> {
            self.0.push("hand_over");
            Ok(())
        }

        fn take_back(&mut self) -> std::io::Result<()> {
            self.0.push("take_back");
            Ok(())
        }
    }

    fn fake_mpv() -> PathBuf {
        let name = if cfg!(windows) {
            "fake-mpv.cmd"
        } else {
            "fake-mpv"
        };
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures")
            .join(name)
            .canonicalize()
            .expect("the test fixtures are committed alongside the crate")
    }

    fn args(command: &Command) -> Vec<&OsStr> {
        command.get_args().collect()
    }

    fn no_search() -> (Option<&'static OsStr>, Option<&'static OsStr>) {
        (None, None)
    }

    #[test]
    fn player_command_uses_kitty_video_when_the_terminal_shows_pictures() {
        let command = player_command(Path::new("mpv"), &[PathBuf::from("a.mp4")], true, None);
        assert_eq!(
            args(&command),
            [
                "--vo=kitty",
                "--ytdl=no",
                "--access-references=no",
                "--demuxer-lavf-o=protocol_whitelist=[file,crypto,data]",
                "--",
                "a.mp4"
            ]
        );
    }

    #[test]
    fn player_command_falls_back_to_text_cells() {
        let command = player_command(Path::new("mpv"), &[PathBuf::from("a.mp4")], false, None);
        assert_eq!(
            args(&command),
            [
                "--vo=tct",
                "--ytdl=no",
                "--access-references=no",
                "--demuxer-lavf-o=protocol_whitelist=[file,crypto,data]",
                "--",
                "a.mp4"
            ]
        );
    }

    #[test]
    fn player_command_ends_options_before_paths() {
        let command = player_command(Path::new("mpv"), &[PathBuf::from("-x.mp4")], false, None);
        assert_eq!(
            args(&command),
            [
                "--vo=tct",
                "--ytdl=no",
                "--access-references=no",
                "--demuxer-lavf-o=protocol_whitelist=[file,crypto,data]",
                "--",
                "-x.mp4"
            ]
        );
    }

    /// The full-screen player is kept to the files it is given, as the
    /// tile's is: a file cannot make it look a URL up, follow a reference to
    /// another file such as a playlist's entries, or open anything but local
    /// files in what the demuxer reads.
    #[test]
    fn player_command_keeps_the_player_to_the_files_it_is_given() {
        let command = player_command(Path::new("mpv"), &[PathBuf::from("a.flac")], false, None);
        let args = args(&command);
        let paths_at = args.iter().position(|arg| *arg == "--").unwrap();
        for wanted in [
            "--ytdl=no",
            "--access-references=no",
            "--demuxer-lavf-o=protocol_whitelist=[file,crypto,data]",
        ] {
            assert!(
                args[..paths_at].contains(&OsStr::new(wanted)),
                "{wanted} is missing from {args:?}"
            );
        }
    }

    /// The full-screen player tries the sound outputs the tile's would,
    /// where those are named or derived, and leaves mpv to choose otherwise.
    #[test]
    fn player_command_names_the_sound_outputs_the_tile_would_try() {
        let path = [PathBuf::from("a.mp4")];
        let command = player_command(Path::new("mpv"), &path, false, Some("pulse,alsa"));
        assert_eq!(
            args(&command),
            [
                "--vo=tct",
                "--ytdl=no",
                "--access-references=no",
                "--demuxer-lavf-o=protocol_whitelist=[file,crypto,data]",
                "--ao=pulse,alsa",
                "--",
                "a.mp4"
            ]
        );
        let command = player_command(Path::new("mpv"), &path, false, None);
        assert!(
            !args(&command)
                .iter()
                .any(|arg| arg.to_string_lossy().starts_with("--ao")),
            "{command:?}"
        );
    }

    #[test]
    fn several_media_operands_go_to_one_run() {
        let paths = ["a.mp4", "b.ogg"].map(PathBuf::from);
        let command = player_command(Path::new("/opt/mpv"), &paths, false, None);
        assert_eq!(command.get_program(), "/opt/mpv");
        assert_eq!(
            args(&command),
            [
                "--vo=tct",
                "--ytdl=no",
                "--access-references=no",
                "--demuxer-lavf-o=protocol_whitelist=[file,crypto,data]",
                "--",
                "a.mp4",
                "b.ogg"
            ]
        );
    }

    /// A loop channel of the session's own size, and its sender.
    fn loop_channel() -> (LoopSender, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::sync_channel(crate::startup::MSG_CHANNEL_CAPACITY);
        (LoopSender::new(tx), rx)
    }

    /// The fake player with its streams off the terminal. Its input is the
    /// read end of a pipe, and it plays until the returned write end is
    /// written to or dropped.
    fn fake_player(paths: &[PathBuf]) -> (PathBuf, Command, std::io::PipeWriter) {
        let player = fake_mpv();
        let mut command = player_command(&player, paths, false, None);
        let (key, keys) = std::io::pipe().expect("a pipe for the fake player's input");
        command.stdin(key);
        command.stdout(std::process::Stdio::null());
        (player, command, keys)
    }

    /// Starts `command` on `screen`, expecting it to run.
    fn started<S: Screen>(
        screen: &mut S,
        heartbeat: &HeartbeatWatch,
        command: Command,
        player: &Path,
        tx: &LoopSender,
    ) -> Playing {
        match start(screen, heartbeat, command, player, no_search(), tx) {
            Ok(Started::Playing(playing)) => playing,
            Ok(Started::Failed(_, outcome)) | Err(outcome) => {
                panic!("the committed fixture did not start: {outcome:?}")
            }
        }
    }

    /// The player's exit, as the waiter sends it to the loop.
    fn exit_of(rx: &mpsc::Receiver<Msg>) -> LoanOutcome {
        match rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(10))) {
            Ok(Msg::TerminalReturned(outcome)) => outcome,
            other => panic!("the player's exit never arrived: {other:?}"),
        }
    }

    #[test]
    fn a_missing_player_raises_a_notice_and_keeps_the_terminal() {
        let scratch = view_test_support::ScratchDir::new("media-missing-player")
            .expect("a scratch directory for this test");
        let named = scratch.join("nowhere/mpv");
        let empty_path = std::env::join_paths([scratch.to_path_buf()]).expect("one entry");
        let (tx, _rx) = loop_channel();
        for (player, search) in [
            (named.as_path(), no_search()),
            (Path::new("mpv"), (Some(empty_path.as_os_str()), None)),
        ] {
            let mut screen = Recorder::default();
            let mut heartbeat = HeartbeatWatch::default();
            heartbeat.resume(Duration::ZERO);
            let started = start(
                &mut screen,
                &heartbeat,
                player_command(player, &[], false, None),
                player,
                search,
                &tx,
            );
            assert_eq!(
                started.err(),
                Some(LoanOutcome::PlayerMissing {
                    player: player.to_path_buf()
                })
            );
            assert!(screen.0.is_empty(), "the terminal was lent: {:?}", screen.0);
            assert!(!heartbeat.is_paused(), "the heartbeat was paused");
        }
    }

    /// A screen whose hand-over fails partway, the way a teardown write the
    /// terminal refuses does.
    #[derive(Default)]
    struct Refusing(Vec<&'static str>);

    impl Screen for Refusing {
        fn hand_over(&mut self) -> std::io::Result<()> {
            self.0.push("hand_over");
            Err(std::io::Error::other("the terminal refused the teardown"))
        }

        fn take_back(&mut self) -> std::io::Result<()> {
            self.0.push("take_back");
            Ok(())
        }
    }

    #[test]
    fn a_hand_over_that_fails_partway_takes_the_screen_back_and_starts_nothing() {
        let (player, command, _keys) = fake_player(&[]);
        let (tx, rx) = loop_channel();
        let mut screen = Refusing::default();
        let mut heartbeat = HeartbeatWatch::default();
        heartbeat.resume(Duration::ZERO);
        let started = start(&mut screen, &heartbeat, command, &player, no_search(), &tx);
        assert!(
            matches!(started, Err(LoanOutcome::PlayerFailed(_))),
            "a failed hand-over is reported as the player not starting"
        );
        assert_eq!(screen.0, ["hand_over", "take_back"]);
        assert!(!heartbeat.is_paused(), "the heartbeat was paused");
        assert!(rx.try_recv().is_err(), "a player was started");
    }

    #[test]
    fn the_player_exit_resumes_the_heartbeat() {
        let (player, command, keys) = fake_player(&[PathBuf::from("a.mp4")]);
        let (tx, rx) = loop_channel();
        let mut screen = Recorder::default();
        let mut heartbeat = HeartbeatWatch::default();
        heartbeat.resume(Duration::ZERO);
        let playing = started(&mut screen, &heartbeat, command, &player, &tx);
        assert_eq!(screen.0, ["hand_over"]);
        assert!(heartbeat.is_paused(), "the heartbeat ran through the loan");
        drop(keys);
        assert_eq!(exit_of(&rx), LoanOutcome::PlayerExited { code: Some(0) });
        let lent = give_back(playing, &mut screen);
        assert_eq!(screen.0, ["hand_over", "take_back"]);
        finish(&mut heartbeat, lent, &TermSizeCell::default());
        assert!(!heartbeat.is_paused());
    }

    #[test]
    fn a_nonzero_player_exit_is_reported_with_its_code() {
        let (player, mut command, keys) = fake_player(&[]);
        command.env("FAKE_MPV_EXIT", "3");
        let (tx, rx) = loop_channel();
        let playing = started(
            &mut Recorder::default(),
            &HeartbeatWatch::default(),
            command,
            &player,
            &tx,
        );
        drop(keys);
        assert_eq!(exit_of(&rx), LoanOutcome::PlayerExited { code: Some(3) });
        drop(playing);
    }

    #[test]
    fn the_player_is_run_with_its_arguments() {
        let scratch = view_test_support::ScratchDir::new("media-argv")
            .expect("a scratch directory for this test");
        let argv = scratch.join("argv");
        let (player, mut command, keys) = fake_player(&[PathBuf::from("a.mp4")]);
        command.env("FAKE_MPV_ARGV", &argv);
        let (tx, rx) = loop_channel();
        let playing = started(
            &mut Recorder::default(),
            &HeartbeatWatch::default(),
            command,
            &player,
            &tx,
        );
        drop(keys);
        assert_eq!(exit_of(&rx), LoanOutcome::PlayerExited { code: Some(0) });
        drop(playing);
        let recorded = std::fs::read(&argv).expect("the fake records its arguments");
        assert_eq!(
            recorded,
            b"--vo=tct\0--ytdl=no\0--access-references=no\0--demuxer-lavf-o=protocol_whitelist=[file,crypto,data]\0--\0a.mp4\0"
        );
    }

    /// A stop that arrives while the player runs, as a `SIGTERM` or
    /// `SIGHUP` ends the loop with, ends the player before the terminal is
    /// torn down.
    #[test]
    fn a_stop_during_playback_ends_the_player() {
        let (player, command, _keys) = fake_player(&[]);
        let (tx, rx) = loop_channel();
        let playing = started(
            &mut Recorder::default(),
            &HeartbeatWatch::default(),
            command,
            &player,
            &tx,
        );
        let pid = lock(&playing.child).id();
        // the polite stop and the forced one each wait out one grace
        let budget = view_test_support::HostBudget::new(STOP_GRACE * 2, Duration::from_millis(500));
        let stopping = std::time::Instant::now();
        drop(playing);
        assert!(
            stopping.elapsed() < budget.total(),
            "the stop waited {:?} on the player, over {budget}",
            stopping.elapsed()
        );
        assert!(!view_proc::pid_running(pid), "the player outlived the stop");
        assert!(
            !matches!(exit_of(&rx), LoanOutcome::PlayerExited { code: Some(0) }),
            "the player ran to its own exit"
        );
    }

    fn media(paths: &[&str]) -> TerminalLoan {
        TerminalLoan::Media {
            player: PathBuf::from("mpv"),
            paths: paths.iter().map(PathBuf::from).collect(),
            kitty_graphics: false,
        }
    }

    #[test]
    fn opens_during_playback_are_held_as_one_batch() {
        let mut held = None;
        hold(&mut held, media(&["b.mkv", "a.mp4"]));
        hold(&mut held, TerminalLoan::Shell);
        hold(&mut held, media(&["a.mp4", "c.webm", "b.mkv"]));
        hold(&mut held, media(&["c.webm", "d.ogg"]));
        assert_eq!(held, Some(media(&["b.mkv", "a.mp4", "c.webm", "d.ogg"])));
    }

    #[test]
    fn a_suspend_during_playback_is_dropped() {
        let mut held = None;
        hold(&mut held, TerminalLoan::Shell);
        assert_eq!(held, None);
    }

    /// An engine restarted while the player runs has its own heartbeat,
    /// armed by its own attach. The loan pauses that one and puts it back
    /// as it found it, whatever state the replaced engine's was in.
    #[test]
    fn a_restart_during_playback_moves_the_loan_to_the_new_engine() {
        for (old_armed, new_armed) in [(true, true), (true, false), (false, true)] {
            let (player, command, keys) = fake_player(&[]);
            let (tx, rx) = loop_channel();
            let mut screen = Recorder::default();
            let mut old = HeartbeatWatch::default();
            if old_armed {
                old.resume(Duration::ZERO);
            }
            let mut playing = started(&mut screen, &old, command, &player, &tx);
            let mut new = HeartbeatWatch::default();
            if new_armed {
                new.resume(Duration::ZERO);
            }
            engine_replaced(&mut playing, &new);
            assert!(
                new.is_paused(),
                "the new engine's heartbeat ran through the loan"
            );
            drop(keys);
            assert_eq!(exit_of(&rx), LoanOutcome::PlayerExited { code: Some(0) });
            let lent = give_back(playing, &mut screen);
            finish(&mut new, lent, &TermSizeCell::default());
            assert_eq!(
                new.is_paused(),
                !new_armed,
                "old armed {old_armed}, new armed {new_armed}: the loan's end left the new \
                 engine's heartbeat in the old one's state"
            );
        }
    }

    /// A player that ignores the stop is killed, and the terminal it had is
    /// put back the way it was lent: its mode, the main screen and a shown
    /// cursor.
    #[cfg(unix)]
    #[test]
    fn a_player_killed_by_force_leaves_the_terminal_as_it_was_lent() {
        use std::io::{BufRead, Read};
        use std::os::unix::ffi::OsStrExt;

        let master =
            rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
                .unwrap();
        rustix::pty::grantpt(&master).unwrap();
        rustix::pty::unlockpt(&master).unwrap();
        let name = rustix::pty::ptsname(&master, Vec::new()).unwrap();
        let tty = std::fs::File::options()
            .read(true)
            .write(true)
            .open(OsStr::from_bytes(name.as_bytes()))
            .unwrap();
        let lent_mode = rustix::termios::tcgetattr(&tty).unwrap();

        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "trap '' TERM; echo ready; exec sleep 30"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped());
        let (tx, rx) = loop_channel();
        let mut playing = started(
            &mut Recorder::default(),
            &HeartbeatWatch::default(),
            command,
            Path::new("/bin/sh"),
            &tx,
        );
        playing.before = TtySnapshot::of(tty.try_clone().unwrap());
        let stdout = lock(&playing.child).stdout.take().unwrap();
        let mut ready = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n", "the player never ignored the stop");
        // what a player in raw mode leaves on the terminal
        let mut raw = lent_mode.clone();
        raw.make_raw();
        rustix::termios::tcsetattr(&tty, rustix::termios::OptionalActions::Now, &raw).unwrap();

        let pid = lock(&playing.child).id();
        drop(playing);
        assert!(!view_proc::pid_running(pid), "the player outlived the kill");
        assert!(matches!(
            exit_of(&rx),
            LoanOutcome::PlayerExited { code: None }
        ));
        let now = rustix::termios::tcgetattr(&tty).unwrap();
        // PENDIN is the kernel's own note that input waits to be read again
        // after a mode change, which macOS raises here; no setting restores it
        let pending = rustix::termios::LocalModes::PENDIN;
        assert_eq!(now.local_modes - pending, lent_mode.local_modes - pending);
        assert_eq!(now.input_modes, lent_mode.input_modes);
        assert_eq!(now.output_modes, lent_mode.output_modes);
        let mut written = [0_u8; 64];
        let read = std::fs::File::from(master).read(&mut written).unwrap();
        assert_eq!(&written[..read], b"\x1b\\\x1b[?1049l\x1b[?25h");
    }

    /// A player that runs the real one as its child, the way a wrapper
    /// script or a sandbox launcher does, started in a group of its own as
    /// the terminal loan starts it. `ignore_stop` makes both ignore
    /// `SIGTERM`. Returns the child's pid once it waits on its input.
    #[cfg(unix)]
    fn wrapped_player(ignore_stop: bool, tx: &LoopSender) -> (Playing, u32, std::io::PipeWriter) {
        use std::io::BufRead;
        use std::os::unix::process::CommandExt;

        // the trailing `exit` keeps bash from exec'ing its last command,
        // so the player stays a parent
        let script = format!(
            "{}bash -c 'echo $$; exec \"$0\"' \"$1\"; exit $?",
            if ignore_stop { "trap '' TERM; " } else { "" }
        );
        let fake = fake_mpv();
        let mut command = Command::new("/bin/bash");
        let (key, keys) = std::io::pipe().expect("a pipe for the player's input");
        command
            .args(["-c", &script, "wrapper"])
            .arg(&fake)
            .stdin(key)
            .stdout(std::process::Stdio::piped())
            .process_group(0);
        let mut playing = started(
            &mut Recorder::default(),
            &HeartbeatWatch::default(),
            command,
            Path::new("/bin/bash"),
            tx,
        );
        let stdout = lock(&playing.child).stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(stdout).lines();
        let inner: u32 = lines.next().unwrap().unwrap().parse().unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "FAKE-MPV PLAYING");
        playing.before = None;
        (playing, inner, keys)
    }

    /// Whether `pid` has ended within the host's deadline. An orphan is
    /// reaped by whoever adopts it, so its end is waited for, and one left
    /// unreaped counts as ended: a PID 1 that never reaps, as in a
    /// container with no init, keeps it a zombie for good.
    #[cfg(unix)]
    fn ends(pid: u32) -> bool {
        let deadline =
            std::time::Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
        while view_proc::pid_running(pid) && !zombie(pid) {
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Whether `pid` has exited and waits only to be reaped.
    #[cfg(unix)]
    fn zombie(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        let state = std::fs::read(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // the name before the state may hold any byte, `)` included
                let close = stat.iter().rposition(|&byte| byte == b')')?;
                stat.get(close + 2).copied()
            });
        #[cfg(not(target_os = "linux"))]
        let state = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .ok()
            .and_then(|out| out.stdout.trim_ascii_start().first().copied());
        state == Some(b'Z')
    }

    /// A child that has exited and is not yet reaped reads as ended.
    #[cfg(unix)]
    #[test]
    fn an_unreaped_child_reads_as_ended() {
        use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};

        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )
        .unwrap();
        assert!(
            view_proc::pid_running(child.id()),
            "the exited child was reaped already"
        );
        assert!(ends(child.id()), "an unreaped child read as running");
        child.wait().unwrap();
    }

    /// A player stopped by Ctrl-Z when a stop arrives acts on the stop. The
    /// polite stop alone leaves the `SIGTERM` pending on a stopped process.
    #[cfg(unix)]
    #[test]
    fn a_player_stopped_by_ctrl_z_acts_on_the_stop() {
        use rustix::process::{waitid, Pid, Signal, WaitId, WaitIdOptions};
        use std::os::unix::process::{CommandExt, ExitStatusExt};

        let mut child = Command::new("/bin/sh")
            .args(["-c", "exec sleep 30"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        rustix::process::kill_process_group(pid, Signal::TSTP).unwrap();
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::STOPPED | WaitIdOptions::NOWAIT,
        )
        .unwrap();
        ask_to_stop(&mut child, None);
        let deadline =
            std::time::Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the stopped player never acted on the stop");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    /// Ctrl-Z stops every process of a wrapped player, and the waiter
    /// continues all of them, so the player still ends when its input does.
    #[cfg(unix)]
    #[test]
    fn a_wrapped_player_stopped_by_ctrl_z_plays_on() {
        let (tx, rx) = loop_channel();
        let (playing, inner, keys) = wrapped_player(false, &tx);
        let pid = lock(&playing.child).id();
        let group = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
        rustix::process::kill_process_group(group, rustix::process::Signal::TSTP).unwrap();
        drop(keys);
        assert_eq!(exit_of(&rx), LoanOutcome::PlayerExited { code: Some(0) });
        assert!(ends(inner), "the wrapped player's child stayed stopped");
        drop(playing);
    }

    /// A stop during playback ends the wrapped player's child as well.
    #[cfg(unix)]
    #[test]
    fn a_stop_during_playback_ends_every_process_of_a_wrapped_player() {
        let (tx, rx) = loop_channel();
        let (playing, inner, _keys) = wrapped_player(false, &tx);
        drop(playing);
        assert!(ends(inner), "the wrapped player's child outlived the stop");
        assert!(!matches!(
            exit_of(&rx),
            LoanOutcome::PlayerExited { code: Some(0) }
        ));
    }

    /// A wrapped player that ignores the stop is killed whole.
    #[cfg(unix)]
    #[test]
    fn a_wrapped_player_killed_by_force_leaves_no_child() {
        let (tx, rx) = loop_channel();
        let (playing, inner, _keys) = wrapped_player(true, &tx);
        drop(playing);
        assert!(ends(inner), "the wrapped player's child outlived the kill");
        assert!(matches!(
            exit_of(&rx),
            LoanOutcome::PlayerExited { code: None }
        ));
    }

    /// A stop during playback ends what a wrapper script started as well,
    /// down to a process the wrapper starts as its very first command,
    /// which is in the player's job from its first instant.
    #[cfg(windows)]
    #[test]
    fn a_stop_during_playback_ends_every_process_of_a_wrapped_player() {
        use std::io::BufRead;

        let scratch = view_test_support::ScratchDir::new("media-wrapped-player")
            .expect("a scratch directory for this test");
        let wrapper = scratch.join("wrapper.cmd");
        std::fs::write(
            &wrapper,
            "@start /b \"\" powershell -NoProfile -NonInteractive -Command \"$PID; Start-Sleep 120\"\r\n\
             @set /p _=\r\n",
        )
        .unwrap();
        let mut command = Command::new(&wrapper);
        let (key, _keys) = std::io::pipe().expect("a pipe for the player's input");
        command.stdin(key).stdout(std::process::Stdio::piped());
        let (tx, rx) = loop_channel();
        let mut playing = started(
            &mut Recorder::default(),
            &HeartbeatWatch::default(),
            command,
            &wrapper,
            &tx,
        );
        playing.before = None;
        let stdout = lock(&playing.child).stdout.take().unwrap();
        // the first line holding only a number, past any blank one cmd
        // writes between commands
        let inner: u32 = std::io::BufReader::new(stdout)
            .lines()
            .find_map(|line| line.unwrap().trim().parse().ok())
            .unwrap();
        assert!(view_proc::pid_running(inner));
        drop(playing);
        let deadline =
            std::time::Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
        while view_proc::pid_running(inner) {
            assert!(
                std::time::Instant::now() < deadline,
                "the wrapped player's child outlived the stop"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = exit_of(&rx);
    }

    #[test]
    fn a_heartbeat_paused_before_the_loan_stays_paused_after_it() {
        let mut heartbeat = HeartbeatWatch::default();
        let lent = lend(&heartbeat);
        finish(&mut heartbeat, lent, &TermSizeCell::default());
        assert!(heartbeat.is_paused());
    }
}
