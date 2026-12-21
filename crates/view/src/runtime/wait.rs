//! The loop's unix wait: one readiness poll over the terminal, its signal
//! pipes and the wake pipe, and the zero-timeout look at the terminal each
//! pass takes before a channel message.

use std::sync::mpsc;

use view_core::msg::Msg;

/// The most terminal messages the loop takes in a row while the channel
/// holds a message.
const TERMINAL_RUN: u8 = 16;

/// What the wait keeps from one call to the next.
#[derive(Default)]
pub(super) struct WaitState {
    /// The last deadline logged as armed, so the idle cadence is recorded
    /// once per value.
    armed: Option<Option<u128>>,
    /// The terminal messages taken in a row since the last channel message.
    streak: u8,
}

/// `wait_for_msg`'s unix counterpart: sleeps in the fd readiness poll
/// over the terminal fd, the SIGWINCH pipe, the fatal-signal pipe (whose
/// delivery becomes [`Msg::Terminated`], so an exit view did not choose
/// still leaves through the one teardown), and the wake pipe, so a
/// keystroke wakes this thread directly and is decoded inline in
/// `view-tui` -- the cross-thread hop the input thread used to charge
/// every key is gone by construction. Staged terminal events win ties: a
/// keystroke already drained into `pending` pops before the channel is
/// checked, up to the bound [`take_ready`] states, and each call returns
/// one message, so the loop still paints between a burst's events exactly
/// as it did when each arrived as its own `recv` wakeup.
///
/// The rearm ordering is the lost-wakeup guard: [`LoopWaker::clear`]
/// runs *before* the final queue re-check, so a send consumed by an
/// earlier check can never leave a stale byte, and a send landing after
/// the re-check writes a fresh byte the poll sees. `None` means the stall
/// deadline elapsed, exactly as in `wait_for_msg`.
///
/// [`LoopWaker::clear`]: crate::wake::LoopWaker::clear
///
/// # Errors
///
/// Returns the underlying `std::io::Error` if the readiness poll itself
/// fails; the caller aborts the session the way it does for any other
/// terminal I/O failure.
#[allow(clippy::type_complexity)]
pub(super) fn wait_for_msg_unified(
    msg_rx: &mpsc::Receiver<Msg>,
    wakeups: super::Wakeups<'_>,
    input: &mut view_tui::input::InputSource,
    waker: &crate::wake::LoopWaker,
    term_size: &view_tui::terminal::TermSizeCell,
    pending: &mut std::collections::VecDeque<Msg>,
    state: &mut WaitState,
) -> std::io::Result<Option<Result<Msg, mpsc::RecvError>>> {
    if let Some(received) = take_ready(msg_rx, input, waker, term_size, pending, &mut state.streak)?
    {
        return Ok(Some(received));
    }
    loop {
        if let Some(msg) = pending.pop_front() {
            state.streak = state.streak.saturating_add(1);
            return Ok(Some(Ok(msg)));
        }
        if let Some(received) = try_channel(msg_rx) {
            state.streak = 0;
            return Ok(Some(received));
        }
        waker.clear();
        if let Some(received) = try_channel(msg_rx) {
            state.streak = 0;
            return Ok(Some(received));
        }
        // the input deadline is read here rather than taken from the
        // caller: the run it bounds can be opened by a drain inside this
        // very loop, and a value resolved before the loop would be `None`
        // for exactly the pass that needed it
        let deadline = super::watch_deadline(super::Wakeups {
            input: input
                .next_deadline()
                .map(|at| at.saturating_duration_since(std::time::Instant::now())),
            ..wakeups
        });
        // logged on change rather than on every block: an idle session
        // re-arms the same engine-liveness deadline twice a second forever,
        // and a log a user is asked to attach to a bug report was 96% that
        // one repeated line. A deadline that moves still logs, so every
        // distinct arming is on the record
        let arming = deadline.map(|d| d.as_millis());
        if state.armed != Some(arming) {
            state.armed = Some(arming);
            crate::vlog::log_with("sleep", || match arming {
                Some(ms) => format!("armed {ms}ms"),
                None => "unbounded".to_owned(),
            });
        }
        let ready = crate::wake::poll_readiness(input, waker, deadline)?;
        // before the drain and before the timeout verdict: a signal
        // delivered mid-poll is this session's last message, and anything
        // dispatched ahead of it would be work done for a process that is
        // already leaving
        if let Some(signal) = input.take_fatal_signal() {
            crate::vlog::log_with("exit", || format!("signal {signal}"));
            return Ok(Some(Ok(Msg::Terminated { signal })));
        }
        // ahead of the timeout verdict, and on a timeout as much as on a
        // readable fd: one of the deadlines armed above is the half-arrived
        // key code's own, and the drain is what flushes it -- the fd has
        // nothing more to report and never becomes ready again on its own.
        // A timeout that is any of the other deadlines drains nothing: the
        // spinner and the heartbeat come due on an idle terminal all
        // session, and a drain each is three syscalls for a descriptor
        // nothing has written to
        let flush_due = ready.timed_out
            && input
                .next_deadline()
                .is_some_and(|at| at <= std::time::Instant::now());
        if ready.input || flush_due {
            input.drain(term_size, |msg| pending.push_back(msg));
        }
        if ready.timed_out {
            crate::vlog::log("sleep", "expired");
            return Ok(None);
        }
    }
}

