//! The startup sequence (see the design spec's startup-sequence section):
//! paint a themed placeholder shell
//! immediately from the cached theme, spawn the engine on a background
//! thread so a slow-starting nvim can never delay that first paint, buffer
//! keys (and the latest resize) seen in the gap, and hand everything back
//! to `main.rs` once the child is up. The UI itself goes on later, from the
//! loop, once nvim has sourced the user's config (see
//! [`view_core::model::Model::takes_attach`]).
//!
//! [`paint_shell_frame`] happens entirely outside `runtime::run`'s
//! steady-state loop: nothing has set `Model::dirty` yet at this point,
//! since no `Flush` has ever arrived, so the loop's own `if model.dirty`
//! paint gate would never fire for this very first frame without an
//! explicit call here.
//!
//! [`attach_in_background`] deliberately never calls
//! [`Engine::start_pump`]: only `main.rs` does, strictly after
//! [`drain_pre_attach`] has already observed the [`Msg::EngineReady`]
//! marker this module sends. See `attach_in_background`'s doc comment for
//! the full ordering argument this depends on, and [`run_cutover`]'s doc
//! comment for how everything `Engine::start_pump` returns (rather than
//! sends) is resolved once a consumer of `msg_tx` is guaranteed to exist.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvError, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use view_core::events::UiEvent;
use view_core::model::Model;
use view_core::msg::{Effect, Key, Msg, RpcCall};
use view_core::native::ext::Ext;
use view_engine::handle::EngineError;
use view_engine::process::{Engine, EngineConfig};
use view_tui::terminal::Term;

/// How many pre-attach keystrokes [`drain_pre_attach`] holds before it
/// starts dropping the oldest to make room for the newest -- the design
/// spec's "bounded ring of 64".
const KEY_RING_CAPACITY: usize = 64;

/// The opening the pre-attach key-overflow notice's wordings share, and so
/// the family `EngineModel::record_native_notice_once` withdraws before
/// writing the next count. Both halves of the line are built from it, so the
/// prefix the withdrawal matches on cannot drift from the prefix the notice
/// carries.
const KEY_OVERFLOW_FAMILY: &str = "Startup key buffer full";

/// The line the pre-attach window raises once the engine has taken longer
/// than [`SLOW_ATTACH_AFTER`] to attach, and the family the cutover
/// withdraws by.
const SLOW_ATTACH_FAMILY: &str = "Starting the editor";

/// How long the engine may take to attach before the wait is worth saying
/// out loud. Under it nothing is said at all: an attach that lands inside
/// this window is not a wait a user is aware of, and a line about it makes
/// the start read as slower than it was.
const SLOW_ATTACH_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// `main.rs`'s `msg_tx`/`msg_rx` channel capacity. Deliberately tied to [`KEY_RING_CAPACITY`]
/// rather than stated as its own literal: a maximally-full pre-attach key ring replays exactly
/// `KEY_RING_CAPACITY` messages onto this channel during cutover, and the two numbers drifting
/// apart would silently change the replay-hazard model `runtime`'s
/// `re_enqueueing_replayed_keys_onto_a_full_bounded_channel_with_no_consumer_blocks_forever` test
/// pins, with no compile error to catch it.
pub(crate) const MSG_CHANNEL_CAPACITY: usize = KEY_RING_CAPACITY;

/// A fixed-capacity FIFO of pre-attach keystrokes. [`push`](Self::push)
/// evicts the oldest entry once full rather than rejecting the newest: a
/// keystroke the user just typed is more likely to still matter than one
/// typed a while ago, and reports whether an eviction happened so the
/// caller can surface exactly one updated toast per drop instead of
/// staying silent about lost input.
struct KeyRing {
    buf: VecDeque<Key>,
    cap: usize,
}

impl KeyRing {
    fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap),
            cap,
        }
    }

    /// Returns `true` if an older entry was evicted to make room for `key`.
    fn push(&mut self, key: Key) -> bool {
        let evicted = if self.buf.len() >= self.cap {
            self.buf.pop_front();
            true
        } else {
            false
        };
        self.buf.push_back(key);
        evicted
    }

    /// Drains every buffered key, oldest first, for replay through the
    /// normal `Msg::Key` path once attach completes.
    fn drain(&mut self) -> Vec<Key> {
        self.buf.drain(..).collect()
    }
}

/// Paints the very first frame directly, bypassing `runtime::run`'s own
/// `if model.dirty` gate: nothing has set `dirty` yet this early in startup
/// (no `Flush` has ever arrived), so without this explicit call the
/// terminal would show whatever `Term::init` last left on screen until the
/// engine attaches and streams real content -- a blank screen for however
/// long attach takes, rather than an immediate themed placeholder. The
/// caller must have already set
/// `model.chrome_painted = false` (`Model`'s default is `true`, the
/// ordinary steady state; startup is the one caller that opts into the
/// placeholder) for this frame to show the shell rather than an empty grid.
///
/// Logs the elapsed time since `process_start` under the `"startup"`
/// `VIEW_LOG` topic: the design spec's informal 50ms shell-paint budget,
/// logged here but not enforced (the gate that does enforce one lands with
/// the bench harness). Routed through [`crate::vlog::log_with`] rather than a
/// bare stderr write: this fires from inside `paint_shell_frame`, called
/// only after `Term::init` has entered both raw mode and the alternate
/// screen (see `main.rs`'s own call ordering), so a bare stderr write here
/// lands inside the frame this call just painted, on no screen a developer
/// could read it from, and resurfaces at teardown describing a session that
/// has already ended. `vlog` is the zero-overhead-when-unset channel every
/// other startup measurement in `main.rs` already uses for the same reason
/// -- the capability line `view-tui` used to write to stderr itself among
/// them (see `view_tui::tiers::resolve`).
///
/// # Errors
///
/// Returns the underlying `std::io::Error` if the terminal write fails.
pub fn paint_shell_frame(
    term: &mut Term,
    model: &Model,
    process_start: Instant,
) -> std::io::Result<()> {
    let surface = view_surface::render(model);
    // the placeholder shell is always a whole-frame paint
    term.draw_surface(model, &surface, &view_core::grid::GridDamage::full())?;
    crate::vlog::log_with("startup", || {
        format!(
            "shell frame painted {:?} after process start",
            process_start.elapsed()
        )
    });
    Ok(())
}

/// Distinguishes a failure launching the `nvim` process at all (a missing
/// or broken `--nvim-bin`/`PATH` binary, most commonly) from a failure
/// during the post-spawn handshake/attach sequence against a process that
/// did launch, so `main.rs` can report each with its own actionable
/// context instead of one blanket "attach failed" message that could mean
/// either.
#[derive(Debug)]
pub enum AttachFailure {
    /// `Engine::spawn` itself failed: the process never started.
    Spawn(EngineError),
    /// The process started, but the post-spawn registrations against it
    /// failed or timed out.
    Attach(EngineError),
}

/// Spawns `nvim --embed --headless`, whose own startup hooks ride the
/// spawn's `--cmd` arguments ([`EngineConfig::with_late_attach`]).
/// Deliberately does not attach: the UI goes on from the loop, on the
/// `VimEnter` pass, behind the takeover batch and the answer that frees
/// nvim ([`view_core::model::Model::takes_attach`]). Deliberately does not call
/// [`Engine::start_pump`] either: only `main.rs` does, once the buffered
/// pre-attach window has been fully replayed (see [`attach_in_background`]'s
/// doc comment for why).
///
/// The one child that is attached here is the one that cannot start without
/// a UI: a spawn carrying a relayed stdin reads its piped content during
/// startup, from the descriptor the attach names
/// ([`EngineConfig::attaches_late`]), so it is still parked waiting for one.
///
/// The terminal's own facts arrive through a callback rather than as
/// arguments because the caller does not have them yet when the child should
/// start: the child sources the user's config while this thread is still
/// initializing the terminal.
///
/// A `None` from that callback means the terminal handshake failed and no
/// session will ever run. The child is killed and reaped here, before
/// returning, so a process that could not take the terminal cannot leave an
/// nvim running behind it.
fn spawn_and_attach(
    cfg: EngineConfig,
    spawned: &AtomicU32,
    start: impl FnOnce() -> Option<(u16, u16, Vec<Ext>)>,
    residue: impl FnOnce() -> Vec<u8>,
) -> Result<Engine, AttachFailure> {
    // read before `Engine::spawn` consumes `cfg` by value: there is no
    // config left to ask afterward, and both the log line and the branch
    // below depend on them
    let stdin_relay = cfg.stdin_relay_requested();
    let attaches_late = cfg.attaches_late();
    let engine = Engine::spawn(cfg).map_err(AttachFailure::Spawn)?;
    // published before the handshake and the registrations below, not
    // after them: the window this pid identifies a child through is
    // exactly the window in which the child can stop answering, and a
    // diagnostic that names it only once the attach is nearly done cannot
    // describe the failure anybody would be hunting
    spawned.store(engine.pid(), Ordering::SeqCst);
    crate::vlog::log_with("engine", || {
        format!("spawned pid={} stdin_relay={stdin_relay}", engine.pid())
    });
    let Some((width, height, surfaces)) = start() else {
        crate::vlog::log("engine", "no terminal size ever came; killing the child");
        // `Engine`'s own `Drop` is the kill and the reap (see its impl):
        // dropping it here is what performs them, and returning without it
        // is what leaves the stray nvim behind
        drop(engine);
        return Err(AttachFailure::Attach(EngineError::Closed));
    };
    if !attaches_late {
        let names: Vec<&str> = surfaces.iter().copied().map(Ext::as_str).collect();
        engine
            .handle
            .ui_attach_with_stdin_relay(width, height, &names)
            .map_err(AttachFailure::Attach)?;
        crate::vlog::log_with("engine", || {
            format!("attached ahead of startup surfaces={names:?}")
        });
    }
    // resolved here rather than at the call site: this waits on a channel
    // the capability probe fills, and everything above it is work that must
    // not be held up for a terminal's reply (see `attach_in_background`)
    let residue = residue();
    // typed ahead of the takeover, so no key of view's is registered yet
    let notations = view_tui::keys::encode_residue_bytes(&residue, &[]);
    log_replay(notations.len(), "terminal probe");
    // best-effort, matching this project's original startup ordering: a
    // write failure here means the connection is already gone, which the
    // caller discovers through the engine's own EngineDown path moments
    // later rather than through this loop
    for notation in notations {
        let _ = engine.handle.input(&notation);
    }
    Ok(engine)
}

/// Takes the attach a launch owes once its engine was attached ahead of
/// its startup, so its `VimEnter` sends no second one, and returns it with
/// the settle the attached engine is asked for (`Dvr::settle_attached`),
/// whose reading sizes a later replacement's start bound.
pub(crate) fn attached_early(model: &mut Model) -> (Option<RpcCall>, Vec<Effect>) {
    let attach = model.takes_attach();
    (attach, model.dvr.settle_attached())
}

/// Logs, under the `"startup"` `VIEW_LOG` topic, that `count` keys typed
/// before the engine was ready are being handed to it, and which window
/// held them. One line per replay and none when nothing was held, so the
/// key path itself logs nothing per key.
fn log_replay(count: usize, held_by: &str) {
    if count > 0 {
        crate::vlog::log_with("startup", || {
            format!("replaying {count} keys held by the {held_by}")
        });
    }
}

/// Replaces a failed engine with a fresh one, spawned the same way
/// [`spawn_and_attach`] spawns the first: its `VimEnter` hook, its
/// `view_bridge` group and its surface-claimant probe all ride the spawn's
/// own `--cmd` arguments, so a replacement is armed in the one order that
/// has ever been correct rather than in a second copy of it. The UI goes on
/// afterwards, from the loop, exactly as the first start's did (see
/// [`view_core::model::Model::takes_attach`]) -- unless the replacement is
/// one nvim will not run headless, which is what `attach` is for: it yields
/// the session's pending attach, and is left uncalled (and so the attach
/// left pending for `VimEnter`) wherever the replacement does attach late.
/// A swap recovery is the case that reaches it
/// ([`EngineConfig::attaches_late`]).
///
/// `cfg` therefore carries the grid's own target size, not the raw
/// terminal's: the chrome the session already reserved (the statusline row,
/// most notably) was reserved by a resize the dead engine was told about and
/// the fresh one has never heard of, so starting at the terminal's full
/// height would put the statusline one row below the screen -- the same
/// failure `NativeSession::load`'s own resize exists to prevent at startup.
///
/// The engine being replaced is torn down here, in place, and then kept:
/// the teardown is [`Engine::kill_exit`], so no replacement is ever brought
/// up alongside a live connection -- but the caller still holds
/// the corpse when this returns, whichever way it returned. That is what
/// lets a failed attempt be retried: a session whose replacement could not
/// be started has no second engine to report through, and one that had
/// dropped its first has nothing to keep painting with either.
pub(crate) fn respawn_engine(
    engine: &mut Engine,
    cfg: EngineConfig,
    attach: impl FnOnce() -> Option<RpcCall>,
) -> Result<Engine, AttachFailure> {
    // on every attempt, not only the first: a child already reaped reports
    // its cached status and this returns at once. `kill_exit`, never
    // `wait_exit`: a restart reached with the child still alive is one the
    // user's unsaved work depends on getting back off the swap file, and
    // `wait_exit`'s opening `qa!` is what deletes it (see `kill_exit`)
    let _ = engine.kill_exit();
    spawn_replacement(cfg, attach)
}

/// The spawn half of [`respawn_engine`], for a caller whose engine has
/// already stopped: spawns from `cfg` and attaches the one replacement nvim
/// will not run headless. Blocks for the spawn's handshake.
pub(crate) fn spawn_replacement(
    cfg: EngineConfig,
    attach: impl FnOnce() -> Option<RpcCall>,
) -> Result<Engine, AttachFailure> {
    let stdin_relay = cfg.stdin_relay_requested();
    let attaches_late = cfg.attaches_late();
    let grid = cfg.late_attach();
    let engine = Engine::spawn(cfg).map_err(AttachFailure::Spawn)?;
    crate::vlog::log_with("engine", || {
        format!(
            "restarted pid={} stdin_relay={stdin_relay} grid={grid:?} late={attaches_late}",
            engine.pid()
        )
    });
    if !attaches_late {
        if let Some(RpcCall::UiAttach {
            width,
            height,
            surfaces,
            stdin_relay,
        }) = attach()
        {
            let names: Vec<&str> = surfaces.iter().copied().map(Ext::as_str).collect();
            if stdin_relay {
                engine
                    .handle
                    .ui_attach_with_stdin_relay(width, height, &names)
            } else {
                engine.handle.ui_attach(width, height, &names)
            }
            .map_err(AttachFailure::Attach)?;
            crate::vlog::log_with("engine", || {
                format!("restart attached ahead of startup surfaces={names:?}")
            });
        }
    }
    Ok(engine)
}

