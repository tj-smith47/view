//! The clipboard worker: the one thread that touches the system clipboard,
//! off the paint loop. The loop only ever hands a read or write across a
//! channel and never blocks on the answer itself; this thread owns the
//! reply obligation for both.
//!
//! # The remote-paste contract
//!
//! Nothing here ever asks a terminal what is on its clipboard. OSC 52
//! paste-back would require the terminal to answer a query escape, which
//! most emulators refuse by default for the obvious security reason (an
//! arbitrary program reading the system clipboard without a user gesture),
//! so it is not a mechanism this worker can lean on. Instead, every copy --
//! [`ClipboardJobKind::Write`] through view's own provider, or
//! [`ClipboardJobKind::Store`] mirroring one nvim's provider performed --
//! updates an in-memory shadow register alongside the real system-clipboard
//! write, and a read falls back to that shadow whenever `arboard` itself
//! cannot reach a clipboard, which is exactly the situation an SSH session
//! with no forwarded display is in. That matches the behavior every remote
//! nvim setup already has: `"+p` after `"+yy` works across the same
//! session, and reading a value copied on the far end (something no local
//! backend can do either) simply is not promised.
//!
//! Inside tmux this worker also hands each copy bound for the terminal to a
//! thread that carries it through tmux itself (see [`TerminalCopies`]), and
//! a paste with no reachable clipboard reads tmux's newest paste buffer
//! (see [`read_text`]).
//!
//! Both providers reach the same state, which is the point of the `Store`
//! and `Query` pair: a user whose own `g:clipboard` names nvim's OSC 52
//! provider gets the identical paste semantics as one who left the slot for
//! view, rather than a second set that depends on which provider won.

mod terminal;
pub(crate) mod tmux;
pub(crate) mod tmux_pictures;

pub use terminal::TerminalCopies;

use std::collections::HashMap;
use std::sync::mpsc;
use std::thread::JoinHandle;

use view_core::msg::{Msg, RegisterType, ReplyToken, ReplyValue};
use view_core::sink::MsgSink;
use view_engine::handle::EngineError;
use view_native::clipboard::{lines_to_text, text_to_lines};

use crate::engine_ops::EngineOps;
use crate::osc52::Osc52Job;

/// One clipboard request the loop has handed off. The obligation each kind
/// carries rides inside it: the two that answer a blocked nvim request carry
/// the token they must answer (see
/// `Effect::ClipboardRead`/`Effect::ClipboardWrite`'s docs for why the
/// worker, not the loop, owns that obligation), and the two that serve
/// nvim's own OSC 52 provider carry none, because nothing on the wire is
/// blocked on them.
pub struct ClipboardJob {
    /// Which engine this job belongs to
    /// ([`ReplyRoute::epoch`]). A `ReplyToken` is a bare msgid, and a fresh
    /// nvim starts its own msgids low again, so a job still in flight when
    /// the engine is replaced holds a number that names a live request on
    /// the replacement -- an unrelated one. Stamped by the producer, not
    /// read by the worker at answer time, because the worker cannot tell a
    /// job queued before the swap from one queued after it.
    pub epoch: u64,
    pub kind: ClipboardJobKind,
}

/// What this worker can be asked for. `register` is carried on every kind
/// rather than assumed: `'+'` and `'*'` share one backend (see
/// `Effect::ClipboardRead`'s doc for why), but the shadow fallback keeps
/// them as separate entries, so a design that later gave them distinct
/// backends would not have to replumb this job shape.
///
/// The two halves differ in who is waiting. [`Read`](Self::Read) and
/// [`Write`](Self::Write) answer a `g:clipboard` provider call view itself
/// registered, so each carries the [`ReplyToken`] of the nvim request
/// blocked on it -- inside the variant rather than beside it, so a kind
/// with nobody to answer cannot be handed one, and a kind that owes an
/// answer cannot be built without it. [`Store`](Self::Store) and
/// [`Query`](Self::Query) serve nvim's *own* OSC 52 provider, which blocks
/// on no request at all (see `Effect::ClipboardStore` and
/// `Effect::ClipboardQuery`), and carry text rather than lines because an
/// OSC 52 escape carries no regtype field to split out.
pub enum ClipboardJobKind {
    Read {
        token: ReplyToken,
        register: char,
    },
    /// `Write` carries the copy's [`RegisterType`] alongside its lines: the
    /// system clipboard has no field of its own for it, so it must ride
    /// here to reach [`lines_to_text`]'s trailing-newline convention (see
    /// `view_native::clipboard`'s module doc).
    ///
    /// Its `token` is optional where `Read`'s is not, for the reason
    /// `Effect::ClipboardWrite`'s own doc gives: a copy view initiated
    /// itself (the message history's `y`) performs the same write with no
    /// nvim request behind it, and a reply written for one would answer
    /// whatever request currently holds that msgid.
    Write {
        token: Option<ReplyToken>,
        register: char,
        lines: Vec<String>,
        regtype: RegisterType,
    },
    Store {
        register: char,
        text: String,
    },
    Query {
        register: char,
    },
    /// A copy bound for the terminal, handed here in place of the loop's
    /// escape when view runs inside tmux (see [`TerminalCopies`]). Queued
    /// behind the `Write` or `Store` of the same copy, so copies reach
    /// tmux in the order they were made.
    Terminal(Osc52Job),
}

/// The one capability this worker needs of a system clipboard, factored out
/// of `arboard::Clipboard` so a test can drive `run`'s exact logic --
/// including the unreachable-vs-reachable-but-failed distinction
/// `read_lines` branches on -- against a fake that does not depend on a
/// host display, rather than only against the reply-exactly-once contract
/// `spawn`'s own tests can prove without one.
///
/// The error carries `arboard`'s own message rather than collapsing to
/// `()`: both branches that see it (`read_lines`, `write_system`) treat a
/// failure the same way regardless of cause (fall back to the shadow, or
/// drop the write), but a run under `VIEW_LOG` needs the real reason --
/// "no display" and "clipboard holds non-text content" look identical to
/// this worker and identical to `()`, but are two different bugs to a user
/// debugging why `"+p` came back empty.
trait ClipboardBackend {
    fn get_text(&mut self) -> Result<String, String>;
    fn set_text(&mut self, text: String) -> Result<(), String>;
}

impl ClipboardBackend for arboard::Clipboard {
    fn get_text(&mut self) -> Result<String, String> {
        self.get_text().map_err(|err| err.to_string())
    }
    fn set_text(&mut self, text: String) -> Result<(), String> {
        self.set_text(text).map_err(|err| err.to_string())
    }
}

