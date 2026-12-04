//! The run's write queue and the writer that drains it down the pipe in
//! order. A mouse move still waiting at the back of the queue is replaced
//! by the next one, so a browser slow to read gets the latest pointer
//! position and the queue does not grow with every move.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write as _;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use super::{lock, Shared};

/// Commands waiting for the writer.
#[derive(Default)]
pub(super) struct Writes {
    queue: Mutex<Queue>,
    ready: Condvar,
}

#[derive(Default)]
struct Queue {
    /// Each command's bytes, and whether a later replaceable command may
    /// take its place while it waits.
    items: VecDeque<(Vec<u8>, bool)>,
    open: bool,
}

impl Writes {
    /// Starts taking commands: the writer is about to run.
    pub(super) fn open(&self) {
        lock(&self.queue).open = true;
    }

    /// Stops taking commands and lets the writer go, dropping what it has
    /// not sent.
    pub(super) fn close(&self) {
        let mut queue = lock(&self.queue);
        queue.open = false;
        queue.items.clear();
        self.ready.notify_all();
    }

    /// Queues `bytes`, answering whether they were taken. A `replaceable`
    /// command replaces the command at the back of the queue when that one
    /// is replaceable too; every other command keeps its place.
    pub(super) fn push(&self, bytes: Vec<u8>, replaceable: bool) -> bool {
        let mut queue = lock(&self.queue);
        if !queue.open {
            return false;
        }
        if replaceable && queue.items.back().is_some_and(|(_, waiting)| *waiting) {
            queue.items.pop_back();
        }
        queue.items.push_back((bytes, replaceable));
        self.ready.notify_one();
        true
    }

    /// The next command to send, waiting for one; `None` once closed.
    pub(super) fn next(&self) -> Option<Vec<u8>> {
        let mut queue = lock(&self.queue);
        loop {
            if !queue.open {
                return None;
            }
            if let Some((bytes, _)) = queue.items.pop_front() {
                return Some(bytes);
            }
            queue = self
                .ready
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Starts the writer, which sends every queued command down `pipe` until
/// the queue closes or the pipe does.
pub(super) fn spawn_writer(shared: &Arc<Shared>, mut pipe: File) -> std::io::Result<()> {
    let shared = Arc::clone(shared);
    view_proc::spawn_thread("view-browser-write", move || {
        while let Some(bytes) = shared.writes.next() {
            if pipe.write_all(&bytes).is_err() {
                return;
            }
        }
    })
    .map(drop)
}
