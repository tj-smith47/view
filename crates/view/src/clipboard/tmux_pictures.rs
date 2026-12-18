//! tmux's word on the terminals attached to its server, read off the loop
//! and delivered to it as [`Msg::TmuxClients`].
//!
//! Read at launch, on each focus gain and resize under tmux, and every
//! [`REREAD`] while pictures draw through tmux, since a terminal attached
//! later sends neither signal for certain. A terminal that has just
//! attached has not yet told tmux its name, so a read that finds a client
//! with no name is taken again a few times before it counts. A read that
//! fails is delivered as `None`, which takes the pictures away.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use view_core::model::{TermCaps, TmuxClients};
use view_core::msg::Msg;
use view_core::sink::MsgSink;

use super::tmux::Tmux;
use crate::wake::LoopSender;

/// How many times a read that finds a client with no name is taken.
const UNNAMED_READS: u32 = 5;

/// How long apart those reads are. tmux asks a terminal for its name as it
/// attaches, and kitty's answer was in within the first of these.
const UNNAMED_PAUSE: Duration = Duration::from_millis(200);

/// How long apart the reads are while pictures draw through tmux, each one
/// short tmux process off the loop.
pub(crate) const REREAD: Duration = Duration::from_secs(1);

/// The tmux to ask and where its answer goes, once [`start`] found view
/// inside tmux.
static READER: OnceLock<Reader> = OnceLock::new();

/// One session's reader.
struct Reader {
    tmux: Tmux,
    loop_tx: LoopSender,
    reads: Arc<Reads>,
}

/// Whether a read runs, whether another is owed once it ends, and when the
/// last one started.
#[derive(Default)]
struct Reads {
    running: AtomicBool,
    again: AtomicBool,
    started: Mutex<Option<Instant>>,
}

impl Reads {
    /// Asks for a read: true when the caller starts the thread that runs
    /// it, false when a running read takes it on once it ends.
    fn ask(&self) -> bool {
        if self.running.swap(true, Ordering::AcqRel) {
            self.again.store(true, Ordering::Release);
            return false;
        }
        true
    }

    /// When the last read started.
    fn started(&self) -> Option<Instant> {
        self.started.lock().ok().and_then(|started| *started)
    }

    /// Runs reads with `read` until none is owed, delivering each to
    /// `sink` and waiting for room in it: a verdict that takes pictures
    /// away is never dropped. A read that finds a client with no name is
    /// taken again `pause` apart.
    fn run(&self, read: &dyn Fn() -> Option<TmuxClients>, sink: &dyn MsgSink, pause: Duration) {
        loop {
            self.again.store(false, Ordering::Release);
            if let Ok(mut started) = self.started.lock() {
                *started = Some(Instant::now());
            }
            let mut clients = read();
            for _ in 1..UNNAMED_READS {
                if !clients.is_some_and(|clients| clients.unnamed()) {
                    break;
                }
                std::thread::sleep(pause);
                clients = read();
            }
            let _ = sink.send(Msg::TmuxClients(clients));
            self.running.store(false, Ordering::Release);
            // a read asked for while this one ran is taken here, unless an
            // ask that came after the store above started a thread of its own
            if !self.again.swap(false, Ordering::AcqRel)
                || self.running.swap(true, Ordering::AcqRel)
            {
                return;
            }
        }
    }

    /// How long until the next read is due while pictures draw through
    /// tmux (`on`), and whether one is due at `now`.
    fn due(&self, on: bool, now: Instant) -> (bool, Option<Duration>) {
        if !on {
            return (false, None);
        }
        let since = self
            .started()
            .map_or(REREAD, |at| now.saturating_duration_since(at));
        match REREAD.checked_sub(since).filter(|left| !left.is_zero()) {
            Some(left) => (false, Some(left)),
            None => (true, Some(REREAD)),
        }
    }
}

/// Starts the first read when `TMUX` says view runs inside tmux, and does
/// nothing otherwise.
pub(crate) fn start(loop_tx: &LoopSender) {
    let Some(tmux) = Tmux::inside() else {
        return;
    };
    let _ = READER.set(Reader {
        tmux,
        loop_tx: loop_tx.clone(),
        reads: Arc::new(Reads::default()),
    });
    read_again();
}

/// Reads again on a thread of its own, or once the running read ends, and
/// does nothing when view is not inside tmux.
pub(crate) fn read_again() {
    let Some(reader) = READER.get() else {
        return;
    };
    if !reader.reads.ask() {
        return;
    }
    let tmux = reader.tmux.clone();
    let loop_tx = reader.loop_tx.clone();
    let reads = Arc::clone(&reader.reads);
    let spawned = view_proc::spawn_thread("view-tmux-pictures", move || {
        reads.run(&|| tmux.pictures(), &loop_tx, UNNAMED_PAUSE);
    });
    if let Err(err) = spawned {
        reader.reads.running.store(false, Ordering::Release);
        crate::vlog::log_with("pictures", || {
            format!("could not start the tmux pictures read: {err}")
        });
    }
}

/// Reads again on the messages that can follow a terminal attaching: a
/// focus gain, and a resize, which an attach usually makes. Only where the
/// graphics answer came back through tmux. Reads again as well when that
/// answer arrives after launch.
pub(crate) fn note(msg: &Msg, caps: &TermCaps) {
    if reads_again(msg, caps) {
        read_again();
    }
}

/// Whether `msg` is followed by a read, under the capabilities `caps` held
/// before it.
fn reads_again(msg: &Msg, caps: &TermCaps) -> bool {
    match msg {
        Msg::FocusGained | Msg::Resized { .. } => caps.tmux.answered,
        // the read at launch can find the terminal before tmux has its
        // name, and nothing reads again while no picture draws
        Msg::CapsAnsweredLate(upgraded) => upgraded.tmux.answered && !caps.tmux.answered,
        _ => false,
    }
}