/// What [`attach_in_background`]'s thread waits for before it hands its
/// engine back: the runtime loop's sender, whose one use here is the
/// [`Msg::EngineReady`] marker, and the terminal size and `ext_*` surfaces
/// the one child that still attaches here needs
/// ([`EngineConfig::attaches_late`]). None of them exists until `Term::init`
/// has returned and `view.toml` has been read, and an ordinary child's own
/// startup depends on none of them, which is why the thread starts without
/// them -- and why their absence is the signal that no session will ever run.
type AttachStart = (crate::wake::LoopSender, u16, u16, Vec<Ext>);

/// Sends `EngineReady` once the attach thread ends, however it ends, so a
/// wait on the attach always wakes.
struct ReadyOnEnd(crate::wake::LoopSender);

impl Drop for ReadyOnEnd {
    fn drop(&mut self) {
        let _ = self.0.send(Msg::EngineReady);
    }
}

/// Runs [`spawn_and_attach`] on a background thread so a slow-starting
/// nvim can never delay [`paint_shell_frame`], and returns the
/// [`AttachGuard`] that owns it: the child starts immediately, the loop
/// sender reaches it later through [`AttachGuard::release`], and its result
/// is read exactly once, success or failure, through
/// [`AttachGuard::engine_result`]. The same background thread then sends
/// `Msg::EngineReady` down the sender `release` handed it, so
/// [`drain_pre_attach`]'s blocking loop wakes deterministically instead of
/// polling, with no timer and no poll.
///
/// # Ordering: no pump message can ever precede `EngineReady` in `msg_tx`
///
/// This function never calls [`Engine::start_pump`] -- `main.rs` is the
/// only caller of `start_pump` in the whole process, and it only calls it
/// after `drain_pre_attach` has already returned, having observed this
/// exact `EngineReady` send or a channel disconnect. `Engine::start_pump`
/// -> `attach_sink` (`view-engine`'s `damage` module) is the *only* code
/// path that connects the engine's pump (and therefore any
/// `Msg::RedrawReady`, `Msg::EngineRequest`, or `Msg::EngineStopped`) to
/// `msg_tx` at all -- before it runs, those messages stay staged in the
/// pump's own presink, untouched by anything reading `msg_tx`; once it
/// runs, it returns what was staged instead of sending it (see
/// `attach_sink`'s doc comment), for [`run_cutover`] to resolve directly.
/// Since `start_pump` cannot be called until strictly after this
/// `EngineReady` send has already been consumed by `drain_pre_attach`, it
/// is structurally impossible -- not merely unobserved in testing -- for a
/// pump-routed message to reach `msg_tx` (by send or by being handed back
/// through `SinkCutover`) ahead of `EngineReady`. This is why
/// `drain_pre_attach`'s catch-all match arm for "any other message kind" is
/// correct rather than merely lucky: there is no other kind of message this
/// loop could ever see before `EngineReady`, besides `Msg::Key` and
/// `Msg::Resized` from the input thread.
pub fn attach_in_background(cfg: EngineConfig) -> AttachGuard {
    attach_in_background_with(cfg, |cfg, spawned, start, residue| {
        // ahead of the spawn, since nvim looks for the launch's swaps when
        // it opens the files
        crate::dvr::branch::restore_swap_copies();
        spawn_and_attach(cfg, spawned, start, residue)
    })
}

/// The start the attach waits for, handed to the attach body.
type StartWait<'a> = Box<dyn FnOnce() -> Option<(u16, u16, Vec<Ext>)> + 'a>;

/// [`attach_in_background`] with the body that spawns and attaches given
/// as `body`.
fn attach_in_background_with(
    cfg: EngineConfig,
    body: impl FnOnce(
            EngineConfig,
            &AtomicU32,
            StartWait<'_>,
            Box<dyn FnOnce() -> Vec<u8> + '_>,
        ) -> Result<Engine, AttachFailure>
        + Send
        + 'static,
) -> AttachGuard {
    let (result_tx, result_rx) = std::sync::mpsc::sync_channel(1);
    let (start_tx, start_rx) = std::sync::mpsc::sync_channel(1);
    let (residue_tx, residue_rx) = std::sync::mpsc::sync_channel(1);
    let pid = Arc::new(AtomicU32::new(0));
    let spawned = Arc::clone(&pid);
    let attach = view_proc::spawn_thread("view-attach", move || {
        let mut started: Option<ReadyOnEnd> = None;
        // a panic still owes the loop its EngineReady, below; the result
        // channel stays empty, which the caller reads as no result
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            body(
                cfg,
                &spawned,
                Box::new(|| {
                    let (msg_tx, width, height, surfaces) = start_rx.recv().ok()?;
                    started = Some(ReadyOnEnd(msg_tx));
                    Some((width, height, surfaces))
                }),
                // a sender dropped without ever sending (a caller that
                // failed between here and its own probe) reads as "nothing
                // was typed", which is what an empty residue already means
                Box::new(|| residue_rx.recv().unwrap_or_default()),
            )
        }));
        // a spawn that failed before the size was ever asked for still owes
        // its caller a report, and the sender it is reported over is the
        // one that arrives with that size: this waits for it rather than
        // dropping the failure. Nothing arrives at all only when the
        // terminal itself never came up -- and then the caller is already
        // returning that error, with no loop left to wake.
        let Some(ready) =
            started.or_else(|| start_rx.recv().ok().map(|(msg_tx, ..)| ReadyOnEnd(msg_tx)))
        else {
            return;
        };
        if let Ok(result) = result {
            let _ = result_tx.send(result);
        }
        drop(ready);
    });
    AttachGuard {
        start_tx: Some(start_tx),
        residue_tx: Some(residue_tx),
        attach: attach.ok(),
        engine_rx: result_rx,
        pid,
        armed: true,
    }
}

/// Owns the background attach, and the nvim it spawned, until the caller
/// has the attach's result in hand.
///
/// Every `?` between the spawn and that result -- `Term::init` itself, the
/// shell frame, the probe's second window, opening the input handle -- is
/// an exit from a process that has a live `nvim --embed` child and no
/// remaining path to it: nothing downstream ever attaches, and nothing
/// left in the process knows the child exists. This guard is what makes
/// that unrepresentable rather than a list of call sites to remember: its
/// [`Drop`] kills and reaps whatever the attach produced, so a new early
/// return added between those two points is safe by construction.
///
/// It owns *both* channels the attach thread can block on, and that is
/// load-bearing rather than tidy: a sender left in `main` outlives the
/// guard (locals drop in reverse declaration order), so `Drop` would join
/// a thread parked on a channel nothing can ever disconnect, and an
/// editor that failed to paint its first frame would hang holding the very
/// child this exists to kill.
pub struct AttachGuard {
    /// Dropping this is what tells the attach thread no session is coming.
    start_tx: Option<SyncSender<AttachStart>>,
    /// Dropping this is what tells it no probe residue is coming, which is
    /// the last thing an attach that already succeeded waits for.
    residue_tx: Option<SyncSender<Vec<u8>>>,
    attach: Option<JoinHandle<()>>,
    engine_rx: Receiver<Result<Engine, AttachFailure>>,
    /// The spawned child, `0` until it exists; see [`Self::pid`].
    pid: Arc<AtomicU32>,
    armed: bool,
}

impl AttachGuard {
    /// Hands the attach the loop sender it announces itself over and the
    /// terminal facts the one attaching child still needs (see
    /// [`spawn_and_attach`]), releasing it to finish and report.
    pub fn release(
        &self,
        msg_tx: crate::wake::LoopSender,
        width: u16,
        height: u16,
        surfaces: Vec<Ext>,
    ) {
        // a receiver already gone means the attach thread ended early, and
        // the failure it ended with is already in `engine_rx` for
        // `engine_result` to report
        let _ = self
            .start_tx
            .as_ref()
            .map(|start_tx| start_tx.send((msg_tx, width, height, surfaces)));
    }

    /// Hands the attach the capability probe's leftover bytes, the last
    /// thing it waits for (see [`spawn_and_attach`]).
    pub fn send_residue(&self, residue: Vec<u8>) {
        let _ = self
            .residue_tx
            .as_ref()
            .map(|residue_tx| residue_tx.send(residue));
    }

    /// Blocks for the attach's result and disarms: from here the caller
    /// owns the engine, and dropping this guard does nothing.
    ///
    /// Disarming only on `Ok` is the point of the `if let`: an `Err` means
    /// the caller was handed no engine at all, so the guard is still the
    /// only thing that can kill one.
    ///
    /// # Errors
    ///
    /// Returns [`RecvError`] if the attach thread ended without producing
    /// a result at all.
    pub fn engine_result(&mut self) -> Result<Result<Engine, AttachFailure>, RecvError> {
        let result = self.engine_rx.recv();
        if result.is_ok() {
            self.armed = false;
        }
        result
    }

    /// The `nvim` this attach spawned, once it exists -- `None` before the
    /// spawn, and for a spawn that never got a process at all.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        match self.pid.load(Ordering::SeqCst) {
            0 => None,
            pid => Some(pid),
        }
    }
}

impl Drop for AttachGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // both, and both before the join: whichever of the two the thread
        // is parked on, a disconnected channel is what returns it
        self.start_tx.take();
        self.residue_tx.take();
        // the thread is what owns the engine until it sends it, so the join
        // is what makes "there is nothing left running" true rather than
        // eventually true
        if let Some(attach) = self.attach.take() {
            let _ = attach.join();
        }
        // `Engine`'s own `Drop` is the kill and the reap: taking the result
        // out of the channel and letting it fall here is what runs them
        let killed = self.engine_rx.try_recv().is_ok();
        crate::vlog::log_with("engine", || {
            format!(
                "attach abandoned before its result was read (pid={:?} attached={killed})",
                self.pid()
            )
        });
    }
}

/// The pre-attach window's buffered input, for [`run_cutover`] to replay
/// directly through `update()`/`Executor` (never by re-enqueuing onto the
/// bounded channel `msg_tx` -- see `run_cutover`'s doc comment for why)
/// once attach completes.
pub struct DrainedInput {
    /// The most recent terminal size observed during the window, if it was
    /// resized at all. Only the latest matters at cutover: an intermediate
    /// size mid-resize is already stale by the time attach completes, and
    /// there is no engine yet during the window to notify of any of them.
    pub resize: Option<(u16, u16)>,
    /// Buffered keystrokes, oldest first.
    pub keys: Vec<Key>,
    /// `Effect::ScheduleToastExpiry` owed by every native notice this
    /// window's key-ring overflow pushed (via
    /// `EngineModel::record_native_notice`), buffered rather than run: no
    /// executor exists yet at the point this window drains (`main.rs`
    /// builds one strictly after `drain_pre_attach` returns), so there is
    /// nothing to hand the effect to. The caller runs these once its own
    /// executor exists -- see `main.rs`'s cutover setup -- which still
    /// starts the toast's clock before `runtime::run`'s loop does anything
    /// else, never silently drops it.
    pub toast_effects: Vec<Effect>,
}

/// Drains `msg_rx` until [`attach_in_background`]'s `Msg::EngineReady`
/// marker arrives, buffering every `Msg::Key` seen in the meantime into a
/// bounded ring of [`KEY_RING_CAPACITY`] (oldest dropped first once full,
/// each drop repainting an updated toast through
/// `EngineModel::record_native_notice` -- the same classify/history/expiry
/// choke point every other locally-synthesized notice goes through, never
/// silent), and tracking the latest `Msg::Resized` seen, if any.
///
/// No other message kind can reach `msg_rx` before `EngineReady` -- see
/// [`attach_in_background`]'s doc comment for the ordering argument. A
/// paste or mouse event is still out of this window's scope even though it
/// is unreachable here in practice: there is no engine yet to forward
/// either to, and only keystrokes and the terminal size are retained
/// across the window.
///
/// Delegates the drop-overflow repaint to [`drain_pre_attach_with`] so the
/// accumulation logic itself (the part [`Msg`] kind does what, and which
/// one wins on conflict) is testable without a live [`Term`], which
/// `cargo test` cannot construct outside a real tty.
#[cfg_attr(not(unix), allow(unused_variables))]
pub fn drain_pre_attach(
    msg_rx: &Receiver<Msg>,
    msg_tx: &crate::wake::LoopSender,
    model: &mut Model,
    term: &mut Term,
    input: crate::runtime::TermInput<'_>,
    term_size: &view_tui::terminal::TermSizeCell,
) -> DrainedInput {
    let repaint = |model: &mut Model| {
        let surface = view_surface::render(model);
        let _ = term.draw_surface(model, &surface, &view_core::grid::GridDamage::full());
    };
    #[cfg(unix)]
    {
        drain_pre_attach_polled(msg_rx, msg_tx, model, input, term_size, repaint)
    }
    #[cfg(not(unix))]
    {
        drain_pre_attach_with(msg_rx, model, repaint)
    }
}

