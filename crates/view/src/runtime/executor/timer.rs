//! The one thread that sends each scheduled message once its deadline
//! passes.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use view_core::msg::Msg;

use crate::runtime::spawn_or_log;
use crate::wake::LoopSender;

/// A message and the instant it is due.
type Due = (Instant, Msg);

/// The timer thread's queue, started on first use and again after the
/// thread has gone.
pub(super) struct Timer {
    queue: std::sync::Mutex<Option<mpsc::Sender<Due>>>,
    /// Starts the thread, answering whether it started.
    start: fn(Box<dyn FnOnce() + Send>) -> bool,
    /// Whether a refused start has been reported.
    refused: std::sync::atomic::AtomicBool,
}

impl Default for Timer {
    fn default() -> Self {
        Self {
            queue: std::sync::Mutex::default(),
            start: |run| spawn_or_log("timer", run),
            refused: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl Timer {
    /// A timer whose thread never starts, as on a host out of threads.
    #[cfg(test)]
    pub(super) fn refusing() -> Self {
        Self {
            queue: std::sync::Mutex::default(),
            start: |_| false,
            refused: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// True on the first call after a refused start, so the refusal is
    /// reported once.
    pub(super) fn first_refusal(&self) -> bool {
        !self
            .refused
            .swap(true, std::sync::atomic::Ordering::Relaxed)
    }

    /// Sends `msg` on `out` once `after` has passed. Hands `msg` back when
    /// the thread could not be started.
    pub(super) fn schedule(&self, out: &LoopSender, after: Duration, msg: Msg) -> Result<(), Msg> {
        let due = (Instant::now() + after, msg);
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let due = match queue.as_ref() {
            Some(timer) => match timer.send(due) {
                Ok(()) => return Ok(()),
                Err(gone) => gone.0,
            },
            None => due,
        };
        let (tx, rx) = mpsc::channel::<Due>();
        let out = out.clone();
        *queue = None;
        if !(self.start)(Box::new(move || run(&rx, &out))) {
            return Err(due.1);
        }
        if let Err(gone) = tx.send(due) {
            return Err((gone.0).1);
        }
        *queue = Some(tx);
        Ok(())
    }
}

/// Sends each message off `rx` to `out` at its deadline, earliest first and
/// in arming order on a tie. Once `rx` closes it sends what is still
/// pending, each at its own deadline, and ends.
fn run(rx: &mpsc::Receiver<Due>, out: &LoopSender) {
    let mut pending: Vec<Due> = Vec::new();
    let mut open = true;
    loop {
        pending.sort_by_key(|(at, _)| *at);
        let now = Instant::now();
        let ready = pending.partition_point(|(at, _)| *at <= now);
        for (_, msg) in pending.drain(..ready) {
            let _ = out.send(msg);
        }
        let wait = pending
            .first()
            .map(|(at, _)| at.saturating_duration_since(Instant::now()));
        if !open {
            match wait {
                Some(wait) => std::thread::sleep(wait),
                None => return,
            }
            continue;
        }
        let next = match wait {
            Some(wait) => rx.recv_timeout(wait),
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match next {
            Ok(due) => pending.push(due),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => open = false,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn ticket(id: u64) -> Msg {
        Msg::TreeHoverDue { generation: id }
    }

    fn id(msg: Msg) -> u64 {
        match msg {
            Msg::TreeHoverDue { generation } => generation,
            other => panic!("expected a ticket, got {other:?}"),
        }
    }

    /// Deadlines armed out of order arrive in deadline order, all off one
    /// thread, and those still pending when the timer is dropped arrive.
    #[test]
    fn one_thread_sends_every_deadline_in_order() {
        let _watchdog = view_test_support::watchdog();
        let (tx, rx) = mpsc::sync_channel(8);
        let out = LoopSender::new(tx);
        let timer = Timer::default();
        let ms = Duration::from_millis;
        assert!(timer.schedule(&out, ms(60), ticket(3)).is_ok());
        assert!(timer.schedule(&out, ms(20), ticket(1)).is_ok());
        assert!(timer.schedule(&out, ms(40), ticket(2)).is_ok());
        assert!(timer.schedule(&out, ms(40), ticket(4)).is_ok());
        drop(timer);
        let deadline = view_test_support::host_deadline(Duration::from_secs(5));
        let got: Vec<u64> = (0..4)
            .map(|_| id(rx.recv_timeout(deadline).expect("a deadline never arrived")))
            .collect();
        assert_eq!(got, [1, 2, 4, 3]);
    }

    /// A nearer deadline armed while a later one is waiting arrives first,
    /// without waiting out the later one.
    #[test]
    fn a_nearer_deadline_armed_later_is_sent_first() {
        let _watchdog = view_test_support::watchdog();
        let (tx, rx) = mpsc::sync_channel(8);
        let out = LoopSender::new(tx);
        let timer = Timer::default();
        assert!(timer
            .schedule(&out, Duration::from_secs(30), ticket(9))
            .is_ok());
        assert!(timer
            .schedule(&out, Duration::from_millis(10), ticket(1))
            .is_ok());
        let deadline = view_test_support::host_deadline(Duration::from_secs(5));
        assert_eq!(id(rx.recv_timeout(deadline).expect("never arrived")), 1);
    }
}