/// The engine connection this worker answers over, re-pointed rather than
/// rebuilt when the engine behind it is replaced.
///
/// The worker is session-scoped and the engine is not. Its shadow registers
/// are the entire clipboard on a host with no reachable display (see this
/// module's own doc), and a restart that started a second worker instead
/// would empty them -- while on a host that does have a display, the very
/// same copy survives a restart untouched, because the OS holds it. So on a
/// restart the handle moves and the thread stays.
///
/// A lock rather than a channel because the worker reads it once per job and
/// the loop writes it once per restart, and because
/// [`EngineHandle::reply`](view_engine::handle::EngineHandle::reply) never
/// blocks (it hands bytes to the outbox and returns), so the loop thread
/// cannot be held here by a wedged engine.
pub struct ReplyRoute<E: EngineOps> {
    ops: std::sync::Arc<std::sync::Mutex<E>>,
    epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl<E: EngineOps> Clone for ReplyRoute<E> {
    fn clone(&self) -> Self {
        Self {
            ops: std::sync::Arc::clone(&self.ops),
            epoch: std::sync::Arc::clone(&self.epoch),
        }
    }
}

#[cfg(all(test, unix))]
impl ReplyRoute<view_engine::handle::EngineHandle> {
    /// Whether this route currently names a connection that is still open.
    ///
    /// The one externally observable fact about which engine a route holds,
    /// and enough to tell a route that followed a restart from one left
    /// pointing at the engine that died: the dead one's handle is closed and
    /// its replacement's is not.
    pub(crate) fn addresses_a_live_connection(&self) -> bool {
        self.ops.lock().is_ok_and(|ops| !ops.is_closed())
    }
}

impl<E: EngineOps> ReplyRoute<E> {
    /// A route answering over `ops`.
    pub fn new(ops: E) -> Self {
        Self {
            ops: std::sync::Arc::new(std::sync::Mutex::new(ops)),
            epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Which engine this route currently answers over, counted from zero and
    /// stepped by every [`rebind`](Self::rebind).
    ///
    /// Stamped onto each [`ClipboardJob`] as it is queued, so a reply can be
    /// checked against the connection its token was issued on rather than
    /// written blind to whichever connection is current when it comes back.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Points every later reply at `ops` instead, for the engine that has
    /// replaced the one this route was built on.
    pub fn rebind(&self, ops: E) {
        match self.ops.lock() {
            Ok(mut held) => {
                *held = ops;
                // published under the same lock the reply path takes, so a
                // worker mid-reply either answers the old engine before the
                // swap or reads the stepped epoch after it, never the new
                // engine with the old epoch's blessing
                self.epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            // a poisoned route means the loop thread panicked mid-swap, and
            // the process is already coming down; the worker's replies fail
            // the same way they would against a closed connection
            Err(_) => crate::vlog::log("clipboard", "reply route poisoned; not rebound"),
        }
    }

    /// Answers `token` over the engine this route names, if `epoch` still
    /// names that engine.
    ///
    /// A stale epoch is dropped rather than written: the request this token
    /// answers died with its connection, and nvim already failed it. Writing
    /// it anyway would answer whatever request the replacement happens to
    /// have open under the same msgid -- a blocked `g:clipboard` call
    /// answered with another register's text, or a `VimEnter` answered with
    /// a list of lines.
    fn reply(&self, epoch: u64, token: ReplyToken, value: ReplyValue) -> Result<(), EngineError> {
        match self.ops.lock() {
            Ok(ops) => {
                if epoch != self.epoch() {
                    crate::vlog::log_with("clipboard", || {
                        format!(
                            "dropped a reply for msgid {} from engine epoch {epoch} (now {})",
                            token.msgid,
                            self.epoch()
                        )
                    });
                    return Ok(());
                }
                ops.reply(token, value)
            }
            Err(_) => Err(EngineError::Closed),
        }
    }

    /// Delivers `sequence` to the engine this route names as a terminal
    /// response, if `epoch` still names that engine.
    ///
    /// Epoch-checked for a milder version of [`reply`](Self::reply)'s
    /// reason: a `TermResponse` is broadcast to whatever autocommands the
    /// engine has, so an answer arriving at the *replacement* engine would
    /// hand it a clipboard reply nothing there ever asked for. The paste
    /// that did ask died with its connection.
    fn ui_term_event(&self, epoch: u64, sequence: &str) -> Result<(), EngineError> {
        match self.ops.lock() {
            Ok(ops) => {
                if epoch != self.epoch() {
                    crate::vlog::log_with("clipboard", || {
                        format!(
                            "dropped a term event from engine epoch {epoch} (now {})",
                            self.epoch()
                        )
                    });
                    return Ok(());
                }
                ops.ui_term_event(sequence)
            }
            Err(_) => Err(EngineError::Closed),
        }
    }
}

/// Queues `kind` on the worker's channel, or -- when no worker is wired
/// (every bare test `Executor`) or its thread is already gone -- discharges
/// the obligation the job carries inline, on the loop thread.
///
/// The fallbacks are the whole reason this is one function rather than four
/// effect arms. Each is the answer that costs the caller least while still
/// being an answer:
///
/// - [`Read`](ClipboardJobKind::Read) replies charwise-empty, what an
///   unreachable clipboard reads as, because the token must be answered
///   exactly once whatever happens to the worker;
/// - [`Write`](ClipboardJobKind::Write) replies `Nil` when it carries a
///   token, for the same exactly-once reason, and answers nobody when it
///   carries none;
/// - [`Query`](ClipboardJobKind::Query) sends the empty OSC 52 payload,
///   because nvim is sitting in `vim.wait` for it and silence there costs a
///   one-second stall and then a hit-enter prompt that wedges a narrow
///   window (see `Effect::ClipboardQuery`);
/// - [`Store`](ClipboardJobKind::Store) alone degrades silently: nvim
///   already performed that copy and nothing is waiting on the mirror.
pub(crate) fn dispatch<E: EngineOps>(
    jobs: Option<&mpsc::Sender<ClipboardJob>>,
    ops: &E,
    epoch: u64,
    kind: ClipboardJobKind,
) {
    let undelivered = match jobs {
        Some(tx) => tx
            .send(ClipboardJob { epoch, kind })
            .err()
            .map(|err| err.0.kind),
        None => Some(kind),
    };
    let Some(kind) = undelivered else {
        return;
    };
    match kind {
        ClipboardJobKind::Read { token, .. } => {
            let _ = ops.reply(
                token,
                ReplyValue::ClipboardLines {
                    lines: Vec::new(),
                    regtype: RegisterType::Charwise,
                },
            );
        }
        ClipboardJobKind::Write { token, .. } => {
            if let Some(token) = token {
                let _ = ops.reply(token, ReplyValue::Nil);
            }
        }
        ClipboardJobKind::Query { register } => {
            let _ = ops.ui_term_event(&view_core::osc52::clipboard_escape(register, ""));
        }
        // the executor keeps a terminal copy no worker took and writes it
        // as the escape itself (see `Executor::to_terminal`)
        ClipboardJobKind::Store { .. } | ClipboardJobKind::Terminal(_) => {}
    }
}

/// Spawns the clipboard worker and returns its handle; the caller (`run`'s
/// setup) keeps the `JoinHandle` alive for the session's duration but never
/// joins it -- the thread runs until `jobs`'s sender side (owned by the
/// `Executor`) is dropped at process exit, same lifetime as the writer and
/// reader threads `Engine::spawn` starts.
///
/// Generic over [`EngineOps`] rather than the concrete `EngineHandle`: the
/// only capability this thread needs of its engine connection is `reply`,
/// and taking the same trait `Executor` is generic over lets a test drive
/// the reply-exactly-once contract this function owns against a recording
/// fake instead of a live nvim connection.
///
/// `msgs` is how the worker tells the loop something the user has to be
/// told -- today only [`Msg::ClipboardUnavailable`], for a copy that
/// reached no system clipboard. The worker cannot raise a notice itself:
/// the message log lives in the model, on the loop thread.
///
/// `terminal` is where the copies the loop hands over as
/// [`ClipboardJobKind::Terminal`] go.
///
/// # Errors
///
/// Returns the underlying `std::io::Error` if the OS cannot start the
/// thread.
pub fn spawn<E: EngineOps + Send + 'static, S: MsgSink + Send + 'static>(
    route: ReplyRoute<E>,
    jobs: mpsc::Receiver<ClipboardJob>,
    msgs: S,
    mut terminal: TerminalCopies,
) -> std::io::Result<JoinHandle<()>> {
    view_proc::spawn_thread("view-clipboard", move || {
        run(&route, &jobs, &msgs, open_system, &mut terminal);
    })
}

/// Opens the clipboard of the display view reaches: the desktop's on macOS
/// and Windows, the one `WAYLAND_DISPLAY` or `DISPLAY` names elsewhere.
/// `None` where none opens.
///
/// The open can wait on the display server it connects to, so a caller
/// with a deadline calls it on a thread of its own.
pub(crate) fn open_system() -> Option<arboard::Clipboard> {
    arboard::Clipboard::new().ok()
}

/// The worker's body: one register-keyed shadow map, one lazily-created
/// backend (see `ensure_clip`'s doc for why it must outlive any single
/// job), both live for the thread's whole lifetime, and one reply per job
/// -- the loop's one-reply-per-token invariant (see `EngineRequest`'s doc)
/// is this function's contract to keep, since `update()` has already
/// handed both obligations here and has no further chance to answer them
/// itself.
///
/// Generic over [`ClipboardBackend`] via an injected `connect` closure
/// rather than calling `arboard::Clipboard::new()` directly: `spawn` is the
/// only caller that needs the real backend, and a test supplying a fake
/// instead is the only way to prove `read_lines`'s unreachable-vs-failed
/// branches without a host display.
fn run<E: EngineOps, S: MsgSink, C: ClipboardBackend + Send + 'static>(
    route: &ReplyRoute<E>,
    jobs: &mpsc::Receiver<ClipboardJob>,
    msgs: &S,
    connect: impl Fn() -> Option<C>,
    terminal: &mut TerminalCopies,
) {
    let mut shadow: HashMap<char, String> = HashMap::new();
    let mut clip: Option<C> = connect();
    while let Ok(job) = jobs.recv() {
        match job.kind {
            ClipboardJobKind::Read { token, register } => {
                let tmux = terminal.paste_source();
                let (lines, regtype) = read_lines(&mut clip, &connect, register, &shadow, tmux);
                // an EngineError here means the engine connection is
                // already gone (the writer thread exited), and the token
                // it answered belonged to that engine: a restart brings up
                // a connection with no memory of this request, so there is
                // nothing to retry against. The paint loop's own
                // EngineLost/supervision path is what notices the
                // connection is down, not this reply
                let _ = route.reply(
                    job.epoch,
                    token,
                    ReplyValue::ClipboardLines { lines, regtype },
                );
            }
            ClipboardJobKind::Write {
                token,
                register,
                lines,
                regtype,
            } => {
                let reached = store(
                    &mut clip,
                    &connect,
                    &mut shadow,
                    register,
                    lines_to_text(&lines, regtype),
                );
                // after the shadow write above, so the notice can promise
                // what it promises: the copy is already recoverable by this
                // session's own `"+p` before the user is told the system
                // clipboard was not part of it. `try_send` because this
                // thread is not free: a `Query` behind this one owes nvim
                // an answer inside READ_BUDGET, and blocking on a full
                // queue would spend that budget on an advisory line. The
                // whole cost of losing it is that the user is not told
                // once about something the copy already worked around.
                if !reached {
                    let _ = msgs.try_send(Msg::ClipboardUnavailable);
                }
                if let Some(token) = token {
                    let _ = route.reply(job.epoch, token, ReplyValue::Nil);
                }
            }
            // no notice on this one: nvim's own OSC 52 provider already
            // performed this copy and already put it where the user asked,
            // so an unreachable local backend costs nothing to report
            ClipboardJobKind::Store { register, text } => {
                let _ = store(&mut clip, &connect, &mut shadow, register, text);
            }
            ClipboardJobKind::Query { register } => {
                // answered on every path and inside `READ_BUDGET`, or
                // `tmux::PASTE_BUDGET` inside tmux, on every path, which for
                // this job are the same requirement: nvim's
                // provider is inside `vim.wait` for one second, so a late
                // answer costs exactly what silence does
                let tmux = terminal.paste_source();
                let text = read_text(&mut clip, &connect, register, &shadow, tmux);
                let _ = route.ui_term_event(
                    job.epoch,
                    &view_core::osc52::clipboard_escape(register, &text),
                );
            }
            ClipboardJobKind::Terminal(job) => terminal.copy(job),
        }
    }
}

/// Puts `text` on the system clipboard and in `shadow`'s entry for
/// `register`, the pair every copy leaves behind whichever provider
/// performed it -- so a paste answers the same text back whether the host
/// has a reachable display or only this worker's own memory of the session.
///
/// Reports whether the system clipboard half actually happened, which is
/// the one thing about a copy the user cannot see for themselves.
#[must_use]
fn store<C: ClipboardBackend>(
    clip: &mut Option<C>,
    connect: &impl Fn() -> Option<C>,
    shadow: &mut HashMap<char, String>,
    register: char,
    text: String,
) -> bool {
    let reached = write_system(clip, connect, &text);
    shadow.insert(register, text);
    reached
}

/// How long a system-clipboard read may take before this worker stops
/// waiting for it and answers from what it already has.
///
/// The number is set by the consumer with the tightest deadline, nvim's own
/// OSC 52 provider: it waits one second for a paste answer, and past that
/// echoes a notice that raises a hit-enter prompt -- an editor wedged until
/// a keystroke on any window under 100 columns (see
/// `Effect::ClipboardQuery`). So an answer is only an answer if it is back
/// well inside that second, and 250 ms leaves room for the RPC hop and the
/// provider's own polling granularity on top.
///
/// The bound is not theoretical: `arboard`'s X11 backend waits up to four
/// seconds for a slow or wedged selection owner, and its Wayland backend
/// reads the owner's pipe to EOF with no timeout at all. Both are ordinary
/// desktop configurations, and both are longer than the provider will wait.
const READ_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);

/// Returns the live backend, retrying `connect()` if the worker started
/// before a display was reachable and none has been claimed yet. Once a
/// connection exists it is never dropped and re-opened between jobs: on
/// X11, dropping the last non-global `Clipboard` handle (this worker's own
/// instance, once no other thread in the process holds one) tears the
/// whole clipboard connection down -- destroys the selection window and
/// hands the data to a clipboard manager to persist it, which no manager is
/// running to receive under a bare Xvfb/CI/SSH session -- so a fresh
/// instance per call would silently erase whatever it had just written
/// before any reader, including this same thread's own next read, could
/// observe it.
fn ensure_clip<'a, C: ClipboardBackend>(
    clip: &'a mut Option<C>,
    connect: &impl Fn() -> Option<C>,
) -> Option<&'a mut C> {
    if clip.is_none() {
        *clip = connect();
    }
    clip.as_mut()
}