/// The timer the loop runs every pass: while pictures draw through tmux,
/// starts a read when one is due, and says how long until the sooner of
/// the next read and `settle`, the wait the pictures already owe.
pub(crate) fn poll(caps: &TermCaps, settle: Option<Duration>) -> Option<Duration> {
    let Some(reader) = READER.get() else {
        return settle;
    };
    let on = caps.kitty_graphics && caps.tmux.answered;
    let (start, left) = reader.reads.due(on, Instant::now());
    if start {
        read_again();
    }
    settle.into_iter().chain(left).min()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc;
    use view_core::model::{ClientName, TmuxClient};

    fn clients(name: ClientName) -> Option<TmuxClients> {
        let client = TmuxClient {
            name,
            foreground: true,
            underline: true,
        };
        Some(TmuxClients::read([client], false))
    }

    fn delivered(rx: &mpsc::Receiver<Msg>) -> Vec<Option<TmuxClients>> {
        rx.try_iter()
            .map(|msg| match msg {
                Msg::TmuxClients(clients) => clients,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_failed_read_is_delivered_and_takes_the_pictures_away() {
        let (tx, rx) = mpsc::sync_channel(4);
        let reads = Reads::default();
        assert!(reads.ask());
        reads.run(&|| None, &tx, Duration::ZERO);
        assert_eq!(delivered(&rx), [None]);
        assert!(!reads.running.load(Ordering::Acquire));
    }

    #[test]
    fn a_verdict_waits_for_room_in_a_full_channel() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(Msg::FocusGained).unwrap();
        let reads = Arc::new(Reads::default());
        assert!(reads.ask());
        let running = Arc::clone(&reads);
        let thread = std::thread::spawn(move || {
            running.run(&|| None, &tx, Duration::ZERO);
        });
        let deadline = view_test_support::host_deadline(Duration::from_secs(5));
        assert!(matches!(rx.recv_timeout(deadline), Ok(Msg::FocusGained)));
        assert!(matches!(
            rx.recv_timeout(deadline),
            Ok(Msg::TmuxClients(None))
        ));
        thread.join().unwrap();
    }

    #[test]
    fn a_read_asked_for_while_one_runs_is_taken_when_it_ends() {
        let (tx, rx) = mpsc::sync_channel(4);
        let reads = Reads::default();
        assert!(reads.ask());
        let taken = AtomicU32::new(0);
        let read = || {
            // the ask a focus report makes while this read runs
            if taken.fetch_add(1, Ordering::AcqRel) == 0 {
                assert!(!reads.ask());
            }
            clients(ClientName::Draws)
        };
        reads.run(&read, &tx, Duration::ZERO);
        assert_eq!(taken.load(Ordering::Acquire), 2);
        assert_eq!(delivered(&rx).len(), 2);
        assert!(reads.ask(), "nothing runs after the last read");
    }

    #[test]
    fn a_client_with_no_name_is_read_again_until_it_has_one() {
        let (tx, rx) = mpsc::sync_channel(4);
        let reads = Reads::default();
        let taken = AtomicU32::new(0);
        let read = || match taken.fetch_add(1, Ordering::AcqRel) {
            0 | 1 => clients(ClientName::Unnamed),
            _ => clients(ClientName::Draws),
        };
        assert!(reads.ask());
        reads.run(&read, &tx, Duration::ZERO);
        assert_eq!(taken.load(Ordering::Acquire), 3);
        assert_eq!(delivered(&rx), [clients(ClientName::Draws)]);
        // a name that never comes counts after the last retry
        let never = AtomicU32::new(0);
        let unnamed = || {
            never.fetch_add(1, Ordering::AcqRel);
            clients(ClientName::Unnamed)
        };
        assert!(reads.ask());
        reads.run(&unnamed, &tx, Duration::ZERO);
        assert_eq!(never.load(Ordering::Acquire), UNNAMED_READS);
        assert_eq!(delivered(&rx), [clients(ClientName::Unnamed)]);
    }

    #[test]
    fn a_graphics_answer_through_tmux_that_comes_after_launch_is_followed_by_a_read() {
        let unanswered = TermCaps::default();
        let answered = unanswered.with_tmux(true, false);
        assert!(reads_again(&Msg::CapsAnsweredLate(answered), &unanswered));
        assert!(
            !reads_again(&Msg::CapsAnsweredLate(answered), &answered),
            "an upgrade of something else read tmux again"
        );
        assert!(!reads_again(
            &Msg::CapsAnsweredLate(unanswered),
            &unanswered
        ));
        for msg in [
            Msg::FocusGained,
            Msg::Resized {
                width: 80,
                height: 24,
            },
        ] {
            assert!(reads_again(&msg, &answered), "{msg:?}");
            assert!(!reads_again(&msg, &unanswered), "{msg:?}");
        }
        assert!(!reads_again(&Msg::FocusLost, &answered));
    }

    #[test]
    fn the_timer_runs_only_while_pictures_draw_and_once_a_period() {
        let reads = Reads::default();
        let now = Instant::now();
        assert_eq!(reads.due(false, now), (false, None));
        assert_eq!(reads.due(true, now), (true, Some(REREAD)));
        *reads.started.lock().unwrap() = Some(now);
        let half = REREAD / 2;
        assert_eq!(reads.due(true, now + half), (false, Some(REREAD - half)));
        assert_eq!(reads.due(true, now + REREAD), (true, Some(REREAD)));
    }
}
