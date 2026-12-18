//! Carrying out one [`Effect`] against the engine connection: the
//! [`Executor`] the loop hands every effect to, and the [`Flow`] its answer
//! is read as.
//!
//! Split out of [`super`] whole: the loop (`run`, `dispatch`, the wait and
//! its wakeups) and the effect table are two concerns of one size each, and
//! the table is the half that grows with every new effect.

use super::spawn_or_log;
use crate::engine_ops::EngineOps;
use crate::osc52::Osc52Job;
use std::sync::mpsc;
use view_core::msg::{Effect, Msg, RpcCall};
use view_engine::handle::EngineError;
use view_engine::nvim_api::BufWriteOutcome;

mod timer;

/// What the runtime loop does after one effect crosses [`Executor::run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Keep processing the current effect batch.
    Continue,
    /// Quit with the given exit code; the caller returns immediately.
    Quit(i32),
    /// An engine write failed: the engine connection is gone, not the UI.
    /// The caller resolves the real exit status and decides between the two
    /// things that can mean -- an engine told to stop ends the session with
    /// its own status, an engine nobody asked to stop is handed to
    /// supervision (see [`crate::recovery::step`]).
    EngineLost,
    /// The user asked the supervision modal to restart the engine. Distinct
    /// from [`EngineLost`](Self::EngineLost) because the two arrive for
    /// opposite reasons -- one is the connection failing, the other is a
    /// deliberate choice made about a connection that may still be open --
    /// and the recovery each is owed differs accordingly.
    RestartEngine,
}

/// One purpose's picture decodes: the generation of its latest request,
/// and the queue of the one thread that decodes them.
#[derive(Default)]
struct ImageSlot {
    latest: std::sync::Arc<std::sync::atomic::AtomicU64>,
    queue: std::sync::Mutex<Option<mpsc::Sender<(u64, std::path::PathBuf)>>>,
}

/// Held by the running picture decode, whatever its purpose, so the
/// process holds one decode's memory at a time.
static DECODING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held by a test that runs picture decodes, since [`DECODING`] is the
/// process's and a test that counts waits on it sees every other one.
#[cfg(test)]
pub(super) static DECODE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The hooks a picture decode runs: `pace` before each of its cancel
/// checks, `waited` when it finds another purpose's decode running.
struct DecodeHooks<P, W> {
    pace: P,
    waited: W,
}

/// Decodes each request off `requests` for `purpose`, newest first, until
/// the executor that feeds it is gone, answering from `cache` a picture
/// whose file is unchanged since it was decoded.
///
/// A newer request of the same purpose stops the running decode at its next
/// cancel check. A request of another purpose waits on [`DECODING`].
fn decode_pictures(
    requests: &mpsc::Receiver<(u64, std::path::PathBuf)>,
    latest: &std::sync::atomic::AtomicU64,
    purpose: view_core::msg::ImageUse,
    cache: &std::sync::Mutex<view_native::image::PictureCache>,
    tx: &crate::wake::LoopSender,
    hooks: &DecodeHooks<impl Fn(), impl Fn()>,
) {
    use std::sync::atomic::Ordering;
    while let Ok(mut request) = requests.recv() {
        while let Ok(newer) = requests.try_recv() {
            request = newer;
        }
        let (generation, path) = request;
        let superseded = || latest.load(Ordering::Relaxed) != generation;
        if superseded() {
            continue;
        }
        let exclusive = || match DECODING.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                (hooks.waited)();
                DECODING
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            }
        };
        let image = view_native::image::decode_cached(&path, cache, exclusive, || {
            (hooks.pace)();
            superseded()
        });
        if superseded() {
            continue;
        }
        let _ = tx.send(Msg::ImageDecoded {
            generation,
            purpose,
            image: image.map_err(|e| e.to_string()),
        });
    }
}

/// Carries out [`Effect`]s against an [`EngineOps`] connection. Never
/// blocks: every `Effect::Rpc` maps onto a fire-and-forget notify call, and
/// `run` performs zero `request` calls of its own (startup owns the only
/// requests the process makes).
pub struct Executor<E: EngineOps> {
    ops: E,
    /// The clipboard worker's job channel (`crate::clipboard::spawn`), or
    /// `None` when no worker is wired -- every test `Executor` built via
    /// plain `new`, and the only state a `ClipboardRead`/`ClipboardWrite`
    /// effect has to check before it must degrade to a direct reply rather
    /// than silently drop the token (see `run`'s match arms below and
    /// `EngineRequest`'s one-reply-per-token contract).
    clipboard: Option<mpsc::Sender<crate::clipboard::ClipboardJob>>,
    /// Which engine this executor's connection is, as
    /// [`crate::clipboard::ReplyRoute::epoch`] counts them. Stamped onto
    /// every clipboard job this executor queues, so a job outstanding when
    /// the engine is replaced is recognisable as belonging to the dead
    /// connection -- a restart builds a new executor from the stepped
    /// epoch, and the jobs the old one left in the channel keep the old
    /// number. Read here rather than at reply time because the worker
    /// cannot tell those two apart once they are in the same queue.
    reply_epoch: u64,
    /// The terminal's OSC52 job channel, drained synchronously by `run`'s
    /// loop on the thread that owns `Term` (see `Effect::Osc52Copy`'s doc
    /// for why this cannot be a write from the clipboard worker thread).
    osc52: Option<mpsc::Sender<Osc52Job>>,
    /// Whether a copy bound for the terminal goes to the clipboard worker,
    /// which copies through tmux, in place of the escape `osc52` carries
    /// (see [`crate::clipboard::TerminalCopies`]).
    tmux_copies: bool,
    /// The loop's own message channel, handed to the timer thread every
    /// scheduled message such as `Effect::ScheduleToastExpiry` waits on (see
    /// `run`'s match arm below). `None` degrades a scheduled expiry to a silent no-op --
    /// the toast then simply outlives its intended timeout instead of the
    /// executor panicking or blocking, matching every other unwired-channel
    /// degrade in this type. A [`crate::wake::LoopSender`] rather than a
    /// bare `SyncSender`: the unix loop sleeps in an fd poll a bare send
    /// cannot interrupt, so every producer here must carry the wake signal
    /// with it.
    pub(super) toast_timer: Option<crate::wake::LoopSender>,
    /// The matcher worker's query channel (`view_native::picker::matcher::spawn`),
    /// or `None` when no worker is wired -- every test `Executor` built via
    /// plain `new`. `PickerQuery` carries no `ReplyToken` (see that
    /// effect's own doc), so an unwired channel degrades to a silent no-op
    /// the same way `Osc52Copy`/`ScheduleToastExpiry` do below, not the
    /// must-answer-the-token shape `ClipboardRead`/`Write` need.
    picker: Option<mpsc::Sender<view_native::picker::matcher::WorkerRequest>>,
    /// The still-running tree scan's cancel flag, if any -- the executor's
    /// only handle on the worker thread `Effect::TreeScan` spawned, since
    /// `view_native::tree::fs::scan` is one blocking call with no generation
    /// check of its own along the way (see that function's own doc).
    /// `Effect::TreeScan` flips whatever was here before storing its own
    /// fresh flag (a superseding scan cancels the one it replaces, exactly
    /// like `TreeState::request_rescan` already discards a superseded
    /// generation on the `update()` side), and `Effect::TreeClose` flips it
    /// and clears the slot. A `Mutex` rather than a plain field because
    /// `run` takes `&self`: every other piece of executor state that a
    /// worker thread reads back is either `Clone`d out to the thread
    /// (`toast_timer`) or, like this one, mutated from behind `&self` by
    /// more than one effect over the executor's lifetime.
    tree_scan_cancel: std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    /// The generation of the latest preview request, stored by both the RPC
    /// arm and the disk-fallback arm. A fallback read whose own generation
    /// no longer matches stops, so a selection moving deep through a large
    /// unopened file leaves one scan running.
    preview_latest: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Run by a fallback read immediately before each check of
    /// `preview_latest`, so a test can hold the read there. Test builds
    /// only: a release read passes `|| {}`, which compiles to nothing.
    #[cfg(test)]
    preview_pace: std::sync::Arc<dyn Fn() + Send + Sync>,
    /// The picture decodes for the viewer, the picker preview and the tree
    /// hover, each its own.
    viewer_image: std::sync::Arc<ImageSlot>,
    picker_image: std::sync::Arc<ImageSlot>,
    hover_image: std::sync::Arc<ImageSlot>,
    /// The pictures the decode workers answer again without decoding,
    /// shared by every purpose.
    pictures: std::sync::Arc<std::sync::Mutex<view_native::image::PictureCache>>,
    /// The thread every [`Self::one_shot`] message waits on.
    timer: timer::Timer,
    /// Run by a picture decode before each of its cancel checks, so a test
    /// can hold it there. Test builds only.
    #[cfg(test)]
    image_pace: std::sync::Arc<dyn Fn() + Send + Sync>,
    /// Run by a picture decode that finds another purpose's decode running,
    /// before it waits. Test builds only.
    #[cfg(test)]
    image_waited: std::sync::Arc<dyn Fn() + Send + Sync>,
    /// The project's agent session worker, or `None` when `[ai]` is
    /// disabled -- the one degrade in this type that is never reachable in
    /// practice rather than merely untested: `update()`'s own
    /// `Msg::FeatureInvoke` gate refuses to ever produce an `Effect::AiTo`
    /// while `model.ai_enabled` is false (see `notice_ai_disabled`), so no
    /// command can arrive here with nothing wired to take it.
    ai: Option<crate::ai_worker::AiWorker>,
    /// The messages this type answers an effect with itself, parked when
    /// the loop's channel cannot take one (see
    /// [`LoopMsgOutbox`](crate::loop_msgs::LoopMsgOutbox)).
    loop_msgs: crate::loop_msgs::LoopMsgOutbox,
    /// The context worker's job channel
    /// (`crate::ai_context_worker::spawn`), or `None` when no worker is
    /// wired -- every test `Executor` built via plain `new`.
    /// `Effect::AiSubmitTo` carries no reply token (assembly happens
    /// entirely off this thread; the worker calls straight into `ai` once
    /// it has read a snapshot), so an unwired channel degrades to a silent
    /// no-op the same way `PickerQuery` does, not the must-answer-the-token
    /// shape `ClipboardRead`/`Write` need.
    ai_context: Option<mpsc::Sender<crate::ai_context_worker::AiContextJob>>,
    /// The loop's terminal-loan channel, drained on the thread that owns
    /// `Term`. `None` drops a loan, which leaves the terminal where it is.
    loans: Option<mpsc::Sender<view_core::msg::TerminalLoan>>,
    /// The media tile's player. The session's slot belongs to the process,
    /// so a run outlives the executor an engine restart replaces.
    player: &'static crate::media::pane::PlayerSlot,
}