/// [`read_text`] in the line-list-plus-regtype shape a `g:clipboard.paste`
/// reply takes, the trailing newline decoded back into a
/// [`RegisterType`] by [`text_to_lines`].
fn read_lines<C: ClipboardBackend + Send + 'static>(
    clip: &mut Option<C>,
    connect: &impl Fn() -> Option<C>,
    register: char,
    shadow: &HashMap<char, String>,
    tmux: Option<&tmux::Tmux>,
) -> (Vec<String>, RegisterType) {
    text_to_lines(&read_text(clip, connect, register, shadow, tmux))
}

/// Reads the system clipboard, falling back to `shadow`'s entry for
/// `register` only when the clipboard is unreachable at all (`ensure_clip`
/// returns `None`, e.g. no display) -- see the module doc's remote-paste
/// contract for why a fallback, not an error, is correct in exactly that
/// case. A clipboard that *is* reachable but fails the read for any other
/// reason (non-text content, e.g. an image copied in a browser) must not
/// fall back to the shadow: that would silently resurrect this session's
/// own last yank as the answer to a paste of something else entirely,
/// which is a stale read, not a missing one -- it degrades to the empty
/// string instead, matching what a real clipboard with nothing pasteable
/// in it looks like.
///
/// Text rather than lines because both callers want it that way in the
/// end: an OSC 52 answer carries text and has no regtype field to split
/// one out for (see `Effect::ClipboardQuery`), and [`read_lines`] recovers
/// the pair from the same string.
///
/// # Inside tmux
///
/// An unreachable clipboard inside tmux answers with tmux's newest paste
/// buffer, which is where nvim's own provider pastes from there: it holds a
/// copy made in another pane, in tmux's copy mode or on the outer terminal
/// as well as view's own. `tmux` is `None` while view's newest copy is not
/// in that buffer (see [`TerminalCopies::paste_source`]). The shadow
/// answers when tmux holds no buffer. [`tmux::PASTE_BUDGET`] bounds the
/// whole tmux read, and a read it ends answers the empty string, the same
/// degrade as a stale read: tmux may hold something newer than the shadow.
///
/// # The [`READ_BUDGET`] and what it costs
///
/// The backend call is made on a scratch thread and collected with a
/// timeout, because two of `arboard`'s three backends can outlast the
/// deadline the answer has to meet (see [`READ_BUDGET`]). Every caller
/// therefore returns inside the budget, whatever the host's clipboard
/// owner is doing.
///
/// A read that overruns is treated as an unreachable clipboard: the answer
/// falls back to `shadow`, which is the same degrade a host with no
/// display already takes, and `clip` is left `None` so the next job
/// reconnects. The backend goes with the stranded thread and is not
/// waited on -- the alternative is holding the worker's single job queue
/// open behind it, which would strand the `Read` and `Write` jobs behind
/// it too, each owing a reply token to an nvim blocked on `rpcrequest`. A
/// leaked thread on a connection that is already wedged is the cheaper
/// half of that trade.
///
/// ponytail: one orphaned thread and one dropped connection per overrun.
/// Fine while an overrun means a wedged clipboard owner, which is rare and
/// not self-inflicted; if a backend is ever found that overruns routinely,
/// the upgrade is one long-lived reader thread the worker hands requests
/// to, so a wedge costs one thread for the session rather than one per
/// read.
fn read_text<C: ClipboardBackend + Send + 'static>(
    clip: &mut Option<C>,
    connect: &impl Fn() -> Option<C>,
    register: char,
    shadow: &HashMap<char, String>,
    tmux: Option<&tmux::Tmux>,
) -> String {
    let from_shadow = || shadow.get(&register).cloned().unwrap_or_default();
    ensure_clip(clip, connect);
    let Some(mut backend) = clip.take() else {
        return tmux
            .and_then(tmux::Tmux::paste_within_budget)
            .unwrap_or_else(from_shadow);
    };
    let (tx, rx) = mpsc::channel();
    if view_proc::spawn_thread("view-clipboard-read", move || {
        let read = backend.get_text();
        // the backend rides back with its answer so an in-budget read
        // keeps the one connection alive: reopening per read can erase
        // an X11 selection this worker itself just wrote (see
        // `ensure_clip`)
        let _ = tx.send((backend, read));
    })
    .is_err()
    {
        crate::vlog::log("clipboard", "could not start a read thread");
        return from_shadow();
    }
    match rx.recv_timeout(READ_BUDGET) {
        Ok((backend, read)) => {
            *clip = Some(backend);
            read.unwrap_or_else(|err| {
                crate::vlog::log_with("clipboard", || format!("read failed: {err}"));
                String::new()
            })
        }
        Err(_) => {
            crate::vlog::log_with("clipboard", || {
                format!("read exceeded {READ_BUDGET:?}; answering from the shadow register")
            });
            from_shadow()
        }
    }
}