/// The unix pre-attach wait: the same fd readiness poll the runtime loop
/// sleeps in, over the terminal handle and the wake pipe, with every ready
/// terminal event decoded inline (`view-tui`'s drain) and absorbed through
/// the same [`PreAttach`] accumulator the channel-driven wait uses --
/// pre-attach keys still land in the bounded ring, oldest evicted first,
/// and are replayed in order at cutover. `Msg::EngineReady` still arrives
/// through the channel from the attach thread, whose wake-wired send is
/// what interrupts the poll.
///
/// A failing poll degrades to the channel-only blocking wait: attach
/// completion still terminates the window (the attach thread's send is
/// unconditional), at the cost of any keys typed during it -- the same
/// loss profile the input-thread design had when its thread died.
#[cfg(unix)]
fn drain_pre_attach_polled(
    msg_rx: &Receiver<Msg>,
    msg_tx: &crate::wake::LoopSender,
    model: &mut Model,
    input: &mut view_tui::input::InputSource,
    term_size: &view_tui::terminal::TermSizeCell,
    mut repaint: impl FnMut(&mut Model),
) -> DrainedInput {
    use std::sync::mpsc::TryRecvError;

    let Some(waker) = msg_tx.waker() else {
        // no waker wired means no poll to interrupt: the blocking
        // channel wait is the only correct wait left
        return drain_pre_attach_with(msg_rx, model, repaint);
    };
    let mut state = PreAttach::new();
    let opened = Instant::now();
    let mut said_slow = false;
    'window: loop {
        loop {
            match msg_rx.try_recv() {
                Ok(msg) => {
                    if state.absorb(msg, model, &mut repaint) {
                        break 'window;
                    }
                }
                Err(TryRecvError::Disconnected) => break 'window,
                Err(TryRecvError::Empty) => break,
            }
        }
        waker.clear();
        // re-checked after the rearm, mirroring the runtime loop's own
        // lost-wakeup guard (see `runtime`'s unified wait)
        match msg_rx.try_recv() {
            Ok(msg) => {
                if state.absorb(msg, model, &mut repaint) {
                    break 'window;
                }
                continue 'window;
            }
            Err(TryRecvError::Disconnected) => break 'window,
            Err(TryRecvError::Empty) => {}
        }
        // the deadline rides the poll this wait already sleeps in rather
        // than arming a clock of its own, and is dropped once the line has
        // been said so a long wait sleeps uninterrupted as before
        let until_slow = (!said_slow).then(|| SLOW_ATTACH_AFTER.saturating_sub(opened.elapsed()));
        match crate::wake::poll_readiness(input, waker, until_slow) {
            Ok(ready) => {
                if ready.input {
                    let mut events = Vec::new();
                    input.drain(term_size, |msg| events.push(msg));
                    for msg in events {
                        if state.absorb(msg, model, &mut repaint) {
                            break 'window;
                        }
                    }
                }
                if slow_attach_due(opened, said_slow) {
                    said_slow = true;
                    state.note_slow_attach(model, &mut repaint);
                }
            }
            Err(_) => loop {
                match msg_rx.recv() {
                    Ok(msg) => {
                        if state.absorb(msg, model, &mut repaint) {
                            break 'window;
                        }
                    }
                    Err(_) => break 'window,
                }
            },
        }
    }
    state.finish()
}

/// Whether the slow-attach line is due: the window has been open for
/// [`SLOW_ATTACH_AFTER`] and has not said so yet.
///
/// A predicate rather than an inline condition so both halves of the rule
/// -- silence under the threshold, exactly one line over it -- are provable
/// without a live terminal, which the poll-driven wait it guards needs and
/// `cargo test` cannot construct.
fn slow_attach_due(opened: Instant, said: bool) -> bool {
    !said && opened.elapsed() >= SLOW_ATTACH_AFTER
}

/// The accumulation logic behind [`drain_pre_attach`], generic over the
/// overflow repaint so tests can supply a no-op (or call-counting) closure
/// instead of a real [`Term`]. Also the whole wait off unix, where input
/// arrives through the channel from the dedicated input thread.
fn drain_pre_attach_with(
    msg_rx: &Receiver<Msg>,
    model: &mut Model,
    mut repaint: impl FnMut(&mut Model),
) -> DrainedInput {
    let mut state = PreAttach::new();
    let opened = Instant::now();
    let mut said_slow = false;
    loop {
        // the same deadline the polled wait rides, on the wait this side
        // has: bounded until the line has been said and unbounded after,
        // so a long attach sleeps through the rest of the window. Without
        // it a Windows session -- and a unix one that fell back here --
        // sat on a blank shell frame saying nothing, because the notice
        // lived in a poll this wait never enters
        let bound = (!said_slow).then(|| SLOW_ATTACH_AFTER.saturating_sub(opened.elapsed()));
        // a recv error means every producer is gone: nothing left to wait
        // for
        let received = match bound {
            Some(bound) => match msg_rx.recv_timeout(bound) {
                Ok(msg) => Some(msg),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match msg_rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => break,
            },
        };
        if let Some(msg) = received {
            if state.absorb(msg, model, &mut repaint) {
                break;
            }
        }
        // after every return and not only after a timeout, which is where
        // the polled wait checks it too: a user typing at a stalled attach
        // keeps this wait returning messages, and a line owed only to
        // silence would never be said to the one person waiting on it
        if slow_attach_due(opened, said_slow) {
            said_slow = true;
            state.note_slow_attach(model, &mut repaint);
        }
    }
    state.finish()
}

/// The pre-attach window's accumulator, shared by the channel-driven and
/// poll-driven waits so the two cannot drift in what a message does to the
/// buffered state.
struct PreAttach {
    ring: KeyRing,
    resize: Option<(u16, u16)>,
    dropped: u32,
    toast_effects: Vec<Effect>,
}

impl PreAttach {
    fn new() -> Self {
        Self {
            ring: KeyRing::new(KEY_RING_CAPACITY),
            resize: None,
            dropped: 0,
            toast_effects: Vec::new(),
        }
    }

    /// Raises the one notice a slow attach is owed, through the same
    /// family choke point every other locally-synthesized line goes
    /// through, and repaints so it is on screen while the wait continues.
    fn note_slow_attach(&mut self, model: &mut Model, mut repaint: impl FnMut(&mut Model)) {
        self.toast_effects.extend(
            model
                .engine
                .record_native_notice_once(SLOW_ATTACH_FAMILY, format!("{SLOW_ATTACH_FAMILY}...")),
        );
        repaint(model);
    }

    /// Folds one message into the window's state, returning `true` when
    /// the window is over (`Msg::EngineReady` observed).
    fn absorb(&mut self, msg: Msg, model: &mut Model, mut repaint: impl FnMut(&mut Model)) -> bool {
        match msg {
            Msg::Key(key) => {
                if self.ring.push(key) {
                    self.dropped = self.dropped.saturating_add(1);
                    let dropped = self.dropped;
                    let (plural, was) = if dropped == 1 {
                        ("", "was")
                    } else {
                        ("s", "were")
                    };
                    // through the family mechanism rather than
                    // `replace_last`: the line this count means to overwrite
                    // is the one it wrote itself, and nvim's `replace_last`
                    // names nvim's own previous message instead -- pointed at
                    // a native line it either finds nothing and stacks one
                    // entry per dropped keystroke, or finds whichever native
                    // line happens to stand last and destroys it
                    let text = format!(
                        "{KEY_OVERFLOW_FAMILY}, so {dropped} keystroke{plural} {was} dropped."
                    );
                    self.toast_effects.extend(
                        model
                            .engine
                            .record_native_notice_once(KEY_OVERFLOW_FAMILY, text),
                    );
                    repaint(model);
                }
                false
            }
            Msg::Resized { width, height } => {
                // applied to the model here, not only carried to the
                // cutover: the overflow repaint above paints from the
                // model's terminal size, so a resize that arrives during
                // the attach window would otherwise leave every repaint
                // for the rest of that window addressing rows and columns
                // the terminal no longer has. Still carried, because the
                // cutover owes nvim its own `TryResize` and this window has
                // no engine to send one to.
                model.term_width = width;
                model.term_height = height;
                self.resize = Some((width, height));
                false
            }
            // applied to the model here for the same reason a resize is:
            // the first frame the loop paints reads the model's
            // capabilities, and this window is the one place a late answer
            // has no loop to reach. No repaint of its own -- the shell
            // frame carries no cell a tier changes, so the cutover is
            // early enough.
            //
            // Logged through the loop's own path rather than beside it: the
            // last `caps tier=` line is the session's record of what it
            // settled at, and a reader cannot be asked to know which side
            // of the attach the answer happened to land on.
            Msg::CapsAnsweredLate(caps) => {
                crate::vlog::log_msg(&msg);
                model.caps = caps
                    .with_cell_px(model.caps.cell_px.or(caps.cell_px))
                    .with_tmux_clients(model.caps.tmux.clients);
                false
            }
            Msg::TmuxClients(clients) => {
                crate::vlog::log_msg(&msg);
                model.caps = model.caps.with_tmux_clients(clients);
                false
            }
            Msg::EngineReady => {
                // the wait it describes is over, and a line about a wait
                // that has ended would sit on top of the first real frame
                // for the rest of its transient lifetime
                let _ = model.engine.withdraw_native_notice(SLOW_ATTACH_FAMILY);
                true
            }
            // structurally unreachable before EngineReady (see
            // attach_in_background's doc comment); kept for the same
            // defensive-totality reason update()'s own no-op arms are
            _ => false,
        }
    }

    fn finish(mut self) -> DrainedInput {
        DrainedInput {
            resize: self.resize,
            keys: self.ring.drain(),
            toast_effects: self.toast_effects,
        }
    }
}

/// Everything [`run_cutover`] needs to resolve, gathered by the caller from
/// `Engine::start_pump`'s `SinkCutover` (`presink`, and `pending_redraw`
/// once resolved via `DamagePump::take_damage`) and [`drain_pre_attach`]'s
/// [`DrainedInput`] (`resize`, `keys`). A plain data bundle rather than
/// separate parameters: `run_cutover` already takes the channel/executor
/// seam alongside it, and folding the four staged-state fields into one
/// struct keeps the call site self-describing instead of four
/// same-shaped-looking positional arguments.
pub(crate) struct CutoverInput {
    pub presink: Vec<Msg>,
    pub pending_redraw: Vec<UiEvent>,
    pub resize: Option<(u16, u16)>,
    pub keys: Vec<Key>,
}

/// What [`run_cutover`] decides once every staged message and buffered
/// input has been resolved.
pub(crate) enum CutoverOutcome {
    /// Every stage resolved with `Flow::Continue`, or the engine connection
    /// was lost partway through -- discovered cleanly by `runtime::run`'s
    /// own loop once it starts, the same way a mid-loop write failure
    /// already is. The caller proceeds to `runtime::run`.
    Continue,
    /// `update()` produced `Effect::Quit` while resolving a presink message
    /// (nvim exited before the runtime loop ever started running). The
    /// caller exits with this code without calling `runtime::run`.
    Quit(i32),
}

