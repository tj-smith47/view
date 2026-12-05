//! Copies bound for the terminal inside tmux, carried on a thread of their
//! own so a paste behind them never waits on one.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use view_core::msg::{Msg, OSC52_MAX_PAYLOAD_BYTES};

use super::tmux::{self, Copied, Probed, Route, Tmux};
use crate::osc52::Osc52Job;

/// Where a copy bound for the terminal goes from the clipboard worker:
/// through tmux on the copier thread inside tmux, and to the loop as the
/// OSC 52 escape outside it.
///
/// The copier decides where copies go from tmux's answer about its version
/// and view's pane, asked once at launch (see [`tmux::route`]). Remembered
/// for the session are a tmux missing from `PATH`, one that takes no `-w`,
/// and a view running in a terminal other than its tmux pane. Any other
/// failure (a timeout, a failed exit, a server that went away) sends that
/// one copy as the escape, and the next copy tries tmux again. A copy too
/// large for the escape that tmux did not take raises
/// [`Msg::TerminalCopyLost`].
pub struct TerminalCopies {
    /// Where a copy goes outside tmux.
    escape: Option<Box<dyn Fn(Osc52Job) + Send>>,
    copier: Option<mpsc::Sender<(u64, Osc52Job)>>,
    thread: Option<JoinHandle<()>>,
    /// The tmux a paste reads, the copier's own copy of it.
    tmux: Option<Tmux>,
    /// The number of copies handed to the copier.
    queued: u64,
    state: Arc<State>,
}

/// What the copier publishes for the worker's paste.
struct State {
    /// [`THROUGH`] once copies go through tmux.
    route: AtomicU8,
    /// The number of the newest copy tmux holds as its newest buffer.
    held: AtomicU64,
    /// How far the copier has got, for a test to wait on.
    progress: (Mutex<Progress>, Condvar),
}

/// Whether tmux has been asked once, answered or not, and the number of the
/// last copy the copier finished with.
#[derive(Default)]
struct Progress {
    probed: bool,
    finished: u64,
}

const UNKNOWN: u8 = 0;
const THROUGH: u8 = 1;
const ESCAPE: u8 = 2;

impl TerminalCopies {
    /// Copies through `tmux` on a copier thread, falling back to `escape`,
    /// which hands a job to the loop's terminal writer, and telling `lost`
    /// the size of a copy neither took. Without `tmux` every copy goes to
    /// `escape`.
    pub(crate) fn new(
        tmux: Option<Tmux>,
        escape: impl Fn(Osc52Job) + Send + 'static,
        lost: impl Fn(usize) + Send + 'static,
    ) -> Self {
        let state = Arc::new(State {
            route: AtomicU8::new(UNKNOWN),
            held: AtomicU64::new(0),
            progress: (Mutex::new(Progress::default()), Condvar::new()),
        });
        let Some(tmux) = tmux else {
            return Self {
                escape: Some(Box::new(escape)),
                copier: None,
                thread: None,
                tmux: None,
                queued: 0,
                state,
            };
        };
        let (tx, rx) = mpsc::channel();
        let copier = Copier {
            tmux: tmux.clone(),
            escape: Box::new(escape),
            lost: Box::new(lost),
            state: Arc::clone(&state),
        };
        match view_proc::spawn_thread("view-clipboard-tmux", move || copier.run(&rx)) {
            Ok(thread) => Self {
                escape: None,
                copier: Some(tx),
                thread: Some(thread),
                tmux: Some(tmux),
                queued: 0,
                state,
            },
            Err(err) => {
                // the loop is told no copy goes through tmux and writes each
                // escape itself
                crate::vlog::log_with("clipboard", || {
                    format!("could not start the tmux copier: {err}")
                });
                Self {
                    escape: None,
                    copier: None,
                    thread: None,
                    tmux: None,
                    queued: 0,
                    state,
                }
            }
        }
    }

    /// The copies of this session: through tmux when `TMUX` was set at
    /// launch, and otherwise none, since the loop writes the escape itself.
    /// A copy tmux does not take goes on `osc52`, and the loop is woken
    /// through `loop_tx` to write it.
    pub(crate) fn for_this_session(
        osc52: mpsc::Sender<Osc52Job>,
        loop_tx: &crate::wake::LoopSender,
    ) -> Self {
        #[cfg(unix)]
        let waker = loop_tx.waker().cloned();
        let msgs = loop_tx.clone();
        let escape = move |job| {
            let _ = osc52.send(job);
            #[cfg(unix)]
            if let Some(waker) = &waker {
                waker.wake();
            }
        };
        let lost = move |bytes| {
            let _ = msgs.try_send(Msg::TerminalCopyLost(bytes));
        };
        Self::new(Tmux::inside(), escape, lost)
    }

    /// Whether the loop hands this worker its terminal copies, which it
    /// does while a tmux was found at launch and the copier runs.
    pub(crate) fn through_tmux(&self) -> bool {
        self.copier.is_some()
    }