/// Where the media tile's player sends what it says, from its worker. A
/// message that finds the loop's channel full is not taken, and the player
/// offers it again, since waiting for room here could hold up a stop the
/// loop thread is making. With no channel wired, or the loop gone, there is
/// no one to tell, and the message counts as taken.
fn media_sink(tx: Option<crate::wake::LoopSender>) -> crate::media::pane::Sink {
    Box::new(move |msg| {
        let Some(tx) = &tx else {
            return true;
        };
        !matches!(tx.try_send(msg), Err(mpsc::TrySendError::Full(_)))
    })
}

/// What the user is told when the confirming second look at `path`
/// (`Effect::ReprobeExternalWrite`) could not be scheduled at all.
///
/// Written for that user rather than for a log, and routed through
/// `Msg::ExternalWatchDegraded` because the consequence is that message's
/// own subject: a removal whose confirmation never runs is never announced,
/// so detection is quietly not covering what `docs/ai.md` says it covers.
pub(super) fn reprobe_unscheduled(path: &std::path::Path) -> String {
    format!(
        "{} could not be re-checked after it stopped being readable",
        path.display()
    )
}

impl<E: EngineOps> Executor<E> {
    /// Wraps `ops` for the runtime loop to drive, with neither the
    /// clipboard worker nor the OSC52 terminal channel wired: every
    /// existing call site stays source-compatible, and a bare `Executor`
    /// (every test today) still answers a clipboard effect safely (see
    /// `run`'s match arms) rather than needing every one of them updated to
    /// wire a channel it does not otherwise exercise.
    pub fn new(ops: E) -> Self {
        Self {
            ops,
            clipboard: None,
            reply_epoch: 0,
            osc52: None,
            tmux_copies: false,
            toast_timer: None,
            picker: None,
            tree_scan_cancel: std::sync::Mutex::new(None),
            preview_latest: std::sync::Arc::default(),
            #[cfg(test)]
            preview_pace: std::sync::Arc::new(|| {}),
            viewer_image: std::sync::Arc::default(),
            picker_image: std::sync::Arc::default(),
            hover_image: std::sync::Arc::default(),
            pictures: std::sync::Arc::default(),
            timer: timer::Timer::default(),
            #[cfg(test)]
            image_pace: std::sync::Arc::new(|| {}),
            #[cfg(test)]
            image_waited: std::sync::Arc::new(|| {}),
            loop_msgs: crate::loop_msgs::LoopMsgOutbox::default(),
            ai: None,
            ai_context: None,
            loans: None,
            player: crate::media::pane::PlayerSlot::process(),
        }
    }

    /// Whether a tree scan's cancel flag is still installed, which
    /// `Effect::TreeClose` clears.
    #[cfg(test)]
    pub(crate) fn holds_tree_scan(&self) -> bool {
        self.tree_scan_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// [`LoopMsgOutbox::route`](crate::loop_msgs::LoopMsgOutbox::route) for
    /// this executor's own outbox and loop channel.
    pub(super) fn route_loop_msg(&self, msg: Msg) {
        self.loop_msgs.route(self.toast_timer.as_ref(), msg);
    }

    /// [`LoopMsgOutbox::flush`](crate::loop_msgs::LoopMsgOutbox::flush) for
    /// this executor's own outbox and loop channel.
    pub(crate) fn flush_loop_msgs(&self) {
        self.loop_msgs.flush(self.toast_timer.as_ref());
    }

    /// Sends `msg` to the loop's own channel after `after`, from the one
    /// timer thread every scheduled message shares. The loop has no clock
    /// of its own, so that thread is what wakes an idle editor. Answers
    /// whether the timer was armed: false when no channel is wired or the
    /// thread was refused, and then `msg` never comes.
    fn one_shot(&self, after: std::time::Duration, msg: Msg) -> bool {
        self.arm_timer(after, msg).unwrap_or(false)
    }

    /// [`Self::one_shot`] for a bound that stands in for an engine answer
    /// that may never come: where the thread is refused, `msg` goes to the
    /// loop at once, so the hold it bounds still ends.
    fn bound(&self, after: std::time::Duration, msg: Msg) {
        if let Err(msg) = self.arm_timer(after, msg) {
            self.route_loop_msg(msg);
        }
    }

    /// [`Self::one_shot`] for an arm with a degrade of its own: hands `msg`
    /// back where the thread is refused, and answers false with no channel
    /// wired. The first refusal tells the user, since every timed thing
    /// after it is lost too.
    fn arm_timer(&self, after: std::time::Duration, msg: Msg) -> Result<bool, Msg> {
        let Some(tx) = &self.toast_timer else {
            return Ok(false);
        };
        let armed = self.timer.schedule(tx, after, msg);
        if armed.is_err() && self.timer.first_refusal() {
            self.route_loop_msg(Msg::TimerUnavailable);
        }
        armed.map(|()| true)
    }

    /// Wires the clipboard worker's job channel; `ClipboardRead`/
    /// `ClipboardWrite` effects forward to it instead of self-answering.
    #[must_use]
    pub fn with_clipboard(mut self, tx: mpsc::Sender<crate::clipboard::ClipboardJob>) -> Self {
        self.clipboard = Some(tx);
        self
    }

    /// Stamps every clipboard job this executor queues as belonging to
    /// engine `epoch` (see [`crate::clipboard::ReplyRoute::epoch`]).
    #[must_use]
    pub fn with_reply_epoch(mut self, epoch: u64) -> Self {
        self.reply_epoch = epoch;
        self
    }

    /// Wires the terminal's OSC52 job channel; `Osc52Copy` effects forward
    /// to it instead of silently no-oping.
    #[must_use]
    pub fn with_osc52(mut self, tx: mpsc::Sender<Osc52Job>) -> Self {
        self.osc52 = Some(tx);
        self
    }

    /// Hands every copy bound for the terminal to the clipboard worker when
    /// `through_tmux`, as [`crate::clipboard::TerminalCopies::through_tmux`]
    /// answers.
    #[must_use]
    pub fn with_tmux_copies(mut self, through_tmux: bool) -> Self {
        self.tmux_copies = through_tmux;
        self
    }

    /// Wires the loop's own message channel; `ScheduleToastExpiry` effects
    /// arm the timer thread against it instead of silently no-oping.
    #[must_use]
    pub fn with_toast_timer(mut self, tx: crate::wake::LoopSender) -> Self {
        self.toast_timer = Some(tx);
        self
    }

    /// Holds every fallback read on `pace` ahead of its cancel checks.
    #[cfg(test)]
    #[must_use]
    pub fn with_preview_pace(mut self, pace: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        self.preview_pace = pace;
        self
    }

    /// Holds every picture decode on `pace` ahead of its cancel checks.
    #[cfg(test)]
    #[must_use]
    pub fn with_image_pace(mut self, pace: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        self.image_pace = pace;
        self
    }

    /// Runs `waited` whenever a picture decode waits on another purpose's.
    #[cfg(test)]
    #[must_use]
    pub fn with_image_waited(mut self, waited: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        self.image_waited = waited;
        self
    }

    /// Wires the matcher worker's query channel; `PickerQuery`/`PickerClose`
    /// effects forward to it instead of silently no-oping.
    #[must_use]
    pub fn with_picker(
        mut self,
        tx: mpsc::Sender<view_native::picker::matcher::WorkerRequest>,
    ) -> Self {
        self.picker = Some(tx);
        self
    }

    /// Wires the agent session worker; `Effect::AiTo` forwards to it instead
    /// of silently no-oping.
    #[must_use]
    pub(crate) fn with_ai(mut self, worker: crate::ai_worker::AiWorker) -> Self {
        self.ai = Some(worker);
        self
    }

    /// Wires the context worker's job channel; `AiSubmitTo` effects
    /// forward to it instead of silently no-oping.
    #[must_use]
    pub(crate) fn with_ai_context(
        mut self,
        tx: mpsc::Sender<crate::ai_context_worker::AiContextJob>,
    ) -> Self {
        self.ai_context = Some(tx);
        self
    }

    /// Wires the loop's terminal-loan channel; `LendTerminal` effects
    /// forward to it, and are dropped while it is unwired.
    #[must_use]
    pub(crate) fn with_loans(mut self, tx: mpsc::Sender<view_core::msg::TerminalLoan>) -> Self {
        self.loans = Some(tx);
        self
    }

    /// Plays the media tile through `player`, in place of the session's.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_player(mut self, player: &'static crate::media::pane::PlayerSlot) -> Self {
        self.player = player;
        self
    }