/// Writes `text` to the system clipboard, reporting whether a backend was
/// reachable at all. The copy is never lost either way: the shadow register
/// the caller updates regardless is what keeps `"+p` working, and the copy
/// bound for the terminal travels on its own, as the escape the loop writes
/// or, inside tmux, as a job queued behind this one.
///
/// Reachability alone, not success. A backend that exists and then refuses
/// the write (a wedged selection owner, a clipboard holding something it
/// will not replace) is a different fault from a host with no display, and
/// only the second one is what `Msg::ClipboardUnavailable`'s notice
/// describes; the first stays a `VIEW_LOG` line, as it was.
fn write_system<C: ClipboardBackend>(
    clip: &mut Option<C>,
    connect: &impl Fn() -> Option<C>,
    text: &str,
) -> bool {
    let Some(clip) = ensure_clip(clip, connect) else {
        return false;
    };
    if let Err(err) = clip.set_text(text.to_owned()) {
        crate::vlog::log_with("clipboard", || format!("write failed: {err}"));
    }
    true
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// A [`ClipboardBackend`] a test can drive without a host display:
    /// `unreachable()` models `connect()` returning `None` (no display, the
    /// worker's own `ensure_clip` never gets a backend at all); `reachable`
    /// models a backend that exists but whose read can still fail on its
    /// own terms (e.g. non-text content) independently of reachability --
    /// a distinction the shadow fallback once collapsed, silently losing
    /// readable-but-failed reads.
    #[derive(Clone)]
    struct FakeClipboard {
        text: Option<String>,
        fail_get: bool,
        /// How long `get_text` blocks before answering, standing in for
        /// `arboard`'s X11 four-second ceiling and its Wayland backend's
        /// unbounded pipe read -- the two configurations that can outlast
        /// the deadline a paste answer has to meet.
        get_delay: std::time::Duration,
    }

    impl FakeClipboard {
        fn reachable(text: Option<&str>) -> Self {
            Self {
                text: text.map(str::to_owned),
                fail_get: false,
                get_delay: std::time::Duration::ZERO,
            }
        }

        fn reachable_but_unreadable() -> Self {
            Self {
                text: None,
                fail_get: true,
                get_delay: std::time::Duration::ZERO,
            }
        }

        fn reachable_but_slow(delay: std::time::Duration) -> Self {
            Self {
                text: Some("the wedged owner finally answered".to_owned()),
                fail_get: false,
                get_delay: delay,
            }
        }
    }

    impl ClipboardBackend for FakeClipboard {
        fn get_text(&mut self) -> Result<String, String> {
            std::thread::sleep(self.get_delay);
            if self.fail_get {
                Err("fake read failure".to_owned())
            } else {
                self.text
                    .clone()
                    .ok_or_else(|| "fake clipboard is empty".to_owned())
            }
        }
        fn set_text(&mut self, text: String) -> Result<(), String> {
            self.text = Some(text);
            Ok(())
        }
    }

    fn unreachable_connect() -> Option<FakeClipboard> {
        None
    }

    #[test]
    fn ensure_clip_lazily_connects_once_and_reuses_the_same_backend() {
        let calls = std::cell::Cell::new(0);
        let connect = || {
            calls.set(calls.get() + 1);
            Some(FakeClipboard::reachable(Some("first")))
        };
        let mut clip: Option<FakeClipboard> = None;
        assert!(ensure_clip(&mut clip, &connect).is_some());
        assert!(ensure_clip(&mut clip, &connect).is_some());
        assert_eq!(
            calls.get(),
            1,
            "an already-live backend must never be reconnected between calls \
             (see ensure_clip's doc: a fresh instance per call can erase an \
             X11 selection before any reader observes it)"
        );
    }

    #[test]
    fn an_unreachable_clipboard_with_no_shadow_entry_reads_no_lines() {
        let shadow: HashMap<char, String> = HashMap::new();
        let mut clip: Option<FakeClipboard> = None;
        let (lines, regtype) = read_lines(&mut clip, &unreachable_connect, '+', &shadow, None);
        assert!(lines.is_empty());
        assert_eq!(regtype, RegisterType::Charwise);
    }

    /// The unreachable case (no display, `ensure_clip` returns `None`) is
    /// the one case a shadow fallback is correct for -- the SSH-with-no-
    /// forwarded-display scenario the module doc's remote-paste contract
    /// exists for.
    #[test]
    fn an_unreachable_clipboard_falls_back_to_its_own_shadow_entry() {
        let mut shadow: HashMap<char, String> = HashMap::new();
        shadow.insert(
            '+',
            lines_to_text(&["yanked".to_owned()], RegisterType::Charwise),
        );
        let mut clip: Option<FakeClipboard> = None;
        let (lines, regtype) = read_lines(&mut clip, &unreachable_connect, '+', &shadow, None);
        assert_eq!(lines, vec!["yanked"]);
        assert_eq!(regtype, RegisterType::Charwise);
    }

    /// A clipboard that *is* reachable but fails the read for its own
    /// reason (e.g. an image copied in a browser, which decodes to no
    /// text) must not fall back to a stale shadow entry from this
    /// session's last yank -- doing so silently answers a paste of
    /// something else entirely with the wrong text instead of reporting
    /// nothing pasteable.
    #[test]
    fn a_reachable_but_unreadable_clipboard_does_not_fall_back_to_a_stale_shadow_entry() {
        let mut shadow: HashMap<char, String> = HashMap::new();
        shadow.insert(
            '+',
            lines_to_text(&["stale session yank".to_owned()], RegisterType::Charwise),
        );
        let mut clip = Some(FakeClipboard::reachable_but_unreadable());
        let connect = || Some(FakeClipboard::reachable_but_unreadable());
        let (lines, regtype) = read_lines(&mut clip, &connect, '+', &shadow, None);
        assert!(
            lines.is_empty(),
            "a reachable-but-unreadable clipboard must read as empty, not resurrect \
             the shadow's stale entry: got {lines:?}"
        );
        assert_eq!(regtype, RegisterType::Charwise);
    }

    #[test]
    fn a_reachable_clipboard_with_text_ignores_the_shadow_entirely() {
        let mut shadow: HashMap<char, String> = HashMap::new();
        shadow.insert(
            '+',
            lines_to_text(&["stale".to_owned()], RegisterType::Charwise),
        );
        let mut clip = Some(FakeClipboard::reachable(Some("fresh\n")));
        let connect = || Some(FakeClipboard::reachable(Some("fresh\n")));
        let (lines, regtype) = read_lines(&mut clip, &connect, '+', &shadow, None);
        assert_eq!(lines, vec!["fresh"]);
        assert_eq!(regtype, RegisterType::Linewise);
    }

    #[test]
    fn write_system_writes_through_to_a_reachable_backend() {
        let mut clip = Some(FakeClipboard::reachable(None));
        let connect = || Some(FakeClipboard::reachable(None));
        write_system(&mut clip, &connect, "hello\n");
        assert_eq!(clip.unwrap().text.as_deref(), Some("hello\n"));
    }

    #[test]
    fn write_system_to_an_unreachable_clipboard_is_silent_and_never_panics() {
        let mut clip: Option<FakeClipboard> = None;
        write_system(&mut clip, &unreachable_connect, "hello");
        assert!(clip.is_none());
    }

    #[test]
    fn write_then_shadow_read_round_trips_without_a_display() {
        let mut shadow: HashMap<char, String> = HashMap::new();
        shadow.insert(
            '+',
            lines_to_text(
                &["hello".to_owned(), "world".to_owned()],
                RegisterType::Charwise,
            ),
        );
        let (lines, regtype) = read_lines(&mut None, &unreachable_connect, '+', &shadow, None);
        assert_eq!(lines, vec!["hello", "world"]);
        assert_eq!(regtype, RegisterType::Charwise);
    }

    /// An [`EngineOps`] whose only live methods are `reply` and
    /// `ui_term_event`: every other method is unreachable from this
    /// worker's own logic, so this fake exists to observe the two calls the
    /// worker thread's answer obligation actually needs proof of, over
    /// channels a test thread can wait on with a bound instead of joining a
    /// loop that never exits on its own.
    struct ReplyRecorder {
        tx: mpsc::Sender<(u64, ReplyValue)>,
        terms: mpsc::Sender<String>,
    }

    impl ReplyRecorder {
        /// A recorder for a test that only watches replies. Its term-event
        /// channel has no receiver, so an unexpected answer there is
        /// dropped exactly as a closed engine connection would drop it,
        /// rather than deadlocking the worker.
        fn replies_only(tx: mpsc::Sender<(u64, ReplyValue)>) -> Self {
            Self {
                tx,
                terms: mpsc::channel().0,
            }
        }
    }

    impl EngineOps for ReplyRecorder {
        fn input(&self, _notation: &str) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn try_resize(
            &self,
            _width: u16,
            _height: u16,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn try_resize_grid(
            &self,
            _grid: u64,
            _width: u16,
            _height: u16,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn paste(&self, _text: &str) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn input_mouse(
            &self,
            _button: &str,
            _action: &str,
            _modifier: &str,
            _grid: u64,
            _row: u16,
            _col: u16,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn takeover(
            &self,
            _steps: &[view_core::msg::TakeoverStep],
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn hold_option(
            &self,
            _name: &str,
            _value: &view_core::msg::OptionValue,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn release_option(&self, _name: &str) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn hold_window_option(
            &self,
            _name: &str,
            _value: &view_core::msg::OptionValue,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn hold_notify(&self) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn raise_notice(&self, _text: &str) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn reply(
            &self,
            token: ReplyToken,
            value: ReplyValue,
        ) -> Result<(), view_engine::handle::EngineError> {
            let _ = self.tx.send((token.msgid, value));
            Ok(())
        }
        fn probe_default_hl(
            &self,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn probe_accent_hl(
            &self,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn probe_swap_recovery(
            &self,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn redraw(&self) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn detach(&self) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn colorscheme(&self, _name: &str) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn claim_stdout_tty(&self) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn ui_term_event(&self, sequence: &str) -> Result<(), view_engine::handle::EngineError> {
            let _ = self.terms.send(sequence.to_owned());
            Ok(())
        }
        fn register_mappings(
            &self,
            _specs: &[view_core::native::mappings::MappingSpec],
            _channel_id: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn register_bridge(
            &self,
            _channel_id: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn register_open_handoff(
            &self,
            _image: bool,
            _media: bool,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn restore_line_report(&self, _armed: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn ui_attach(
            &self,
            _width: u16,
            _height: u16,
            _surfaces: &[view_core::native::ext::Ext],
            _stdin_relay: bool,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn register_clipboard(
            &self,
            _channel_id: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn list_buffers(&self, _generation: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn flush_replay(
            &self,
            _generation: u64,
            _settle: Option<std::time::Duration>,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn replay_blocking(
            &self,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn open_native_window(
            &self,
            _surface: view_core::native::geometry::NativeSurface,
            _split: view_core::msg::WinSplit,
            _size: u16,
            _generation: u64,
            _enter: bool,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn close_native_window(&self, _win: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn set_window_size(
            &self,
            _generation: u64,
            _win: u64,
            _width: Option<u16>,
            _height: Option<u16>,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn spread_window_size(
            &self,
            _generation: u64,
            _win: u64,
            _width: Option<u16>,
            _height: Option<u16>,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn even_out_zoom(
            &self,
            _generation: u64,
            _sizes: &[(u64, Option<u16>, Option<u16>)],
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn zoom_window(
            &self,
            _generation: u64,
            _restore: bool,
            _sizes: &[(u64, Option<u16>, Option<u16>)],
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn forget_zoom(&self, _win: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn forget_resize(
            &self,
            _width: u16,
            _height: u16,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn focus_previous_window(&self) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn confirm_window_leave(&self, _seq: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn move_window_to_tabpage(
            &self,
            _win: u64,
            _destination: view_core::msg::TabpageDestination,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn fit_window(&self, _inset_cols: u16) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn fit_entered(&self, _inset_cols: u16) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn set_fit_active(
            &self,
            _on: bool,
            _inset_cols: u16,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn preview_buffer_window(
            &self,
            _path: &str,
            _first_line: u64,
            _line_count: u64,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn read_float_rows(&self, _win: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn close_float(&self, _win: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn scan_floats(&self) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn set_ui_ext(
            &self,
            _surface: &str,
            _on: bool,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn set_focus(&self, _gained: bool) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn select_tab(&self, _tab: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn select_buffer(&self, _buf: u64) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn show_report(&self, _lines: &[String]) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn list_far_tree(
            &self,
            _generation: u64,
            _root: &str,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn list_far_files(
            &self,
            _generation: u64,
            _root: &str,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn far_grep(
            &self,
            _generation: u64,
            _root: &str,
            _needle: &str,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn far_preview_window(
            &self,
            _generation: u64,
            _path: &str,
            _first_line: u64,
            _line_count: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn far_git_status(
            &self,
            _generation: u64,
            _root: &str,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn far_create_file(
            &self,
            _generation: u64,
            _root: &str,
            _path: &str,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn far_delete_file(
            &self,
            _generation: u64,
            _root: &str,
            _path: &str,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn open_picked(
            &self,
            _target: &view_core::native::picker::Picked,
            _how: view_core::msg::OpenIn,
            _claimed: &[view_core::events::WinHandle],
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn open_file_at(
            &self,
            _path: &str,
            _line: Option<u32>,
            _open_target: view_core::msg::ReviewOpenTarget,
            _claimed: &[view_core::events::WinHandle],
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn rename_file(
            &self,
            _old_path: &str,
            _new_path: &str,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn tree_create_prompt(
            &self,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn tree_rename_prompt(
            &self,
            _old_path: &str,
            _current_name: &str,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn tree_delete_confirm(
            &self,
            _path: &str,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn set_buf_text(
            &self,
            _buf: view_core::msg::BufferHandle,
            _edits: &[view_core::msg::TextEdit],
            _undojoin: bool,
            _expected_changedtick: Option<u64>,
        ) -> Result<view_engine::nvim_api::BufWriteOutcome, view_engine::handle::EngineError>
        {
            Ok(view_engine::nvim_api::BufWriteOutcome::Applied { changedtick: 0 })
        }
        fn buf_attach(
            &self,
            _buf: view_core::msg::BufferHandle,
            _generation: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn load_hidden(
            &self,
            _path: &str,
            _generation: u64,
            _rows: &[(u32, u32)],
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn release_hidden(&self, _path: &str) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn ai_fs_read(
            &self,
            _request_id: u64,
            _buf: view_core::msg::BufferHandle,
            _line: Option<u32>,
            _limit: Option<u32>,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn ai_fs_write(
            &self,
            _request_id: u64,
            _buf: view_core::msg::BufferHandle,
            _lines: &[String],
            _eol: bool,
            _expected_changedtick: Option<u64>,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn buf_detach(
            &self,
            _buf: view_core::msg::BufferHandle,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn review_show(
            &self,
            _buf: view_core::msg::BufferHandle,
            _marks: &[view_core::msg::HunkMark],
            _cursor_row: u32,
            _focus: bool,
            _open_target: view_core::msg::ReviewOpenTarget,
            _keys: &[String],
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn review_clear(
            &self,
            _buf: view_core::msg::BufferHandle,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn review_refit(
            &self,
            _buf: view_core::msg::BufferHandle,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn checktime(
            &self,
            _request_id: u64,
            _paths: &[String],
            _force: bool,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn checktime_shown(
            &self,
            _request_id: u64,
        ) -> Result<(), view_engine::handle::EngineError> {
            Ok(())
        }
        fn read_current_buffer_text(
            &self,
        ) -> Result<
            view_core::native::ai_context::CurrentBufferRead,
            view_engine::handle::EngineError,
        > {
            Ok(view_core::native::ai_context::CurrentBufferRead::new(
                std::path::PathBuf::new(),
                String::new(),
            ))
        }
        fn read_cursor_context(
            &self,
        ) -> Result<
            (
                view_core::native::ai_context::CursorRead,
                Option<view_core::native::ai_context::SelectionRead>,
            ),
            view_engine::handle::EngineError,
        > {
            Ok((view_core::native::ai_context::CursorRead::new(0, 0), None))
        }
        fn read_diagnostic_entries(
            &self,
        ) -> Result<
            Vec<view_core::native::ai_context::DiagnosticEntry>,
            view_engine::handle::EngineError,
        > {
            Ok(Vec::new())
        }
        fn read_quickfix_entries(
            &self,
        ) -> Result<
            Vec<view_core::native::ai_context::QuickfixEntry>,
            view_engine::handle::EngineError,
        > {
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_read_job_answers_its_token_exactly_once_within_a_bounded_wait() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let worker = spawn(
            ReplyRoute::new(ReplyRecorder::replies_only(reply_tx)),
            job_rx,
            mpsc::sync_channel::<Msg>(1).0,
            no_tmux(),
        )
        .unwrap();
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Read {
                    token: ReplyToken { msgid: 42 },
                    register: '+',
                },
            })
            .unwrap();

        // a bounded wait, not a join on a loop that runs until its sender
        // is dropped: a worker that silently swallowed the job must fail
        // this test with a named timeout, never hang it
        let (msgid, value) = reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("a read job must answer its token within 2s, not block the engine forever");
        assert_eq!(msgid, 42, "the reply must answer the token the job carried");
        assert!(matches!(value, ReplyValue::ClipboardLines { .. }));
        assert!(
            reply_rx.try_recv().is_err(),
            "a read job must reply exactly once, never twice"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    #[test]
    fn a_write_job_answers_its_token_exactly_once_within_a_bounded_wait() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let worker = spawn(
            ReplyRoute::new(ReplyRecorder::replies_only(reply_tx)),
            job_rx,
            mpsc::sync_channel::<Msg>(1).0,
            no_tmux(),
        )
        .unwrap();
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Write {
                    token: Some(ReplyToken { msgid: 7 }),
                    register: '+',
                    lines: vec!["hello".to_owned()],
                    regtype: RegisterType::Charwise,
                },
            })
            .unwrap();

        let (msgid, value) = reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("a write job must answer its token within 2s, not block the engine forever");
        assert_eq!(msgid, 7, "the reply must answer the token the job carried");
        assert!(matches!(value, ReplyValue::Nil));
        assert!(
            reply_rx.try_recv().is_err(),
            "a write job must reply exactly once, never twice"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// `spawn`'s own tests above only ever exercise the real `arboard`
    /// backend, whose reachability depends on the host's display -- proof
    /// of the reply-exactly-once contract, but not of `run`'s own
    /// unreachable-vs-reachable-but-failed branching (that is what
    /// `read_lines`'s own tests above prove directly). This helper drives
    /// `run` end to end, through the real job channel and `EngineOps`
    /// contract, with a `FakeClipboard` in place of `arboard` -- covering
    /// the seam between the two: that `run` actually calls `read_lines`/
    /// `write_system` with the connect closure it was given, and answers
    /// with the [`ReplyValue::ClipboardLines`] pair form the fake's own
    /// text and regtype produced.
    fn spawn_fake<E: EngineOps + Send + 'static>(
        route: ReplyRoute<E>,
        jobs: mpsc::Receiver<ClipboardJob>,
        connect: impl Fn() -> Option<FakeClipboard> + Send + 'static,
    ) -> JoinHandle<()> {
        spawn_fake_watching(route, jobs, connect).0
    }

    /// [`spawn_fake`], handing back the receiving half of the worker's
    /// message sink so a test can read what the worker told the loop. The
    /// plain `spawn_fake` above drops it, which is the same degrade a
    /// closed loop already gives every notice this worker sends.
    fn spawn_fake_watching<E: EngineOps + Send + 'static>(
        route: ReplyRoute<E>,
        jobs: mpsc::Receiver<ClipboardJob>,
        connect: impl Fn() -> Option<FakeClipboard> + Send + 'static,
    ) -> (JoinHandle<()>, mpsc::Receiver<Msg>) {
        let (msgs, notices) = mpsc::sync_channel::<Msg>(8);
        (
            std::thread::spawn(move || run(&route, &jobs, &msgs, connect, &mut no_tmux())),
            notices,
        )
    }

    #[test]
    fn a_read_job_against_a_reachable_fake_replies_with_its_lines_and_regtype() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let worker = spawn_fake(
            ReplyRoute::new(ReplyRecorder::replies_only(reply_tx)),
            job_rx,
            || Some(FakeClipboard::reachable(Some("hi\nthere\n"))),
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Read {
                    token: ReplyToken { msgid: 1 },
                    register: '+',
                },
            })
            .unwrap();

        let (_msgid, value) = reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("a read job must answer within 2s");
        assert_eq!(
            value,
            ReplyValue::ClipboardLines {
                lines: vec!["hi".to_owned(), "there".to_owned()],
                regtype: RegisterType::Linewise,
            }
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// The end-to-end version of the shadow-fallback regression test: a write
    /// populates the shadow while the backend is unreachable, and the very
    /// next read on the same register must answer from that shadow -- the
    /// worker's real job-handling loop, not just `read_lines` called
    /// directly.
    #[test]
    fn a_write_then_read_through_an_unreachable_backend_round_trips_via_the_shadow() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let worker = spawn_fake(
            ReplyRoute::new(ReplyRecorder::replies_only(reply_tx)),
            job_rx,
            || None,
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Write {
                    token: Some(ReplyToken { msgid: 1 }),
                    register: '+',
                    lines: vec!["shadowed".to_owned()],
                    regtype: RegisterType::Charwise,
                },
            })
            .unwrap();
        reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("the write must reply within 2s");

        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Read {
                    token: ReplyToken { msgid: 2 },
                    register: '+',
                },
            })
            .unwrap();
        let (_msgid, value) = reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("the read must reply within 2s");
        assert_eq!(
            value,
            ReplyValue::ClipboardLines {
                lines: vec!["shadowed".to_owned()],
                regtype: RegisterType::Charwise,
            }
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// A copy view initiated itself (the message history's `y`) carries no
    /// token, and the worker must answer nobody for it: a `Nil` written
    /// against a msgid nvim never issued answers whatever request currently
    /// holds that number -- a blocked `g:clipboard` call, or a `VimEnter`.
    ///
    /// The copy still has to happen, which is the second half here: the read
    /// that follows it comes back with the tokenless write's own text, so a
    /// worker that "skipped the reply" by skipping the job would fail this
    /// too.
    #[test]
    fn a_copy_with_no_reply_token_is_not_replied_to() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let worker = spawn_fake(
            ReplyRoute::new(ReplyRecorder::replies_only(reply_tx)),
            job_rx,
            || Some(FakeClipboard::reachable(None)),
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Write {
                    token: None,
                    register: '+',
                    lines: vec!["/home/tj/my notes/plan v2.md".to_owned()],
                    regtype: RegisterType::Charwise,
                },
            })
            .unwrap();
        // ordered behind a job that *does* owe an answer, so the absence
        // proved below is the tokenless write's own and not a race with a
        // worker that had not reached it yet
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Read {
                    token: ReplyToken { msgid: 3 },
                    register: '+',
                },
            })
            .unwrap();

        let (msgid, value) = reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("the read behind the tokenless write must answer within 2s");
        assert_eq!(
            msgid, 3,
            "the first reply off this worker must be the read's, never one \
             invented for the tokenless write"
        );
        assert_eq!(
            value,
            ReplyValue::ClipboardLines {
                lines: vec!["/home/tj/my notes/plan v2.md".to_owned()],
                regtype: RegisterType::Charwise,
            },
            "the tokenless write must still have performed the copy"
        );
        assert!(
            reply_rx.try_recv().is_err(),
            "a tokenless write must produce no reply at all"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// The worker is the only thing that knows a copy reached no system
    /// clipboard, and the model is the only thing that can say so; this is
    /// the edge between them. Per copy, not per session -- the once-ness is
    /// the model's family dedupe (`update::surfaces`), proved there.
    #[test]
    fn an_unreachable_write_tells_the_loop_the_clipboard_was_not_reached() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let (worker, notices) = spawn_fake_watching(
            ReplyRoute::new(ReplyRecorder::replies_only(reply_tx)),
            job_rx,
            || None,
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Write {
                    token: None,
                    register: '+',
                    lines: vec!["copied with no display".to_owned()],
                    regtype: RegisterType::Charwise,
                },
            })
            .unwrap();

        let notice = notices
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("an unreachable write must report itself within 2s");
        assert!(matches!(notice, Msg::ClipboardUnavailable), "{notice:?}");

        drop(job_tx);
        let _ = worker.join();
    }

    /// The other side of the same edge: a copy that did reach the system
    /// clipboard says nothing, so the notice cannot appear on a host that
    /// has a display.
    #[test]
    fn a_reachable_write_reports_no_clipboard_trouble() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let (worker, notices) = spawn_fake_watching(
            ReplyRoute::new(ReplyRecorder::replies_only(reply_tx)),
            job_rx,
            || Some(FakeClipboard::reachable(None)),
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Write {
                    token: Some(ReplyToken { msgid: 4 }),
                    register: '+',
                    lines: vec!["copied with a display".to_owned()],
                    regtype: RegisterType::Charwise,
                },
            })
            .unwrap();
        reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("the write must reply within 2s");
        assert!(
            notices.try_recv().is_err(),
            "a reachable write must raise no notice"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// The whole `"+y` then `"+p` round trip through nvim's *own* OSC 52
    /// provider, at the layer where both halves meet.
    ///
    /// The store is not decoration: with a user's `g:clipboard` installed
    /// view's provider stands down, so `Write` never runs and this shadow
    /// would otherwise be empty for the entire session -- the query would
    /// answer the user's own yank with nothing. The answer's exact bytes
    /// matter too, because nvim's provider matches them with a Lua pattern
    /// and decodes the capture as base64.
    #[test]
    fn a_store_then_query_answers_the_copy_back_as_an_osc52_escape() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let (term_tx, term_rx) = mpsc::channel();
        let worker = spawn_fake(
            ReplyRoute::new(ReplyRecorder {
                tx: reply_tx,
                terms: term_tx,
            }),
            job_rx,
            || None,
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Store {
                    register: '+',
                    text: "yanked\n".to_owned(),
                },
            })
            .unwrap();
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Query { register: '+' },
            })
            .unwrap();

        let answer = term_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("a query must be answered within 2s, never left to nvim's own timeout");
        assert_eq!(answer, "\x1b]52;c;eWFua2VkCg==\x1b\\");
        assert!(
            term_rx.try_recv().is_err(),
            "a store must answer nothing of its own"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// A backend slower than the provider will wait is answered *around*,
    /// not waited on. `arboard` gives X11 a four-second ceiling and Wayland
    /// none at all, both of which outlast the one second nvim's provider
    /// waits before echoing the notice that wedges a narrow window -- so an
    /// answer that arrives late is the very bug this job exists to prevent,
    /// and the shadow's copy delivered on time beats the real clipboard's
    /// delivered after the editor has already stalled.
    ///
    /// The second query is the other half of the finding: the worker is a
    /// serial queue, so a read that blocked it would strand every job
    /// behind it, `Read` and `Write` included -- and those owe reply tokens
    /// to an nvim blocked on `rpcrequest`.
    /// What the two answers below get on top of their own [`READ_BUDGET`]s:
    /// a channel hop and two wakeups, which cost the host rather than the
    /// clipboard, and which `HostBudget` therefore scales while the pair of
    /// budgets it is added to stays fixed.
    const ANSWER_SLACK: std::time::Duration = std::time::Duration::from_millis(500);

    #[test]
    fn a_backend_slower_than_the_budget_is_answered_around_and_blocks_no_later_job() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let (term_tx, term_rx) = mpsc::channel();
        let worker = spawn_fake(
            ReplyRoute::new(ReplyRecorder {
                tx: reply_tx,
                terms: term_tx,
            }),
            job_rx,
            || {
                Some(FakeClipboard::reachable_but_slow(
                    std::time::Duration::from_secs(4),
                ))
            },
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Store {
                    register: '+',
                    text: "yanked\n".to_owned(),
                },
            })
            .unwrap();
        for _ in 0..2 {
            job_tx
                .send(ClipboardJob {
                    epoch: 0,
                    kind: ClipboardJobKind::Query { register: '+' },
                })
                .unwrap();
        }

        let started = std::time::Instant::now();
        let first = term_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(1),
            ))
            .expect("a slow backend must not hold the answer past the provider's own wait");
        let second = term_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(1),
            ))
            .expect("a timed-out read must not strand the jobs queued behind it");
        let elapsed = started.elapsed();

        let from_shadow = view_core::osc52::clipboard_escape('+', "yanked\n");
        assert_eq!(first, from_shadow);
        assert_eq!(second, from_shadow);
        assert!(
            elapsed < view_test_support::HostBudget::new(READ_BUDGET * 2, ANSWER_SLACK).total(),
            "two answers took {elapsed:?}; each read must cost at most READ_BUDGET"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// Nothing to report is still an answer. Silence here is what the
    /// investigation measured as a one-second stall followed by a hit-enter
    /// prompt that wedges any window under 100 columns until a key is
    /// pressed, then nine seconds more; the empty payload satisfies the
    /// provider's own capture and returns at once.
    #[test]
    fn a_query_with_nothing_to_report_answers_an_empty_payload() {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let (term_tx, term_rx) = mpsc::channel();
        let worker = spawn_fake(
            ReplyRoute::new(ReplyRecorder {
                tx: reply_tx,
                terms: term_tx,
            }),
            job_rx,
            || None,
        );
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Query { register: '*' },
            })
            .unwrap();

        let answer = term_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("an empty clipboard must still answer within 2s");
        assert_eq!(answer, "\x1b]52;p;\x1b\\");

        drop(job_tx);
        let _ = worker.join();
    }

    /// What a restart must not cost a user on a host with no reachable
    /// display: the shadow registers are the whole clipboard there, and
    /// they live in the worker thread. A second worker per engine would
    /// answer the next `"+p` with nothing, while the same copy on a host
    /// that has a display would still be sitting in the OS clipboard.
    #[test]
    fn a_rebound_route_answers_the_new_engine_and_keeps_the_registers_it_held() {
        let (job_tx, job_rx) = mpsc::channel();
        let (first_tx, first_rx) = mpsc::channel();
        let route = ReplyRoute::new(ReplyRecorder::replies_only(first_tx));
        let worker = spawn_fake(route.clone(), job_rx, || None);
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Write {
                    token: Some(ReplyToken { msgid: 1 }),
                    register: '+',
                    lines: vec!["copied before the crash".to_owned()],
                    regtype: RegisterType::Charwise,
                },
            })
            .unwrap();
        first_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("the write must reply within 2s");

        let (second_tx, second_rx) = mpsc::channel();
        route.rebind(ReplyRecorder::replies_only(second_tx));
        job_tx
            .send(ClipboardJob {
                epoch: route.epoch(),
                kind: ClipboardJobKind::Read {
                    token: ReplyToken { msgid: 2 },
                    register: '+',
                },
            })
            .unwrap();

        let (msgid, value) = second_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("the read must answer the engine the route now names, within 2s");
        assert_eq!(msgid, 2);
        assert_eq!(
            value,
            ReplyValue::ClipboardLines {
                lines: vec!["copied before the crash".to_owned()],
                regtype: RegisterType::Charwise,
            },
            "a restart must not empty the registers the worker already held"
        );
        assert!(
            first_rx.try_recv().is_err(),
            "no reply may reach the engine the route was pointed away from"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// The hazard a bare msgid cannot see: a job queued against the dead
    /// engine reaches the worker after the swap, and its `ReplyToken` names
    /// a msgid the *replacement* is just as likely to have open -- msgids
    /// start low again on every fresh connection. Answering it would hand
    /// some unrelated blocked request another register's text.
    #[test]
    fn a_job_stamped_by_the_dead_engine_is_never_answered_by_its_replacement() {
        let (job_tx, job_rx) = mpsc::channel();
        let (first_tx, _first_rx) = mpsc::channel();
        let route = ReplyRoute::new(ReplyRecorder::replies_only(first_tx));
        let worker = spawn_fake(route.clone(), job_rx, || None);

        let stale = ClipboardJob {
            epoch: route.epoch(),
            kind: ClipboardJobKind::Read {
                token: ReplyToken { msgid: 4 },
                register: '+',
            },
        };
        let (second_tx, second_rx) = mpsc::channel();
        route.rebind(ReplyRecorder::replies_only(second_tx));
        job_tx.send(stale).unwrap();
        job_tx
            .send(ClipboardJob {
                epoch: route.epoch(),
                kind: ClipboardJobKind::Read {
                    token: ReplyToken { msgid: 4 },
                    register: '*',
                },
            })
            .unwrap();

        let (msgid, _value) = second_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(2),
            ))
            .expect("the replacement's own job must still answer, within 2s");
        assert_eq!(msgid, 4);
        assert!(
            second_rx.try_recv().is_err(),
            "the stale job's reply must be dropped, not written to the \
             connection that inherited its msgid"
        );

        drop(job_tx);
        let _ = worker.join();
    }

    /// The terminal the tests' view runs in, and its tmux pane.
    const OWN_TTY: &str = "/dev/pts/test";
    const PANE: &str = "%1";

    /// The committed stand-in `tmux` in `scripts/test-fixtures/{name}`, in
    /// the modes `env` names on top of its record file and the pane
    /// terminal [`OWN_TTY`], for a view in pane [`PANE`] on [`OWN_TTY`].
    /// The stand-in is a `#!` script, which Windows runs as no program,
    /// and view asks no tmux off unix, so every test that needs its
    /// answers is `#[cfg(unix)]`.
    fn tmux_fixture(
        name: &str,
        record: &std::path::Path,
        env: &[(&'static str, &str)],
    ) -> tmux::Tmux {
        let mut all = vec![
            ("VIEW_TMUX_RECORD", record.as_os_str().to_owned()),
            ("VIEW_TMUX_PANE_TTY", OWN_TTY.into()),
        ];
        all.extend(env.iter().map(|(name, value)| (*name, (*value).into())));
        let program = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures")
            .join(name)
            .join("tmux");
        tmux::Tmux::at(
            program,
            all,
            Some(PANE),
            Some(std::path::Path::new(OWN_TTY)),
        )
    }

    /// What the stand-in recorded, or nothing when it was never run.
    fn recorded(record: &std::path::Path) -> String {
        std::fs::read_to_string(record).unwrap_or_default()
    }

    /// The probe as the stand-in records it.
    #[cfg(unix)]
    const PROBE: &str = "argv: display-message -p -t %1 #{version}|#{pane_tty}\nstdin:\n";

    /// A worker without tmux, whose terminal copies go nowhere.
    fn no_tmux() -> TerminalCopies {
        TerminalCopies::new(None, |_| {}, |_| {})
    }

    /// What a run through the worker gave back.
    // `took` and `lost` are read by the tests of tmux's answers alone,
    // which run on unix
    #[cfg_attr(not(unix), allow(dead_code))]
    struct Ran {
        /// The paste's answer.
        value: ReplyValue,
        /// How long the paste took from the moment it was queued.
        took: std::time::Duration,
        /// The text of each copy handed back to the loop as an escape.
        escapes: Vec<String>,
        /// The size of each copy that reached neither tmux nor the escape.
        lost: Vec<usize>,
    }

    /// Runs `jobs` and then a paste through a worker whose terminal copies
    /// go to `tmux`, on a host where the system clipboard is reachable and
    /// holds `system`, or unreachable when that is `None`.
    fn through_worker(
        tmux: Option<tmux::Tmux>,
        system: Option<&'static str>,
        jobs: Vec<ClipboardJobKind>,
    ) -> Ran {
        through_worker_after(tmux, system, jobs, false)
    }

    /// [`through_worker`], with the paste made only once the copier is done
    /// with every copy in `jobs` when `settled`.
    fn through_worker_after(
        tmux: Option<tmux::Tmux>,
        system: Option<&'static str>,
        jobs: Vec<ClipboardJobKind>,
        settled: bool,
    ) -> Ran {
        let (job_tx, job_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let (escape_tx, escape_rx) = mpsc::channel();
        let (lost_tx, lost_rx) = mpsc::channel();
        let route = ReplyRoute::new(ReplyRecorder::replies_only(reply_tx));
        let mut terminal = TerminalCopies::new(
            tmux,
            move |job| {
                let _ = escape_tx.send(job);
            },
            move |bytes| {
                let _ = lost_tx.send(bytes);
            },
        );
        // a paste made before tmux answered at launch reads the shadow, and
        // these tests are about the paste after it
        let waiter = terminal.waiter();
        if let Some(waiter) = &waiter {
            waiter.probed();
        }
        let worker = std::thread::spawn(move || {
            let (msgs, _notices) = mpsc::sync_channel::<Msg>(8);
            let connect = move || system.map(|text| FakeClipboard::reachable(Some(text)));
            run(&route, &job_rx, &msgs, connect, &mut terminal);
        });
        let copies = jobs
            .iter()
            .filter(|kind| matches!(kind, ClipboardJobKind::Terminal(_)))
            .count() as u64;
        for kind in jobs {
            job_tx.send(ClipboardJob { epoch: 0, kind }).unwrap();
        }
        if settled {
            if let Some(waiter) = &waiter {
                waiter.finished(copies);
            }
        }
        let queued = std::time::Instant::now();
        job_tx
            .send(ClipboardJob {
                epoch: 0,
                kind: ClipboardJobKind::Read {
                    token: ReplyToken { msgid: 9 },
                    register: '+',
                },
            })
            .unwrap();
        let (_, value) = reply_rx
            .recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(10),
            ))
            .expect("the paste behind the copies must be answered");
        let took = queued.elapsed();
        drop(job_tx);
        worker.join().unwrap();
        Ran {
            value,
            took,
            escapes: escape_rx
                .try_iter()
                .map(|job| tmux::job_text(&job).unwrap())
                .collect(),
            lost: lost_rx.try_iter().collect(),
        }
    }

    fn terminal_copy(text: &str) -> ClipboardJobKind {
        ClipboardJobKind::Terminal(Osc52Job::Copy {
            register: '+',
            lines: vec![text.to_owned()],
            regtype: RegisterType::Charwise,
        })
    }

    /// A copy through view's own provider: its `Write`, then the copy bound
    /// for the terminal queued behind it.
    #[cfg(unix)]
    fn copy_of(text: &str) -> [ClipboardJobKind; 2] {
        let lines = if text.is_empty() {
            Vec::new()
        } else {
            vec![text.to_owned()]
        };
        [
            ClipboardJobKind::Write {
                token: None,
                register: '+',
                lines: lines.clone(),
                regtype: RegisterType::Charwise,
            },
            ClipboardJobKind::Terminal(Osc52Job::Copy {
                register: '+',
                lines,
                regtype: RegisterType::Charwise,
            }),
        ]
    }

    /// The lines a paste answered, none for an answer of any other kind.
    fn pasted(value: &ReplyValue) -> Vec<String> {
        match value {
            ReplyValue::ClipboardLines { lines, .. } => lines.clone(),
            _ => Vec::new(),
        }
    }

    /// The calls the stand-in recorded whose arguments start with `verb`.
    fn calls(record: &std::path::Path, verb: &str) -> usize {
        recorded(record)
            .lines()
            .filter(|line| line.starts_with(&format!("argv: {verb}")))
            .count()
    }

    #[cfg(unix)]
    #[test]
    fn inside_tmux_a_copy_goes_through_load_buffer_w_with_the_text_on_stdin_and_no_escape() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-copy").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[]);
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![terminal_copy("secret one")],
        );
        assert!(ran.escapes.is_empty(), "{:?}", ran.escapes);
        assert_eq!(
            recorded(&record),
            format!("{PROBE}argv: load-buffer -w -\nstdin:secret one\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn two_quick_copies_reach_tmux_in_the_order_they_were_made() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-order").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[]);
        // the second is the escape nvim's own OSC 52 provider forms
        let from_nvim = view_core::osc52::clipboard_escape('+', "second");
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![
                terminal_copy("first"),
                ClipboardJobKind::Terminal(Osc52Job::Passthrough(from_nvim.into_bytes())),
            ],
        );
        assert!(ran.escapes.is_empty(), "{:?}", ran.escapes);
        let said = recorded(&record);
        assert_eq!(
            said,
            format!(
                "{PROBE}argv: load-buffer -w -\nstdin:first\nargv: load-buffer -w -\nstdin:second\n"
            )
        );
        assert!(
            said.lines()
                .filter(|line| line.starts_with("argv:"))
                .all(|line| !line.contains("first") && !line.contains("second")),
            "{said}"
        );
    }

    /// A tmux whose version does not say whether it takes `-w` is tried
    /// once; its refusal is a property of the host and is kept.
    #[cfg(unix)]
    #[test]
    fn a_tmux_that_refuses_w_sends_that_copy_and_every_later_one_as_an_escape() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-refuses").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux-old",
            &record,
            &[("VIEW_TMUX_VERSION", "openbsd-6.8")],
        );
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![terminal_copy("one"), terminal_copy("two")],
        );
        assert_eq!(ran.escapes, ["one", "two"]);
        assert_eq!(
            recorded(&record),
            "argv: display-message -p -t %1 #{version}|#{pane_tty}\nargv: load-buffer -w -\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_tmux_older_than_3_2_is_never_asked_to_take_a_copy() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-old").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux-old", &record, &[]);
        let ran = through_worker(
            Some(tmux),
            None,
            vec![terminal_copy("one"), terminal_copy("two")],
        );
        assert_eq!(ran.escapes, ["one", "two"]);
        assert_eq!(calls(&record, "load-buffer"), 0);
        assert_eq!(calls(&record, "display-message"), 1);
        assert_eq!(calls(&record, "save-buffer"), 0, "the paste reads no tmux");
    }

    #[test]
    fn a_tmux_missing_from_path_sends_every_copy_as_an_escape() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-missing").unwrap();
        let tmux = tmux::Tmux::at(
            dir.path().join("no-tmux-here"),
            Vec::new(),
            Some(PANE),
            None,
        );
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![terminal_copy("one"), terminal_copy("two")],
        );
        assert_eq!(ran.escapes, ["one", "two"]);
    }

    #[test]
    fn outside_tmux_a_copy_handed_here_goes_to_the_terminal_as_an_escape() {
        let ran = through_worker(None, Some("system"), vec![terminal_copy("one")]);
        assert_eq!(ran.escapes, ["one"]);
    }

    /// A tmux that never answers is asked again at the next copy: a
    /// timeout is no property of the host.
    #[cfg(unix)]
    #[test]
    fn a_tmux_that_never_answers_is_ended_at_the_bound_and_asked_again() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-silent").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("doctor-tmux-silent", &record, &[]);
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![terminal_copy("one"), terminal_copy("two")],
        );
        assert_eq!(ran.escapes, ["one", "two"]);
        assert!(
            calls(&record, "display-message") >= 2,
            "{}",
            recorded(&record)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_that_timed_out_leaves_the_next_copy_to_go_through_tmux() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-hang-once").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux",
            &record,
            &[("VIEW_TMUX_LOAD", "hang-once")],
        );
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![terminal_copy("one"), terminal_copy("two")],
        );
        assert_eq!(ran.escapes, ["one"]);
        assert_eq!(calls(&record, "load-buffer"), 2, "{}", recorded(&record));
        assert!(
            recorded(&record).ends_with("stdin:two\n"),
            "{}",
            recorded(&record)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_tmux_failed_leaves_the_next_copy_to_go_through_tmux() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-fail-once").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux",
            &record,
            &[("VIEW_TMUX_LOAD", "fail-once")],
        );
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![terminal_copy("one"), terminal_copy("two")],
        );
        assert_eq!(ran.escapes, ["one"]);
        assert_eq!(calls(&record, "load-buffer"), 2, "{}", recorded(&record));
        assert!(
            recorded(&record).ends_with("stdin:two\n"),
            "{}",
            recorded(&record)
        );
    }

    /// A copy tmux did not take and the escape cannot carry is told once,
    /// by its size, and written nowhere.
    #[cfg(unix)]
    #[test]
    fn a_copy_too_large_for_the_escape_that_tmux_failed_is_told_once() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-lost").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux",
            &record,
            &[("VIEW_TMUX_LOAD", "fail-once")],
        );
        let big = "a".repeat(view_core::msg::OSC52_MAX_PAYLOAD_BYTES);
        let ran = through_worker(Some(tmux), Some("system"), vec![terminal_copy(&big)]);
        assert!(ran.escapes.is_empty(), "{} escapes", ran.escapes.len());
        assert_eq!(ran.lost, [big.len()]);
    }

    /// TMUX inherited by a terminal that is not the tmux pane sends every
    /// copy to view's own terminal, and the answer is kept.
    #[cfg(unix)]
    #[test]
    fn a_view_in_a_terminal_other_than_its_tmux_pane_copies_as_an_escape() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-other").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux",
            &record,
            &[("VIEW_TMUX_PANE_TTY", "/dev/pts/other")],
        );
        let ran = through_worker(
            Some(tmux),
            Some("system"),
            vec![terminal_copy("one"), terminal_copy("two")],
        );
        assert_eq!(ran.escapes, ["one", "two"]);
        assert_eq!(recorded(&record), PROBE);
    }

    #[test]
    fn with_no_tmux_pane_named_a_copy_goes_as_an_escape_and_tmux_is_not_asked() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-no-pane").unwrap();
        let record = dir.path().join("record");
        let program = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures/clipboard-tmux/tmux");
        let tmux = tmux::Tmux::at(
            program,
            vec![("VIEW_TMUX_RECORD", record.as_os_str().to_owned())],
            None,
            Some(std::path::Path::new(OWN_TTY)),
        );
        let ran = through_worker(Some(tmux), None, vec![terminal_copy("one")]);
        assert_eq!(ran.escapes, ["one"]);
        assert_eq!(recorded(&record), "");
    }

    /// What a paste gets on top of its own budget, [`READ_BUDGET`] behind a
    /// copy and [`tmux::PASTE_BUDGET`] for a read of tmux.
    #[cfg(unix)]
    const PASTE_SLACK: std::time::Duration = std::time::Duration::from_millis(150);

    /// A paste queued behind a copy tmux is still holding is answered
    /// inside its budget, from the shadow, which holds that copy.
    #[cfg(unix)]
    #[test]
    fn a_paste_behind_a_copy_tmux_never_answers_is_answered_inside_its_budget() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-hung-copy").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux",
            &record,
            &[("VIEW_TMUX_LOAD", "hang"), ("VIEW_TMUX_BUFFER", "older")],
        );
        let ran = through_worker(Some(tmux), None, Vec::from(copy_of("newest")));
        assert_eq!(pasted(&ran.value), ["newest"]);
        assert!(
            ran.took < view_test_support::HostBudget::new(READ_BUDGET, PASTE_SLACK).total(),
            "the paste took {:?}",
            ran.took
        );
    }

    /// The whole tmux read, its wait and its processes' own bounds
    /// included, ends inside the budget when tmux never answers it.
    #[cfg(unix)]
    #[test]
    fn a_tmux_paste_that_never_answers_ends_inside_its_budget() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-hung-read").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[("VIEW_TMUX_READ", "hang")]);
        let ran = through_worker(Some(tmux), None, Vec::new());
        assert_eq!(pasted(&ran.value), Vec::<String>::new());
        assert!(
            ran.took < view_test_support::HostBudget::new(tmux::PASTE_BUDGET, PASTE_SLACK).total(),
            "the paste took {:?}",
            ran.took
        );
    }

    /// A tmux paste that runs out of its budget answers nothing, since the
    /// shadow's copy may be older than what tmux holds.
    #[cfg(unix)]
    #[test]
    fn a_tmux_paste_out_of_its_budget_answers_nothing_and_not_views_own_copy() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-late-read").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[("VIEW_TMUX_READ", "hang")]);
        let ran = through_worker_after(Some(tmux), None, Vec::from(copy_of("own")), true);
        assert!(pasted(&ran.value).is_empty(), "{:?}", ran.value);
        assert_eq!(calls(&record, "load-buffer"), 1, "{}", recorded(&record));
    }

    /// `tmux` with its paste given the time a loaded host takes for two
    /// processes and the refresh wait, for a test whose subject is tmux's
    /// answer: on a loaded host the session's own budget can end the paste
    /// before tmux answers, and the paste then answers nothing.
    #[cfg(unix)]
    fn answering(tmux: tmux::Tmux) -> tmux::Tmux {
        tmux.reading_within(view_test_support::host_deadline(
            std::time::Duration::from_secs(5),
        ))
    }

    #[cfg(unix)]
    #[test]
    fn inside_tmux_with_no_system_clipboard_a_paste_reads_tmuxs_newest_buffer() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-paste").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux",
            &record,
            &[("VIEW_TMUX_BUFFER", "from another pane")],
        );
        let ran = through_worker(Some(answering(tmux)), None, Vec::new());
        assert_eq!(pasted(&ran.value), ["from another pane"]);
    }

    /// nvim's paste step: the outer terminal is asked for its clipboard
    /// before tmux's newest buffer is read.
    #[cfg(unix)]
    #[test]
    fn a_tmux_paste_asks_the_outer_terminal_before_reading_the_buffer() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-refresh").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[("VIEW_TMUX_BUFFER", "outer")]);
        let ran = through_worker(Some(answering(tmux)), None, Vec::new());
        assert_eq!(pasted(&ran.value), ["outer"]);
        assert_eq!(
            recorded(&record),
            format!("{PROBE}argv: refresh-client -l\nstdin:\nargv: save-buffer -\nstdin:\n")
        );
    }

    /// Once view's own copy is in tmux, the paste reads tmux's newest
    /// buffer, which holds it or something newer.
    #[cfg(unix)]
    #[test]
    fn a_paste_after_a_copy_tmux_took_reads_tmuxs_buffer() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-after").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[("VIEW_TMUX_BUFFER", "newer")]);
        let ran =
            through_worker_after(Some(answering(tmux)), None, Vec::from(copy_of("own")), true);
        assert_eq!(pasted(&ran.value), ["newer"]);
    }

    /// tmux makes no buffer for an empty copy, so the paste after one
    /// answers the empty copy from the shadow and never tmux's older buffer.
    #[cfg(unix)]
    #[test]
    fn a_paste_after_an_empty_copy_answers_empty_and_not_tmuxs_older_buffer() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-empty-copy").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[("VIEW_TMUX_BUFFER", "older")]);
        let ran = through_worker_after(Some(tmux), None, Vec::from(copy_of("")), true);
        assert!(pasted(&ran.value).is_empty(), "{:?}", ran.value);
    }

    #[cfg(unix)]
    #[test]
    fn a_tmux_with_no_buffer_leaves_the_paste_to_the_shadow_register() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-empty").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture("clipboard-tmux", &record, &[]);
        let write = ClipboardJobKind::Write {
            token: None,
            register: '+',
            lines: vec!["own copy".to_owned()],
            regtype: RegisterType::Charwise,
        };
        let ran = through_worker(Some(tmux), None, vec![write]);
        assert_eq!(pasted(&ran.value), ["own copy"]);
    }

    #[test]
    fn a_reachable_system_clipboard_answers_a_paste_without_asking_tmux() {
        let dir = view_test_support::ScratchDir::new("clipboard-tmux-system").unwrap();
        let record = dir.path().join("record");
        let tmux = tmux_fixture(
            "clipboard-tmux",
            &record,
            &[("VIEW_TMUX_BUFFER", "from another pane")],
        );
        let ran = through_worker(Some(tmux), Some("system"), Vec::new());
        assert_eq!(pasted(&ran.value), ["system"]);
        assert_eq!(calls(&record, "save-buffer"), 0);
    }
}