/// What is ready without blocking, once per loop pass: a terminal event
/// already drained, then the terminal looked at with a zero timeout, then
/// the channel. The look comes before the channel because a redraw stream
/// keeps the channel from ever running empty, and a key, a resize or a
/// signal read only on an empty channel would wait for the stream to end.
/// After [`TERMINAL_RUN`] terminal messages in a row a message waiting on
/// the channel goes first, so a paste cannot hold back the engine's
/// redraws and replies or the timers' bounds. `None` when nothing is
/// ready.
///
/// # Errors
///
/// Returns the underlying `std::io::Error` if the readiness poll fails.
fn take_ready(
    msg_rx: &mpsc::Receiver<Msg>,
    input: &mut view_tui::input::InputSource,
    waker: &crate::wake::LoopWaker,
    term_size: &view_tui::terminal::TermSizeCell,
    pending: &mut std::collections::VecDeque<Msg>,
    streak: &mut u8,
) -> std::io::Result<Option<Result<Msg, mpsc::RecvError>>> {
    if pending.is_empty() {
        let ready = crate::wake::poll_readiness(input, waker, Some(std::time::Duration::ZERO))?;
        if let Some(signal) = input.take_fatal_signal() {
            crate::vlog::log_with("exit", || format!("signal {signal}"));
            return Ok(Some(Ok(Msg::Terminated { signal })));
        }
        // a key code whose rest never came is flushed by the drain, and the
        // descriptor has nothing more to say about it
        let flush_due = input
            .next_deadline()
            .is_some_and(|at| at <= std::time::Instant::now());
        if ready.input || flush_due {
            input.drain(term_size, |msg| pending.push_back(msg));
        }
    }
    if *streak >= TERMINAL_RUN {
        if let Some(received) = try_channel(msg_rx) {
            *streak = 0;
            return Ok(Some(received));
        }
    }
    if let Some(msg) = pending.pop_front() {
        *streak = streak.saturating_add(1);
        return Ok(Some(Ok(msg)));
    }
    let received = try_channel(msg_rx);
    if received.is_some() {
        *streak = 0;
    }
    Ok(received)
}