    /// Unwraps back to the owned `ops`, so a test can inspect what a fake
    /// recorded after driving `Executor` through a call it does not
    /// otherwise expose a getter for.
    #[cfg(test)]
    pub(crate) fn into_ops(self) -> E {
        self.ops
    }

    /// The worker `Effect::AiTo` forwards to, if wired -- exposed only so a
    /// test can confirm restart survival's identity (see
    /// `crate::ai_worker::AiWorker::is_same_worker_as`'s own doc);
    /// `Effect::AiTo`'s own arm never needs a getter, only `dispatch_to`.
    #[cfg(all(test, unix))]
    pub(crate) fn ai_worker(&self) -> Option<&crate::ai_worker::AiWorker> {
        self.ai.as_ref()
    }

    /// Queues `job` on the wired context worker's one channel -- the single
    /// FIFO both `Effect::AiTo` and `Effect::AiSubmitTo` funnel through
    /// (see [`crate::ai_context_worker::AiContextJob`]'s own doc for why a
    /// shared queue, not two, is what makes a `Cancel` overtaking its own
    /// `Submit` unrepresentable). `mpsc::Sender::send` never blocks the loop
    /// thread here: the channel behind `ai_context` is unbounded (built with
    /// plain `mpsc::channel()`, never a `sync_channel`), so this call
    /// returns as soon as the job is enqueued, with none of the worker's own
    /// (possibly slow) context reads ever running on this thread.
    ///
    /// A send that fails -- `ai_context` unwired, or the worker thread
    /// already gone -- degrades through the same `AiEvent::SessionCrashed`
    /// local-error path a genuine session crash reports through, tagged with
    /// the job's agent and injected via `toast_timer`'s non-blocking
    /// `try_send`: the same "recurse a synthesized `Msg` back through the
    /// loop" shape `Effect::AiTrustSet`'s own degrade in `dispatch` uses,
    /// just reachable from inside `run` itself since `try_send` (unlike a
    /// blocking send) needs no `&mut Model` to stay non-blocking. `update()`'s
    /// existing `SessionCrashed` arm is what actually clears
    /// `panel.turn_in_flight` on this path -- see that arm in
    /// `view-core/src/update/ai.rs`. With no `toast_timer` wired either (a
    /// bare test `Executor`, never a real one -- see `LoopChannels::executor`,
    /// which wires `toast_timer` unconditionally ahead of `ai`/`ai_context`),
    /// this is a silent no-op, the same degrade every other unwired-channel
    /// effect in this type falls back to.
    fn queue_ai_job(&self, job: crate::ai_context_worker::AiContextJob) {
        let agent = job.agent();
        let queued = self
            .ai_context
            .as_ref()
            .is_some_and(|tx| tx.send(job).is_ok());
        if !queued {
            if let Some(toast_timer) = &self.toast_timer {
                let _ = toast_timer.try_send(Msg::AiFrom {
                    agent,
                    event: view_core::native::ai_event::AiEvent::SessionCrashed {
                        message: "no AI worker wired for this command".to_string(),
                    },
                });
            }
        }
    }

    /// Queues one clipboard job on the worker, or discharges the job's own
    /// obligation inline when no worker takes it (see
    /// [`crate::clipboard::dispatch`]).
    fn hand_to_clipboard(&self, kind: crate::clipboard::ClipboardJobKind) -> Flow {
        crate::clipboard::dispatch(self.clipboard.as_ref(), &self.ops, self.reply_epoch, kind);
        Flow::Continue
    }

    /// Sends a copy bound for the terminal on its way: to the clipboard
    /// worker inside tmux, and to the loop's escape writer otherwise or when
    /// no worker takes it.
    fn to_terminal(&self, job: Osc52Job) -> Flow {
        use crate::clipboard::{ClipboardJob, ClipboardJobKind};
        let job = match (&self.clipboard, self.tmux_copies) {
            (Some(tx), true) => {
                let queued = tx.send(ClipboardJob {
                    epoch: self.reply_epoch,
                    kind: ClipboardJobKind::Terminal(job),
                });
                match queued {
                    Ok(()) => return Flow::Continue,
                    Err(mpsc::SendError(ClipboardJob {
                        kind: ClipboardJobKind::Terminal(job),
                        ..
                    })) => job,
                    Err(_) => return Flow::Continue,
                }
            }
            _ => job,
        };
        if let Some(tx) = &self.osc52 {
            let _ = tx.send(job);
        }
        Flow::Continue
    }