/// Resolves everything staged at cutover -- pending damage, presink
/// messages, then the pre-attach input buffer (latest resize, then every
/// key, oldest first) -- directly through `runtime::dispatch`, in that
/// order, then returns so the caller can start `runtime::run`. Never sends
/// into `msg_tx`; see the "why nothing here can block" section below.
///
/// Order matches arrival: presink messages and pending damage were both staged before this call
/// ever ran (see `view_engine::damage::PumpShared::attach_sink`'s doc comment), so they resolve
/// first, damage ahead of the presink because a startup blocked on a reply this call is about to
/// send cannot have drawn anything since; every key not yet delivered when this call runs (queued
/// in `msg_tx` by the non-unix input thread, or still in the kernel's tty queue for the unix inline
/// drain) was typed after `drain_pre_attach` observed `Msg::EngineReady`, which is after every key
/// in `keys` was already buffered, so applying `keys` here, before either source is read again by
/// `runtime::run`'s loop, reproduces arrival order exactly. The resize (if any) is applied before
/// the keys typed at that size, so nvim sees the final pre-attach terminal size first. A presink
/// `Msg::EngineStopped` is translated to `Msg::EngineDown` exactly like `runtime::run`'s own loop
/// translates a live one (see `view_core::msg`'s module doc comment): `dispatch` does not replicate
/// that loop-specific mapping itself, since it is otherwise unreachable from the
/// `Msg::Key`/`Msg::Resized` messages replay sends. Between the staged traffic and the replayed
/// input sits `Msg::EngineAttached`, the one announcement this call makes rather than replays: it
/// comes after the presink because a connection that died on the way up says so there, and asking a
/// dead connection anything ahead of that
/// would lose the exit that saying carries.
///
/// # Why nothing here can ever block on `msg_tx`
///
/// Every stage resolves through `runtime::dispatch`, which drives
/// `update()` -> `Executor` directly and never references `mpsc` at all
/// (see `dispatch`'s own doc comment). No channel end appears in this
/// signature, so reintroducing a send here is a compile error, not a
/// runtime hazard a test has to catch. `main.rs` calls this strictly
/// after `Engine::start_pump` has already returned its `SinkCutover`
/// (never sent into `msg_tx`, see `attach_sink`'s doc comment) and
/// strictly before `runtime::run`'s loop starts consuming `msg_tx`, so
/// this is the one place in the whole process that resolves messages
/// staged before a consumer of `msg_tx` existed.
///
/// That includes nvim's `VimEnter`, which is why `native` is threaded here
/// rather than only into `runtime::run`: a config that sources quickly fires
/// `VimEnter` before the sink attaches, so the presink is the ordinary place
/// this session's takeover and key registration are triggered from.
pub(crate) fn run_cutover<E: crate::engine_ops::EngineOps>(
    model: &mut Model,
    executor: &crate::runtime::Executor<E>,
    follow_ups: &mut crate::runtime::FollowUps<'_>,
    input: CutoverInput,
    engine_stopped_exit: impl FnOnce() -> view_core::msg::ExitInfo,
) -> CutoverOutcome {
    let CutoverInput {
        presink,
        pending_redraw,
        resize,
        keys,
    } = input;
    let mut engine_alive = true;
    let mut engine_stopped_exit = Some(engine_stopped_exit);

    // ahead of the presink, which is the wire order: nvim sends no UI event
    // at all before a UI attaches, and the attach this window's `VimEnter`
    // performs is in the presink, so damage staged here belongs to a
    // connection that was already attached -- a restart's. Its own failure
    // is noted rather than returned on, because the presink below is where a
    // connection that died on the way up says so, and that saying still has
    // to become an exit.
    if !pending_redraw.is_empty() {
        engine_alive =
            crate::runtime::dispatch(model, executor, follow_ups, Msg::Redraw(pending_redraw))
                == crate::runtime::Flow::Continue;
    }

    for msg in presink {
        let msg = match msg {
            Msg::EngineStopped { reason, .. } => {
                model.fatal_reason = reason;
                let exit = engine_stopped_exit.take().map_or(
                    view_core::msg::ExitInfo {
                        code: None,
                        by_signal: false,
                    },
                    |f| f(),
                );
                Msg::EngineDown(exit)
            }
            other => other,
        };
        match crate::runtime::dispatch(model, executor, follow_ups, msg) {
            crate::runtime::Flow::Continue => {}
            crate::runtime::Flow::Quit(code) => return CutoverOutcome::Quit(code),
            // a restart chosen during the cutover is the same teardown here
            // as a lost engine: the fresh connection this window is still
            // establishing is the one that would be torn down, and startup
            // has no steady-state loop to bring a replacement back into
            crate::runtime::Flow::EngineLost | crate::runtime::Flow::RestartEngine => {
                engine_alive = false;
                break;
            }
        }
    }

    // after the connection's own staged traffic and before anything replayed
    // from the terminal: the staged messages are the only place a connection
    // that died on the way up says so, and that saying has to be translated
    // into an exit before anything else is asked of it. Still ahead of the
    // steady-state loop, which is what the reading needs -- the connection
    // this asks about can park itself at a prompt nobody answers, so waiting
    // for it to announce it finished starting would wait forever (see
    // `SWAP_RECOVERY_PROBE`)
    if engine_alive {
        match crate::runtime::dispatch(model, executor, follow_ups, Msg::EngineAttached) {
            crate::runtime::Flow::Continue => {}
            crate::runtime::Flow::Quit(code) => return CutoverOutcome::Quit(code),
            crate::runtime::Flow::EngineLost | crate::runtime::Flow::RestartEngine => {
                engine_alive = false;
            }
        }
    }

    if engine_alive {
        if let Some((width, height)) = resize {
            engine_alive = crate::runtime::dispatch(
                model,
                executor,
                follow_ups,
                Msg::Resized { width, height },
            ) == crate::runtime::Flow::Continue;
        }
    }
    // skipped entirely once an earlier write already reported the engine
    // gone: further replayed input would fail the same way, and
    // runtime::run's own loop discovers the same failure cleanly once its
    // pump is attached
    if engine_alive {
        log_replay(keys.len(), "attach window");
        for key in keys {
            if crate::runtime::dispatch(model, executor, follow_ups, Msg::Key(key))
                != crate::runtime::Flow::Continue
            {
                break;
            }
        }
    }
    CutoverOutcome::Continue
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    #[cfg(unix)]
    use view_test_support::ScratchDir;

    fn key(notation: &str) -> Key {
        Key {
            notation: notation.to_string(),
        }
    }

    /// A launch attached ahead of its startup owes no second attach, and
    /// its engine is asked to settle, so the launch's own reading sizes a
    /// replacement's start bound.
    #[test]
    fn an_early_attach_takes_the_attach_and_asks_the_launch_to_settle() {
        let mut model = Model::with_term_size(80, 24);
        model.dvr.enable_at(1 << 20, (80, 24));
        let (attach, settle) = attached_early(&mut model);
        assert!(
            matches!(attach, Some(RpcCall::UiAttach { .. })),
            "{attach:?}"
        );
        assert!(!model.awaits_attach(), "VimEnter would attach again");
        assert!(
            matches!(
                settle.as_slice(),
                [Effect::Rpc(RpcCall::FlushReplay {
                    settle: Some(_),
                    ..
                })]
            ),
            "{settle:?}"
        );
        let (again, unasked) = attached_early(&mut model);
        assert!(again.is_none() && unasked.is_empty(), "asked twice");
    }

    // nvim reads piped stdin once, during startup, from the descriptor a UI
    // named in `stdin_fd` -- so this is the one spawn that keeps `--embed`'s
    // wait-for-attach barrier and the one `spawn_and_attach` still attaches
    // itself ([`EngineConfig::attaches_late`]). A child given the late-attach
    // geometry and a relay together must therefore still come up with its
    // content in buffer 1. Spawns a real nvim, matching `cli_live.rs`'s own
    // live-relay test and this crate's `task test` target, which already
    // documents "requires nvim >= 0.11 on PATH".
    #[cfg(unix)]
    #[test]
    fn a_relayed_stdin_keeps_the_barrier_and_reaches_the_child() {
        use std::os::fd::AsFd;

        let scratch = ScratchDir::new("startup-relayed-stdin").unwrap();
        let content = scratch.join("source.txt");
        std::fs::write(&content, "hello from the relay\n").unwrap();
        let source = std::fs::File::open(&content).unwrap();

        let cfg = EngineConfig::isolated()
            .with_arg("-")
            .with_stdin_relay(source.as_fd().try_clone_to_owned().unwrap())
            .with_late_attach(80, 24);
        assert!(
            !cfg.attaches_late(),
            "a relayed stdin must keep the wait-for-attach barrier, or nvim \
             reads its own RPC descriptor instead of the relayed one"
        );
        let mut engine = spawn_and_attach(
            cfg,
            &AtomicU32::new(0),
            || Some((80, 24, view_core::native::ext::ALL.to_vec())),
            Vec::new,
        )
        .unwrap();

        assert_eq!(
            engine.handle.eval_str("getline(1)").unwrap(),
            "hello from the relay",
            "spawn_and_attach must attach a relaying child itself, naming \
             `stdin_fd`, or the fd nvim was told to read from never gets \
             wired up at all"
        );
        let _ = engine.wait_exit();
    }

    /// The size the loop releases is what this spends on `nvim_ui_attach`
    /// for the one child it attaches itself, and the engine refuses a
    /// geometry below `view_core::model::ENGINE_MIN_SIZE` outright rather
    /// than clamping it the way its own TUI would. So a relaying child
    /// released with a terminal's raw 0x0 reading has no session at all,
    /// while the same child released with what `grid_target_for` answered
    /// the same reading with comes up and reads its pipe -- which is why
    /// `main.rs` releases the spawn's geometry and not the reading
    /// (`the_attach_is_released_with_the_size_the_spawn_was_seeded_with`
    /// there is the half that says it still does).
    #[cfg(unix)]
    #[test]
    fn an_attach_at_a_geometry_the_engine_refuses_leaves_no_session() {
        use std::os::fd::AsFd;

        let scratch = ScratchDir::new("startup-refused-attach-size").unwrap();
        let content = scratch.join("source.txt");
        std::fs::write(&content, "hello from the relay\n").unwrap();
        let source = std::fs::File::open(&content).unwrap();
        let floor = view_core::model::grid_target_for((0, 0), 0, false, 0);

        let spawned = AtomicU32::new(0);
        let refused = spawn_and_attach(
            EngineConfig::isolated()
                .with_arg("-")
                .with_stdin_relay(source.as_fd().try_clone_to_owned().unwrap())
                .with_late_attach(floor.0, floor.1),
            &spawned,
            || Some((0, 0, view_core::native::ext::ALL.to_vec())),
            Vec::new,
        );

        let outcome = match refused {
            Ok(_) => "the engine took the attach".to_string(),
            Err(AttachFailure::Spawn(err) | AttachFailure::Attach(err)) => err.to_string(),
        };
        assert!(
            outcome.contains("width") && outcome.contains("height"),
            "an attach released at 0x0 ended with `{outcome}` rather than \
             the engine's own refusal of the geometry, so releasing the \
             terminal's raw reading is no longer the failure this pins -- \
             the same child at {floor:?} is the contrast leg \
             (`a_relayed_stdin_keeps_the_barrier_and_reaches_the_child`)"
        );
        assert_reaped(spawned.load(Ordering::SeqCst));
    }

    /// A process that cannot bring its terminal up still spawned an nvim
    /// first, and the moment it returns that error there is nothing left
    /// holding the child: no attach will ever happen, no handle survives
    /// the return, and the editor stays resident until the user finds it.
    /// This is the half of that the attach thread owns -- a size that never
    /// arrives at all.
    #[cfg(unix)]
    #[test]
    fn a_size_that_never_arrives_leaves_no_nvim_behind() {
        let spawned = AtomicU32::new(0);
        let failed = spawn_and_attach(EngineConfig::isolated(), &spawned, || None, Vec::new);

        assert!(
            failed.is_err(),
            "an attach that never got a terminal size cannot report success"
        );
        let pid = spawned.load(Ordering::SeqCst);
        assert!(pid != 0, "the child was never spawned at all");
        assert_reaped(pid);
    }

    /// The other half, at the point it is most dangerous: the size did
    /// arrive, `ui_attach` succeeded, and the caller failed before it could
    /// hand over the probe's residue -- `paint_shell_frame` writing into a
    /// pty that has gone away, or `settle_probe` itself. The attach thread
    /// is parked in the residue wait at that moment, so the guard's `Drop`
    /// returns only if it disconnects that channel too: a residue sender
    /// living anywhere else outlives the guard, and this hangs forever
    /// holding the child it exists to kill.
    #[cfg(unix)]
    #[test]
    fn a_failure_before_the_residue_is_handed_over_leaves_no_nvim_behind() {
        let (raw_tx, _msg_rx) = std::sync::mpsc::sync_channel(MSG_CHANNEL_CAPACITY);
        let msg_tx =
            crate::wake::LoopSender::with_waker(raw_tx, crate::wake::LoopWaker::new().unwrap());

        let guard = attach_in_background(EngineConfig::isolated());
        guard.release(msg_tx, 80, 24, view_core::native::ext::ALL.to_vec());
        let pid = wait_for_spawn(&guard);

        drop(guard);

        assert_reaped(pid);
    }

    /// An attach that panics, before the start reaches it or after, still
    /// wakes the wait on it with `EngineReady`, and leaves no result.
    #[test]
    #[allow(clippy::panic)]
    fn an_attach_that_panics_still_wakes_the_wait_on_it() {
        let _watchdog = view_test_support::watchdog();
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(5));
        for after_start in [false, true] {
            let (raw_tx, msg_rx) = std::sync::mpsc::sync_channel(MSG_CHANNEL_CAPACITY);
            let mut guard =
                attach_in_background_with(EngineConfig::isolated(), move |_, _, start, _| {
                    if after_start {
                        let _ = start();
                    }
                    panic!("the attach fails");
                });
            guard.release(
                crate::wake::LoopSender::new(raw_tx),
                80,
                24,
                view_core::native::ext::ALL.to_vec(),
            );
            assert!(
                matches!(msg_rx.recv_timeout(deadline), Ok(Msg::EngineReady)),
                "after_start={after_start}"
            );
            assert!(guard.engine_result().is_err(), "after_start={after_start}");
        }
    }

    /// And the ordinary early return, after everything the attach waits on
    /// has been handed over: the engine is sitting in the result channel,
    /// owned by nobody the caller can still reach.
    #[cfg(unix)]
    #[test]
    fn dropping_the_guard_before_its_result_leaves_no_nvim_behind() {
        let (raw_tx, msg_rx) = std::sync::mpsc::sync_channel(MSG_CHANNEL_CAPACITY);
        let msg_tx =
            crate::wake::LoopSender::with_waker(raw_tx, crate::wake::LoopWaker::new().unwrap());

        let guard = attach_in_background(EngineConfig::isolated());
        guard.release(msg_tx, 80, 24, view_core::native::ext::ALL.to_vec());
        guard.send_residue(Vec::new());
        assert!(
            matches!(msg_rx.recv().unwrap(), Msg::EngineReady),
            "the attach thread announces itself once, with EngineReady"
        );
        let pid = guard.pid().expect("the attach spawned a child");

        drop(guard);

        assert_reaped(pid);
    }

    /// The pid is published the moment `Engine::spawn` returns, so this
    /// resolves during the handshake rather than at the end of the attach.
    ///
    /// The bound is a wedge, not a measurement: a fork that has not
    /// happened within it did not happen at all, so it is generous and
    /// scaled for the host rather than picked to fit one.
    #[cfg(unix)]
    fn wait_for_spawn(guard: &AttachGuard) -> u32 {
        let deadline =
            Instant::now() + view_test_support::host_deadline(std::time::Duration::from_secs(5));
        std::iter::repeat_with(|| guard.pid())
            .take_while(|_| Instant::now() < deadline)
            .find_map(|pid| {
                if pid.is_none() {
                    std::thread::yield_now();
                }
                pid
            })
            .expect("the attach never reported a spawned child")
    }

    /// Killed *and* reaped: a zombie is still a child this process left
    /// behind, and both checks below report one.
    #[cfg(unix)]
    fn assert_reaped(pid: u32) {
        let gone = if cfg!(target_os = "linux") {
            !std::path::Path::new(&format!("/proc/{pid}")).exists()
        } else {
            // `.output()`, and an unrunnable `ps` failing the test rather
            // than reading as an absent child: a check that cannot run is
            // the one result this assertion must never accept quietly
            !std::process::Command::new("ps")
                .args(["-p", &pid.to_string()])
                .output()
                .expect("`ps` has to run for this assertion to mean anything")
                .status
                .success()
        };
        assert!(
            gone,
            "pid {pid} is still around: startup left an nvim running with \
             nothing in the process able to reach it"
        );
    }

    /// Pins what makes the capability probe's second window free: the
    /// attach asks for the probe's residue only once its own work is done.
    ///
    /// `main` hands this thread a channel and then spends the wait for a
    /// slow terminal's replies on its own thread, so the two run at the
    /// same time. That only holds while the residue is read at the very end
    /// -- move the read up to the top of `spawn_and_attach` and the engine
    /// spawn stops overlapping the wait and starts queueing behind it, with
    /// nothing failing to say so.
    #[cfg(unix)]
    #[test]
    fn the_attach_asks_for_the_probe_residue_only_after_its_own_work() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;

        let start = Instant::now();
        let asked_after = Arc::new(AtomicU64::new(0));
        let recorder = Arc::clone(&asked_after);
        let mut engine = spawn_and_attach(
            EngineConfig::isolated(),
            &AtomicU32::new(0),
            || Some((80, 24, view_core::native::ext::ALL.to_vec())),
            move || {
                let elapsed = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
                recorder.store(elapsed, Ordering::SeqCst);
                Vec::new()
            },
        )
        .unwrap();
        let attached_after = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
        let asked_after = asked_after.load(Ordering::SeqCst);

        assert!(
            asked_after * 2 >= attached_after,
            "the residue was asked for {asked_after}us into an attach that \
             took {attached_after}us: everything before that point is time \
             the caller's own probe wait no longer overlaps"
        );
        let _ = engine.wait_exit();
    }

    #[test]
    fn ring_under_capacity_never_evicts_and_drains_in_order() {
        let mut ring = KeyRing::new(3);
        assert!(!ring.push(key("a")));
        assert!(!ring.push(key("b")));
        let drained = ring.drain();
        assert_eq!(
            drained
                .iter()
                .map(|k| k.notation.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn ring_at_capacity_evicts_oldest_and_keeps_arrival_order() {
        let mut ring = KeyRing::new(2);
        assert!(!ring.push(key("a")));
        assert!(!ring.push(key("b")));
        // over capacity: "a" (oldest) is evicted to make room for "c"
        assert!(ring.push(key("c")));
        let drained = ring.drain();
        assert_eq!(
            drained
                .iter()
                .map(|k| k.notation.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "c"]
        );
    }

    #[test]
    fn drain_empties_the_ring_so_a_second_drain_yields_nothing() {
        let mut ring = KeyRing::new(4);
        ring.push(key("x"));
        assert_eq!(ring.drain().len(), 1);
        assert!(ring.drain().is_empty());
    }

    /// A terminal that answers while nvim is still attaching answers into
    /// this window, which has no loop to hand the upgrade to: the tier has
    /// to land on the model here or the session paints the rest of its life
    /// at the one the probe settled for.
    #[test]
    fn a_capability_answer_inside_the_attach_window_still_reaches_the_model() {
        let (tx, rx) = std::sync::mpsc::sync_channel(MSG_CHANNEL_CAPACITY);
        let full = view_core::model::TermCaps::from_probe(true, true, true);
        tx.send(Msg::CapsAnsweredLate(full)).unwrap();
        tx.send(Msg::EngineReady).unwrap();

        let mut model = Model::with_term_size(80, 24);
        let _ = drain_pre_attach_with(&rx, &mut model, |_| {});

        assert_eq!(
            model.caps, full,
            "the answer arrived before the loop existed and was dropped with \
             the window, so every frame after the cutover paints at the tier \
             the probe gave up on"
        );
    }

    #[test]
    fn drain_pre_attach_keeps_only_the_latest_resize_and_every_key_in_order() {
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        tx.send(Msg::Resized {
            width: 80,
            height: 24,
        })
        .unwrap();
        tx.send(Msg::Key(key("a"))).unwrap();
        // a later resize supersedes the first: only the final size at
        // cutover matters
        tx.send(Msg::Resized {
            width: 120,
            height: 40,
        })
        .unwrap();
        tx.send(Msg::Key(key("b"))).unwrap();
        tx.send(Msg::EngineReady).unwrap();

        let mut model = Model::with_term_size(80, 24);
        let drained = drain_pre_attach_with(&rx, &mut model, |_| {});

        assert_eq!(drained.resize, Some((120, 40)));
        assert_eq!(
            drained
                .keys
                .iter()
                .map(|k| k.notation.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert_eq!(
            (model.term_width, model.term_height),
            (120, 40),
            "the model must follow the terminal during the attach window too: \
             an overflow repaint here paints from these fields"
        );
    }

    #[test]
    fn an_overflow_repaint_during_the_attach_window_sees_the_resized_terminal() {
        // the pre-attach hole this closes: a resize arriving before the
        // key-ring overflow toast leaves every repaint for the rest of the
        // attach window painting at the startup size -- on a shrink, at
        // rows the terminal no longer has
        let (tx, rx) = std::sync::mpsc::sync_channel(256);
        tx.send(Msg::Resized {
            width: 40,
            height: 12,
        })
        .unwrap();
        for _ in 0..=KEY_RING_CAPACITY {
            tx.send(Msg::Key(key("a"))).unwrap();
        }
        tx.send(Msg::EngineReady).unwrap();

        let mut model = Model::with_term_size(80, 24);
        let mut painted_sizes = Vec::new();
        let _ = drain_pre_attach_with(&rx, &mut model, |model| {
            painted_sizes.push((model.term_width, model.term_height));
        });

        assert!(
            !painted_sizes.is_empty(),
            "the overflow repaint must have run for this test to say anything"
        );
        assert!(
            painted_sizes.iter().all(|&size| size == (40, 12)),
            "every repaint after the resize must paint at the new size, got {painted_sizes:?}"
        );
    }

    #[test]
    fn drain_pre_attach_returns_on_channel_disconnect_with_no_engine_ready() {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        tx.send(Msg::Key(key("a"))).unwrap();
        drop(tx);

        let mut model = Model::with_term_size(80, 24);
        let drained = drain_pre_attach_with(&rx, &mut model, |_| {});

        assert_eq!(
            drained
                .keys
                .iter()
                .map(|k| k.notation.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );
        assert_eq!(drained.resize, None);
    }

    #[test]
    fn drain_pre_attach_repaints_once_per_eviction_and_keeps_the_ring_at_capacity() {
        let (tx, rx) = std::sync::mpsc::sync_channel(KEY_RING_CAPACITY + 2);
        for i in 0..KEY_RING_CAPACITY + 1 {
            tx.send(Msg::Key(key(&i.to_string()))).unwrap();
        }
        tx.send(Msg::EngineReady).unwrap();

        let mut model = Model::with_term_size(80, 24);
        let repaints = std::cell::RefCell::new(0u32);
        let drained = drain_pre_attach_with(&rx, &mut model, |_| {
            *repaints.borrow_mut() += 1;
        });

        assert_eq!(drained.keys.len(), KEY_RING_CAPACITY);
        // the oldest ("0") was evicted to make room for the (KEY_RING_CAPACITY)-th key
        assert_eq!(drained.keys[0].notation, "1");
        assert_eq!(*repaints.borrow(), 1);

        // the overflow notice is pushed through EngineModel::record_native_notice
        // (never a raw Messages::push), so it must carry the same
        // ScheduleToastExpiry and scrollback-history treatment any other
        // locally-synthesized notice gets -- the drain runs before any
        // Executor exists to run that effect against, so it must come back
        // to the caller rather than being silently dropped
        let entry = model
            .engine
            .messages
            .entries
            .last()
            .expect("the overflow notice must be pushed to the message surface");
        assert!(
            matches!(
                drained.toast_effects.as_slice(),
                [Effect::ScheduleToastExpiry { id, after }]
                    if *id == entry.id() && *after == view_core::native::toast::TRANSIENT_TOAST_TIMEOUT
            ),
            "the drain must hand back exactly one ScheduleToastExpiry for the overflow \
             notice, to be run once the caller's own executor exists: {:?}",
            drained.toast_effects
        );
        assert_eq!(
            model.engine.toast_history.entries().next().map(|e| e.id()),
            Some(entry.id()),
            "the overflow notice must land in scrollback history too, not just on screen"
        );
    }

    /// The wait that has no poll raises the line too, and raises it while
    /// the window is still receiving.
    ///
    /// It is the whole pre-attach wait on Windows and the fallback on unix,
    /// and with the deadline living in the poll alone a stalled start there
    /// showed a blank shell frame and said nothing. Reading the deadline
    /// only out of silence leaves the same gap for the one user who is
    /// doing something about the stall: a person typing at a start that has
    /// hung keeps this wait returning messages, and the line it owes them
    /// waits for them to stop.
    ///
    /// The keys are queued before the wait opens and the repaint they
    /// overflow into holds each one, so the channel is never empty across
    /// the threshold and the window ends on the disconnect behind them.
    #[test]
    fn a_stalled_attach_is_announced_while_the_window_is_still_receiving() {
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        let mut model = Model::with_term_size(80, 24);
        let held = std::time::Duration::from_millis(1);
        let keys = (SLOW_ATTACH_AFTER.as_millis() as u32).saturating_mul(3) / 2;
        for _ in 0..keys {
            tx.send(Msg::Key(key("a"))).unwrap();
        }
        drop(tx);

        let opened = Instant::now();
        drain_pre_attach_with(&rx, &mut model, |_| std::thread::sleep(held));
        // reported rather than asserted on: a window that drained faster
        // than the threshold owes no line, so the assertion below fails on
        // its own, and a host slow enough to change this number cannot
        // make the drain shorter
        let open_for = opened.elapsed();
        let lines: Vec<String> = model
            .engine
            .messages
            .entries
            .iter()
            .flat_map(view_core::model::MessageEntry::lines)
            .collect();
        assert!(
            lines
                .iter()
                .any(|line| line == &format!("{SLOW_ATTACH_FAMILY}...")),
            "the wait said nothing about the stall while it was being typed \
             at, over {open_for:?}; it said: {lines:?}"
        );
    }

    #[test]
    fn an_attach_that_lands_inside_the_first_second_is_never_announced() {
        // the whole point of the threshold: a start the user never waited
        // on gains no line, and a line would make it read as slower than it
        // was
        assert!(
            !slow_attach_due(Instant::now(), false),
            "a window that just opened is not owed a notice"
        );
    }

    #[test]
    fn a_stalled_attach_is_announced_exactly_once() {
        let stalled = Instant::now()
            .checked_sub(SLOW_ATTACH_AFTER * 2)
            .expect("a monotonic clock two seconds past its own epoch");
        assert!(
            slow_attach_due(stalled, false),
            "a window open twice the threshold is owed the notice"
        );
        assert!(
            !slow_attach_due(stalled, true),
            "a window that has already spoken stays quiet however long it waits"
        );

        // and the raising itself is one line and one expiry, whatever the
        // caller does: the family choke point is what makes a repeat a no-op
        let mut model = Model::with_term_size(80, 24);
        let mut state = PreAttach::new();
        state.note_slow_attach(&mut model, |_| {});
        state.note_slow_attach(&mut model, |_| {});
        let lines: Vec<String> = model
            .engine
            .messages
            .entries
            .iter()
            .flat_map(view_core::model::MessageEntry::lines)
            .collect();
        assert_eq!(lines, vec![format!("{SLOW_ATTACH_FAMILY}...")]);
        assert_eq!(
            state.toast_effects.len(),
            1,
            "one notice owes one expiry: {:?}",
            state.toast_effects
        );

        // and the line leaves with the wait it describes
        assert!(state.absorb(Msg::EngineReady, &mut model, |_| {}));
        assert!(
            !model.engine.has_native_notice(SLOW_ATTACH_FAMILY),
            "attach ending must take the notice about waiting for it down"
        );
    }

    #[test]
    fn a_second_pre_attach_overflow_updates_the_count_in_place_rather_than_stacking() {
        // the counter is one line whose number changes. Stacked instead, a
        // flood of keys at a slow startup buries the screen in copies of
        // itself, and each copy takes the toast stack's top slot for a full
        // dismissal timeout before the next one is even reachable
        let (tx, rx) = std::sync::mpsc::sync_channel(KEY_RING_CAPACITY + 3);
        for i in 0..KEY_RING_CAPACITY + 2 {
            tx.send(Msg::Key(key(&i.to_string()))).unwrap();
        }
        tx.send(Msg::EngineReady).unwrap();

        let mut model = Model::with_term_size(80, 24);
        let drained = drain_pre_attach_with(&rx, &mut model, |_| {});

        let lines: Vec<String> = model
            .engine
            .messages
            .entries
            .iter()
            .flat_map(view_core::model::MessageEntry::lines)
            .collect();
        assert_eq!(
            lines,
            vec![format!(
                "{KEY_OVERFLOW_FAMILY}, so 2 keystrokes were dropped."
            )],
            "two evictions must leave one line carrying the later count"
        );
        // each update supersedes the previous line's timer rather than
        // adding one beside it: the earlier effects name ids nothing stands
        // at any more, which the top-slot guard ignores on arrival, and the
        // standing line is armed exactly once
        let entry = model
            .engine
            .messages
            .entries
            .last()
            .expect("the counter must be on the message surface");
        assert!(
            matches!(
                drained.toast_effects.last(),
                Some(Effect::ScheduleToastExpiry { id, .. }) if *id == entry.id()
            ),
            "the live timer must name the line that is actually standing: {:?}",
            drained.toast_effects
        );
        assert_eq!(
            drained
                .toast_effects
                .iter()
                .filter(
                    |e| matches!(e, Effect::ScheduleToastExpiry { id, .. } if *id == entry.id())
                )
                .count(),
            1,
            "the standing line owns one slot and so one timer: {:?}",
            drained.toast_effects
        );
    }

    /// Drives the literal production `run_cutover` -- not a hand-recreated
    /// shape of it -- against a `msg_tx` pre-filled to its full 64-slot
    /// capacity with no consumer draining it, proving the whole cutover
    /// (presink dispatch, pending-damage dispatch, resize replay, key
    /// replay) completes without ever touching that channel. A version that
    /// writes into `msg_tx` anywhere in this path deadlocks against this
    /// setup instead of passing.
    #[test]
    fn run_cutover_against_a_pre_filled_channel_replays_everything_without_blocking() {
        use view_core::msg::{EngineRequest, ReplyToken};

        let (tx, _rx) = std::sync::mpsc::sync_channel::<Msg>(KEY_RING_CAPACITY);
        for _ in 0..KEY_RING_CAPACITY {
            tx.send(Msg::Key(key("filler"))).unwrap();
        }
        // the channel is now completely full with no consumer draining it --
        // the exact state main.rs's real msg_tx can be in by the time
        // cutover runs: the input thread's own blocking sends can fill it
        // during attach, and runtime::run's loop has not started consuming
        // yet

        let presink = vec![Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 1 },
            leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
        })];
        let keys: Vec<Key> = (0..KEY_RING_CAPACITY)
            .map(|i| key(&i.to_string()))
            .collect();

        let handle = std::thread::spawn(move || {
            let ops = crate::engine_ops::FakeOps::default();
            let executor = crate::runtime::Executor::new(ops);
            let mut model = Model::with_term_size(80, 24);
            model.chrome_painted = false;
            let outcome = run_cutover(
                &mut model,
                &executor,
                &mut crate::runtime::FollowUps {
                    native: &mut crate::native::NativeSession::inert(),
                    theme: &mut crate::bridge::ThemeBridge::new(None, None),
                    speculate: crate::speculate::SpeculationClock::default(),
                },
                CutoverInput {
                    presink,
                    pending_redraw: vec![UiEvent::Flush],
                    resize: Some((100, 40)),
                    keys,
                },
                || view_core::msg::ExitInfo {
                    code: None,
                    by_signal: false,
                },
            );
            (
                outcome,
                // what a dispatched `Flush` leaves behind (see
                // `Model::chrome_painted`)
                model.chrome_painted,
                executor.into_ops().calls.into_inner(),
            )
        });

        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            handle.is_finished(),
            "run_cutover blocked against a fully pre-filled channel with no \
             consumer -- a channel send was likely reintroduced into the \
             cutover path"
        );
        let (outcome, flush_dispatched, calls) = handle.join().unwrap();
        assert!(matches!(outcome, CutoverOutcome::Continue));
        assert!(
            flush_dispatched,
            "the pending-damage Flush was not dispatched"
        );
        // the call presink's VimEnter carries and then its reply, which
        // travels last so nvim reads the traffic behind it in the same turn,
        // then the attach probe the cutover closes the staged traffic with,
        // then the resize, then every buffered key, in that exact order --
        // the arrival order run_cutover's doc comment claims. The takeover
        // and the attach it closes with belong to a session that has one,
        // which this inert one is deliberately not
        // (`NativeSession::inert`)
        let expected_len = 4 + KEY_RING_CAPACITY;
        assert_eq!(calls.len(), expected_len, "{calls:?}");
        assert_eq!(calls[0], "probe_swap_recovery(1)");
        assert_eq!(calls[1], "reply(1,Nil)");
        assert_eq!(calls[2], "probe_swap_recovery(2)");
        assert!(calls[3].starts_with("try_resize("));
        assert_eq!(calls[4], "input(0)");
        assert_eq!(
            calls[expected_len - 1],
            format!("input({})", KEY_RING_CAPACITY - 1)
        );
    }

    /// A desktop chord typed while view starts reaches nvim only once the
    /// registration that maps it has answered. The takeover leaves the
    /// chords for a follow-up sent once the takeover's claims come back,
    /// which is after the cutover replays buffered keys, and nvim runs a
    /// key written right behind that follow-up before the follow-up itself.
    #[test]
    fn a_chord_typed_during_launch_reaches_nvim_after_its_mapping() {
        use view_core::msg::{EngineRequest, ReplyToken};

        let ops = crate::engine_ops::FakeOps::default();
        let executor = crate::runtime::Executor::new(&ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = crate::native::NativeSession::desktop(7, None);
        let mut theme = crate::bridge::ThemeBridge::new(None, None);
        let mut follow_ups = crate::runtime::FollowUps {
            native: &mut native,
            theme: &mut theme,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let (modifier, _, _) = view_native::config::profile::modifier_for(
            view_core::native::chords::ModifierChoice::Auto,
            model.caps.kitty_kbd,
        );
        let chord = view_core::native::chords::desktop_chords()[0].lhs(modifier);

        let outcome = run_cutover(
            &mut model,
            &executor,
            &mut follow_ups,
            CutoverInput {
                // the claim's answer leads, so the chord's own hold is what
                // keeps it back
                presink: vec![
                    Msg::EngineRequest(EngineRequest::VimEnter {
                        token: ReplyToken { msgid: 1 },
                        leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
                    }),
                    claimed(),
                ],
                pending_redraw: vec![],
                resize: None,
                keys: vec![key(chord)],
            },
            || view_core::msg::ExitInfo {
                code: None,
                by_signal: false,
            },
        );
        assert!(matches!(outcome, CutoverOutcome::Continue));
        let typed = format!("input({chord})");
        assert!(
            !ops.calls.borrow().contains(&typed),
            "the replayed chord went out before its mapping existed: {:?}",
            ops.calls.borrow()
        );
        let flow = crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, claims());
        assert!(flow == crate::runtime::Flow::Continue);
        assert!(
            !ops.calls.borrow().contains(&typed),
            "the chord went out behind a registration nvim has not run yet: {:?}",
            ops.calls.borrow()
        );
        let flow = crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, claims());
        assert!(flow == crate::runtime::Flow::Continue);

        let calls = ops.calls.borrow().clone();
        let registers_chord = |c: &String| {
            c.strip_prefix("register_mappings(")
                .and_then(|rest| rest.rsplit_once(','))
                .is_some_and(|(keys, _)| keys.split(' ').any(|lhs| lhs == chord))
        };
        let follow_up = calls
            .iter()
            .position(registers_chord)
            .expect("the chord follow-up must reach the wire");
        let sent = calls
            .iter()
            .position(|c| *c == typed)
            .expect("the held chord must reach the wire once its mapping has");
        assert!(
            follow_up < sent,
            "the chord's mapping must precede the chord on the wire: {calls:?}"
        );
    }

    /// A desktop chord typed while a live nvim is still starting runs view's
    /// desktop action. The chord is typed in the window after the takeover
    /// and before the chord registration exists, and the notification the
    /// chord's mapping sends back is the proof its mapping ran: unmapped,
    /// nvim takes the chord as its own keys and nothing comes back.
    #[cfg(unix)]
    #[test]
    fn a_chord_typed_during_launch_runs_its_desktop_action_in_a_live_nvim() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(256);
        let mut engine = Engine::spawn(EngineConfig::isolated().with_late_attach(80, 24)).unwrap();
        let (_pump, cutover) = engine.start_pump(tx.clone());
        let executor = crate::runtime::Executor::new(engine.handle.clone())
            .with_toast_timer(crate::wake::LoopSender::new(tx));
        let mut model = Model::with_term_size(80, 24);
        let mut native = crate::native::NativeSession::desktop(engine.api_info.channel_id, None);
        let mut theme = crate::bridge::ThemeBridge::new(None, None);
        let mut follow_ups = crate::runtime::FollowUps {
            native: &mut native,
            theme: &mut theme,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let (modifier, _, _) = view_native::config::profile::modifier_for(
            view_core::native::chords::ModifierChoice::Auto,
            model.caps.kitty_kbd,
        );
        let chord = view_core::native::chords::desktop_chord("window_zoom")
            .expect("the zoom chord is a shipped row")
            .lhs(modifier);

        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(5));
        let mut incoming = cutover.presink.into_iter();
        let mut typed = false;
        let mut seen = Vec::new();
        let invoked = loop {
            let msg = match incoming.next() {
                Some(msg) => msg,
                None => match rx
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                {
                    Ok(msg) => msg,
                    Err(_) => break false,
                },
            };
            if let Msg::FeatureInvoke { feature, verb, .. } = &msg {
                if feature == "window" && verb == "zoom" {
                    break true;
                }
            }
            seen.push(format!("{msg:?}").chars().take(80).collect::<String>());
            if matches!(msg, Msg::RedrawReady) {
                continue;
            }
            let vim_enter = matches!(
                msg,
                Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter { .. })
            );
            let flow = crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, msg);
            assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
            if vim_enter && !typed {
                typed = true;
                let flow = crate::runtime::dispatch(
                    &mut model,
                    &executor,
                    &mut follow_ups,
                    Msg::Key(key(chord)),
                );
                assert_eq!(flow, crate::runtime::Flow::Continue);
            }
        };
        assert!(typed, "nvim never asked for its VimEnter answer: {seen:?}");
        assert!(
            invoked,
            "{chord} typed during launch ran as nvim's own keys, so its \
             mapping did not exist when nvim read it; saw {seen:?}"
        );
        let _ = engine.wait_exit();
    }

    /// A desktop chord typed while the takeover's reply is still crossing a
    /// slow link runs view's desktop action. The reply is delivered at
    /// `REPLY_AT`, past the first bound, and the chord is typed at
    /// `TYPED_AT`, after that bound expired with the reply still out, so the
    /// hold's re-arm is what keeps the chord from reaching nvim before its
    /// mapping does.
    #[cfg(unix)]
    #[test]
    fn a_chord_typed_before_a_late_takeover_reply_runs_its_desktop_action() {
        const TYPED_AT: std::time::Duration = std::time::Duration::from_millis(350);
        const REPLY_AT: std::time::Duration = std::time::Duration::from_millis(400);
        const _: () = assert!(
            TYPED_AT.as_millis() > crate::native::CHORD_HOLD_BOUND.as_millis()
                && REPLY_AT.as_millis() > TYPED_AT.as_millis()
        );
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(256);
        let mut engine = Engine::spawn(EngineConfig::isolated().with_late_attach(80, 24)).unwrap();
        let (_pump, cutover) = engine.start_pump(tx.clone());
        let executor = crate::runtime::Executor::new(engine.handle.clone())
            .with_toast_timer(crate::wake::LoopSender::new(tx));
        let mut model = Model::with_term_size(80, 24);
        let mut native = crate::native::NativeSession::desktop(engine.api_info.channel_id, None);
        let mut theme = crate::bridge::ThemeBridge::new(None, None);
        let mut follow_ups = crate::runtime::FollowUps {
            native: &mut native,
            theme: &mut theme,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let (modifier, _, _) = view_native::config::profile::modifier_for(
            view_core::native::chords::ModifierChoice::Auto,
            model.caps.kitty_kbd,
        );
        let chord = view_core::native::chords::desktop_chord("window_zoom")
            .expect("the zoom chord is a shipped row")
            .lhs(modifier);

        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(8));
        let mut incoming = cutover.presink.into_iter();
        let mut vim_enter_at: Option<std::time::Instant> = None;
        let mut typed = false;
        let mut withheld: Option<Msg> = None;
        let mut delivered = false;
        let mut seen = Vec::new();
        let invoked = loop {
            let now = std::time::Instant::now();
            let type_at = vim_enter_at.filter(|_| !typed).map(|at| at + TYPED_AT);
            let reply_at = vim_enter_at
                .filter(|_| withheld.is_some())
                .map(|at| at + REPLY_AT);
            let pending = if type_at.is_some_and(|at| at <= now) {
                typed = true;
                Some(Msg::Key(key(chord)))
            } else if reply_at.is_some_and(|at| at <= now) {
                delivered = true;
                withheld.take()
            } else {
                None
            };
            if let Some(msg) = pending {
                seen.push(format!("{msg:?}").chars().take(80).collect::<String>());
                let flow = crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, msg);
                assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
                continue;
            }
            let wait = [type_at, reply_at]
                .into_iter()
                .flatten()
                .fold(deadline, std::cmp::min);
            let msg = match incoming.next() {
                Some(msg) => msg,
                None => match rx.recv_timeout(wait.saturating_duration_since(now)) {
                    Ok(msg) => msg,
                    Err(_) if std::time::Instant::now() < deadline => continue,
                    Err(_) => break false,
                },
            };
            if let Msg::FeatureInvoke { feature, verb, .. } = &msg {
                if feature == "window" && verb == "zoom" {
                    break true;
                }
            }
            // the takeover's own reply, which nvim answers in milliseconds,
            // held back until the link's delay is spent
            if !delivered && withheld.is_none() && matches!(msg, Msg::MappingsClaimed { .. }) {
                withheld = Some(msg);
                continue;
            }
            seen.push(format!("{msg:?}").chars().take(80).collect::<String>());
            if matches!(msg, Msg::RedrawReady) {
                continue;
            }
            if matches!(
                msg,
                Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter { .. })
            ) {
                vim_enter_at = Some(std::time::Instant::now());
            }
            let flow = crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, msg);
            assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
        };
        assert!(typed, "nvim never asked for its VimEnter answer: {seen:?}");
        assert!(
            delivered,
            "the takeover's reply was never held back, so the hold's re-arm \
             went unexercised: {seen:?}"
        );
        assert!(
            invoked,
            "{chord} typed ahead of a late takeover reply ran as nvim's own \
             keys, so the hold let it through before its mapping existed; \
             saw {seen:?}"
        );
        let _ = engine.wait_exit();
    }

    /// The same chord over a real slow link: a remote engine reached
    /// through the delay relay at 250 ms each way, so every reply the
    /// takeover waits on crosses the link twice. A `:vsplit` establishes a
    /// real tiled pane first (the same shape `window_zoom_live.rs` drives
    /// against a local engine), so the fold the chord reaches has a window
    /// to act on. The split is itself a round trip over the same slow link,
    /// so the takeover's claims reply is caught and held here, on purpose,
    /// so the hold stays live no matter how long the split takes; the chord
    /// types with the hold still up, and the reply is released only once it
    /// has typed.
    /// The chord then has to run view's real desktop action: the focused
    /// window widens to fill the tiled area, `<C-w>_<C-w>|`'s own answer to
    /// a fresh split.
    #[cfg(unix)]
    #[test]
    fn a_chord_typed_over_a_slow_link_before_the_claims_reply_runs_its_desktop_action() {
        let relay = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures/delay-relay-slow")
            .canonicalize()
            .expect("the test fixtures are committed alongside the crate");
        let cfg = EngineConfig::isolated()
            .with_remote(view_engine::RemoteSpec::new("view-test-host").with_ssh_bin(relay))
            .with_handshake_timeout(std::time::Duration::from_secs(10))
            .with_late_attach(80, 24);
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(256);
        let mut engine = Engine::spawn(cfg).expect("a remote spawn through the relay");
        assert!(
            engine.is_remote(),
            "the engine under test must be a remote one"
        );
        let (pump, cutover) = engine.start_pump(tx.clone());
        let executor = crate::runtime::Executor::new(engine.handle.clone())
            .with_toast_timer(crate::wake::LoopSender::new(tx));
        let mut model = Model::with_term_size(80, 24);
        let mut native = crate::native::NativeSession::desktop(engine.api_info.channel_id, None);
        let mut theme = crate::bridge::ThemeBridge::new(None, None);
        let mut follow_ups = crate::runtime::FollowUps {
            native: &mut native,
            theme: &mut theme,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        let (modifier, _, _) = view_native::config::profile::modifier_for(
            view_core::native::chords::ModifierChoice::Auto,
            model.caps.kitty_kbd,
        );
        let chord = view_core::native::chords::desktop_chord("window_zoom")
            .expect("the zoom chord is a shipped row")
            .lhs(modifier);

        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(20));
        let mut incoming = cutover.presink.into_iter();
        let mut split_sent = false;
        let mut withheld: Option<Msg> = None;
        let mut typed = false;
        let mut before_width: Option<u16> = None;
        let mut zoomed = false;
        let mut seen = Vec::new();
        let invoked = loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                break false;
            }
            let msg = match incoming.next() {
                Some(msg) => msg,
                None => match rx.recv_timeout(deadline.saturating_duration_since(now)) {
                    Ok(msg) => msg,
                    Err(_) => break false,
                },
            };
            // grid state (window_grids/window_slot below) has to reflect
            // what nvim actually placed, so damage is folded into a real
            // `Msg::Redraw` here, which reads the real slot geometry a
            // message-traffic-only test never needs
            let msg = match msg {
                Msg::RedrawReady => Msg::Redraw(pump.take_damage()),
                msg => msg,
            };
            // caught here so its timing is this loop's own decision: the
            // split below is its own round trip over the same link, and
            // this reply lands whenever the relay finishes it, which is a
            // point this test picks by releasing it itself, once typed
            if withheld.is_none() && matches!(msg, Msg::MappingsClaimed { .. }) {
                withheld = Some(msg);
                continue;
            }
            seen.push(format!("{msg:?}").chars().take(80).collect::<String>());
            let is_zoom_invoke = matches!(
                &msg,
                Msg::FeatureInvoke { feature, verb, .. } if feature == "window" && verb == "zoom"
            );
            let vim_enter = matches!(
                msg,
                Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter { .. })
            );
            let flow = crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, msg);
            assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
            if vim_enter && !split_sent {
                split_sent = true;
                engine
                    .handle
                    .command(":vsplit")
                    .expect("the split crosses the same slow link as everything else here");
            }
            if split_sent && !typed && model.engine.grids().window_grids().len() > 1 {
                assert!(
                    follow_ups.native.holds_input(),
                    "the split's own round trip must not have outlasted the \
                     claims reply held back for it: {seen:?}"
                );
                let cursor = model
                    .engine
                    .grids()
                    .cursor_grid()
                    .expect("a fresh vsplit leaves the cursor on a registered window");
                let win = model
                    .engine
                    .grids()
                    .window_handle(cursor)
                    .expect("the cursor's own grid carries a placed window");
                before_width = model
                    .engine
                    .grids()
                    .window_slot(win)
                    .map(|(_, _, width, _)| width);
                assert!(
                    before_width.is_some(),
                    "the split's window has no slot yet: {seen:?}"
                );
                typed = true;
                seen.push(format!("typed {chord}"));
                let flow = crate::runtime::dispatch(
                    &mut model,
                    &executor,
                    &mut follow_ups,
                    Msg::Key(key(chord)),
                );
                assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
                let pending = withheld.take().expect("withheld above, still held here");
                let flow =
                    crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, pending);
                assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
                continue;
            }
            if is_zoom_invoke {
                zoomed = true;
            }
            if zoomed {
                let cursor = model.engine.grids().cursor_grid();
                let width = cursor
                    .and_then(|grid| model.engine.grids().window_handle(grid))
                    .and_then(|win| model.engine.grids().window_slot(win))
                    .map(|(_, _, width, _)| width);
                if let (Some(before), Some(after)) = (before_width, width) {
                    if after > before {
                        break true;
                    }
                }
            }
        };
        assert!(typed, "nvim never asked for its VimEnter answer: {seen:?}");
        assert!(
            invoked,
            "{chord} typed over a slow link ahead of the claims reply either \
             ran as nvim's own keys or never widened the tiled window it \
             zoomed; saw {seen:?}"
        );
        let _ = engine.wait_exit();
    }

    /// A config that prints a multi-line message from a `vim.schedule`
    /// queued at `VimEnter` puts a live nvim at a hit-enter prompt ahead of
    /// the chord registration, in a desktop session that leaves messages to
    /// nvim. nvim runs the registration only once a key dismisses the
    /// prompt, so the leader typed during launch, which the hold keeps, has
    /// to reach it while the keys are still unmapped. Returns whether nvim
    /// answered the
    /// registration, which it can only do once it has left the prompt, and
    /// what the session saw.
    #[cfg(unix)]
    fn launch_behind_a_prompt(
        surfaces: Vec<view_core::native::ext::Ext>,
        bound: bool,
        withhold_takeover_reply: bool,
    ) -> (bool, Vec<String>, Option<std::time::Duration>) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(256);
        let mut engine = Engine::spawn(
            EngineConfig::isolated()
                .with_late_attach(80, 24)
                .with_arg("--cmd")
                .with_arg(
                    "autocmd VimEnter * lua vim.schedule(function() \
                     print('one\\ntwo\\nthree') end)",
                ),
        )
        .unwrap();
        let (pump, cutover) = engine.start_pump(tx.clone());
        let mut executor = crate::runtime::Executor::new(engine.handle.clone());
        if bound {
            executor = executor.with_toast_timer(crate::wake::LoopSender::new(tx));
        }
        let mut model = Model::with_term_size(80, 24);
        model.attach_surfaces(
            surfaces
                .into_iter()
                .filter(|ext| *ext != view_core::native::ext::Ext::Messages)
                .collect(),
        );
        let mut native = crate::native::NativeSession::desktop(engine.api_info.channel_id, None);
        let mut theme = crate::bridge::ThemeBridge::new(None, None);
        let mut follow_ups = crate::runtime::FollowUps {
            native: &mut native,
            theme: &mut theme,
            speculate: crate::speculate::SpeculationClock::default(),
        };

        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(if withhold_takeover_reply {
                std::time::Duration::from_secs(8)
            } else {
                std::time::Duration::from_secs(5)
            });
        let mut incoming = cutover.presink.into_iter();
        let mut typed = false;
        let mut claims = 0;
        let mut seen = Vec::new();
        let mut withheld: Option<Msg> = None;
        let mut vim_enter_at: Option<std::time::Instant> = None;
        let mut lift_elapsed: Option<std::time::Duration> = None;
        let answered = loop {
            let msg = match incoming.next() {
                Some(msg) => msg,
                None => match rx
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                {
                    Ok(msg) => msg,
                    Err(_) => break false,
                },
            };
            if withhold_takeover_reply
                && withheld.is_none()
                && matches!(msg, Msg::MappingsClaimed { .. })
            {
                withheld = Some(msg);
                continue;
            }
            seen.push(format!("{msg:?}").chars().take(80).collect::<String>());
            if matches!(msg, Msg::MappingsClaimed { .. }) {
                claims += 1;
            }
            let vim_enter = matches!(
                msg,
                Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter { .. })
            );
            let msg = match msg {
                Msg::RedrawReady => Msg::Redraw(pump.take_damage()),
                msg => msg,
            };
            // taken ahead of the dispatch that stamps the takeover's send,
            // so a lift at the ceiling never reads short of it
            if vim_enter {
                vim_enter_at = Some(std::time::Instant::now());
            }
            let flow = crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, msg);
            assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
            if withheld.is_some() && !follow_ups.native.holds_input() {
                if let (Some(at), None) = (vim_enter_at, lift_elapsed) {
                    lift_elapsed = Some(at.elapsed());
                }
                let pending = withheld.take().expect("checked Some above");
                seen.push(format!("{pending:?}").chars().take(80).collect::<String>());
                claims += 1;
                let flow =
                    crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, pending);
                assert_eq!(flow, crate::runtime::Flow::Continue, "{seen:?}");
            }
            if claims == 2 {
                break true;
            }
            if vim_enter && !typed {
                typed = true;
                let flow = crate::runtime::dispatch(
                    &mut model,
                    &executor,
                    &mut follow_ups,
                    Msg::Key(key(view_core::msg::DEFAULT_MAPLEADER)),
                );
                assert_eq!(flow, crate::runtime::Flow::Continue);
            }
        };
        assert!(typed, "nvim never asked for its VimEnter answer: {seen:?}");
        let _ = engine.wait_exit();
        (answered, seen, lift_elapsed)
    }

    /// Under multigrid the prompt shows as a scrolled message area, and the
    /// session releases the leader on that alone, with no bound armed.
    #[cfg(unix)]
    #[test]
    fn a_prompt_raised_during_launch_takes_the_key_typed_into_it() {
        let (answered, seen, _) =
            launch_behind_a_prompt(view_core::native::ext::shipped_multigrid(), false, false);
        assert!(
            answered,
            "the leader typed at the hit-enter prompt was held, so nvim never \
             left it to run the chord registration; saw {seen:?}"
        );
    }

    /// A single-grid session is sent no sign of the prompt, and the bound
    /// armed from the takeover's reply releases the leader.
    #[cfg(unix)]
    #[test]
    fn a_prompt_raised_during_launch_on_a_single_grid_ends_at_the_bound() {
        let (answered, seen, _) =
            launch_behind_a_prompt(view_core::native::ext::shipped(), true, false);
        assert!(
            answered,
            "the leader typed at the hit-enter prompt was held past the bound, \
             so nvim never left it to run the chord registration; saw {seen:?}"
        );
    }

    /// A single-grid session whose takeover reply never arrives sends the
    /// prompt no sign at all, so the ceiling on the hold is what releases
    /// the leader. No bound is ever armed from a reply.
    #[cfg(unix)]
    #[test]
    fn a_prompt_raised_during_launch_on_a_single_grid_ends_at_the_ceiling() {
        let (answered, seen, lift_elapsed) =
            launch_behind_a_prompt(view_core::native::ext::shipped(), true, true);
        assert!(
            answered,
            "the leader typed at the hit-enter prompt was held past the ceiling, \
             so nvim never left it to run the chord registration; saw {seen:?}"
        );
        assert!(lift_elapsed.is_some(), "the hold never lifted: {seen:?}");
        let lift_elapsed = lift_elapsed.expect("checked above");
        assert!(
            lift_elapsed >= crate::native::CHORD_HOLD_CEILING,
            "the hold lifted {lift_elapsed:?} after VimEnter, short of the \
             {:?} ceiling; saw {seen:?}",
            crate::native::CHORD_HOLD_CEILING,
        );
    }

    /// Dispatches `msgs` through a desktop session on `ops`, returning each
    /// pass's flow.
    fn dispatch_desktop(
        ops: &crate::engine_ops::FakeOps,
        msgs: Vec<Msg>,
        between: impl Fn(usize),
    ) -> Vec<crate::runtime::Flow> {
        dispatch_session(
            ops,
            crate::native::NativeSession::desktop(7, None),
            msgs,
            between,
        )
    }

    /// [`dispatch_desktop`] through `native`.
    fn dispatch_session(
        ops: &crate::engine_ops::FakeOps,
        mut native: crate::native::NativeSession,
        msgs: Vec<Msg>,
        between: impl Fn(usize),
    ) -> Vec<crate::runtime::Flow> {
        let executor = crate::runtime::Executor::new(ops);
        let mut model = Model::with_term_size(80, 24);
        let mut theme = crate::bridge::ThemeBridge::new(None, None);
        let mut follow_ups = crate::runtime::FollowUps {
            native: &mut native,
            theme: &mut theme,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        msgs.into_iter()
            .enumerate()
            .map(|(at, msg)| {
                between(at);
                crate::runtime::dispatch(&mut model, &executor, &mut follow_ups, msg)
            })
            .collect()
    }

    fn vim_enter() -> Msg {
        vim_enter_with(view_core::msg::DEFAULT_MAPLEADER)
    }

    fn vim_enter_with(leader: &str) -> Msg {
        Msg::EngineRequest(view_core::msg::EngineRequest::VimEnter {
            token: view_core::msg::ReplyToken { msgid: 1 },
            leader: leader.to_string(),
        })
    }

    /// The chord [`dispatch_desktop`]'s session registers first.
    fn first_chord() -> &'static str {
        let (modifier, _, _) = view_native::config::profile::modifier_for(
            view_core::native::chords::ModifierChoice::Auto,
            Model::with_term_size(80, 24).caps.kitty_kbd,
        );
        view_core::native::chords::desktop_chords()[0].lhs(modifier)
    }

    /// A `"+p` typed behind the takeover reaches nvim only once nvim has
    /// answered the `stdout_tty` claim, even after every registration has
    /// answered, and then once and in the order it was typed. nvim runs a
    /// key as it reads it and the claim later, so the paste's read query
    /// would otherwise go out while no UI holds the option, and nvim drops
    /// it (`tty_claim_order_live.rs`).
    #[test]
    fn a_paste_typed_behind_the_takeover_waits_for_the_tty_claim() {
        let ops = crate::engine_ops::FakeOps::default();
        let before_claim = std::cell::RefCell::new(Vec::new());
        let msgs = vec![
            vim_enter(),
            Msg::Key(key("\"")),
            Msg::Key(key("+")),
            Msg::Key(key("p")),
            claims(),
            claims(),
            claimed(),
        ];
        let answered_at = msgs.len() - 1;
        let flows = dispatch_desktop(&ops, msgs, |at| {
            if at == answered_at {
                *before_claim.borrow_mut() = ops.calls.borrow().clone();
            }
        });
        assert!(flows.iter().all(|f| *f == crate::runtime::Flow::Continue));
        let before_claim = before_claim.into_inner();
        assert!(
            before_claim.iter().any(|c| c == "claim_stdout_tty()"),
            "the takeover sends the claim: {before_claim:?}"
        );
        assert!(
            !before_claim.iter().any(|c| c.starts_with("input(")),
            "a key reached nvim ahead of the claim's answer: {before_claim:?}"
        );
        let sent: Vec<String> = ops
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("input("))
            .cloned()
            .collect();
        assert_eq!(sent, ["input(\")", "input(+)", "input(p)"]);
    }

    /// Plain keys typed ahead of a chord while both the `stdout_tty` claim
    /// and the chord registration are owed reach nvim on the claim's
    /// answer. The chord and the key behind it reach nvim on the
    /// registration's answer, in the order typed. Answered the other way
    /// round, everything reaches nvim on the second answer.
    #[test]
    fn the_claims_answer_releases_the_keys_typed_ahead_of_a_held_chord() {
        let chord = first_chord();
        let typed = ["a", "b", chord, "c"];
        let all: Vec<String> = typed.iter().map(|k| format!("input({k})")).collect();
        let inputs = |calls: &[String]| -> Vec<String> {
            calls
                .iter()
                .filter(|c| c.starts_with("input("))
                .cloned()
                .collect()
        };
        for claim_first in [true, false] {
            let ops = crate::engine_ops::FakeOps::default();
            let mut msgs = vec![vim_enter()];
            msgs.extend(typed.map(|k| Msg::Key(key(k))));
            let first_answer = msgs.len();
            if claim_first {
                msgs.extend([claimed(), claims(), claims()]);
            } else {
                msgs.extend([claims(), claims(), claimed()]);
            }
            let last_answer = msgs.len() - 1;
            let before = std::cell::RefCell::new(Vec::new());
            let flows = dispatch_desktop(&ops, msgs, |_| {
                before.borrow_mut().push(inputs(&ops.calls.borrow()));
            });
            assert!(flows.iter().all(|f| *f == crate::runtime::Flow::Continue));
            let before = before.into_inner();
            assert!(
                before[first_answer].is_empty(),
                "{claim_first}: a key reached nvim while both answers were owed: {:?}",
                before[first_answer]
            );
            let expected: &[String] = if claim_first { &all[..2] } else { &[] };
            assert_eq!(
                before[first_answer + 1],
                expected,
                "{claim_first}: what the first answer released"
            );
            assert_eq!(
                before[last_answer], expected,
                "{claim_first}: what went out ahead of the last answer"
            );
            assert_eq!(
                inputs(&ops.calls.borrow()),
                all,
                "{claim_first}: every key goes out once, in order"
            );
        }
    }

    /// Input typed between `VimEnter` and the key registration's reply,
    /// under both profiles and a space leader, once the `stdout_tty` claim
    /// has run: a plain key, text, a mouse press and a resize reach nvim at
    /// once. The leader waits for the registration's reply, and a plain key
    /// typed behind it waits behind it, so nvim runs the chord mapped and in
    /// the order it was typed.
    #[test]
    fn only_input_that_could_begin_an_unmapped_key_waits_for_the_registration() {
        for native in [
            crate::native::NativeSession::desktop(7, None),
            crate::native::NativeSession::all_enabled(7, None),
        ] {
            let ops = crate::engine_ops::FakeOps::default();
            let flows = dispatch_session(
                &ops,
                native,
                vec![
                    vim_enter_with(" "),
                    // the claim answered first, so only the registration holds
                    claimed(),
                    Msg::Key(key("j")),
                    Msg::Paste("hello".to_string()),
                    Msg::Mouse(view_core::msg::MouseInput {
                        button: "left".into(),
                        action: "press".into(),
                        modifier: String::new(),
                        row: 5,
                        col: 10,
                    }),
                    Msg::Resized {
                        width: 100,
                        height: 30,
                    },
                    Msg::Key(key(" ")),
                    Msg::Key(key("f")),
                    Msg::Key(key("f")),
                    Msg::Key(key("k")),
                    claims(),
                    claims(),
                ],
                |_| {},
            );
            assert!(flows.iter().all(|f| *f == crate::runtime::Flow::Continue));
            let calls = ops.calls.borrow().clone();
            let at = |call: &str| {
                let at = calls.iter().position(|c| c.starts_with(call));
                assert!(at.is_some(), "{call} never reached nvim: {calls:?}");
                at.unwrap_or_default()
            };
            let mapped = calls
                .iter()
                .position(|c| c.starts_with("register_mappings(") && c.contains("<leader>ff"));
            assert!(
                mapped.is_some(),
                "the keys were never registered: {calls:?}"
            );
            let mapped = mapped.unwrap_or_default();
            for passed in ["input(j)", "paste(", "input_mouse(", "try_resize("] {
                assert!(
                    at(passed) < mapped,
                    "{passed} waited for the registration: {calls:?}"
                );
            }
            let leader = at("input( )");
            assert!(
                leader > mapped,
                "the leader reached nvim ahead of its mapping: {calls:?}"
            );
            assert!(
                leader < at("input(k)"),
                "a key typed behind the held leader overtook it: {calls:?}"
            );
        }
    }

    fn claims() -> Msg {
        Msg::MappingsClaimed {
            claimed: Vec::new(),
            colon_mapped: false,
            generation: 0,
        }
    }

    /// nvim's answer to the `stdout_tty` claim, which the takeover sends
    /// behind its batch, so it arrives between the batch's claims and the
    /// chord registration's.
    fn claimed() -> Msg {
        Msg::StdoutTtyClaimed { generation: 0 }
    }

    /// A chord typed after the first bound expired, into a takeover that has
    /// not answered yet, still reaches nvim behind its mapping: 350 ms into
    /// a takeover that answers at 400 ms, the expiry at 300 ms arms the
    /// bound again and the chord waits for the registration's reply.
    #[test]
    fn a_chord_typed_into_a_slow_takeover_reaches_nvim_after_its_mapping() {
        let chord = first_chord();
        let ops = crate::engine_ops::FakeOps::default();
        let flows = dispatch_desktop(
            &ops,
            vec![
                vim_enter(),
                claimed(),
                Msg::ChordHoldExpired { generation: 1 },
                Msg::Key(key(chord)),
                claims(),
                claims(),
            ],
            |_| {},
        );
        assert!(flows.iter().all(|f| *f == crate::runtime::Flow::Continue));
        let calls = ops.calls.borrow().clone();
        let typed = format!("input({chord})");
        let registers_chord = |c: &String| {
            c.strip_prefix("register_mappings(")
                .and_then(|rest| rest.rsplit_once(','))
                .is_some_and(|(keys, _)| keys.split(' ').any(|lhs| lhs == chord))
        };
        let mapped = calls.iter().position(registers_chord);
        let sent = calls.iter().position(|c| *c == typed);
        assert!(
            matches!((mapped, sent), (Some(m), Some(s)) if m < s),
            "the chord reached nvim ahead of its mapping: {calls:?}"
        );
    }

    /// A resize made while a chord typed before it is held goes out behind
    /// that chord, the order the terminal produced them in.
    #[test]
    fn a_resize_during_the_input_hold_stays_behind_the_keys_typed_before_it() {
        let chord = first_chord();
        let ops = crate::engine_ops::FakeOps::default();
        let flows = dispatch_desktop(
            &ops,
            vec![
                vim_enter(),
                claimed(),
                Msg::Key(key(chord)),
                Msg::Resized {
                    width: 100,
                    height: 30,
                },
                claims(),
                claims(),
            ],
            |_| {},
        );
        assert!(flows.iter().all(|f| *f == crate::runtime::Flow::Continue));
        let calls = ops.calls.borrow().clone();
        let typed = calls.iter().position(|c| *c == format!("input({chord})"));
        let resized = calls.iter().position(|c| c.starts_with("try_resize("));
        assert!(
            matches!((typed, resized), (Some(t), Some(r)) if t < r),
            "the resize overtook a key typed before it: {calls:?}"
        );
    }

    /// Input held when a pass loses the connection is dropped with it: a
    /// claims reply already queued behind the failure must not write it to
    /// the dead engine before the restart rebinds the session.
    #[test]
    fn input_held_when_a_pass_loses_the_connection_is_never_written() {
        let chord = first_chord();
        let ops = crate::engine_ops::FakeOps::default();
        let flows = dispatch_desktop(
            &ops,
            vec![
                vim_enter(),
                claimed(),
                Msg::Key(key(chord)),
                claims(),
                claims(),
            ],
            |at| {
                if at == 3 {
                    *ops.fail_next.borrow_mut() = true;
                }
            },
        );
        assert_eq!(flows[3], crate::runtime::Flow::EngineLost);
        let calls = ops.calls.borrow().clone();
        assert!(
            !calls.iter().any(|c| *c == format!("input({chord})")),
            "held input went to a connection already lost: {calls:?}"
        );
    }

    /// A presink `Msg::EngineStopped` (nvim's reader thread detected the
    /// connection close before `main.rs` ever called `start_pump`) is
    /// translated to `Msg::EngineDown` and produces `Effect::Quit`, exactly
    /// like a live `Msg::EngineStopped` does in `runtime::run`'s own loop.
    /// Any later presink entries, the pending redraw, and the input replay
    /// are all skipped once that happens: there is no steady-state loop
    /// left to hand them to.
    #[test]
    fn run_cutover_translates_a_presink_engine_stopped_into_quit_and_skips_the_rest() {
        let ops = crate::engine_ops::FakeOps::default();
        let executor = crate::runtime::Executor::new(ops);
        let mut model = Model::with_term_size(80, 24);
        model.chrome_painted = false;

        let exit_called = std::cell::Cell::new(false);
        let outcome = run_cutover(
            &mut model,
            &executor,
            &mut crate::runtime::FollowUps {
                native: &mut crate::native::NativeSession::inert(),
                theme: &mut crate::bridge::ThemeBridge::new(None, None),
                speculate: crate::speculate::SpeculationClock::default(),
            },
            CutoverInput {
                presink: vec![Msg::EngineStopped {
                    generation: 1,
                    reason: None,
                }],
                pending_redraw: vec![UiEvent::Flush],
                resize: Some((100, 40)),
                keys: vec![key("should-not-be-sent")],
            },
            || {
                exit_called.set(true);
                view_core::msg::ExitInfo {
                    code: Some(3),
                    by_signal: false,
                }
            },
        );

        assert!(matches!(outcome, CutoverOutcome::Quit(3)));
        assert!(exit_called.get());
        // no call was made at all: Quit short-circuits everything, the
        // attach probe included
        assert!(executor.into_ops().calls.into_inner().is_empty());
    }

    /// A presink `Msg::EngineStopped` carrying a reason stashes it on
    /// `model.fatal_reason` before translating to `Msg::EngineDown`, the
    /// same as a live one does in `runtime::run`'s own loop: `main.rs`
    /// reads it off the returned model after the terminal is restored,
    /// never from a direct write inside the reader thread itself.
    #[test]
    fn run_cutover_stashes_a_presink_engine_stopped_reason_on_the_model() {
        let ops = crate::engine_ops::FakeOps::default();
        let executor = crate::runtime::Executor::new(ops);
        let mut model = Model::with_term_size(80, 24);

        let outcome = run_cutover(
            &mut model,
            &executor,
            &mut crate::runtime::FollowUps {
                native: &mut crate::native::NativeSession::inert(),
                theme: &mut crate::bridge::ThemeBridge::new(None, None),
                speculate: crate::speculate::SpeculationClock::default(),
            },
            CutoverInput {
                presink: vec![Msg::EngineStopped {
                    generation: 1,
                    reason: Some("wedged reader".to_string()),
                }],
                pending_redraw: vec![],
                resize: None,
                keys: vec![],
            },
            || view_core::msg::ExitInfo {
                code: Some(1),
                by_signal: false,
            },
        );

        assert!(matches!(outcome, CutoverOutcome::Quit(1)));
        assert_eq!(model.fatal_reason.as_deref(), Some("wedged reader"));
    }

    /// A connection that died while starting still exits with its own status
    /// and its own reason, even though nothing it is asked can be written to
    /// it. The staged `Msg::EngineStopped` is what carries both, so it is
    /// translated before the cutover asks the connection anything: an
    /// unanswerable question asked first would take the exit down with it and
    /// leave the session running against a dead engine.
    #[test]
    fn run_cutover_exits_with_the_status_of_an_engine_that_died_while_starting() {
        let ops = crate::engine_ops::FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = crate::runtime::Executor::new(ops);
        let mut model = Model::with_term_size(80, 24);

        let exit_called = std::cell::Cell::new(false);
        let outcome = run_cutover(
            &mut model,
            &executor,
            &mut crate::runtime::FollowUps {
                native: &mut crate::native::NativeSession::inert(),
                theme: &mut crate::bridge::ThemeBridge::new(None, None),
                speculate: crate::speculate::SpeculationClock::default(),
            },
            CutoverInput {
                presink: vec![Msg::EngineStopped {
                    generation: 1,
                    reason: Some("nvim: E492: Not an editor command".to_string()),
                }],
                pending_redraw: vec![],
                resize: None,
                keys: vec![],
            },
            || {
                exit_called.set(true);
                view_core::msg::ExitInfo {
                    code: Some(3),
                    by_signal: false,
                }
            },
        );

        assert!(matches!(outcome, CutoverOutcome::Quit(3)));
        assert!(exit_called.get());
        assert_eq!(
            model.fatal_reason.as_deref(),
            Some("nvim: E492: Not an editor command")
        );
    }

    /// Once a dispatch reports the engine connection lost, every later
    /// stage (pending damage, resize, keys) is skipped rather than
    /// attempted: a further write would fail the same way, and
    /// `runtime::run`'s own loop discovers the same failure cleanly once
    /// its pump is attached.
    #[test]
    fn run_cutover_stops_replaying_once_a_write_reports_the_engine_lost() {
        use view_core::msg::{EngineRequest, ReplyToken};

        let ops = crate::engine_ops::FakeOps::default();
        *ops.fail_next.borrow_mut() = true;
        let executor = crate::runtime::Executor::new(ops);
        let mut model = Model::with_term_size(80, 24);
        model.chrome_painted = false;

        let outcome = run_cutover(
            &mut model,
            &executor,
            &mut crate::runtime::FollowUps {
                native: &mut crate::native::NativeSession::inert(),
                theme: &mut crate::bridge::ThemeBridge::new(None, None),
                speculate: crate::speculate::SpeculationClock::default(),
            },
            CutoverInput {
                presink: vec![Msg::EngineRequest(EngineRequest::VimEnter {
                    token: ReplyToken { msgid: 1 },
                    leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
                })],
                pending_redraw: vec![UiEvent::Flush],
                resize: Some((100, 40)),
                keys: vec![key("a")],
            },
            || view_core::msg::ExitInfo {
                code: None,
                by_signal: false,
            },
        );

        assert!(matches!(outcome, CutoverOutcome::Continue));
        // the failed probe and the reply held behind it are the only calls
        // made: pending damage, the cutover's own attach probe, the resize
        // and the key are all skipped once the engine is lost. The reply is
        // still attempted, because an nvim that is still there is blocked on
        // it
        let calls = executor.into_ops().calls.into_inner();
        assert_eq!(calls, vec!["probe_swap_recovery(1)", "reply(1,Nil)"]);
    }

    /// The takeover a real session performs is triggered here rather than by
    /// `runtime::run`'s loop: a config that sources quickly fires `VimEnter`
    /// into the presink, and nothing else in the process resolves that. It
    /// travels ahead of the answer for the reason
    /// [`crate::runtime::dispatch`] holds that answer back: the takeover is
    /// in force by the time nvim reads the answer, and the attach follows
    /// the answer.
    #[test]
    fn a_presink_vim_enter_hands_the_surfaces_over_before_answering_nvim() {
        use view_core::msg::{EngineRequest, ReplyToken};

        let ops = crate::engine_ops::FakeOps::default();
        let executor = crate::runtime::Executor::new(ops);
        let mut model = Model::with_term_size(80, 24);
        let mut native = crate::native::NativeSession::all_enabled(7, None);

        let outcome = run_cutover(
            &mut model,
            &executor,
            &mut crate::runtime::FollowUps {
                native: &mut native,
                theme: &mut crate::bridge::ThemeBridge::new(None, None),
                speculate: crate::speculate::SpeculationClock::default(),
            },
            CutoverInput {
                presink: vec![Msg::EngineRequest(EngineRequest::VimEnter {
                    token: ReplyToken { msgid: 1 },
                    leader: view_core::msg::DEFAULT_MAPLEADER.to_string(),
                })],
                pending_redraw: vec![],
                resize: None,
                keys: vec![],
            },
            || view_core::msg::ExitInfo {
                code: None,
                by_signal: false,
            },
        );

        assert!(matches!(outcome, CutoverOutcome::Continue));
        let calls = executor.into_ops().calls.into_inner();
        let answered = calls.iter().position(|c| c == "reply(1,Nil)");
        let took_over = calls
            .iter()
            .position(|c| c.starts_with("hold_option(laststatus"));
        assert!(
            took_over < answered && took_over.is_some(),
            "the takeover is written before the answer that lets nvim read \
             it: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("hold_option(laststatus")),
            "the planned option takeover must reach the engine: {calls:?}"
        );
        let registrations: Vec<&String> = calls
            .iter()
            .filter(|c| c.starts_with("register_mappings("))
            .collect();
        assert_eq!(
            registrations.len(),
            1,
            "the takeover registers once per session: {calls:?}"
        );
        // the keys follow from the takeover's claims reply, behind the answer
        // that stops nvim's startup clock (`NativeSession::take_over`)
        assert_eq!(
            registrations[0], "register_mappings(,7)",
            "the takeover's registration carries no key, on this session's channel"
        );
    }
}
