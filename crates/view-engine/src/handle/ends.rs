//! How the connection ends when the reader or writer thread ends, however
//! it ends: the stream closing, a broken pipe, a panic, or a host that
//! refused the thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, PoisonError};

use super::{EngineError, Pending, Waiter};
use crate::damage::PumpShared;

/// Fails every waiter when the writer thread ends, however it ends: a
/// broken pipe, its queue closing, a panic, or a host that refused the
/// thread.
pub(super) struct WriterEnd(pub(super) Pending, pub(super) Arc<Condvar>);

impl Drop for WriterEnd {
    fn drop(&mut self) {
        close_and_drain(&self.0, &self.1);
    }
}

/// The reader thread's end, run when it drops so a panic in the reader, or
/// a host that refused the thread, ends the connection the way the stream
/// ending does: what the reader found is published, the loop is told the
/// engine stopped, and every waiter fails.
pub(super) struct ReaderEnd {
    pub(super) pending: Pending,
    pub(super) settled: Arc<Condvar>,
    pub(super) done: Arc<AtomicBool>,
    pub(super) pump: Option<Arc<PumpShared>>,
    pub(super) reason: Option<String>,
}

impl Drop for ReaderEnd {
    fn drop(&mut self) {
        // published before the stop is routed and before the drain below:
        // every finding the reader had to make is made by here, and the
        // route is a blocking send whose channel a stalled loop can leave
        // full -- a waiter held behind that would be waiting on the loop
        // rather than on the reader
        publish_reader_done(&self.pending, &self.settled, &self.done);
        if let Some(pump) = &self.pump {
            // blocking send: a dropped EngineStopped is unrecoverable, not
            // merely best-effort (see damage.rs module docs' bounded
            // channel contract)
            pump.route_engine_stopped(self.reason.take());
        }
        let why = if std::thread::panicking() {
            "it panicked"
        } else {
            "the stream ended"
        };
        crate::diagnose(|| format!("closed by the reader: {why}"));
        close_and_drain(&self.pending, &self.settled);
    }
}

/// Publishes that the reader thread is done with the stream and wakes
/// everyone waiting on that fact.
///
/// The flag is stored under the same lock a waiter holds while it tests
/// the predicate, so a waiter that has just found it unset is either still
/// inside that critical section -- and so has not begun waiting yet -- or
/// already parked on the condvar and reached by the notification below. A
/// store outside the lock can land between those two moments, and the
/// waiter then sleeps out its whole timeout on a condition that already
/// holds.
fn publish_reader_done(pending: &Pending, settled: &Condvar, done: &AtomicBool) {
    let guard = pending.lock().unwrap_or_else(PoisonError::into_inner);
    done.store(true, Ordering::Release);
    drop(guard);
    settled.notify_all();
}

/// Marks the connection closed and drains every pending waiter with
/// [`EngineError::Closed`] in one critical section, so a `send_request`
/// racing this call either lands before that section (and gets drained
/// here) or observes `closed == true` and never inserts at all. An
/// `HlProbe` waiter has nothing to send a `Closed` error to (nothing is
/// blocked on it), so it is dropped silently -- its `Msg::HlProbeReply`
/// simply never arrives, which `update()` already treats identically to any
/// other reply that never lands (the pre-probe fallback in
/// `Theme::from_hl`).
fn close_and_drain(pending: &Pending, settled: &Condvar) {
    let mut p = pending.lock().unwrap_or_else(PoisonError::into_inner);
    let doomed: Vec<Waiter> = p.waiters.drain().map(|(_, waiter)| waiter).collect();
    // flipped between taking the waiters out of the map and failing them,
    // with a release paired against [`EngineHandle::is_closed`]'s acquire,
    // so both readings of the flag hold: nothing is left waiting on a reply
    // once an observer can see `true`, and a caller handed `Closed` can
    // never look at the flag and be told the connection is fine. Ordering
    // the two the other way round makes one of those false whichever way it
    // is written, and both are load-bearing -- the first for an observer
    // deciding the connection is gone, the second for the test that pins
    // it. Still one critical section, so the insert-versus-drain race the
    // shared lock exists to close is unaffected.
    p.closed.store(true, Ordering::Release);
    for waiter in doomed {
        if let Waiter::Reply(tx) = waiter {
            let _ = tx.send(Err(EngineError::Closed));
        }
    }
    drop(p);
    settled.notify_all();
}