    /// Carries out one effect, infallibly by signature: an engine-write
    /// failure never becomes an `Err` that would abort the UI, since the
    /// `Flow::EngineLost` -> `Msg::EngineDown` path exists precisely to
    /// resolve that case through the same loop that handles a clean exit.
    #[must_use]
    pub fn run(&self, eff: Effect) -> Flow {
        match eff {
            Effect::Rpc(call) => {
                let result = match call {
                    RpcCall::Input { notation } => self.ops.input(&notation),
                    RpcCall::TryResize { width, height } => self.ops.try_resize(width, height),
                    RpcCall::TryResizeGrid {
                        grid,
                        width,
                        height,
                    } => self.ops.try_resize_grid(grid.0, width, height),
                    RpcCall::Paste { text } => self.ops.paste(&text),
                    RpcCall::InputMouse {
                        button,
                        action,
                        modifier,
                        grid,
                        row,
                        col,
                    } => self
                        .ops
                        .input_mouse(&button, &action, &modifier, grid.0, row, col),
                    RpcCall::HoldOption { name, value } => self.ops.hold_option(&name, &value),
                    RpcCall::ReleaseOption { name } => self.ops.release_option(&name),
                    RpcCall::HoldWindowOption { name, value } => {
                        self.ops.hold_window_option(&name, &value)
                    }
                    RpcCall::HoldNotify => self.ops.hold_notify(),
                    RpcCall::Notify { text } => self.ops.raise_notice(&text),
                    RpcCall::Takeover { steps } => self.ops.takeover(&steps),
                    RpcCall::GetDefaultHl { generation } => self.ops.probe_default_hl(generation),
                    RpcCall::GetAccentHl { generation } => self.ops.probe_accent_hl(generation),
                    RpcCall::ProbeSwapRecovery { generation } => {
                        self.ops.probe_swap_recovery(generation)
                    }
                    RpcCall::Redraw => self.ops.redraw(),
                    RpcCall::Detach => self.ops.detach(),
                    RpcCall::Colorscheme { name } => self.ops.colorscheme(&name),
                    RpcCall::ClaimStdoutTty => self.ops.claim_stdout_tty(),
                    RpcCall::RegisterMappings { specs, channel_id } => {
                        self.ops.register_mappings(&specs, channel_id)
                    }
                    RpcCall::RegisterBridge { channel_id } => self.ops.register_bridge(channel_id),
                    RpcCall::RegisterOpenHandoff { image, media } => {
                        self.ops.register_open_handoff(image, media)
                    }
                    RpcCall::RestoreLineReport { armed } => self.ops.restore_line_report(armed),
                    RpcCall::RegisterClipboard { channel_id } => {
                        self.ops.register_clipboard(channel_id)
                    }
                    RpcCall::ListBuffers { generation } => self.ops.list_buffers(generation),
                    RpcCall::FlushReplay { generation, settle } => {
                        self.ops.flush_replay(generation, settle)
                    }
                    RpcCall::ReplayBlocking { generation } => self.ops.replay_blocking(generation),
                    RpcCall::OpenNativeWindow {
                        surface,
                        split,
                        size,
                        generation,
                        enter,
                    } => self
                        .ops
                        .open_native_window(surface, split, size, generation, enter),
                    RpcCall::CloseNativeWindow { win } => self.ops.close_native_window(win),
                    RpcCall::SetWindowSize {
                        win,
                        width,
                        height,
                        generation,
                    } => self.ops.set_window_size(generation, win, width, height),
                    RpcCall::SpreadWindowSize {
                        win,
                        width,
                        height,
                        generation,
                    } => self.ops.spread_window_size(generation, win, width, height),
                    RpcCall::ZoomWindow {
                        generation,
                        restore,
                        sizes,
                    } => self.ops.zoom_window(generation, restore, &sizes),
                    RpcCall::EvenOutZoom { generation, sizes } => {
                        self.ops.even_out_zoom(generation, &sizes)
                    }
                    RpcCall::ForgetZoom { win } => self.ops.forget_zoom(win),
                    RpcCall::ForgetResize { width, height } => {
                        self.ops.forget_resize(width, height)
                    }
                    RpcCall::FocusPreviousWindow => self.ops.focus_previous_window(),
                    RpcCall::ConfirmWindowLeave { seq } => self.ops.confirm_window_leave(seq),
                    RpcCall::MoveWindowToTabpage { win, destination } => {
                        self.ops.move_window_to_tabpage(win, destination)
                    }
                    RpcCall::FitWindow { inset_cols } => self.ops.fit_window(inset_cols),
                    RpcCall::FitEntered { inset_cols } => self.ops.fit_entered(inset_cols),
                    RpcCall::SetFitActive { on, inset_cols } => {
                        self.ops.set_fit_active(on, inset_cols)
                    }
                    RpcCall::PreviewBufferWindow {
                        path,
                        first_line,
                        line_count,
                        generation,
                    } => {
                        self.preview_latest
                            .store(generation, std::sync::atomic::Ordering::Relaxed);
                        self.ops
                            .preview_buffer_window(&path, first_line, line_count, generation)
                    }
                    RpcCall::ReadFloatRows { win } => self.ops.read_float_rows(win),
                    RpcCall::CloseFloat { win } => self.ops.close_float(win),
                    RpcCall::ScanFloats => self.ops.scan_floats(),
                    RpcCall::SetUiExt { surface, on } => self.ops.set_ui_ext(surface.as_str(), on),
                    RpcCall::SetFocus { gained } => self.ops.set_focus(gained),
                    RpcCall::SelectTab { tab } => self.ops.select_tab(tab),
                    RpcCall::SelectBuffer { buf } => self.ops.select_buffer(buf),
                    RpcCall::ShowReport { lines } => self.ops.show_report(&lines),
                    RpcCall::ListFarTree { generation, root } => {
                        self.ops.list_far_tree(generation, &root)
                    }
                    RpcCall::FarGitStatus { generation, root } => {
                        self.ops.far_git_status(generation, &root)
                    }
                    RpcCall::ListFarFiles { generation, root } => {
                        self.ops.list_far_files(generation, &root)
                    }
                    RpcCall::FarGrep {
                        generation,
                        root,
                        needle,
                    } => self.ops.far_grep(generation, &root, &needle),
                    RpcCall::FarPreviewWindow {
                        generation,
                        path,
                        first_line,
                        line_count,
                    } => self
                        .ops
                        .far_preview_window(generation, &path, first_line, line_count),
                    RpcCall::FarCreateFile {
                        generation,
                        root,
                        path,
                    } => self.ops.far_create_file(generation, &root, &path),
                    RpcCall::FarDeleteFile {
                        generation,
                        root,
                        path,
                    } => self.ops.far_delete_file(generation, &root, &path),
                    RpcCall::OpenPicked {
                        target,
                        how,
                        claimed,
                        generation,
                    } => self.ops.open_picked(&target, how, &claimed, generation),
                    // a refused path never reaches the wire, so its answer
                    // is stood in for here and the keys held behind it go on
                    RpcCall::OpenFileAt {
                        path,
                        line,
                        open_target,
                        claimed,
                        generation,
                    } => match self
                        .ops
                        .open_file_at(&path, line, open_target, &claimed, generation)
                    {
                        Err(view_engine::handle::EngineError::UnusablePath { .. }) => {
                            self.route_loop_msg(Msg::PickedOpened {
                                generation,
                                window: None,
                            });
                            Ok(())
                        }
                        other => other,
                    },
                    RpcCall::RenameFile {
                        old_path,
                        new_path,
                        generation,
                    } => self.ops.rename_file(&old_path, &new_path, generation),
                    RpcCall::TreeCreatePrompt { generation } => {
                        self.ops.tree_create_prompt(generation)
                    }
                    RpcCall::TreeRenamePrompt {
                        generation,
                        old_path,
                        current_name,
                    } => self
                        .ops
                        .tree_rename_prompt(&old_path, &current_name, generation),
                    RpcCall::TreeDeleteConfirm { generation, path } => {
                        self.ops.tree_delete_confirm(&path, generation)
                    }
                    // The one call whose outcome is not just ok-or-lost: a
                    // buffer that moved past the tick the review named
                    // refuses the write, which is an ordinary race with the
                    // user's own typing, not an engine failure. It is
                    // routed back as `Msg::BufWriteRefused` so the review
                    // puts the hunks back rather than believing they landed.
                    RpcCall::BufSetText {
                        buf,
                        edits,
                        undojoin,
                        expected_changedtick,
                        generation,
                    } => match self
                        .ops
                        .set_buf_text(buf, &edits, undojoin, expected_changedtick)
                    {
                        Ok(outcome) => {
                            self.route_loop_msg(match outcome {
                                BufWriteOutcome::Applied { changedtick } => Msg::BufWriteApplied {
                                    buf,
                                    generation,
                                    changedtick,
                                },
                                BufWriteOutcome::BufferAdvanced => {
                                    Msg::BufWriteRefused { buf, generation }
                                }
                            });
                            Ok(())
                        }
                        // a late answer or an error raised part way may
                        // have left the write in the buffer, so the review
                        // reads it again. A closed connection routes
                        // nothing: the engine's replacement unbinds the
                        // review, and its next bind reads the same
                        Err(err) => {
                            if matches!(err, EngineError::Timeout { .. } | EngineError::Remote(_)) {
                                self.route_loop_msg(Msg::BufWriteUnconfirmed { buf, generation });
                            }
                            Err(err)
                        }
                    },
                    RpcCall::BufAttach { buf, generation } => self.ops.buf_attach(buf, generation),
                    RpcCall::BufDetach { buf } => self.ops.buf_detach(buf),
                    // Neither call correlates a reply, which is what lets
                    // the loop emit them on the path that paints: the marks
                    // are presentation over text nvim owns, so a draw that
                    // fails to land is one repaint away from being right
                    // again and nothing here waits to find out.
                    RpcCall::ReviewShow {
                        buf,
                        marks,
                        cursor_row,
                        focus,
                        open_target,
                        keys,
                    } => self
                        .ops
                        .review_show(buf, &marks, cursor_row, focus, open_target, &keys),
                    RpcCall::ReviewClear { buf, keys } => self.ops.review_clear(buf, &keys),
                    RpcCall::ReviewRefit { buf } => self.ops.review_refit(buf),
                    // The second call whose outcome is not just ok-or-lost:
                    // a path the engine refuses outright (blank, relative,
                    // or ending in a separator) never reaches the wire, so
                    // no reply is coming to answer the review's bind. It is
                    // stood in for here with the same buffer-less resolve
                    // nvim's own refusal produces, so the review reads as
                    // unbindable instead of waiting for a reply nobody
                    // sent -- and, crucially, so a refusal of one path is
                    // never mistaken for the connection itself being gone.
                    RpcCall::LoadHidden {
                        path,
                        generation,
                        rows,
                    } => match self.ops.load_hidden(&path, generation, &rows) {
                        Err(view_engine::handle::EngineError::UnusablePath { .. }) => {
                            self.route_loop_msg(Msg::HiddenBufferLoaded {
                                generation,
                                buf: None,
                                created: false,
                                changedtick: 0,
                                rows: Vec::new(),
                                format: view_core::msg::BufFormat::default(),
                            });
                            Ok(())
                        }
                        other => other,
                    },
                    RpcCall::ReleaseHidden { path } => self.ops.release_hidden(&path),
                    RpcCall::AiFsRead {
                        request_id,
                        buf,
                        line,
                        limit,
                    } => self.ops.ai_fs_read(request_id, buf, line, limit),
                    RpcCall::AiFsWrite {
                        request_id,
                        buf,
                        lines,
                        eol,
                        expected_changedtick,
                    } => self
                        .ops
                        .ai_fs_write(request_id, buf, &lines, eol, expected_changedtick),
                    RpcCall::Checktime {
                        request_id,
                        paths,
                        force,
                    } => self.ops.checktime(request_id, &paths, force),
                    RpcCall::ChecktimeShown { request_id } => self.ops.checktime_shown(request_id),
                    RpcCall::UiAttach {
                        width,
                        height,
                        surfaces,
                        stdin_relay,
                    } => self.ops.ui_attach(width, height, &surfaces, stdin_relay),
                    // RpcCall is #[non_exhaustive]: a future call kind must
                    // degrade to a no-op here rather than fail to compile.
                    // BufSetText, the two AiFs calls, Checktime and
                    // UiAttach are matched explicitly above rather than
                    // falling through
                    // here: unlike every other call this catch-all covers, a
                    // silently no-op'd write would drop a buffer edit the
                    // user already accepted, a silently no-op'd filesystem
                    // answer would leave the agent that asked blocked on a
                    // request nothing else will ever settle, and a silently
                    // no-op'd checktime would leave a watcher-detected write
                    // -- or the user's own "reload, discard local edits"
                    // answer to a conflict prompt -- never carried out, and
                    // a silently no-op'd attach would leave a session that
                    // never paints anything but its shell frame.
                    _ => return Flow::Continue,
                };
                match result {
                    Ok(()) => Flow::Continue,
                    Err(_) => Flow::EngineLost,
                }
            }
            Effect::Reply { token, value } => match self.ops.reply(token, value) {
                Ok(()) => Flow::Continue,
                Err(_) => Flow::EngineLost,
            },
            // the four clipboard effects share one hand-off, because they
            // share the harder half of it: what happens when no worker is
            // reachable. Each carries its own obligation and
            // `clipboard::dispatch` discharges it (see its doc), rather
            // than being silently dropped the way an unmapped
            // fire-and-forget RpcCall may be
            Effect::ClipboardRead { token, register } => {
                self.hand_to_clipboard(crate::clipboard::ClipboardJobKind::Read { token, register })
            }
            Effect::ClipboardWrite {
                token,
                register,
                lines,
                regtype,
            } => self.hand_to_clipboard(crate::clipboard::ClipboardJobKind::Write {
                token,
                register,
                lines,
                regtype,
            }),
            Effect::ClipboardStore { register, text } => {
                self.hand_to_clipboard(crate::clipboard::ClipboardJobKind::Store { register, text })
            }
            Effect::ClipboardQuery { register } => {
                self.hand_to_clipboard(crate::clipboard::ClipboardJobKind::Query { register })
            }
            // carries no ReplyToken (see the effect's own doc): nothing on
            // the wire is blocked on this, so an unwired osc52 channel (or
            // one whose receiver is gone) costs nothing beyond the escape
            // never being written -- an ordinary fire-and-forget degrade,
            // unlike the clipboard effects above, three of which owe an
            // answer whatever happens to their worker
            Effect::Osc52Copy {
                register,
                lines,
                regtype,
            } => self.to_terminal(Osc52Job::Copy {
                register,
                lines,
                regtype,
            }),
            // the same channel and the same fire-and-forget degrade as
            // `Osc52Copy` above; only the encoding side differs (see
            // `Osc52Job`)
            Effect::TermWrite { bytes } => self.to_terminal(Osc52Job::Passthrough(bytes)),
            // the player's worker answers on the loop's channel; a start
            // the host refused a thread for is answered here instead
            Effect::Media(call) => {
                let sink = media_sink(self.toast_timer.clone());
                if let Some(msg) = self.player.call(call, sink) {
                    self.route_loop_msg(msg);
                }
                Flow::Continue
            }
            // a start is answered from a thread of its own on the loop's
            // channel; one the host refused a thread for is answered here
            Effect::Browser(call) => {
                if let Some(msg) = crate::browser::answer(call, self.toast_timer.clone()) {
                    self.route_loop_msg(msg);
                }
                Flow::Continue
            }
            // only the loop owns `Term`, so the loan is handed to it
            Effect::LendTerminal(loan) => {
                if let Some(tx) = &self.loans {
                    let _ = tx.send(loan);
                }
                Flow::Continue
            }
            Effect::Quit { exit_code } => Flow::Quit(exit_code),
            // handed straight back to the loop: the engine's lifetime
            // belongs to whoever owns the `Engine` value, and this executor
            // holds only a clone of its RPC handle
            Effect::RestartEngine => Flow::RestartEngine,
            // one timer thread holds every scheduled deadline, so arming one
            // costs a channel send and no thread spawn. The loop has no
            // free-running clock of its own (see this module's own doc), so
            // that thread -- not a paint-time check -- is what wakes it back
            // up on an otherwise-idle editor.
            Effect::ScheduleToastExpiry { id, after } => {
                self.one_shot(after, Msg::ToastExpired { id });
                Flow::Continue
            }
            // the same timer thread again, and one live at a time by
            // construction: `update` returns this only while a motion is
            // running and only once per frame, so the chain is at most the
            // frames one dismissal is quantized into and stops on its own.
            // Unlike every other timer here, a lost wakeup does not merely
            // withhold a later state -- it holds the stack at the frame the
            // motion had reached, since the tick that retires the motion is
            // the same one that would have advanced it. So a refused thread
            // answers `Msg::AnimDropped` on the channel it was going to use,
            // which settles the stack the way a terminal below the full tier
            // paints it. The unwired half of the same degrade is `dispatch`'s
            // to fold, there being no channel here to carry it.
            Effect::ScheduleAnimTick { after } => {
                if self.arm_timer(after, Msg::AnimTick).is_err() {
                    if let Some(tx) = &self.toast_timer {
                        let _ = tx.send(Msg::AnimDropped);
                    }
                }
                Flow::Continue
            }
            // the same timer thread, and the same degrade: an unwired
            // channel leaves the hold to be resolved by the probe's answer
            // or the first keypress, both of which arrive on paths that do
            // not need a clock
            Effect::ScheduleStartupHold { after, generation } => {
                self.bound(after, Msg::StartupHoldExpired { generation });
                Flow::Continue
            }
            // the same timer thread, and the degrade `msg.rs` states
            Effect::ScheduleLayoutHold { after, generation } => {
                self.bound(after, Msg::LayoutHoldExpired { generation });
                Flow::Continue
            }
            Effect::ScheduleTileSettle { after, generation } => {
                self.bound(after, Msg::TileSettleExpired { generation });
                Flow::Continue
            }
            // the same timer thread, and the degrade `msg.rs` states
            Effect::ScheduleChordHold { after, generation } => {
                self.one_shot(after, Msg::ChordHoldExpired { generation });
                Flow::Continue
            }
            Effect::ScheduleTreeHover { after, generation } => {
                self.one_shot(after, Msg::TreeHoverDue { generation });
                Flow::Continue
            }
            Effect::ScheduleSubmitHold { after, generation } => {
                self.bound(after, Msg::SubmitHoldExpired { generation });
                Flow::Continue
            }
            Effect::ScheduleSubmitSettle { after, generation } => {
                self.one_shot(after, Msg::SubmitHoldSettle { generation });
                Flow::Continue
            }
            Effect::ScheduleSequenceExpiry { after, generation } => {
                self.one_shot(after, Msg::SequenceExpired { generation });
                Flow::Continue
            }
            Effect::ScheduleReplayBound { after, generation } => {
                self.bound(after, Msg::ReplayUnanswered { generation });
                Flow::Continue
            }
            // `dispatch` hands this to the native session's record writer
            // before an effect reaches here, since the session holds the
            // path; one that arrives anyway costs a repeated notice next
            // launch
            Effect::RecordAnnounced { .. } => Flow::Continue,
            // the same timer thread again, and the degrade `msg.rs`
            // states: an unwired channel leaves the grace open, which is a
            // take-down bounded by the complaint signature alone
            Effect::ScheduleComplaintGrace { after, generation } => {
                self.one_shot(after, Msg::ComplaintGraceExpired { generation });
                Flow::Continue
            }
            // the same timer thread `ScheduleToastExpiry` uses, and the
            // same reason for it: `update()` has no clock, so a reply that
            // said a path could not be read waits out this delay for a
            // second look before it settles. What goes back names the
            // confirming probe as one, since the fold announces on the
            // reply to this look and on no other.
            //
            // The delay is `view_ai`'s, taken from the crate that owns the
            // coalesce window it is keyed to, so it is not restated here.
            //
            // A spawn that fails says so through the same channel rather
            // than swallowing the confirmation: the removal behind it would
            // otherwise never be announced at all, which is detection
            // quietly not covering what it is documented to cover. The
            // unwired-`toast_timer` half of that degrade needs `update()`
            // itself and lives in `dispatch`, beside `Effect::AiTrustSet`'s.
            Effect::ReprobeExternalWrite { path } => {
                let reason = reprobe_unscheduled(&path);
                let armed = self.arm_timer(
                    view_ai::FILE_GONE_GRACE,
                    Msg::ConfirmExternalRemoval { path },
                );
                if armed.is_err() {
                    if let Some(tx) = &self.toast_timer {
                        let _ = tx.try_send(Msg::ExternalWatchDegraded { reason });
                    }
                }
                Flow::Continue
            }
            // carries no ReplyToken (see the effect's own doc): forwarded
            // to the matcher worker when one is wired, silently dropped
            // otherwise -- the worker, not this arm, owns streaming back
            // `Msg::PickerResults`
            Effect::PickerQuery {
                generation,
                needle,
                source,
                resolved,
            } => {
                if let Some(tx) = &self.picker {
                    let _ = tx.send(view_native::picker::matcher::WorkerRequest::Query(
                        view_native::picker::matcher::MatchRequest {
                            generation,
                            needle,
                            source,
                            resolved,
                        },
                    ));
                }
                Flow::Continue
            }
            // carries no ReplyToken (see the effect's own doc): forwarded to
            // the matcher worker when one is wired, silently dropped
            // otherwise, the same unwired-channel degrade every other
            // fire-and-forget effect here uses
            Effect::PickerClose => {
                // no preview request carries generation 0, so a fallback
                // read still skipping through a large file stops
                self.preview_latest
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                if let Some(tx) = &self.picker {
                    let _ = tx.send(view_native::picker::matcher::WorkerRequest::Close);
                }
                Flow::Continue
            }
            // `Msg::PickerPreviewReply` already reported `loaded: false`:
            // nvim has no buffer open for `path`, so this is a plain
            // `std::fs` read, off the paint loop, reusing the loop's own
            // message channel the same way `ScheduleToastExpiry` does --
            // `view-native` never opens an RPC connection, and this is the
            // one place allowed to depend on both `view-engine` and
            // `view-native` (see `docs/picker-preview-wire-capture.md`).
            // The read is bounded to the window the picker asked the engine
            // for, so a large unopened file costs one window.
            Effect::PickerPreviewFallbackWindow {
                generation,
                path,
                first_line,
                line_count,
            } => {
                self.preview_latest
                    .store(generation, std::sync::atomic::Ordering::Relaxed);
                if let Some(tx) = &self.toast_timer {
                    let tx = tx.clone();
                    let latest = std::sync::Arc::clone(&self.preview_latest);
                    #[cfg(test)]
                    let pace = std::sync::Arc::clone(&self.preview_pace);
                    #[cfg(not(test))]
                    let pace = || {};
                    spawn_or_log("picker-preview-fallback", move || {
                        let lines = view_native::picker::preview::read_window(
                            std::path::Path::new(&path),
                            first_line,
                            line_count,
                            || {
                                pace();
                                latest.load(std::sync::atomic::Ordering::Relaxed) != generation
                            },
                        );
                        let _ = tx.send(Msg::PickerPreviewFile { generation, lines });
                    });
                }
                Flow::Continue
            }
            // one decode thread per purpose, fed through its queue; see
            // `decode_pictures` for how requests supersede and wait
            Effect::DecodeImage {
                generation,
                path,
                purpose,
            } => {
                let slot = match purpose {
                    view_core::msg::ImageUse::Viewer => &self.viewer_image,
                    view_core::msg::ImageUse::PickerPreview => &self.picker_image,
                    view_core::msg::ImageUse::TreeHover => &self.hover_image,
                };
                slot.latest
                    .store(generation, std::sync::atomic::Ordering::Relaxed);
                if let Some(tx) = &self.toast_timer {
                    let mut queue = slot
                        .queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // a worker that is gone (a panic, or a host that refused
                    // its thread) hands the request back for a new one
                    let request = match queue.as_ref() {
                        Some(worker) => worker.send((generation, path)).err().map(|e| e.0),
                        None => Some((generation, path)),
                    };
                    if let Some(request) = request {
                        let (requests_tx, requests) = mpsc::channel();
                        let _ = requests_tx.send(request);
                        let latest = std::sync::Arc::clone(&slot.latest);
                        let tx = tx.clone();
                        #[cfg(test)]
                        let hooks = {
                            let (pace, waited) = (
                                std::sync::Arc::clone(&self.image_pace),
                                std::sync::Arc::clone(&self.image_waited),
                            );
                            DecodeHooks {
                                pace: move || pace(),
                                waited: move || waited(),
                            }
                        };
                        #[cfg(not(test))]
                        let hooks = DecodeHooks {
                            pace: || {},
                            waited: || {},
                        };
                        let cache = std::sync::Arc::clone(&self.pictures);
                        let started = spawn_or_log("image-decode", move || {
                            decode_pictures(&requests, &latest, purpose, &cache, &tx, &hooks);
                        });
                        *queue = started.then_some(requests_tx);
                    }
                }
                Flow::Continue
            }
            // One-shot thread per request, exactly like
            // `PickerPreviewFallbackWindow` above:
            // `view_native::tree::fs::scan` is a plain synchronous blocking
            // call, so this is the only place it ever runs off the paint
            // loop, reusing the loop's own message channel to report back. A
            // superseding scan cancels whatever scan preceded it (see
            // `tree_scan_cancel`'s own doc) before installing its own fresh
            // flag, so a burst of rescans never leaves more than one walk
            // running at a time.
            Effect::TreeScan { generation, root } => {
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                {
                    let mut slot = self
                        .tree_scan_cancel
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(previous) = slot.replace(std::sync::Arc::clone(&cancel)) {
                        previous.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                if let Some(tx) = &self.toast_timer {
                    let tx = tx.clone();
                    spawn_or_log("tree-scan", move || {
                        let entries = view_native::tree::fs::scan(&root, &cancel);
                        let _ = tx.send(Msg::TreeScanResult {
                            generation,
                            entries,
                        });
                    });
                }
                Flow::Continue
            }
            // Same one-shot-thread shape as `TreeScan`, calling
            // `view_native::tree::git::status_bounded` instead -- a
            // synchronous, blocking `git status --porcelain=v2` shell-out
            // that never touches RPC (see that module's own doc for why
            // `git` absent from `PATH` degrades there, not here), bounded
            // internally so this spawned thread -- and therefore this
            // `tx.send` -- is guaranteed to complete even against a wedged
            // `git` child. This thread is the whole reason the block above
            // is safe off the paint loop: `Executor::run` itself returns
            // immediately with `Flow::Continue`, so a slow (or now, a
            // bounded-and-killed) `git` only delays this background send,
            // never a frame.
            Effect::TreeGitScan { generation, root } => {
                let delivered = self.toast_timer.as_ref().map(|tx| {
                    let tx = tx.clone();
                    spawn_or_log("tree-git-scan", move || {
                        let (status, timed_out) = view_native::tree::git::status_bounded(&root);
                        let _ = tx.send(Msg::TreeGitResult {
                            generation,
                            status,
                            timed_out,
                        });
                    })
                });
                if delivered != Some(true) {
                    // `TreeState::apply_git` is the only clearer of
                    // `git_refresh_in_flight` (already set `true` by the
                    // `request_git_refresh` call that produced this effect
                    // -- see `view_native::tree::git`'s `GIT_STATUS_TIMEOUT`
                    // doc for why an unanswered generation is a permanent
                    // wedge, not a transient one, and why that call bounds a
                    // wedged `git` child for exactly this reason). An
                    // unwired `toast_timer`, or a `spawn_or_log` that could
                    // not even get the reply thread onto the OS, drops the
                    // reply just as silently, without that bound: the
                    // tree's git decorations freeze for the rest of the
                    // session, or until the tree is closed and reopened.
                    // Every real executor wires `toast_timer`
                    // unconditionally (`main.rs`'s only construction site)
                    // and a thread-spawn failure here is a resource
                    // exhaustion this process is already in serious trouble
                    // from -- reaching here in a debug/test build is a
                    // wiring regression or a test gap worth catching loudly
                    // rather than shipping the silent freeze.
                    debug_assert!(
                        false,
                        "TreeGitScan generation {generation} could not reply; \
                         git_refresh_in_flight can never clear for it"
                    );
                }
                Flow::Continue
            }
            // ordering a listing at the cap costs tens of milliseconds, so
            // it runs here on a thread of its own, as the local scan does
            Effect::FarTreeEntries {
                generation,
                root,
                paths,
                truncated,
            } => {
                if let Some(tx) = &self.toast_timer {
                    let tx = tx.clone();
                    spawn_or_log("far-tree-entries", move || {
                        let paths = paths.into_iter().map(|(p, d)| (p.into(), d)).collect();
                        let (entries, cut) = view_core::native::tree::entries_from_paths(
                            paths,
                            view_core::native::tree::FAR_LISTING_CAP,
                        );
                        let _ = tx.send(Msg::FarTreeScanResult {
                            generation,
                            root,
                            entries,
                            truncated: truncated || cut,
                        });
                    });
                }
                Flow::Continue
            }
            // Flips the still-running scan's cancel flag (if any) and clears
            // the slot: see `tree_scan_cancel`'s own doc for why this, not a
            // generation check inside `tree::fs::scan` itself, is what stops
            // a huge tree's walk once the sidebar that asked for it is
            // already gone.
            Effect::TreeClose => {
                let mut slot = self
                    .tree_scan_cancel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(cancel) = slot.take() {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                }
                Flow::Continue
            }
            // A genuine filesystem effect, never RPC (see the effect's own
            // doc): `create_new` refuses to overwrite a destination that
            // already exists rather than truncating it the way a plain
            // `std::fs::write` would -- a destination this create targets
            // may already hold real content a blind truncate would destroy
            // with no way back. `ok` carries through to
            // `Msg::TreeCreateFileResult` unconditionally, so the caller
            // that issued this can rescan on success or notify on refusal.
            Effect::TreeCreateFile { path, generation } => {
                if let Some(tx) = &self.toast_timer {
                    let tx = tx.clone();
                    spawn_or_log("tree-create-file", move || {
                        let ok = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&path)
                            .is_ok();
                        let _ = tx.send(Msg::TreeCreateFileResult { generation, ok });
                    });
                }
                Flow::Continue
            }
            // Symmetric to `TreeCreateFile`.
            Effect::TreeDeleteFile { path, generation } => {
                if let Some(tx) = &self.toast_timer {
                    let tx = tx.clone();
                    spawn_or_log("tree-delete-file", move || {
                        let ok = std::fs::remove_file(&path).is_ok();
                        let _ = tx.send(Msg::TreeDeleteFileResult { generation, ok });
                    });
                }
                Flow::Continue
            }
            // The one caller of `view_ai::TrustStore::set_trusted` (see
            // `Effect::AiTrustSet`'s own doc for why `view-core` cannot call
            // it directly): spawned off the loop thread on the same terms
            // `TreeCreateFile`/`TreeDeleteFile` are, since this is at most
            // one write per session's first `ai` invocation and holding a
            // `TrustStore` open across the executor's own lifetime buys
            // nothing. A write that fails, or finds no state directory to
            // write into, folds to `trusted: false` regardless of what the
            // user answered: the store did not durably record a "yes", so
            // the model must not believe one happened either. No `else`
            // here for an unwired `toast_timer`: unlike every other effect
            // in this match, that degrade needs `update()` itself to
            // self-announce (the model must learn the answer was dropped,
            // not just find nothing persisted later), and `run` has no
            // `&mut Model` of its own to fold a `Msg` through -- see
            // `dispatch`'s own handling of this effect, immediately below
            // its own call to `run`, where a `Model` is in scope.
            Effect::AiTrustSet {
                project_root,
                trusted,
                verb,
            } => {
                if let Some(tx) = &self.toast_timer {
                    let tx = tx.clone();
                    spawn_or_log("ai-trust-set", move || {
                        let resolved = view_ai::TrustStore::load()
                            .and_then(|mut store| {
                                store.set_trusted(&project_root, trusted).map(|()| trusted)
                            })
                            .unwrap_or(false);
                        let _ = tx.send(Msg::AiTrustResolved {
                            trusted: resolved,
                            verb,
                        });
                    });
                }
                Flow::Continue
            }
            // Queued onto the same single worker channel `Effect::AiSubmitTo`
            // below uses, never dispatched to `self.ai` directly from this
            // thread: a direct dispatch here raced the context worker's
            // (slower, four-read) trip for a `Submit` queued moments
            // earlier, so a `Cancel` following right behind a prompt
            // submission could overtake it -- reaching an idle worker
            // before the prompt it was meant to cancel ever arrived, then
            // spawning a fresh session for a turn nothing was left to
            // cancel by the time the prompt caught up. Routing both through
            // one FIFO channel makes that overtake unrepresentable rather
            // than merely unlikely. See [`crate::ai_context_worker::AiContextJob`]'s
            // own doc.
            Effect::AiTo { agent, command } => {
                crate::vlog::log_with("ai", || {
                    format!(
                        "agent={} {}",
                        agent.shown(),
                        crate::vlog::ai_command_payload(&command)
                    )
                });
                self.queue_ai_job(crate::ai_context_worker::AiContextJob::Direct {
                    agent,
                    command,
                });
                Flow::Continue
            }
            // `update()` stays pure: it hands off the prompt's text, and
            // the context worker (off this thread) performs the four
            // reads, assembles the context, and dispatches the resulting
            // `AiCommand::Prompt` to the agent session itself -- see
            // `Effect::AiSubmitTo`'s own doc for why `view-core` cannot
            // do this assembly itself, and `ai_context_worker`'s module
            // doc for why the reads cannot run on this thread.
            Effect::AiSubmitTo { agent, text } => {
                crate::vlog::log_with("ai", || {
                    format!(
                        "agent={} {}",
                        agent.shown(),
                        crate::vlog::ai_prompt_submit_payload(&text)
                    )
                });
                self.queue_ai_job(crate::ai_context_worker::AiContextJob::Submit { agent, text });
                Flow::Continue
            }
            // on the same queue as `AiTo`, so a `Cancel` sent just before
            // reaches the session ahead of its end
            Effect::AiEnd { agent } => {
                crate::vlog::log_with("ai", || format!("agent={} end", agent.shown()));
                self.queue_ai_job(crate::ai_context_worker::AiContextJob::End { agent });
                Flow::Continue
            }
            // Effect is #[non_exhaustive]: same degrade-to-no-op rule.
            // Which means an effect that owes an answer gets no protection
            // from the compiler here -- a missing arm is a silent no-op,
            // not a build failure. `ClipboardRead`/`Write`/`Query` are held
            // to their obligation by their own executor tests instead, and
            // anything added later that owes an answer needs one too.
            _ => Flow::Continue,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::engine_ops::FakeOps;

    // The executor's arm table ends in a wildcard that degrades an
    // unrecognized effect to a silent no-op -- so a `ReleaseOption` that
    // fell out of the match would leave a flip from tiles to nvim holding
    // `laststatus` forever, with nothing failing loudly.
    #[test]
    fn release_option_effect_reaches_the_engine_op() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::ReleaseOption {
            name: "laststatus".into(),
        }));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(*ops.calls.borrow(), vec!["release_option(laststatus)"]);
    }