/// The channel's next message without waiting, `None` when it is empty.
fn try_channel(msg_rx: &mpsc::Receiver<Msg>) -> Option<Result<Msg, mpsc::RecvError>> {
    match msg_rx.try_recv() {
        Ok(msg) => Some(Ok(msg)),
        Err(mpsc::TryRecvError::Disconnected) => Some(Err(mpsc::RecvError)),
        Err(mpsc::TryRecvError::Empty) => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Puts descriptor 0 back when dropped, so a panic between the swap and
    /// the restore leaves no other test in this binary reading the pty.
    struct RestoreStdin(std::os::fd::OwnedFd);

    impl Drop for RestoreStdin {
        fn drop(&mut self) {
            let _ = rustix::stdio::dup2_stdin(&self.0);
        }
    }

    /// An input source reading a raw pty, the pty's writing end, and its
    /// reading end for readiness checks.
    struct Pty {
        master: std::os::fd::OwnedFd,
        slave: std::fs::File,
        input: view_tui::input::InputSource,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    /// One pty test at a time: descriptor 0 is one per process, and a test
    /// swapping it while another saves it would restore the wrong one.
    static PTY_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    impl Pty {
        fn open() -> Self {
            Self::open_with(view_tui::input::InputSource::open)
        }

        /// Descriptor 0 is the pty only while `source` opens, which takes
        /// a duplicate of it.
        fn open_with(
            source: impl FnOnce() -> std::io::Result<view_tui::input::InputSource>,
        ) -> Self {
            use rustix::pty::OpenptFlags;
            use std::os::unix::ffi::OsStrExt;
            let serial = PTY_TESTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let restore = RestoreStdin(rustix::io::dup(rustix::stdio::stdin()).unwrap());
            let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
            rustix::pty::grantpt(&master).unwrap();
            rustix::pty::unlockpt(&master).unwrap();
            let name = rustix::pty::ptsname(&master, Vec::new()).unwrap();
            let slave = std::fs::File::options()
                .read(true)
                .write(true)
                .open(std::ffi::OsStr::from_bytes(name.as_bytes()))
                .unwrap();
            let mut attrs = rustix::termios::tcgetattr(&slave).unwrap();
            attrs.make_raw();
            rustix::termios::tcsetattr(&slave, rustix::termios::OptionalActions::Now, &attrs)
                .unwrap();
            rustix::stdio::dup2_stdin(&slave).unwrap();
            let input = source().unwrap();
            drop(restore);
            Self {
                master,
                slave,
                input,
                _serial: serial,
            }
        }

        /// Writes `bytes` and waits until the reading end has them.
        fn type_bytes(&self, bytes: &[u8]) {
            use std::os::fd::AsFd;
            rustix::io::write(&self.master, bytes).unwrap();
            assert!(readable(self.slave.as_fd()), "the pty never delivered");
        }
    }

    fn readable(fd: std::os::fd::BorrowedFd<'_>) -> bool {
        let mut fds = [rustix::event::PollFd::from_borrowed_fd(
            fd,
            rustix::event::PollFlags::IN,
        )];
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(2));
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(deadline.as_secs()).unwrap(),
            tv_nsec: i64::from(deadline.subsec_nanos()),
        };
        rustix::event::poll(&mut fds, Some(&timeout)).unwrap() == 1
    }

    /// A loop pass's view of the world: the channel, the wake pipe, the
    /// staged terminal events and the run of terminal messages taken.
    struct Pass {
        tx: mpsc::SyncSender<Msg>,
        rx: mpsc::Receiver<Msg>,
        waker: crate::wake::LoopWaker,
        size: view_tui::terminal::TermSizeCell,
        pending: std::collections::VecDeque<Msg>,
        streak: u8,
    }

    impl Pass {
        fn new() -> Self {
            let (tx, rx) = mpsc::sync_channel::<Msg>(4);
            Self {
                tx,
                rx,
                waker: crate::wake::LoopWaker::new().unwrap(),
                size: view_tui::terminal::TermSizeCell::default(),
                pending: std::collections::VecDeque::new(),
                streak: 0,
            }
        }

        /// Keeps the channel full, the way a redraw stream does.
        fn refill(&self) {
            while self.tx.try_send(Msg::RedrawReady).is_ok() {}
        }

        fn take(&mut self, input: &mut view_tui::input::InputSource) -> Option<Msg> {
            take_ready(
                &self.rx,
                input,
                &self.waker,
                &self.size,
                &mut self.pending,
                &mut self.streak,
            )
            .unwrap()
            .map(Result::unwrap)
        }
    }

    /// A key typed while the engine keeps the channel full of redraws
    /// reaches the loop on its next pass, ahead of the redraws queued
    /// before it.
    #[test]
    fn a_key_is_taken_while_redraws_keep_the_channel_full() {
        let _watchdog = view_test_support::watchdog();
        let mut pty = Pty::open();
        let mut pass = Pass::new();
        pass.refill();
        pty.type_bytes(b"x");
        let taken = pass.take(&mut pty.input);
        assert!(
            matches!(&taken, Some(Msg::Key(key)) if key.notation == "x"),
            "the key waited behind the redraws: {taken:?}"
        );
    }

    /// A fatal signal delivered while the engine keeps the channel full of
    /// redraws ends the session on the loop's next pass.
    #[test]
    fn a_signal_is_taken_while_redraws_keep_the_channel_full() {
        let _watchdog = view_test_support::watchdog();
        let mut pty = Pty::open();
        let mut pass = Pass::new();
        pass.refill();
        pty.input.probe_fatal_signal(libc::SIGTERM);
        let taken = pass.take(&mut pty.input);
        assert!(
            matches!(
                taken,
                Some(Msg::Terminated {
                    signal: libc::SIGTERM
                })
            ),
            "the signal waited behind the redraws: {taken:?}"
        );
    }

    /// A lone Escape, whose bytes could still be the start of a longer key
    /// code, is read as Escape once the key timeout passes, while the
    /// engine keeps the channel full of redraws.
    #[test]
    fn a_lone_escape_is_flushed_while_redraws_keep_the_channel_full() {
        let _watchdog = view_test_support::watchdog();
        let mut pty = Pty::open();
        pty.input
            .set_escape_timeout(std::time::Duration::from_millis(5));
        let mut pass = Pass::new();
        pty.type_bytes(b"\x1b");
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(2));
        let mut taken = None;
        while std::time::Instant::now() < deadline {
            pass.refill();
            taken = pass.take(&mut pty.input);
            if matches!(taken, Some(Msg::Key(_))) {
                break;
            }
        }
        assert!(
            matches!(&taken, Some(Msg::Key(key)) if key.notation == "<Esc>"),
            "the Escape waited for the redraws to stop: {taken:?}"
        );
    }

    /// While the late-reply guard holds a lone Escape to its cap, the wait
    /// still returns at the key timeout, so the empty sweep it makes there
    /// types a later key as a key of its own.
    #[test]
    fn a_guarded_escape_wakes_the_wait_at_the_key_timeout() {
        let _watchdog = view_test_support::watchdog();
        let timeout = std::time::Duration::from_millis(50);
        let cap = view_tui::tiers::PROBE_HARD_CAP;
        let mut pty =
            Pty::open_with(|| view_tui::input::InputSource::open_after_probe(&Default::default()));
        pty.input.set_escape_timeout(timeout);
        let watch = super::super::OutboxStallWatch::new(cap);
        let heartbeat = super::super::HeartbeatWatch::new(cap);
        let fold = super::super::SupervisionFold::default();
        let wakeups = || super::super::Wakeups {
            write: &watch,
            read: &heartbeat,
            supervision: &fold,
            speculation: None,
            spinner: None,
            attach_wait: None,
            pictures: None,
            input: None,
            reconnect: None,
        };
        let pass = Pass::new();
        let mut pending = std::collections::VecDeque::new();
        let mut state = WaitState::default();
        let mut wait = |input: &mut view_tui::input::InputSource| {
            wait_for_msg_unified(
                &pass.rx,
                wakeups(),
                input,
                &pass.waker,
                &pass.size,
                &mut pending,
                &mut state,
            )
            .unwrap()
            .map(Result::unwrap)
        };
        let typed_at = std::time::Instant::now();
        pty.type_bytes(b"\x1b");
        assert!(wait(&mut pty.input).is_none(), "the Escape was typed early");
        assert!(
            typed_at.elapsed() < cap / 2,
            "the wait slept {:?}, toward the cap",
            typed_at.elapsed()
        );
        pty.type_bytes(b"j");
        let keys: Vec<_> = std::iter::from_fn(|| wait(&mut pty.input))
            .take(2)
            .map(|msg| match msg {
                Msg::Key(key) => key.notation,
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(keys, ["<Esc>", "j"]);
    }

    /// A message the engine sends while the terminal floods the loop with
    /// keys, an unbracketed paste, reaches the loop within a bounded run of
    /// those keys.
    #[test]
    fn a_channel_message_is_taken_while_keys_flood_the_loop() {
        let _watchdog = view_test_support::watchdog();
        let mut pty = Pty::open();
        let mut pass = Pass::new();
        pty.type_bytes(&[b'x'; 40]);
        pass.tx.try_send(Msg::RedrawReady).unwrap();
        let mut keys = 0;
        let mut taken = None;
        while keys < 40 {
            taken = pass.take(&mut pty.input);
            match &taken {
                Some(Msg::Key(_)) => keys += 1,
                _ => break,
            }
        }
        assert!(
            matches!(taken, Some(Msg::RedrawReady)),
            "the engine's message waited out the paste: {taken:?}"
        );
        assert_eq!(keys, usize::from(TERMINAL_RUN), "taken after the run");
    }

    /// A terminal that hangs up while the engine keeps the channel full of
    /// redraws ends the session as a hang-up within two passes.
    #[test]
    fn a_hung_up_terminal_ends_the_session_while_redraws_keep_the_channel_full() {
        let _watchdog = view_test_support::watchdog();
        let Pty {
            master,
            slave: _slave,
            mut input,
            _serial,
        } = Pty::open();
        let mut pass = Pass::new();
        drop(master);
        let mut taken = Vec::new();
        for _ in 0..2 {
            pass.refill();
            taken.push(pass.take(&mut input));
        }
        assert!(
            taken.iter().any(|msg| matches!(
                msg,
                Some(Msg::Terminated {
                    signal: libc::SIGHUP
                })
            )),
            "the hang-up was never taken: {taken:?}"
        );
    }
}