    /// A handle a test waits on the copier through once this value has
    /// moved to the worker. `None` without a copier.
    #[cfg(test)]
    pub(crate) fn waiter(&self) -> Option<Waiter> {
        self.copier
            .as_ref()
            .map(|_| Waiter(Arc::clone(&self.state)))
    }

    /// Sends `job` on its way, never waiting on tmux.
    pub(crate) fn copy(&mut self, job: Osc52Job) {
        if let Some(copier) = &self.copier {
            self.queued += 1;
            if copier.send((self.queued, job)).is_err() {
                crate::vlog::log("clipboard", "the tmux copier is gone; a copy was dropped");
            }
        } else if let Some(escape) = &self.escape {
            escape(job);
        }
    }

    /// The tmux a paste reads, while copies go through it and its newest
    /// buffer is view's newest copy or newer. A copy still on its way, one
    /// tmux did not take and an empty one (tmux makes no buffer for it)
    /// leave the paste to the shadow register, which holds that copy.
    pub(crate) fn paste_source(&self) -> Option<&Tmux> {
        let through = self.state.route.load(Ordering::Acquire) == THROUGH;
        let newest = self.state.held.load(Ordering::Acquire) == self.queued;
        self.tmux.as_ref().filter(|_| through && newest)
    }
}

impl Drop for TerminalCopies {
    fn drop(&mut self) {
        self.copier = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The copier thread's half.
struct Copier {
    tmux: Tmux,
    escape: Box<dyn Fn(Osc52Job) + Send>,
    lost: Box<dyn Fn(usize) + Send>,
    state: Arc<State>,
}

impl Copier {
    fn run(self, jobs: &mpsc::Receiver<(u64, Osc52Job)>) {
        let mut route = self.probe();
        self.advance(|progress| progress.probed = true);
        while let Ok((number, job)) = jobs.recv() {
            let Some(text) = tmux::job_text(&job) else {
                (self.escape)(job);
                self.advance(|progress| progress.finished = number);
                continue;
            };
            if route.is_none() {
                route = self.probe();
            }
            let copied = match route {
                Some(Route::Through | Route::Untested) => self.tmux.copy(&text),
                Some(Route::Escape(_)) | None => Copied::Failed,
            };
            match copied {
                Copied::Taken => {
                    route = Some(Route::Through);
                    self.publish(route);
                    if !text.is_empty() {
                        self.state.held.store(number, Ordering::Release);
                    }
                    self.advance(|progress| progress.finished = number);
                    continue;
                }
                Copied::Refused => route = Some(Route::Escape(tmux::Why::OlderTmux)),
                Copied::NotFound => route = Some(Route::Escape(tmux::Why::NotFound)),
                Copied::Failed => {}
            }
            self.publish(route);
            self.fall_back(job, text.len());
            self.advance(|progress| progress.finished = number);
        }
    }

    fn advance(&self, step: impl FnOnce(&mut Progress)) {
        let (progress, changed) = &self.state.progress;
        if let Ok(mut progress) = progress.lock() {
            step(&mut progress);
            changed.notify_all();
        }
    }

    /// The route tmux's answer gives, published for the paste. `None` when
    /// tmux gave none.
    fn probe(&self) -> Option<Route> {
        let route = match self.tmux.probe() {
            Probed::Route(route) => Some(route),
            Probed::NoAnswer => None,
        };
        self.publish(route);
        route
    }

    fn publish(&self, route: Option<Route>) {
        let value = match route {
            Some(Route::Through) => THROUGH,
            Some(Route::Escape(_)) => ESCAPE,
            Some(Route::Untested) | None => UNKNOWN,
        };
        self.state.route.store(value, Ordering::Release);
    }

    /// Hands `job` to the escape, or tells `lost` its size when the escape
    /// is over the cap the loop would drop it at.
    fn fall_back(&self, job: Osc52Job, bytes: usize) {
        if job.payload_len() > OSC52_MAX_PAYLOAD_BYTES {
            (self.lost)(bytes);
        } else {
            (self.escape)(job);
        }
    }
}

/// What a test waits on the copier with.
#[cfg(test)]
pub(crate) struct Waiter(Arc<State>);

#[cfg(test)]
impl Waiter {
    /// Waits until `wanted` holds of the copier's progress: `probed` once
    /// tmux was asked, and `finished` the number of copies it is done with.
    fn until(&self, wanted: impl Fn(bool, u64) -> bool) {
        let (progress, changed) = &self.0.progress;
        let Ok(guard) = progress.lock() else {
            return;
        };
        let _ = changed.wait_timeout_while(
            guard,
            view_test_support::host_deadline(std::time::Duration::from_secs(10)),
            |progress| !wanted(progress.probed, progress.finished),
        );
    }

    /// Waits until tmux was asked once, answered or not.
    pub(crate) fn probed(&self) {
        self.until(|probed, _| probed);
    }

    /// Waits until the copier is done with the first `copies` copies.
    pub(crate) fn finished(&self, copies: u64) {
        self.until(|_, finished| finished >= copies);
    }
}