    /// A far listing is ordered on a worker, and the loop receives the rows
    /// in the tree's order with nothing left to sort.
    #[test]
    fn a_far_listing_is_ordered_off_the_loop() {
        let ops = FakeOps::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let flow = executor.run(Effect::FarTreeEntries {
            generation: 7,
            root: "/far".into(),
            paths: vec![("b.txt".into(), false), ("src/a.rs".into(), false)],
            truncated: false,
        });
        assert!(matches!(flow, Flow::Continue));
        let msg = rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5),
            ))
            .expect("the ordered rows arrive from the worker");
        let Msg::FarTreeScanResult {
            generation,
            root,
            entries,
            truncated,
        } = msg
        else {
            panic!("not the ordered rows: {msg:?}");
        };
        assert_eq!((generation, root.as_str(), truncated), (7, "/far", false));
        let paths: Vec<_> = entries.iter().map(|e| e.path.clone()).collect();
        assert_eq!(
            paths,
            [
                std::path::PathBuf::from("src"),
                std::path::PathBuf::from("src").join("a.rs"),
                std::path::PathBuf::from("b.txt"),
            ]
        );
    }

    /// Every far tree and far picker call reaches the engine as a send, and
    /// the executor goes on without waiting for the answer.
    #[test]
    fn a_far_tree_call_reaches_the_engine() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        for call in [
            RpcCall::ListFarTree {
                generation: 3,
                root: "~/app".into(),
            },
            RpcCall::FarGitStatus {
                generation: 4,
                root: String::new(),
            },
            RpcCall::FarCreateFile {
                generation: 5,
                root: "/r".into(),
                path: "/r/a b".into(),
            },
            RpcCall::FarDeleteFile {
                generation: 6,
                root: "/r".into(),
                path: "/r/c".into(),
            },
            RpcCall::ListFarFiles {
                generation: 7,
                root: "/r".into(),
            },
            RpcCall::FarGrep {
                generation: 8,
                root: "/r".into(),
                needle: "a b".into(),
            },
            RpcCall::FarPreviewWindow {
                generation: 9,
                path: "/r/c".into(),
                first_line: 1,
                line_count: 1000,
            },
        ] {
            assert!(matches!(executor.run(Effect::Rpc(call)), Flow::Continue));
        }
        assert_eq!(
            *ops.calls.borrow(),
            vec![
                "list_far_tree(3,~/app)",
                "far_git_status(4,)",
                "far_create_file(5,/r,/r/a b)",
                "far_delete_file(6,/r,/r/c)",
                "list_far_files(7,/r)",
                "far_grep(8,/r,a b)",
                "far_preview_window(9,/r/c,1,1000)",
            ]
        );
    }

    #[test]
    fn detach_effect_reaches_the_engine_op() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        let flow = executor.run(Effect::Rpc(RpcCall::Detach));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(*ops.calls.borrow(), vec!["detach()"]);
    }

    /// Every timer arm waits on the one timer thread, so arming a timer
    /// costs a channel send and never a thread of its own.
    ///
    /// Disconfirm: restoring one arm's own `spawn_or_log` block with its
    /// `sleep` makes the count one.
    #[test]
    fn every_timer_waits_on_the_one_timer_thread() {
        let source = include_str!("executor.rs");
        let production = source
            .split("#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        let calls = production
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.split(|c: char| !(c.is_alphanumeric() || c == '_')))
            .filter(|token| matches!(*token, "sleep" | "sleep_ms" | "sleep_until"))
            .count();
        assert_eq!(
            calls, 0,
            "a timer arm sleeps on a thread of its own; route it through one_shot"
        );
    }

    /// Where the timer thread cannot start, a bound standing in for an
    /// engine answer goes to the loop at once, so the hold still ends. A
    /// timed thing with no answer behind it stays unarmed, the user is told
    /// once, and the motion keeps its own degrade.
    #[test]
    fn only_a_bound_goes_out_at_once_where_the_timer_cannot_start() {
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(16);
        let mut executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        executor.timer = timer::Timer::refusing();
        let after = std::time::Duration::from_secs(60);
        let generation = 4;
        let mut model = view_core::model::Model::new();
        let _ = model.engine.record_native_notice("saved".into(), false);
        let id = model.engine.messages.entries[0].id();
        let _ = executor.run(Effect::ScheduleToastExpiry { id, after });
        let _ = executor.run(Effect::ScheduleSequenceExpiry { after, generation });
        let _ = executor.run(Effect::ScheduleChordHold { after, generation });
        let _ = executor.run(Effect::ScheduleTreeHover { after, generation });
        let _ = executor.run(Effect::ScheduleSubmitSettle { after, generation });
        let _ = executor.run(Effect::ScheduleComplaintGrace { after, generation });
        let _ = executor.run(Effect::ScheduleStartupHold { after, generation });
        let _ = executor.run(Effect::ScheduleLayoutHold { after, generation });
        let _ = executor.run(Effect::ScheduleTileSettle { after, generation });
        let _ = executor.run(Effect::ScheduleSubmitHold { after, generation });
        let _ = executor.run(Effect::ScheduleReplayBound { after, generation });
        let _ = executor.run(Effect::ScheduleAnimTick { after });
        let sent: Vec<Msg> = rx.try_iter().collect();
        assert!(
            matches!(
                &sent[..],
                [
                    Msg::TimerUnavailable,
                    Msg::StartupHoldExpired { generation: 4 },
                    Msg::LayoutHoldExpired { generation: 4 },
                    Msg::TileSettleExpired { generation: 4 },
                    Msg::SubmitHoldExpired { generation: 4 },
                    Msg::ReplayUnanswered { generation: 4 },
                    Msg::AnimDropped,
                ]
            ),
            "{sent:?}"
        );
    }

    /// An unwired executor arms no timer and says so, which is what the
    /// motion and re-probe arms read to pick their degrade.
    #[test]
    fn an_unwired_one_shot_reports_it_armed_nothing() {
        let ops = FakeOps::default();
        let executor = Executor::new(&ops);
        assert!(!executor.one_shot(std::time::Duration::ZERO, Msg::AnimTick));
    }

    /// A picture decoded for one place is handed to the next place that
    /// asks for the unchanged file as the same pixels, decoded once.
    #[test]
    fn every_purpose_shares_one_decode_of_an_unchanged_picture() {
        let _serial = DECODE_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _watchdog = view_test_support::watchdog();
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../view-native/tests/fixtures/image/rgba.png");
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(5));
        let mut decoded = Vec::new();
        for purpose in [
            view_core::msg::ImageUse::Viewer,
            view_core::msg::ImageUse::PickerPreview,
            view_core::msg::ImageUse::TreeHover,
        ] {
            let _ = executor.run(Effect::DecodeImage {
                generation: 1,
                path: path.clone(),
                purpose,
            });
            match rx.recv_timeout(deadline) {
                Ok(Msg::ImageDecoded {
                    image: Ok(image), ..
                }) => decoded.push(image),
                other => panic!("expected the picture decoded, got {other:?}"),
            }
        }
        assert!(
            decoded
                .windows(2)
                .all(|pair| std::sync::Arc::ptr_eq(&pair[0], &pair[1])),
            "a place decoded the unchanged picture again"
        );
    }

    /// A decode worker that has gone takes the request back, and a new
    /// worker decodes it.
    #[test]
    fn a_decode_for_a_worker_that_has_gone_starts_a_new_one() {
        let _serial = DECODE_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _watchdog = view_test_support::watchdog();
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops).with_toast_timer(crate::wake::LoopSender::new(tx));
        let (gone, _) = mpsc::channel();
        *executor.viewer_image.queue.lock().unwrap() = Some(gone);
        let _ = executor.run(Effect::DecodeImage {
            generation: 1,
            path: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../view-native/tests/fixtures/image/rgba.png"),
            purpose: view_core::msg::ImageUse::Viewer,
        });
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(5));
        match rx.recv_timeout(deadline) {
            Ok(Msg::ImageDecoded {
                generation: 1,
                image: Ok(image),
                ..
            }) => assert_eq!((image.width, image.height), (4, 3)),
            other => panic!("expected the picture decoded, got {other:?}"),
        }
    }

    /// The executor hands the media tile's calls to its player: a run that
    /// cannot open libmpv answers on the loop's channel that the tile is
    /// unavailable and why, and a stop of that run answers nothing.
    #[test]
    fn a_media_call_reaches_the_player_and_its_end_reaches_the_loop() {
        static PLAYER: crate::media::pane::PlayerSlot = crate::media::pane::PlayerSlot::new(
            crate::media::pane::PaneOptions::SESSION.with_library(|| Err("absent".to_owned())),
        );
        let ops = FakeOps::default();
        let (tx, rx) = mpsc::sync_channel(4);
        let executor = Executor::new(&ops)
            .with_toast_timer(crate::wake::LoopSender::new(tx))
            .with_player(&PLAYER);
        let _ = executor.run(Effect::Media(view_core::msg::MediaCall::Start {
            generation: 7,
            paths: vec!["a.flac".into()],
            px: (400, 300),
            fps: 12,
        }));
        match rx.recv_timeout(view_test_support::host_deadline(
            std::time::Duration::from_secs(5),
        )) {
            Ok(Msg::MediaEnded {
                generation: 7,
                outcome: view_core::msg::LoanOutcome::PaneUnavailable(why),
            }) => assert_eq!(why, "absent"),
            other => panic!("expected the run to end, got {other:?}"),
        }
        let _ = executor.run(Effect::Media(view_core::msg::MediaCall::Stop {
            generation: 7,
        }));
        assert!(
            rx.try_recv().is_err(),
            "a stop answered a run that had ended"
        );
    }
}
