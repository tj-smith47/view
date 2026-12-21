use crate::damage::PumpShared;
use crate::hidden_buffers::HiddenHold;
use crate::rpc::{RpcError, RpcMessage};
use crate::ui_events::decode_redraw;
use ends::{ReaderEnd, WriterEnd};
use rmpv::Value;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;
use view_core::msg::{EngineLeave, EngineRequest, Msg, ReplyToken, ReplyValue};

mod decode;
mod ends;
mod failures;
mod lifecycle;
mod reply;

pub(crate) use decode::saturate_u32;
use decode::{
    decode_bridge_event, decode_buf_changedtick_event, decode_buf_lines_event,
    decode_clipboard_get, decode_clipboard_set, decode_feature_invoke, decode_leader,
    decode_scheme_reading, reply_value_to_wire,
};

/// Errors produced by [`EngineHandle`] operations.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// RPC message encoding/decoding error.
    #[error(transparent)]
    Rpc(#[from] RpcError),
    /// I/O error reading from or writing to the engine connection.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The engine returned a non-nil error value for a request.
    #[error("the editor returned an error: {0:?}")]
    Remote(Value),
    /// The engine connection was closed before the response arrived.
    #[error("the connection to the editor closed")]
    Closed,
    /// A path that can never name a hidden buffer, refused by
    /// [`EngineHandle::load_hidden`] before it takes a hold and before
    /// anything reaches the wire. Unlike every other variant here this one
    /// says nothing about the connection, which is untouched and still
    /// usable: a caller that treats any `Err` as a lost engine must match
    /// this variant out first.
    #[error("{reason} is not a usable hidden-buffer path: {path:?}")]
    UnusablePath {
        /// The path exactly as the caller spelled it.
        path: String,
        /// Which rule refused it.
        reason: crate::nvim_api::HiddenPathRefusal,
    },
    /// No response arrived within the caller-supplied timeout. Raised only
    /// by [`EngineHandle::request_timeout`]; the plain
    /// [`request`](EngineHandle::request) call has no timeout and cannot
    /// produce this variant.
    #[error("the editor did not answer within {timeout:?}")]
    Timeout {
        /// The RPC method that timed out.
        method: String,
        /// The timeout duration that elapsed without a response.
        timeout: Duration,
    },
    /// A remote spawn's editor did not answer the handshake within the
    /// spawn's timeout. Raised by [`crate::process::Engine::spawn`] in place
    /// of [`Timeout`](Self::Timeout) when the child is an ssh client.
    #[error(
        "no answer to the editor handshake within {timeout:?} through the ssh \
         client {}, which relayed {} back",
        ssh.display(),
        byte_count(*relayed)
    )]
    RemoteHandshakeTimeout {
        /// The client program that ran, as the spawn resolved it.
        ssh: std::path::PathBuf,
        /// The bytes the client passed back from the far side before the
        /// spawn stopped waiting.
        relayed: u64,
        /// The handshake timeout that elapsed.
        timeout: Duration,
    },
    /// A remote spawn's connection closed before the editor handshake
    /// completed. Raised by [`crate::process::Engine::spawn`] in place of
    /// [`Closed`](Self::Closed) when the child is an ssh client.
    #[error(
        "the connection closed before the editor handshake completed, through \
         the ssh client {}, which relayed {} back",
        ssh.display(),
        byte_count(*relayed)
    )]
    RemoteHandshakeClosed {
        /// The client program that ran, as the spawn resolved it.
        ssh: std::path::PathBuf,
        /// The bytes the client passed back from the far side before the
        /// connection closed.
        relayed: u64,
    },
}

/// A count of bytes in words: `1 byte`, otherwise `N bytes`.
pub fn byte_count(count: u64) -> String {
    if count == 1 {
        "1 byte".to_owned()
    } else {
        format!("{count} bytes")
    }
}

/// A notification received from the engine (e.g., a `redraw` event).
///
/// Notifications are fire-and-forget messages that do not correlate to any
/// specific request. They are delivered on the receiver returned by
/// `EngineHandle::start` in the order they arrive from the engine.
#[derive(Debug)]
pub struct EngineNotification {
    /// The name of the RPC method being notified.
    pub method: String,
    /// The positional arguments for the notification.
    pub params: Vec<Value>,
}

/// What a pending request's `msgid` resolves to once its `Response` arrives.
/// Two shapes share one map (rather than two separate maps keyed by the same
/// `msgid` space) so `close_and_drain`'s single lock-and-drain step covers
/// both kinds atomically: a connection loss must fail every synchronous
/// waiter *and* silently drop every in-flight probe in the same critical
/// section, or a probe registered between the drain and the flag flip could
/// survive as a leaked map entry no future `Response` will ever remove.
#[derive(Debug)]
pub(crate) enum Waiter {
    /// A synchronous [`EngineHandle::request`]/`request_timeout` caller
    /// blocked on `rx.recv()`.
    Reply(mpsc::Sender<Result<Value, EngineError>>),
    /// An async `nvim_get_hl` default-colors probe (see
    /// [`EngineHandle::request_probe`]): nothing is blocked on this `msgid`,
    /// so its `Response` is decoded and routed to `pump` as
    /// `Msg::HlProbeReply` instead of sent anywhere synchronous.
    HlProbe { generation: u64 },
    /// An async read of the two syntax groups the accent role resolves
    /// from (see [`EngineHandle::request_accent_probe`]): nothing is
    /// blocked on this `msgid`, so its `Response` is decoded and routed to
    /// `pump` as `Msg::AccentProbeReply`.
    AccentProbe { generation: u64 },
    /// An async read-side liveness probe (see
    /// [`EngineHandle::request_heartbeat`]): nothing is blocked on this
    /// `msgid` either, and its `Response` carries no value this connection
    /// cares about -- an acknowledgement is a "still answering" signal, not
    /// a reading -- so it is routed to `pump` as `Msg::HeartbeatReply`,
    /// tagged with `generation` so a reply arriving out of order cannot
    /// move a liveness verdict backwards.
    Heartbeat { generation: u64 },
    /// An async mapping registration (see
    /// [`EngineHandle::request_mappings`]): nothing is blocked on this
    /// `msgid` either, and its `Response` carries every key the chunk
    /// claimed, routed to `pump` as `Msg::MappingsClaimed`.
    MappingClaims,
    /// The takeover's own request (see [`EngineHandle::request_takeover`]):
    /// one reply carrying two answers, routed to `pump` as
    /// `Msg::StartupMessages` and then `Msg::MappingsClaimed`.
    ///
    /// Messages first, deliberately: they are the record of a launch that
    /// happened before this one, and the claim report is the first thing
    /// this session says about itself.
    Takeover,
    /// The arming of the `vim.notify` reading (see
    /// [`EngineHandle::read_notify_sink`]): a request rather than a notify
    /// only so that a chunk that fails to arm is heard. Its success reply
    /// carries nothing -- the readings arrive as `view_bridge`
    /// `notify_sink` notifications -- so only an error reply is routed, as
    /// `Msg::NotifySinkRead` answering "nvim's own echo".
    NotifySinkProbe,
    /// An async read of what this engine recovered while starting (see
    /// [`EngineHandle::probe_swap_recovery`]): nothing is blocked on this
    /// `msgid`, so its `Response` is decoded and routed to `pump` as
    /// `Msg::SwapRecovered`.
    ///
    /// Tagged with `generation` like every async reply beside it, and for the
    /// same reason: a restart hands the replacement engine's pump the sink
    /// the dead one wrote into, so a reading that already crossed into that
    /// sink can be folded after the cutover and speak for an engine that is
    /// gone. Draining a closed connection's waiters covers the reply that
    /// never arrives, not the one already in flight.
    SwapRecovery { generation: u64 },
    /// An async buffer-list enumeration for a picker's `Source::Buffers`
    /// (see [`EngineHandle::request_buffer_list`]): nothing is blocked on
    /// this `msgid`, so its `Response` is decoded and routed to `pump` as
    /// `Msg::PickerBuffers`, tagged with `generation` so a reply a later
    /// query has since superseded can be dropped by `update()` instead of
    /// clobbering it.
    BufferList { generation: u64 },
    /// The reply decodes into the window handle nvim opened for one of
    /// view's own surfaces and routes as `Msg::NativeWindowOpened`, tagged
    /// with `generation` and the surface it was opened for so a handle
    /// answering a call the user has already undone is dropped.
    NativeWindow {
        generation: u64,
        surface: view_core::native::geometry::NativeSurface,
    },
    /// The window nvim's cursor is in once a leave sent ahead of the
    /// request has run (see [`EngineHandle::confirm_window_leave`]), routed
    /// to `pump` as `Msg::WindowLeft` carrying `seq`, the number the
    /// request went out with.
    WindowLeft { seq: u64 },
    /// The `stdout_tty` claim (see [`EngineHandle::claim_stdout_tty`]),
    /// whose reply says the claim has run and is routed to `pump` as
    /// `Msg::StdoutTtyClaimed`.
    TtyClaim,
    /// A `RpcCall::LoadHidden` reply: the real buffer handle nvim holds
    /// `path` under, routed to the pump as `Msg::HiddenBufferLoaded` tagged
    /// with `generation` so a review superseded while its resolve was in
    /// flight drops the answer instead of binding a buffer onto the wrong
    /// proposal. `path` is echoed back (the reply itself carries no path)
    /// so the reader thread can record this call's increment against the
    /// same key [`EngineHandle::release_hidden`] will later decrement.
    LoadHidden { generation: u64, path: String },
    /// An async picker-preview lookup for a candidate path (see
    /// [`EngineHandle::request_preview`]): nothing is blocked on this
    /// `msgid`, so its `Response` is decoded and routed to `pump` as
    /// `Msg::PickerPreviewReply`, tagged with `generation` (dropped by
    /// `update()` if a later query has since superseded it) and `path`
    /// (echoed back since the reply itself carries no path -- the picker's
    /// selection may have moved on by the time this lands).
    Preview { generation: u64, path: String },
    /// An async read of a float view is absorbing (see
    /// [`EngineHandle::read_float_rows`]): nothing is blocked on this
    /// `msgid`, so its `Response` is decoded and routed to `pump` as
    /// `Msg::FloatRows`.
    ///
    /// Correlated on `win` rather than tagged with a generation, and echoed
    /// back because the reply carries no window of its own. The handle is
    /// the correlation the absorption is already keyed on and it is stable
    /// for exactly as long as one lasts, so a reply that outlives its
    /// absorption names a window `FloatAbsorption` no longer holds and is
    /// dropped there rather than here.
    FloatRows { win: u64 },
    /// An async file-tree rename (see [`EngineHandle::rename_file`]):
    /// nothing is blocked on this `msgid`, so its `Response` is decoded and
    /// routed to `pump` as `Msg::TreeRenameReply`, tagged with `generation`
    /// -- which names the rename request itself, not a scan or a git
    /// refresh, so `update()` does not compare it against the tree's own
    /// counters: a successful reply always triggers an unconditional
    /// rescan, and a refused one surfaces as a notice with the tree left
    /// exactly as it was.
    Rename { generation: u64 },
    /// An async tree-sidebar create-file prompt (see
    /// [`EngineHandle::request_create_prompt`]): nothing is blocked on this
    /// `msgid`, so its `Response` is decoded and routed to `pump` as
    /// `Msg::TreeCreatePromptReply`, tagged with `generation` so a reply for
    /// a prompt issued before the tree was closed and reopened is dropped by
    /// `update()` rather than creating a file nothing asked for anymore.
    CreatePrompt { generation: u64 },
    /// An async tree-sidebar rename prompt (see
    /// [`EngineHandle::request_rename_prompt`]): nothing is blocked on this
    /// `msgid`, so its `Response` is decoded and routed to `pump` as
    /// `Msg::TreeRenamePromptReply`, tagged with `generation` (the same
    /// stale-reply guard `CreatePrompt` carries) and `old_path` (echoed back
    /// since the reply itself carries only the typed name, and the rename
    /// this eventually issues needs to know what it is renaming from).
    RenamePrompt { generation: u64, old_path: String },
    /// An async tree-sidebar delete confirmation (see
    /// [`EngineHandle::request_delete_confirm`]): nothing is blocked on this
    /// `msgid`, so its `Response` is decoded and routed to `pump` as
    /// `Msg::TreeDeleteConfirmReply`, tagged with `generation` (the same
    /// stale-reply guard `CreatePrompt` carries) and `path` (echoed back
    /// since `vim.fn.confirm`'s reply carries only the chosen button index).
    DeleteConfirm { generation: u64, path: String },
    /// An agent's own file read or write (see
    /// [`EngineHandle::ai_fs_read`](crate::handle::EngineHandle::ai_fs_read)):
    /// nothing is blocked on this `msgid`, so its `Response` is decoded and
    /// routed to `pump` as `Msg::AiFsReadReply`/`Msg::AiFsWriteReply`.
    ///
    /// Correlated on `request_id` rather than tagged with a generation,
    /// unlike every async reply above it: an agent's request is never
    /// superseded by a later one the way a keystroke supersedes a query, so
    /// there is no stale answer to drop and every one of these is owed an
    /// answer back to the agent that asked. `write` is which of the two
    /// replies it decodes into -- one waiter for both because the two
    /// carry the same correlation and differ only in the shape they decode.
    AiFs { request_id: u64, write: bool },
    /// A `RpcCall::Checktime` probe or forced reload (see
    /// [`EngineHandle::checktime`](crate::handle::EngineHandle::checktime)):
    /// nothing is blocked on this `msgid`, so its `Response` is decoded and
    /// routed to `pump` as `Msg::CheckTimeReply`.
    ///
    /// Correlated on `request_id`, the same reason [`AiFs`](Self::AiFs) is:
    /// the watcher's detection this answers is never superseded by a later
    /// one the way a keystroke supersedes a query, and the conflict prompt
    /// it may raise must not silently vanish because a newer probe happened
    /// to land first. `paths` are echoed back the same way
    /// [`Preview`](Self::Preview) and [`LoadHidden`](Self::LoadHidden) carry
    /// their own: the chunk's reply is positional and carries no path of its
    /// own (see `nvim_api::decode_checktime_reply`'s own doc).
    ///
    Checktime(CheckTimeCall),
    /// An open of a chosen file or buffer, answered as `Msg::PickedOpened`.
    Opened { generation: u64 },
    /// A flush behind a branch's replay, answered as `Msg::ReplayFlushed`
    /// by the bridge event it schedules, or by an error reply.
    ReplayFlush { generation: u64 },
    /// Whether nvim is blocked on a prompt while flush `generation` waits,
    /// answered as `Msg::ReplayBlocking`.
    ReplayBlocking { generation: u64 },
    /// A grid's inner size request (see [`EngineHandle::try_resize_grid`]),
    /// whose error reply is routed to `pump` as `Msg::GridRequestRefused`
    /// with the size it asked for, so a refusal of a request since replaced
    /// can be told apart. A success reply routes nothing.
    GridRequest { grid: u64, width: u16, height: u16 },
}

/// The set of in-flight request waiters plus a `closed` flag, guarded by a
/// single lock so a reader or writer thread that discovers the connection
/// is gone can mark it closed and drain every waiter in one atomic step.
/// Without sharing the lock, a request could insert itself into the map
/// after the draining thread has already run, leaking a waiter that will
/// never be resolved (the original hang this type exists to close).
struct PendingState {
    waiters: HashMap<u32, Waiter>,
    /// Whether the reader thread has finished with the stream: every byte
    /// the peer wrote is decoded and every finding it carried is published.
    ///
    /// A flag of its own rather than the `closed` one below, because the
    /// two answer different questions and only this one answers the
    /// question [`EngineHandle::wait_until_settled`] is asked. `closed` is
    /// set by whichever thread discovers the connection is gone, and the
    /// writer is as often that thread as the reader: a write that lost its
    /// pipe sets it while the reader is still working through the bytes
    /// that say why the pipe went. A wait that ended there reported the
    /// reader settled when it had published nothing.
    reader_done: Arc<AtomicBool>,
    /// Shared with [`EngineHandle::is_closed`] rather than owned outright,
    /// so an observer that must not wait on this lock -- a paint loop
    /// asking whether the connection is still there is asking precisely
    /// because it may not be -- can read the flag without taking it. Every
    /// *write* still happens inside the critical section below, so the
    /// insert-versus-drain race the shared lock exists to close is
    /// unaffected; the lock-free read is only ever one observation stale,
    /// which costs the observer one more pass and nothing else.
    closed: Arc<AtomicBool>,
}

type Pending = Arc<Mutex<PendingState>>;

/// What one in-flight `RpcCall::Checktime` needs to decode its own reply.
///
/// `paths` are echoed back the same way `Waiter::Preview` and
/// `Waiter::LoadHidden` carry their own: the chunk's reply is positional
/// and carries no path of its own (see
/// `nvim_api::decode_checktime_reply`'s doc). `forced` records which kind
/// of call this answers, for the one case the reply itself cannot say: an
/// `error` reply carries no `results` array at all, and a forced reload
/// that never ran must degrade to "the discard did not happen" rather than
/// to a probe's silence.
#[derive(Debug)]
pub struct CheckTimeCall {
    pub request_id: u64,
    pub paths: Vec<std::path::PathBuf>,
    pub forced: bool,
}

/// An RPC client for the embedded Neovim process, with request correlation
/// and a flood-proof notification reader.
///
/// `EngineHandle` is cheap to clone (all state is `Arc`- or channel-backed)
/// and `Send`, so requests can be issued from several threads while another
/// thread owns the notification receiver. Cloning does not spawn new
/// threads; every clone shares the same reader/writer pair created by
/// `start`.
///
/// `start` spawns two internal threads:
/// - A reader thread that decodes incoming messages, correlates responses
///   to requests, forwards notifications to a receiver, and dispatches the
///   one nvim-to-client request the runtime understands
///   (`view_vim_enter`, routed to the runtime loop as
///   [`Msg::EngineRequest`] and answered
///   once the runtime replies). Every other incoming `Request` gets an
///   immediate `"method not supported"` error, since the msgpack-RPC
///   contract requires a reply of some kind or the peer's main loop blocks
///   forever waiting for one.
/// - A writer thread that owns the write half and serializes every
///   outgoing message (requests, the auto-replies above, and fire-and-forget
///   notifications) fed to it over an internal channel. Callers never touch
///   the pipe directly, so a write that blocks on a full OS pipe buffer
///   blocks only the writer thread, never the caller's timeout.
///
/// Both threads share one `closed` flag with the pending-waiters map (see
/// `PendingState`): whichever thread notices the connection is gone first
/// marks it closed and drains every waiter with
/// [`EngineError::Closed`] in the same critical
/// section that flips the flag, so a request racing the shutdown either
/// lands before the flag (and gets drained) or after it (and is rejected
/// before it ever touches the pipe).
///
/// A connection started via `start` routes notifications
/// through an unbounded channel, ensuring that a flood of notifications
/// (e.g., a large `redraw` burst) never blocks the delivery of pending
/// responses. A connection started via `start_pumped` routes `redraw`
/// notifications through the bounded, compacted `PumpShared` instead and
/// allocates no notification channel at all; the two routing modes are
/// mutually exclusive per connection.
pub struct EngineHandle {
    /// This connection's own msgpack-RPC channel id, as nvim's handshake
    /// reported it, or `0` before that answer is in.
    ///
    /// Carried here rather than passed in per call because it is a fact
    /// about the connection, not about any caller: the chunks that generate
    /// an `rpcnotify` right-hand side need to name the channel the notify
    /// must come back over, and a restart is a new connection whose id
    /// nothing outside this crate has to remember to re-hand over.
    ///
    /// `pub(crate)`, like [`Self::hidden_bufs`] and for the same reason:
    /// the methods that read it are the ones that generate Lua, and those
    /// live in [`crate::nvim_api`]'s own `impl EngineHandle` block rather
    /// than here, to keep this file's production line count under the
    /// crate's god-file ceiling.
    pub(crate) channel_id: u64,
    next_msgid: Arc<AtomicU32>,
    pending: Pending,
    closed: Arc<AtomicBool>,
    reader_done: Arc<AtomicBool>,
    leave: Arc<lifecycle::LeaveSlot>,
    /// Signalled when the reader thread finishes with the stream, and again
    /// by whichever thread publishes `closed`. What a caller resolving a
    /// stop waits on when it needs the reader's own findings (`leave`) and
    /// not merely the child's exit status.
    settled: Arc<Condvar>,
    outbox: Arc<crate::outbox::Outbox>,
    /// Each live-attached buffer's [`Msg::BufTextChanged`] generation and
    /// pending desync flag, keyed by the buffer's own unwrapped `Ext`
    /// handle. Populated by [`buf_attach`](Self::buf_attach) before the
    /// `nvim_buf_attach` notify is sent, and a `Closed` notify removes it
    /// again. Removed by [`buf_detach`](Self::buf_detach) and by the reader
    /// thread itself on an `nvim_buf_detach_event` nvim sent unasked, so a
    /// stray notification racing either kind of detach cannot resurrect an
    /// entry this connection no longer owes anyone.
    attached_bufs: Arc<Mutex<HashMap<u64, AttachedBuf>>>,
    /// Per buffer, the `nvim_buf_detach_event` confirmations still owed for
    /// detaches this connection sent. A confirmation can arrive after the
    /// buffer's next attach is recorded, and it answers the old attach, so
    /// the reader consumes one here and leaves the new entry live. Locked
    /// only while `attached_bufs` is held, so a detach and the reader see
    /// both maps change together.
    detaches_owed: Arc<Mutex<HashMap<u64, u32>>>,
    /// Every path this connection currently holds a hidden buffer open for,
    /// keyed by [`crate::nvim_api::canonical_hidden_key`] (the same
    /// resolution [`load_hidden`](Self::load_hidden)'s own Lua chunk applies
    /// to the buffer it names, computed independently on this side so the
    /// key is available before any reply arrives), with the in-flight holder
    /// count [`release_hidden`](Self::release_hidden) decrements. An entry
    /// is created the instant [`load_hidden`](Self::load_hidden) is called
    /// -- not once its reply lands -- with `buf: None` until the reader
    /// thread fills it in; see [`crate::hidden_buffers::HiddenHold`] for why
    /// that ordering is what keeps a fast release from orphaning its own
    /// load. `pub(crate)`, unlike this struct's other fields: the methods
    /// that take and release a hold live in `hidden_buffers.rs`'s own `impl
    /// EngineHandle` block (see that module's doc) rather than here, to keep
    /// this file's production line count under the crate's god-file
    /// ceiling.
    pub(crate) hidden_bufs: Arc<Mutex<HashMap<String, HiddenHold>>>,
}

/// One live-attached buffer's connection-side state: the generation
/// [`Msg::BufTextChanged`]/[`Msg::BufDetached`] stamp their events with, and
/// whether this connection knows a prior event for this buffer never
/// reached the sink (dropped at a full `try_send`) or failed to decode --
/// either way, the next event this buffer manages to deliver must carry
/// `desynced: true` rather than let the gap pass as an ordinary hunk (see
/// [`view_core::msg::Msg::BufTextChanged`]'s own doc for why "the next
/// event" cannot recompute a diff-shaped miss the way a coalescible one
/// could).
#[derive(Clone, Copy)]
struct AttachedBuf {
    generation: u64,
    desynced: bool,
}

impl Clone for EngineHandle {
    fn clone(&self) -> Self {
        Self {
            channel_id: self.channel_id,
            next_msgid: Arc::clone(&self.next_msgid),
            pending: Arc::clone(&self.pending),
            closed: Arc::clone(&self.closed),
            reader_done: Arc::clone(&self.reader_done),
            leave: Arc::clone(&self.leave),
            settled: Arc::clone(&self.settled),
            outbox: Arc::clone(&self.outbox),
            attached_bufs: Arc::clone(&self.attached_bufs),
            detaches_owed: Arc::clone(&self.detaches_owed),
            hidden_bufs: Arc::clone(&self.hidden_bufs),
        }
    }
}

impl EngineHandle {
    /// Starts a new engine handle, spawning reader and writer threads.
    ///
    /// # Arguments
    ///
    /// * `reader` - An unbuffered read source (typically one end of a pipe).
    ///   The handle wraps it in a `BufReader` internally.
    /// * `writer` - An unbuffered write sink (typically the other end of the
    ///   pipe pair). Owned entirely by the writer thread; nothing outside
    ///   that thread ever calls into it.
    ///
    /// # Returns
    ///
    /// A tuple of:
    /// - The `EngineHandle` for issuing requests.
    /// - An `mpsc::Receiver<EngineNotification>` for receiving notifications
    ///   from the engine. The receiver is unbounded to prevent the reader
    ///   thread from stalling under a notification flood.
    ///
    /// # Panics
    ///
    /// Never panics. Errors on the internal reader or writer thread (I/O,
    /// decode, a broken pipe) cause the affected thread to exit cleanly,
    /// marking the connection closed and sending `Closed` to any pending
    /// requests.
    ///
    /// # Notification receiver lifetime
    ///
    /// The reader thread sends notifications to the returned `Receiver`
    /// without buffering elsewhere. If the receiver is dropped, the next
    /// `notif_tx.send` fails and the reader thread exits its loop; after
    /// that, every in-flight and future [`request`](Self::request) call
    /// fails with [`EngineError::Closed`] instead of hanging, since nothing
    /// remains to read responses off the wire. Keep the receiver alive (or
    /// drain it) for the lifetime of the handle.
    ///
    /// The reader and writer threads spawned here are detached: `start`
    /// does not return join handles, and there is no shutdown signal beyond
    /// dropping the notification receiver or closing the underlying
    /// reader/writer. Orderly shutdown is the responsibility of the owning
    /// Engine type, which controls the lifetime of the pipe endpoints.
    ///
    /// Test-only: [`Engine::spawn`](crate::process::Engine::spawn) always
    /// uses the crate-private, pumped [`start_pumped`](Self::start_pumped)
    /// instead, so this unbounded-channel constructor has no production
    /// caller. Gated behind the `test-support` feature (which this crate's
    /// own `Cargo.toml` enables for itself during `cargo test` via a self
    /// dev-dependency) so it never ships in an ordinary build.
    #[cfg(any(test, feature = "test-support"))]
    pub fn start(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> (Self, mpsc::Receiver<EngineNotification>) {
        // unbounded so the reader thread can never stall a pending response
        // behind a redraw flood; the bounded, compacted path is `pump`,
        // used instead of this channel by `start_pumped`
        let (notif_tx, notif_rx) = mpsc::channel();
        let handle = Self::start_with_pipe(
            reader,
            writer,
            None,
            Some(notif_tx),
            #[cfg(any(unix, windows))]
            None,
        );
        (handle, notif_rx)
    }

    /// Same as `start`, but the reader thread also decodes
    /// every `redraw` notification and folds it into `pump`'s
    /// [`DamageBuffer`](crate::damage::DamageBuffer), and dispatches known
    /// engine-initiated requests (currently `view_vim_enter`) as
    /// `Msg::EngineRequest` through `pump` instead of auto-erroring them.
    /// A pumped connection routes every `redraw` notification through `pump`
    /// exclusively: no unbounded notification channel is allocated for it at
    /// all, since nothing consumes one.
    ///
    /// Crate-private: only [`Engine::spawn`](crate::process::Engine::spawn)
    /// needs the pump wired up. Direct `EngineHandle` construction (tests,
    /// or any future caller with no damage/runtime loop) uses plain
    /// `start` and keeps the as-built auto-error-every-request
    /// behavior, since there is nowhere to route a dispatched request
    /// without a pump.
    /// [`start_pumped`](Self::start_pumped) for a writer whose pipe this
    /// platform can ask about writability, enabling the outbox's inline
    /// fast path (see [`crate::outbox`]). `pipe` must be a handle on the
    /// same pipe `writer` writes to, or the fast path would consult one
    /// pipe's readiness before writing to another.
    pub(crate) fn start_pumped(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        pump: Arc<PumpShared>,
        #[cfg(any(unix, windows))] pipe: Option<crate::outbox::PipeHandle>,
    ) -> Self {
        Self::start_with_pipe(
            reader,
            writer,
            Some(pump),
            None,
            #[cfg(any(unix, windows))]
            pipe,
        )
    }

    fn start_with_pipe(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        pump: Option<Arc<PumpShared>>,
        notif_tx: Option<mpsc::Sender<EngineNotification>>,
        #[cfg(any(unix, windows))] pipe: Option<crate::outbox::PipeHandle>,
    ) -> Self {
        let closed = Arc::new(AtomicBool::new(false));
        let reader_done = Arc::new(AtomicBool::new(false));
        let leave = Arc::new(lifecycle::LeaveSlot::default());
        let settled = Arc::new(Condvar::new());
        let attached_bufs: Arc<Mutex<HashMap<u64, AttachedBuf>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let detaches_owed: Arc<Mutex<HashMap<u64, u32>>> = Arc::new(Mutex::new(HashMap::new()));
        let hidden_bufs: Arc<Mutex<HashMap<String, HiddenHold>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending: Pending = Arc::new(Mutex::new(PendingState {
            waiters: HashMap::new(),
            reader_done: Arc::clone(&reader_done),
            closed: Arc::clone(&closed),
        }));
        let (write_tx, write_rx) = mpsc::channel::<Vec<u8>>();
        let outbox = Arc::new(crate::outbox::Outbox::new(
            Box::new(writer),
            write_tx,
            #[cfg(any(unix, windows))]
            pipe,
        ));

        let writer_end = WriterEnd(Arc::clone(&pending), Arc::clone(&settled));
        // weak, since the outbox holds this queue's sender: a strong one
        // would keep the queue open, and with it this thread and the pipe,
        // after every handle is gone
        let writer_outbox = Arc::downgrade(&outbox);
        let _ = view_proc::spawn_thread("view-rpc-writer", move || {
            let _end = writer_end;
            // dropped ahead of `_end`, so a send that follows a reported
            // close finds the queue gone and fails
            let write_rx = write_rx;
            while let Ok(bytes) = write_rx.recv() {
                let Some(outbox) = writer_outbox.upgrade() else {
                    break;
                };
                if !outbox.write_from_thread(&bytes) {
                    crate::diagnose(|| "closed by the writer: the pipe is gone".to_string());
                    break;
                }
            }
        });

        let reader_pending = Arc::clone(&pending);
        let reader_outbox = Arc::clone(&outbox);
        let reader_attached_bufs = Arc::clone(&attached_bufs);
        let reader_detaches_owed = Arc::clone(&detaches_owed);
        let reader_hidden_bufs = Arc::clone(&hidden_bufs);
        let mut reader_end = ReaderEnd {
            pending: Arc::clone(&pending),
            settled: Arc::clone(&settled),
            done: Arc::clone(&reader_done),
            pump: pump.clone(),
            reason: Some("this session stopped hearing from the editor".to_string()),
        };
        let reader_pump = pump;
        let reader_leave = Arc::clone(&leave);
        let _ = view_proc::spawn_thread("view-rpc-reader", move || {
            let mut r = std::io::BufReader::new(reader);
            let mut fatal_reason: Option<String> = None;
            let mut failures = failures::FailureLog::default();
            'read: while let Ok(value) = rmpv::decode::read_value(&mut r) {
                match RpcMessage::from_value(value) {
                    Ok(RpcMessage::Response {
                        msgid,
                        error,
                        result,
                    }) => {
                        let waiter = {
                            let mut p = reader_pending
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            p.waiters.remove(&msgid)
                        };
                        if failures.starts_a_run(waiter.as_ref(), &error) {
                            crate::diagnose(|| {
                                format!("async request failed: {waiter:?}: {error}")
                            });
                        }
                        reply::resolve(
                            waiter,
                            error,
                            result,
                            &reader_pump,
                            &reader_hidden_bufs,
                            &reader_outbox,
                        );
                    }
                    Ok(RpcMessage::Notification { method, params }) => {
                        if method == "redraw" {
                            if let Some(leave) = lifecycle::scan_lifecycle(&params) {
                                reader_leave.record(leave);
                            }
                        }
                        if let Some(pump) = &reader_pump {
                            // a pumped connection routes exclusively through
                            // `pump`: nothing else consumes this connection's
                            // notifications, so a method outside this closed
                            // vocabulary is simply dropped rather than routed
                            // anywhere
                            if method == "redraw" {
                                let events = decode_redraw(&params);
                                #[cfg(all(unix, feature = "bench-taps"))]
                                crate::tap::tap_redraw_parsed();
                                crate::redraw_log::batch(&events);
                                pump.fold_redraw(events);
                            } else if method == "view_invoke" {
                                // best-effort, unlike `view_vim_enter`
                                // below: nvim is not blocked on this one, so
                                // a runtime channel that refuses it costs
                                // the user one keypress, exactly as a
                                // dropped key would, and is not worth
                                // tearing the connection down for
                                if let Some((feature, verb)) = decode_feature_invoke(&params) {
                                    pump.route_invocation(feature, verb);
                                }
                            } else if method == "view_bridge" {
                                // into the redraw stream: nvim writes the
                                // reading ahead of the batch that repaints
                                // the scheme, and that stream is what keeps
                                // it inside the batch's flush
                                let reading = decode_scheme_reading(&params);
                                let folded = reading.is_some();
                                if let Some(reading) = reading {
                                    pump.fold_redraw([reading]);
                                }
                                match decode_bridge_event(&params) {
                                    Some(msg) => pump.route_bridge(msg),
                                    // the launch reading is consumed whole
                                    // by the fold above
                                    None if folded => {}
                                    // one line for the whole vocabulary,
                                    // not one per event: what a triage read
                                    // needs is which event arrived in a
                                    // shape this decoder refused, and the
                                    // name and the argument count are what
                                    // tell a chunk sending the wrong
                                    // payload from one nothing consumes yet
                                    None => crate::diagnose(|| {
                                        let event = params
                                            .first()
                                            .and_then(rmpv::Value::as_str)
                                            .unwrap_or("?");
                                        format!(
                                            "bridge event not decoded: {event}                                              args={}",
                                            params.len()
                                        )
                                    }),
                                }
                            } else if method == "nvim_buf_lines_event"
                                || method == "nvim_buf_changedtick_event"
                            {
                                // nvim is never blocked on this notification
                                // -- unlike `view_vim_enter` -- so a dropped
                                // `try_send` here never wedges anything. It
                                // is NOT recoverable from "the buffer's next
                                // event" the way that phrase might suggest,
                                // though: `nvim_buf_lines_event` is a diff
                                // against a specific prior state, not a
                                // resend of anything droppable-and-reissuable,
                                // so a burst that outruns the sink (an undo
                                // of one large edit -- live capture
                                // `docs/nvim-buf-attach-wire-capture.md` #8
                                // shows a single `:%s` across 200 lines
                                // produces ONE event, but undoing it produces
                                // 200 single-line events -- not `:s` itself,
                                // which never bursts) genuinely loses that
                                // content. What keeps
                                // this from silently corrupting the
                                // hunk-rebase state machine's own state is
                                // `decode_buf_lines_event`'s desync marking
                                // plus the drop-detection below: a dropped
                                // send marks `buf` desynced the same way a
                                // decode failure does, so the next delivered
                                // event for `buf` carries `desynced: true`
                                // and obligates a full resync instead of a
                                // fold.
                                let decoded = if method == "nvim_buf_lines_event" {
                                    decode_buf_lines_event(&params, &reader_attached_bufs)
                                } else {
                                    decode_buf_changedtick_event(&params, &reader_attached_bufs)
                                };
                                if let Some(msg) = decoded {
                                    let buf = if let Msg::BufTextChanged { buf, .. } = &msg {
                                        Some(buf.0)
                                    } else {
                                        None
                                    };
                                    if pump.route_msg(msg).is_err() {
                                        if let Some(buf) = buf {
                                            if let Ok(mut attached) = reader_attached_bufs.lock() {
                                                if let Some(entry) = attached.get_mut(&buf) {
                                                    entry.desynced = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if method == "nvim_buf_detach_event" {
                                // A confirmation of a detach this connection
                                // sent answers the attach `buf_detach`
                                // already removed, and the entry it would
                                // find may be the next attach's. So it
                                // consumes one owed confirmation and
                                // reports nothing: the caller of
                                // `buf_detach` already knows. With none
                                // owed, nvim detached on its own (a
                                // wipeout, a reload, `:help
                                // api-buffer-updates`), and the entry is
                                // removed and reported.
                                if let Some(buf) =
                                    params.first().and_then(crate::ui_events::decode_ext_handle)
                                {
                                    let removed = reader_attached_bufs.lock().ok().and_then(
                                        |mut attached| {
                                            let mut owed = reader_detaches_owed.lock().ok()?;
                                            match owed.get_mut(&buf) {
                                                Some(count) if *count > 1 => {
                                                    *count -= 1;
                                                    None
                                                }
                                                Some(_) => {
                                                    owed.remove(&buf);
                                                    None
                                                }
                                                None => attached.remove(&buf),
                                            }
                                        },
                                    );
                                    if let Some(entry) = removed {
                                        // must-deliver, unlike the
                                        // best-effort `route_msg` calls
                                        // above: the map entry above is
                                        // already gone, so a `try_send`
                                        // this loses has no "next event for
                                        // this buffer" to carry a retry --
                                        // `route_buf_detached` queues a
                                        // refused send instead of dropping
                                        // it, retried at the head of every
                                        // subsequent routing attempt (see
                                        // its own doc comment)
                                        pump.route_buf_detached(Msg::BufDetached {
                                            buf: view_core::msg::BufferHandle(buf),
                                            generation: entry.generation,
                                        });
                                    }
                                }
                            }
                        } else if let Some(tx) = &notif_tx {
                            if tx.send(EngineNotification { method, params }).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(RpcMessage::Request {
                        msgid,
                        method,
                        params,
                    }) => {
                        if method == "view_leaving" {
                            // recorded and answered here, on the reader
                            // thread, rather than routed: nothing acts on it
                            // while the engine is still up, and by the time
                            // anything asks, the connection is gone and the
                            // loop needs the answer synchronously. Answering
                            // from this thread is also what keeps nvim's exit
                            // off the runtime channel entirely -- a loop that
                            // is wedged, or gone, must not be able to hold an
                            // exiting editor inside `VimLeavePre`.
                            let code = params
                                .first()
                                .and_then(Value::as_i64)
                                .and_then(|code| i32::try_from(code).ok());
                            let restart = params.get(1).and_then(Value::as_str) == Some("restart");
                            reader_leave.record_quit(code, restart);
                            crate::diagnose(|| "announced: nvim is leaving".to_string());
                            let resp = RpcMessage::Response {
                                msgid,
                                error: Value::Nil,
                                result: Value::Nil,
                            };
                            // a reply that fails to encode is dropped, and
                            // nvim then waits inside `VimLeavePre` until view
                            // ends the connection, whose teardown kills an
                            // editor still running at its bound -- bounded,
                            // never wedged
                            if let Ok(bytes) = encode_message(&resp) {
                                let _ = reader_outbox.send(bytes);
                            }
                            continue 'read;
                        }
                        let token = ReplyToken {
                            msgid: u64::from(msgid),
                        };
                        let routed = if method == "view_vim_enter" {
                            Some(Msg::EngineRequest(EngineRequest::VimEnter {
                                token,
                                leader: decode_leader(&params),
                            }))
                        } else if method == "view_clipboard_get" {
                            decode_clipboard_get(token, &params)
                        } else if method == "view_clipboard_set" {
                            decode_clipboard_set(token, &params)
                        } else {
                            None
                        };
                        if let Some(msg) = routed {
                            if let Some(pump) = &reader_pump {
                                if pump.route_msg(msg).is_err() {
                                    // the runtime loop is gone or wedged
                                    // behind a full channel: no compaction
                                    // can recover a dropped request, and
                                    // leaving it unanswered hangs nvim's
                                    // blocking rpcrequest forever, so stop
                                    // reading rather than keep queuing work
                                    // nothing will ever consume. Carried out
                                    // via Msg::EngineStopped's payload rather
                                    // than a direct stderr write here: this
                                    // thread runs headless behind the
                                    // terminal's raw-mode alternate screen,
                                    // where a write would be invisible or
                                    // corrupt the screen; the caller reports
                                    // it once the terminal is restored.
                                    fatal_reason = Some(format!(
                                        "this session stopped reading the \
                                         editor's requests at `{method}`"
                                    ));
                                    break 'read;
                                }
                                continue 'read;
                            }
                        }
                        // msgpack-RPC obliges a reply to every Request, or
                        // the peer's main loop blocks forever waiting for
                        // one; unknown methods (or no pump attached to
                        // dispatch a known one to) answer with a typed error
                        let resp = RpcMessage::Response {
                            msgid,
                            error: Value::from("method not supported"),
                            result: Value::Nil,
                        };
                        if let Ok(bytes) = encode_message(&resp) {
                            let _ = reader_outbox.send(bytes);
                        }
                    }
                    Err(_) => {
                        // malformed message shape: not fatal on its own: a
                        // future well-formed message can still arrive on
                        // the same connection
                    }
                }
            }
            reader_end.reason = fatal_reason;
            drop(reader_end);
        });
        Self {
            channel_id: 0,
            next_msgid: Arc::new(AtomicU32::new(1)),
            pending,
            closed,
            reader_done,
            leave,
            settled,
            outbox,
            attached_bufs,
            detaches_owed,
            hidden_bufs,
        }
    }

    /// Blocks until this connection has published everything it found, or
    /// `timeout` elapses; `true` when it settled.
    ///
    /// Only the paths that resolve a stop need it, and they need it for one
    /// reason: [`leave`](Self::leave) is a *finding*, not
    /// a status. A stop discovered through the reader's own terminal message
    /// already carries the ordering for free (same thread, message after
    /// finding). A stop discovered because a *write* failed does not -- the
    /// writer can lose its pipe while the reader is still draining the
    /// bytes that say why -- and reading the finding then would call an
    /// engine that announced its exit a death and respawn it.
    ///
    /// What it waits on is the reader thread's own finish, never
    /// [`is_closed`](Self::is_closed): the closed flag is set by whichever
    /// thread discovers the connection is gone, and on a failed write that
    /// thread is the writer. Resting the wait on it answered the one caller
    /// this exists for with the evidence of the other side of the
    /// connection, and the wait returned before the reader had decoded
    /// anything -- which is the exact reading the doc above says it must
    /// not give.
    ///
    /// Bounded rather than unbounded: the caller reaches here having already
    /// reaped the child, so the reader is at EOF and its remaining work is a
    /// drain, but a loop that could block forever on a thread that never
    /// wakes is not a trade a paint loop can make.
    pub fn wait_until_settled(&self, timeout: std::time::Duration) -> bool {
        if self.reader_done.load(Ordering::Acquire) {
            return true;
        }
        let guard = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let (_guard, outcome) = self
            .settled
            .wait_timeout_while(guard, timeout, |p| !p.reader_done.load(Ordering::Acquire))
            .unwrap_or_else(PoisonError::into_inner);
        !outcome.timed_out()
    }

    /// Why the engine left this connection, as it announced it
    /// ([`EngineLeave`] states the precedence when several arrive).
    ///
    /// A quit is nvim's own `VimLeavePre`, relayed by the `view_bridge`
    /// group ([`register_bridge`](Self::register_bridge)) as a blocking
    /// request this thread answers itself. `restart`, `connect` and
    /// `error_exit` are read out of the raw `redraw` stream before it is
    /// decoded. A `restart` stands only once the quit after it carries
    /// `v:exitreason` `restart`: nvim sends the event ahead of a quit it
    /// can still refuse.
    ///
    /// The platform-neutral evidence that a stop was intentional. An exit
    /// status cannot supply it: a signal death is only *reported* as one on
    /// Unix (`ExitStatusExt`), and even there an engine that exited `1`
    /// because its own Lua config threw is indistinguishable by status from
    /// a user who typed `:cq 1`. What is not ambiguous is nvim saying so
    /// itself, which it does on every ordinary exit path -- `:q`, `:qa`,
    /// `:cq`, `:wq` -- and cannot do when it is killed.
    ///
    /// Ordered before the stop it qualifies, by construction: the reader
    /// thread records this while decoding, and the same thread is the one
    /// that later routes `Msg::EngineStopped` when the stream ends. A loop
    /// that has the stop in hand therefore has this answer too.
    ///
    /// The quit is delivered as a request because a notification is queued
    /// into nvim's event loop and lost if the process exits before the loop
    /// writes it, which on Windows happens often enough to read roughly one
    /// deliberate quit in three as a crash. A request holds nvim inside
    /// `VimLeavePre` until the reply lands.
    #[must_use]
    pub fn leave(&self) -> EngineLeave {
        self.leave.leave()
    }

    /// Whether the connection has been marked closed: its peer is gone and
    /// every request from here on fails with
    /// [`EngineError::Closed`] rather than waiting for a reply.
    ///
    /// One atomic load, taking no lock, so a paint loop can afford to ask
    /// on every pass -- and must be able to, since the answer it wants most
    /// is the one a lock-taking version could not give: the connection's
    /// own lock is held by whichever thread is discovering the loss.
    /// Correspondingly one observation stale at worst, never wrong in the
    /// other direction: the flag is set inside the same critical section
    /// that fails every waiter, once the last of them is already out of the
    /// pending map and before any of them is told, and this load acquires
    /// what that store released. So `true` here means no request is still
    /// waiting on a reply that can never arrive, and a caller handed
    /// [`EngineError::Closed`] can never read `false` here afterwards.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Sends a synchronous RPC request to the engine and waits for the response.
    ///
    /// # Arguments
    ///
    /// * `method` - The name of the RPC method to invoke (e.g.,
    ///   `"nvim_get_api_info"`).
    /// * `params` - Positional arguments for the method.
    ///
    /// # Returns
    ///
    /// - `Ok(Value)` with the engine's result (when `error` is nil).
    /// - `Err(EngineError::Remote(error_value))` when the engine returns a
    ///   non-nil error.
    /// - `Err(EngineError::Io(_))` on write errors.
    /// - `Err(EngineError::Closed)` if the engine connection closes before
    ///   the response arrives, including if it was already closed before
    ///   this call started.
    ///
    /// This function blocks until the response is received. A response is
    /// never starved by a flood of notifications on the same connection.
    ///
    /// # msgid wraparound
    ///
    /// The correlation id is a `u32` allocated via a monotonically
    /// increasing counter and wraps at `u32::MAX`. Wraparound is not
    /// guarded against: it takes over four billion requests to occur, which
    /// is acceptable for an interactive editor session and not worth the
    /// extra bookkeeping to prevent.
    pub fn request(&self, method: &str, params: Vec<Value>) -> Result<Value, EngineError> {
        let (_msgid, rx) = self.send_request(method, params)?;
        rx.recv().map_err(|_| EngineError::Closed)?
    }

    /// Sends a synchronous RPC request and waits for the response, but gives
    /// up after `timeout` instead of blocking forever.
    ///
    /// # Arguments
    ///
    /// * `method`, `params` - Same as [`request`](Self::request).
    /// * `timeout` - Maximum time to wait for the response. Bounds the
    ///   entire call, including the time spent writing the request: the
    ///   write happens on a dedicated writer thread fed by a channel, so
    ///   this call never blocks inside a `write()` syscall itself, even
    ///   against a peer that never reads its end of the pipe.
    ///
    /// # Returns
    ///
    /// Same as [`request`](Self::request), plus:
    /// - `Err(EngineError::Timeout { method, timeout })` if no response
    ///   arrives within `timeout`. The pending waiter is removed before
    ///   returning, so a late response from the engine (if one ever arrives)
    ///   is silently dropped by the reader thread rather than leaking the
    ///   waiter for the handle's lifetime.
    ///
    /// A `Timeout` does not mean the request was never sent: the encoded
    /// bytes stay queued for the writer thread, so a peer that stops
    /// reading and later recovers may still receive and execute the call
    /// arbitrarily late. Do not retry side-effectful methods on `Timeout`
    /// assuming the first attempt never happened.
    ///
    /// Use this instead of [`request`](Self::request) for any call where an
    /// unresponsive engine must not hang the caller, e.g. the
    /// `nvim_get_api_info` handshake during [`Engine::spawn`](crate::process::Engine::spawn).
    pub fn request_timeout(
        &self,
        method: &str,
        params: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        let (msgid, rx) = self.send_request(method, params)?;
        self.await_reply(msgid, &rx, method, timeout)
    }

    /// Sends both requests before waiting for either reply, so the pair
    /// costs one round trip, and waits for both within `timeout` in all,
    /// as [`request_timeout`](Self::request_timeout) waits for one.
    /// `check_first` reads the first reply before the second is waited
    /// for, so a first reply the caller refuses fails at once.
    ///
    /// # Errors
    ///
    /// The first error either request meets, as
    /// [`request_timeout`](Self::request_timeout) reports it, or the error
    /// `check_first` returns. Either failure on the first removes the
    /// second's waiter with its own.
    #[cfg(unix)]
    pub(crate) fn request_pair_timeout<T>(
        &self,
        (first, first_params): (&str, Vec<Value>),
        (second, second_params): (&str, Vec<Value>),
        timeout: Duration,
        check_first: impl FnOnce(Value) -> Result<T, EngineError>,
    ) -> Result<(T, Value), EngineError> {
        let deadline = std::time::Instant::now() + timeout;
        let (first_id, first_rx) = self.send_request(first, first_params)?;
        let (second_id, second_rx) = self.send_request(second, second_params)?;
        let checked = self
            .await_reply(first_id, &first_rx, first, timeout)
            .and_then(check_first);
        if checked.is_err() {
            self.forget_waiters(&[second_id]);
        }
        let checked = checked?;
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let second_reply = self.await_reply(second_id, &second_rx, second, left)?;
        Ok((checked, second_reply))
    }

    /// Waits up to `timeout` for the reply `rx` carries to the request
    /// `msgid`, removing its waiter when none arrives in time.
    fn await_reply(
        &self,
        msgid: u32,
        rx: &mpsc::Receiver<Result<Value, EngineError>>,
        method: &str,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        match rx.recv_timeout(timeout) {
            Ok(outcome) => outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // the reader thread may still resolve this msgid later; removing
                // the waiter now means that late response is dropped instead of
                // leaking the waiter for the handle's lifetime
                self.forget_waiters(&[msgid]);
                Err(EngineError::Timeout {
                    method: method.to_owned(),
                    timeout,
                })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(EngineError::Closed),
        }
    }

    fn forget_waiters(&self, msgids: &[u32]) {
        let mut p = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        for msgid in msgids {
            p.waiters.remove(msgid);
        }
    }

    /// How many messages the writer thread still owes the peer, paired with
    /// how many it has delivered since the connection opened.
    ///
    /// A reading, not a verdict: a queue is only alarming if it stops
    /// draining, which takes a second reading to establish (see
    /// [`OutboxStallWatch`](crate::stall::OutboxStallWatch), which is what
    /// callers should reach for). Lock-free and non-blocking on both loads,
    /// so it answers while the writer is parked inside a write that cannot
    /// finish.
    #[must_use]
    pub fn write_progress(&self) -> (usize, u64) {
        self.outbox.write_progress()
    }

    /// Sends a fire-and-forget notification: encodes and enqueues it on the
    /// writer thread's channel, same as a request, but returns as soon as
    /// it is queued rather than waiting for any reply (notifications have
    /// none). Used for calls where the caller does not need to observe the
    /// result, such as the `qa!` sent during [`Engine`](crate::process::Engine) shutdown.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` only if the writer thread itself has
    /// exited, and any error from encoding the message. It can still
    /// succeed after the reader thread has died (requests already fail with
    /// `Closed` at that point) as long as the writer is alive: shutdown
    /// relies on exactly that window to deliver its final `qa!`.
    pub fn notify(&self, method: &str, params: Vec<Value>) -> Result<(), EngineError> {
        let msg = RpcMessage::Notification {
            method: method.to_owned(),
            params,
        };
        let bytes = encode_message(&msg)?;
        #[cfg(all(unix, feature = "bench-taps"))]
        crate::tap::tap(crate::tap::TAG_RPC_HANDOFF);
        if self.outbox.send(bytes) {
            Ok(())
        } else {
            Err(EngineError::Closed)
        }
    }

    /// Records `buf`'s attach generation for the reader thread to stamp onto
    /// the `Msg::BufTextChanged` it decodes from `nvim_buf_lines_event` and
    /// `nvim_buf_changedtick_event` (see [`decode_buf_lines_event`] and
    /// [`decode_buf_changedtick_event`]). Called from
    /// [`buf_attach_then`](Self::buf_attach_then) before the
    /// `nvim_buf_attach` notify is sent, so the attach's announcement finds
    /// the entry however soon nvim answers. A notify that fails
    /// (`EngineError::Closed`) removes the entry again.
    pub(crate) fn note_buf_attach(&self, buf: u64, generation: u64) {
        if let Ok(mut attached) = self.attached_bufs.lock() {
            attached.insert(
                buf,
                AttachedBuf {
                    generation,
                    desynced: false,
                },
            );
        }
    }

    /// Test-only re-arm of the local attach-generation entry, with no
    /// `nvim_buf_attach` notify sent. A wire-level detach test uses this to
    /// hold the local decode gate open across a real `buf_detach` call: if
    /// nvim's own subscription secretly survived the detach (the exact
    /// shape a dropped `nvim_buf_detach` notify would leave behind), a
    /// still-live wire event decodes and reaches the consumer despite the
    /// gate being armed for an unrelated generation; only a connection nvim
    /// genuinely stopped sending on stays silent. Gated behind the
    /// `test-support` feature, same as [`EngineHandle::start`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn note_buf_attach_for_test(&self, buf: u64, generation: u64) {
        self.note_buf_attach(buf, generation);
    }

    /// Removes `buf`'s attach generation, called from
    /// [`crate::handle::EngineHandle::buf_detach`] before the
    /// `nvim_buf_detach` notify is sent, so an event already in flight for
    /// the old attach finds no generation to stamp.
    ///
    /// A removed entry means nvim holds a subscription and will confirm the
    /// detach, so one confirmation is counted as owed for the reader to
    /// consume. nvim confirms nothing for a buffer it holds no subscription
    /// for (`buf_updates_unregister` returns early), so a detach that finds
    /// no entry owes nothing.
    pub(crate) fn note_buf_detach(&self, buf: u64) {
        if let Ok(mut attached) = self.attached_bufs.lock() {
            if attached.remove(&buf).is_some() {
                if let Ok(mut owed) = self.detaches_owed.lock() {
                    *owed.entry(buf).or_insert(0) += 1;
                }
            }
        }
    }

    /// Removes the entry an attach whose notify was never sent recorded.
    /// nvim heard of neither the attach nor a detach, so nothing is owed.
    pub(crate) fn forget_buf_attach(&self, buf: u64) {
        if let Ok(mut attached) = self.attached_bufs.lock() {
            attached.remove(&buf);
        }
    }

    /// Answers a request the engine is blocked on: encodes `[1, msgid, nil,
    /// value]` and enqueues it on the writer thread's channel, same as
    /// [`notify`](Self::notify). Never blocks the caller; the actual write
    /// happens on the writer thread.
    ///
    /// `token` identifies which pending request this answers (see
    /// [`Msg::EngineRequest`]): it
    /// carries the msgid the reader thread captured when it dispatched the
    /// request instead of auto-erroring it. nvim's `rpcrequest` blocks the
    /// engine's main loop until this reply arrives, so a request routed to
    /// `update()` as `Msg::EngineRequest` must always produce exactly one
    /// `reply` call.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Rpc` if `token.msgid` does not fit in the
    /// wire's `u32` msgid (unreachable in practice: every `ReplyToken` this
    /// crate constructs is built from a msgid the reader thread already
    /// decoded as `u32`). Returns `EngineError::Closed` if the writer
    /// thread has already exited.
    pub fn reply(&self, token: ReplyToken, value: ReplyValue) -> Result<(), EngineError> {
        let msgid = u32::try_from(token.msgid)
            .map_err(|_| RpcError::Malformed("reply token exceeds u32 msgid range".into()))?;
        let msg = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: reply_value_to_wire(&value),
        };
        let bytes = encode_message(&msg)?;
        if self.outbox.send(bytes) {
            Ok(())
        } else {
            Err(EngineError::Closed)
        }
    }

    /// Allocates a msgid, registers the pending waiter, and enqueues the
    /// encoded request on the writer thread's channel. Shared by
    /// [`request`](Self::request) and
    /// [`request_timeout`](Self::request_timeout), which differ only in how
    /// they wait on the returned receiver.
    fn send_request(
        &self,
        method: &str,
        params: Vec<Value>,
    ) -> Result<(u32, mpsc::Receiver<Result<Value, EngineError>>), EngineError> {
        let msgid = self.next_msgid.fetch_add(1, Ordering::Relaxed);
        let msg = RpcMessage::Request {
            msgid,
            method: method.to_owned(),
            params,
        };
        // encode before registering the waiter: an encode error must not
        // leave a map entry behind that only close_and_drain could reclaim
        let bytes = encode_message(&msg)?;
        let (tx, rx) = mpsc::channel();
        {
            let mut p = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if p.closed.load(Ordering::Relaxed) {
                return Err(EngineError::Closed);
            }
            p.waiters.insert(msgid, Waiter::Reply(tx));
        }
        if !self.outbox.send(bytes) {
            // the writer thread is gone, so nothing will ever write this
            // request or fail it on this call's behalf; undo the insert here
            let mut p = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            p.waiters.remove(&msgid);
            return Err(EngineError::Closed);
        }
        Ok((msgid, rx))
    }

    /// Issues `method`/`params` as a request, but registers no synchronous
    /// waiter and returns as soon as it is queued for the writer thread --
    /// the async counterpart to `send_request`, used
    /// where the caller must never block on a reply (the paint loop). The
    /// eventual `Response` is decoded and routed to the connection's pump as
    /// `Msg::HlProbeReply` (see `Waiter::HlProbe`), tagged with
    /// `generation` so a stale reply can be dropped by `update()` rather
    /// than clobbering a newer probe's result. Only meaningful on a pumped
    /// connection ([`Engine::spawn`](crate::process::Engine::spawn)'s only
    /// production connection kind); on a bare `EngineHandle::start`
    /// connection (test-only), the reply is decoded but has nowhere to
    /// route, so it is silently dropped once it arrives.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_probe(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::HlProbe { generation })
    }

    /// Issues `method`/`params` as an async probe whose reply is routed to
    /// the pump as `Msg::AccentProbeReply` (see `Waiter::AccentProbe`).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn request_accent_probe(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::AccentProbe { generation })
    }

    /// Issues `nvim_get_mode` as a fire-and-forget liveness probe tagged
    /// with `generation`, whose acknowledgement is routed to the
    /// connection's pump as `Msg::HeartbeatReply` (see
    /// `Waiter::Heartbeat`). Async on the same terms as
    /// [`request_probe`](Self::request_probe).
    ///
    /// `nvim_get_mode` rather than any other method because the pinned
    /// engine answers it on receipt even while its main loop is blocked
    /// waiting for a key (see [`get_mode`](Self::get_mode)), so the states
    /// in which an engine is deliberately waiting read as answering rather
    /// than as silence.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the probe is never written in
    /// either case.
    pub fn request_heartbeat(&self, generation: u64) -> Result<(), EngineError> {
        self.request_async("nvim_get_mode", vec![], Waiter::Heartbeat { generation })
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into every claimed key and routed to the connection's pump as
    /// `Msg::MappingsClaimed` (see `Waiter::MappingClaims`). Async on the
    /// same terms as [`request_probe`](Self::request_probe): the caller is
    /// the runtime loop, which must never block on a reply.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_mappings(&self, method: &str, params: Vec<Value>) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::MappingClaims)
    }

    /// Issues `method`/`params` as the takeover's one request, whose
    /// `Response` is decoded into `Msg::StartupMessages` and
    /// `Msg::MappingsClaimed` (see `Waiter::Takeover`). Async on the same
    /// terms as [`request_probe`](Self::request_probe).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_takeover(&self, method: &str, params: Vec<Value>) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::Takeover)
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded into
    /// a swap-recovery reading and routed to the connection's pump as
    /// `Msg::SwapRecovered`, tagged with `generation` (see
    /// `Waiter::SwapRecovery`). Async on the same terms as
    /// [`request_probe`](Self::request_probe).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_swap_recovery(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::SwapRecovery { generation })
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into a window handle and routed to the connection's pump as
    /// `Msg::NativeWindowOpened`, or as `Msg::NativeWindowOpenFailed` when
    /// the reply carries an error or decodes to no handle (see
    /// `Waiter::NativeWindow`) -- either answer has to reach `update` so
    /// `SurfaceState::pending_open` clears; a call this crate ever dropped
    /// silently on the error branch would leave that surface refusing
    /// every later open request. Async on the same terms as
    /// [`request_buffer_list`](Self::request_buffer_list): the key that
    /// opens a surface is dispatched from the runtime loop, which must
    /// never block on a reply.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_native_window(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
        surface: view_core::native::geometry::NativeSurface,
    ) -> Result<(), EngineError> {
        self.request_async(
            method,
            params,
            Waiter::NativeWindow {
                generation,
                surface,
            },
        )
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into a buffer handle and routed to the connection's pump as
    /// `Msg::HiddenBufferLoaded` (see `Waiter::LoadHidden`). Async on the
    /// same terms as [`request_buffer_list`](Self::request_buffer_list): a
    /// diff review opens from the runtime loop, which must never block on a
    /// reply. Takes `path` in addition to `generation` (the same reason
    /// [`request_preview`](Self::request_preview) takes `path`): the reader
    /// thread needs it to record this call's hidden-buffer hold under the
    /// same key [`EngineHandle::release_hidden`] will later look up.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_load_hidden(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
        path: String,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::LoadHidden { generation, path })
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into the picker preview pane's text for `path` and routed to the
    /// connection's pump as `Msg::PickerPreviewReply` (see
    /// `Waiter::Preview`). Async on the same terms as
    /// [`request_probe`](Self::request_probe). Takes `path` in addition to
    /// `generation` (unlike [`request_buffer_list`](Self::request_buffer_list)):
    /// the eventual reply carries no path of its own, so the waiter must
    /// hold it to echo back.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_preview(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
        path: String,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::Preview { generation, path })
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into one absorbed float's rows and routed to the connection's pump
    /// as `Msg::FloatRows` (see `Waiter::FloatRows`). Async on the same
    /// terms as [`request_probe`](Self::request_probe); `win` is echoed
    /// back for the reason [`request_preview`](Self::request_preview) echoes
    /// its path.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_float_rows(
        &self,
        method: &str,
        params: Vec<Value>,
        win: u64,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::FloatRows { win })
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into an agent's file read or write answer and routed to the
    /// connection's pump as `Msg::AiFsReadReply`/`Msg::AiFsWriteReply` (see
    /// `Waiter::AiFs`). Async on the same terms as
    /// [`request_probe`](Self::request_probe).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn request_ai_fs(
        &self,
        method: &str,
        params: Vec<Value>,
        request_id: u64,
        write: bool,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::AiFs { request_id, write })
    }

    /// Issues `method`/`params` as the arming of the `vim.notify` reading
    /// (see `Waiter::NotifySinkProbe`). Async on the same terms as
    /// [`request_probe`](Self::request_probe): nothing blocks on it, and
    /// only a failure to arm is routed anywhere.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn request_notify_sink_read(
        &self,
        method: &str,
        params: Vec<Value>,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::NotifySinkProbe)
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into an out-of-band write's disposition and routed to the
    /// connection's pump as `Msg::CheckTimeReply` (see `Waiter::Checktime`).
    /// Async on the same terms as [`request_probe`](Self::request_probe).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited.
    pub fn request_checktime(
        &self,
        method: &str,
        params: Vec<Value>,
        call: CheckTimeCall,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::Checktime(call))
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into a rename's success flag and routed to the connection's pump as
    /// `Msg::TreeRenameReply` (see `Waiter::Rename`). Async on the same
    /// terms as [`request_probe`](Self::request_probe): the tree overlay's
    /// rename is issued from the runtime loop, which must never block on a
    /// reply.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_rename(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::Rename { generation })
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into the typed name (or `None` on cancel) and routed to the
    /// connection's pump as `Msg::TreeCreatePromptReply` (see
    /// `Waiter::CreatePrompt`). Async on the same terms as
    /// [`request_probe`](Self::request_probe): the tree overlay's create
    /// prompt is issued from the runtime loop, which must never block on a
    /// reply.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_create_prompt(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::CreatePrompt { generation })
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into the typed name (or `None` on cancel) and routed to the
    /// connection's pump as `Msg::TreeRenamePromptReply` (see
    /// `Waiter::RenamePrompt`). Async on the same terms as
    /// [`request_probe`](Self::request_probe). Takes `old_path` in addition
    /// to `generation` (the same reason [`request_preview`](Self::request_preview)
    /// takes `path`): the eventual reply carries only the typed name, and the
    /// rename this prompt exists to gather input for needs to know what it
    /// is renaming from.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_rename_prompt(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
        old_path: String,
    ) -> Result<(), EngineError> {
        self.request_async(
            method,
            params,
            Waiter::RenamePrompt {
                generation,
                old_path,
            },
        )
    }

    /// Issues `method`/`params` as a request whose `Response` is decoded
    /// into a confirmed flag and routed to the connection's pump as
    /// `Msg::TreeDeleteConfirmReply` (see `Waiter::DeleteConfirm`). Async
    /// on the same terms as [`request_probe`](Self::request_probe). Takes
    /// `path` in addition to `generation` (the same reason
    /// [`request_preview`](Self::request_preview) takes `path`): the
    /// eventual reply carries only the chosen button index, and the delete
    /// this confirmation exists to gate needs to know which file it applies
    /// to.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection is already closed or
    /// the writer thread has already exited; the request is never written in
    /// either case.
    pub fn request_delete_confirm(
        &self,
        method: &str,
        params: Vec<Value>,
        generation: u64,
        path: String,
    ) -> Result<(), EngineError> {
        self.request_async(method, params, Waiter::DeleteConfirm { generation, path })
    }

    /// Allocates a msgid, registers `waiter`, and enqueues the encoded
    /// request, without a synchronous receiver for anything to block on.
    /// Shared by every async request wrapper; how the eventual `Response` is
    /// decoded and where it is routed is the `waiter`'s to say.
    pub(crate) fn request_async(
        &self,
        method: &str,
        params: Vec<Value>,
        waiter: Waiter,
    ) -> Result<(), EngineError> {
        let msgid = self.next_msgid.fetch_add(1, Ordering::Relaxed);
        let msg = RpcMessage::Request {
            msgid,
            method: method.to_owned(),
            params,
        };
        let bytes = encode_message(&msg)?;
        {
            let mut p = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if p.closed.load(Ordering::Relaxed) {
                return Err(EngineError::Closed);
            }
            p.waiters.insert(msgid, waiter);
        }
        if !self.outbox.send(bytes) {
            let mut p = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            p.waiters.remove(&msgid);
            return Err(EngineError::Closed);
        }
        Ok(())
    }
}

fn encode_message(msg: &RpcMessage) -> Result<Vec<u8>, EngineError> {
    let mut buf = Vec::new();
    rmpv::encode::write_value(&mut buf, &msg.to_value())
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))?;
    Ok(buf)
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::decode::{
        decode_accent_probe_reply, decode_float_rows_reply, decode_hl_probe_reply,
        decode_preview_reply,
    };
    use super::*;
    use crate::hidden_buffers::{decode_load_hidden_reply, Created};
    use crate::rpc::RpcMessage;
    use rmpv::Value;
    use view_core::events::UiEvent;
    use view_core::msg::RegisterType;

    /// One byte is written singular, and every other count plural.
    #[test]
    fn a_byte_count_is_singular_only_for_one() {
        assert_eq!(byte_count(0), "0 bytes");
        assert_eq!(byte_count(1), "1 byte");
        assert_eq!(byte_count(2), "2 bytes");
    }

    /// An absolute fixture path in this platform's own shape: a hold is
    /// refused unless its path is absolute, and a POSIX-rooted literal is
    /// not absolute on windows. The base is canonicalized because hold keys
    /// pass through `canonical_hidden_key`, which resolves the parent even
    /// for a file that never exists -- on macOS `/tmp` is a symlink to
    /// `/private/tmp`, so a literal `/tmp/x` spelling would store under one
    /// key and let key-level assertions look up another.
    fn abs(name: &str) -> String {
        if cfg!(unix) {
            let base =
                std::fs::canonicalize("/tmp").unwrap_or_else(|_| std::path::PathBuf::from("/tmp"));
            format!("{}/{name}", base.display())
        } else {
            format!(r"C:\tmp\{name}")
        }
    }

    fn fake_peer(
        mut respond: impl FnMut(u32, &str) -> RpcMessage + Send + 'static,
    ) -> (EngineHandle, std::sync::mpsc::Receiver<EngineNotification>) {
        let (peer_read, our_write) = std::io::pipe().unwrap();
        let (our_read, mut peer_write) = std::io::pipe().unwrap();
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(peer_read);
            while let Ok(v) = rmpv::decode::read_value(&mut r) {
                if let Ok(RpcMessage::Request { msgid, method, .. }) = RpcMessage::from_value(v) {
                    let reply = respond(msgid, &method);
                    rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
                    peer_write.flush().unwrap();
                }
            }
        });
        EngineHandle::start(our_read, our_write)
    }

    /// A first request that fails leaves no waiter behind for the second,
    /// whose reply would otherwise be held for the handle's lifetime.
    #[cfg(unix)]
    #[test]
    fn a_failed_first_of_a_pair_forgets_the_second() {
        let (h, _rx) = fake_peer(|msgid, method| match method {
            "first" => RpcMessage::Response {
                msgid,
                error: Value::from("E5108"),
                result: Value::Nil,
            },
            _ => RpcMessage::Response {
                msgid: msgid.wrapping_add(1000),
                error: Value::Nil,
                result: Value::Nil,
            },
        });
        let wait = view_test_support::host_deadline(Duration::from_secs(2));
        let paired = h.request_pair_timeout(("first", vec![]), ("second", vec![]), wait, Ok);
        assert!(matches!(paired, Err(EngineError::Remote(_))), "{paired:?}");
        let p = h.pending.lock().unwrap();
        assert!(p.waiters.is_empty(), "{} waiters left", p.waiters.len());
    }

    /// A first reply the caller refuses fails the pair at once and leaves
    /// no waiter behind for the second, which is never answered here.
    #[cfg(unix)]
    #[test]
    fn a_refused_first_reply_forgets_the_second() {
        let (h, _rx) = fake_peer(|msgid, method| RpcMessage::Response {
            msgid: if method == "first" {
                msgid
            } else {
                msgid.wrapping_add(1000)
            },
            error: Value::Nil,
            result: Value::Nil,
        });
        let wait = view_test_support::host_deadline(Duration::from_secs(2));
        let refuse = |_| Err::<(), _>(EngineError::Remote(Value::from("refused")));
        let paired = h.request_pair_timeout(("first", vec![]), ("second", vec![]), wait, refuse);
        assert!(matches!(paired, Err(EngineError::Remote(_))), "{paired:?}");
        let p = h.pending.lock().unwrap();
        assert!(p.waiters.is_empty(), "{} waiters left", p.waiters.len());
    }

    /// A pumped [`EngineHandle`] over raw pipes, plus the raw ends for a
    /// test to act as the peer (nvim): write a `Request`/`Notification`
    /// into `peer_write`, read whatever the handle writes back off
    /// `peer_read`.
    fn pumped_peer() -> (
        EngineHandle,
        Arc<PumpShared>,
        std::io::PipeReader,
        std::io::PipeWriter,
    ) {
        let (peer_read, our_write) = std::io::pipe().unwrap();
        let (our_read, peer_write) = std::io::pipe().unwrap();
        let pump = PumpShared::new();
        let h = EngineHandle::start_pumped(
            our_read,
            our_write,
            Arc::clone(&pump),
            #[cfg(any(unix, windows))]
            None,
        );
        (h, pump, peer_read, peer_write)
    }

    /// Writes the request `method` with the params nvim's own call sends:
    /// the leader for `view_vim_enter`, the exit status and reason for
    /// `view_leaving`, none for anything else.
    fn write_request(peer_write: &mut impl Write, msgid: u32, method: &str) {
        let params = match method {
            "view_vim_enter" => vec![Value::Nil],
            "view_leaving" => vec![Value::from(0), Value::from("")],
            _ => vec![],
        };
        let req = RpcMessage::Request {
            msgid,
            method: method.to_owned(),
            params,
        };
        rmpv::encode::write_value(peer_write, &req.to_value()).unwrap();
        peer_write.flush().unwrap();
    }

    #[test]
    fn view_vim_enter_request_surfaces_as_engine_request_and_reply_correlates() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        write_request(&mut peer_write, 42, "view_vim_enter");

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::EngineRequest(EngineRequest::VimEnter { token, leader }) = msg else {
            unreachable!("expected Msg::EngineRequest(VimEnter), got {msg:?}");
        };
        assert_eq!(token.msgid, 42);
        assert_eq!(leader, "\\", "a request with no leader carries nvim's own");

        h.reply(token, ReplyValue::Nil).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        assert_eq!(
            RpcMessage::from_value(v).unwrap(),
            RpcMessage::Response {
                msgid: 42,
                error: Value::Nil,
                result: Value::Nil,
            }
        );
    }

    /// The announcement is answered by the reader thread itself, with no
    /// sink attached at all: nvim blocks inside `VimLeavePre` until this
    /// reply lands, so routing it through the runtime channel would let a
    /// wedged -- or already gone -- loop hold an exiting editor open.
    #[test]
    fn an_exit_announcement_is_answered_by_the_reader_not_the_runtime_loop() {
        let (h, _pump, peer_read, mut peer_write) = pumped_peer();

        assert_eq!(
            h.leave(),
            EngineLeave::Unannounced,
            "nothing had announced anything yet"
        );
        write_request(&mut peer_write, 11, "view_leaving");

        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        assert_eq!(
            RpcMessage::from_value(v).unwrap(),
            RpcMessage::Response {
                msgid: 11,
                error: Value::Nil,
                result: Value::Nil,
            },
            "an announcement answered with an error leaves nvim's exit \
             reporting a failure it did not have"
        );
        assert_eq!(
            h.leave(),
            EngineLeave::Quit,
            "the announcement was answered without being recorded"
        );
    }

    /// The ordering the whole supervision decision rests on: whoever holds
    /// the stop holds the announcement that qualifies it, because one
    /// thread produces both in that order.
    #[test]
    fn a_stop_that_followed_an_announcement_carries_it() {
        let (h, pump, _peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        write_request(&mut peer_write, 12, "view_leaving");
        drop(peer_write);

        loop {
            let msg = rx
                .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
                .unwrap();
            if matches!(msg, Msg::EngineStopped { .. }) {
                break;
            }
        }
        assert_eq!(
            h.leave(),
            EngineLeave::Quit,
            "the stop arrived without the announcement that preceded it on \
             the same thread"
        );
    }

    /// The stop the failed-write arm resolves: the writer has lost its pipe
    /// and the reader has published nothing yet. The wait exists for this
    /// exact ordering, so the writer's own discovery must not answer it --
    /// and while the reader is held on a stream nobody has written to, the
    /// announcement it would carry cannot have been decoded yet.
    #[test]
    fn a_writer_that_lost_its_pipe_does_not_settle_the_reader() {
        let (h, _pump, peer_read, mut peer_write) = pumped_peer();
        // the peer's read end goes, so the very next write this connection
        // makes fails and the writer thread marks the connection closed
        drop(peer_read);

        let err = h
            .request("nvim_get_mode", vec![])
            .expect_err("a request down a pipe with no reader cannot be answered");
        assert!(
            matches!(err, EngineError::Closed),
            "expected the writer's own close to fail this waiter, got {err:?}"
        );
        assert!(
            h.is_closed(),
            "the writer had not published the close this test is built on"
        );

        assert!(
            !h.wait_until_settled(Duration::from_millis(150)),
            "the writer's close answered a wait that exists for the reader, \
             which is still parked on a stream carrying no bytes at all"
        );
        assert_eq!(
            h.leave(),
            EngineLeave::Unannounced,
            "nothing had announced anything on this connection"
        );

        // and the announcement the reader was going to find still settles
        // it, which is the half that makes the wait worth taking
        write_request(&mut peer_write, 13, "view_leaving");
        drop(peer_write);
        assert!(
            h.wait_until_settled(view_test_support::host_deadline(Duration::from_secs(2))),
            "the reader finished and nothing woke the wait"
        );
        assert_eq!(
            h.leave(),
            EngineLeave::Quit,
            "the reader decoded the announcement and the wait still reported \
             a connection with no finding on it"
        );
    }

    fn write_redraw(peer_write: &mut impl Write, name: &str, args: Vec<Value>) {
        let note = RpcMessage::Notification {
            method: "redraw".to_owned(),
            params: vec![Value::Array(vec![Value::from(name), Value::Array(args)])],
        };
        rmpv::encode::write_value(peer_write, &note.to_value()).unwrap();
        peer_write.flush().unwrap();
    }

    /// `:restart`'s wire order: the event in a redraw, then `VimLeavePre`
    /// announcing a restart's quit.
    #[test]
    fn a_restart_in_a_redraw_outranks_the_quit_announced_after_it() {
        let (h, _pump, _peer_read, mut peer_write) = pumped_peer();
        write_redraw(
            &mut peer_write,
            "restart",
            vec![Value::from("/s/nvim.sock")],
        );
        let leaving = RpcMessage::Request {
            msgid: 14,
            method: "view_leaving".to_owned(),
            params: vec![Value::Nil, Value::from("restart")],
        };
        rmpv::encode::write_value(&mut peer_write, &leaving.to_value()).unwrap();
        peer_write.flush().unwrap();
        drop(peer_write);
        assert!(h.wait_until_settled(view_test_support::host_deadline(Duration::from_secs(2))));
        assert_eq!(
            h.leave(),
            EngineLeave::Restarting {
                listen: "/s/nvim.sock".to_string()
            }
        );
    }

    /// `:detach`'s wire order: `error_exit 0`, then EOF.
    #[test]
    fn an_error_exit_zero_in_a_redraw_reads_detached() {
        let (h, _pump, _peer_read, mut peer_write) = pumped_peer();
        write_redraw(&mut peer_write, "error_exit", vec![0.into()]);
        drop(peer_write);
        assert!(h.wait_until_settled(view_test_support::host_deadline(Duration::from_secs(2))));
        assert_eq!(h.leave(), EngineLeave::Detached);
    }

    /// The status nvim leaves with rides on its announcement, for a server
    /// whose exit status view cannot read.
    #[test]
    fn an_exit_announcement_carries_the_status_nvim_leaves_with() {
        let (h, _pump, _peer_read, mut peer_write) = pumped_peer();
        assert_eq!(h.quit_code(), None);
        let req = RpcMessage::Request {
            msgid: 15,
            method: "view_leaving".to_owned(),
            params: vec![Value::from(3), Value::from("")],
        };
        rmpv::encode::write_value(&mut peer_write, &req.to_value()).unwrap();
        peer_write.flush().unwrap();
        drop(peer_write);
        assert!(h.wait_until_settled(view_test_support::host_deadline(Duration::from_secs(2))));
        assert_eq!(h.leave(), EngineLeave::Quit);
        assert_eq!(h.quit_code(), Some(3));
    }

    /// A detach view asks for is recorded before nvim is asked, so the
    /// stop that follows reads as a detach whatever the wire says.
    #[test]
    fn a_detach_view_asks_for_is_recorded_and_sent() {
        let (h, _pump, peer_read, _peer_write) = pumped_peer();
        h.detach().unwrap();
        assert_eq!(h.leave(), EngineLeave::Detached);
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        assert_eq!(
            RpcMessage::from_value(v).unwrap(),
            RpcMessage::Notification {
                method: "nvim_command".into(),
                params: vec![Value::from("detach")],
            }
        );
    }

    /// A connection with no pump forwards its notifications raw and still
    /// records the leave.
    #[test]
    fn an_unpumped_connection_records_the_leave_too() {
        let (peer_read, our_write) = std::io::pipe().unwrap();
        let (our_read, mut peer_write) = std::io::pipe().unwrap();
        let (h, notes) = EngineHandle::start(our_read, our_write);
        write_redraw(
            &mut peer_write,
            "connect",
            vec![Value::from("/s/other.sock")],
        );
        drop(peer_write);
        assert!(h.wait_until_settled(view_test_support::host_deadline(Duration::from_secs(2))));
        assert_eq!(
            h.leave(),
            EngineLeave::Connecting {
                addr: "/s/other.sock".to_string(),
                quit_announced: false,
            }
        );
        drop((peer_read, notes));
    }

    #[test]
    fn unknown_method_still_auto_errors_with_a_pump_attached() {
        let (_h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, _rx) = mpsc::sync_channel::<Msg>(64);
        let _dpump = pump.attach_sink(tx);

        write_request(&mut peer_write, 7, "some_other_method");

        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        assert_eq!(
            RpcMessage::from_value(v).unwrap(),
            RpcMessage::Response {
                msgid: 7,
                error: Value::from("method not supported"),
                result: Value::Nil,
            }
        );
    }

    /// Every other test in this module exercises the reader thread's
    /// `route_msg` success path; this one forces the fallible branch a real
    /// `view_vim_enter` request hits when the runtime channel has no room,
    /// so a regression that stopped constructing `fatal_reason` there would
    /// fail this test instead of only ever taking the untested `None` path.
    ///
    /// Fullness is test-owned: an ordinary barrier request/reply round trip
    /// first proves the reader thread is alive and blocked in
    /// `read_value()` waiting for the next message (not merely spawned and
    /// not yet scheduled), then the dummy fill and the `view_vim_enter`
    /// write happen in the test thread's own program order, so the channel
    /// is guaranteed full at the moment the reader thread starts decoding
    /// the new bytes. The one gap this cannot close mechanically is the
    /// reader thread's own decode-plus-`try_send` versus this test's
    /// drain: nothing in `std::sync::mpsc` exposes "is a receiver about to
    /// call `recv`", so the brief wait below (this file's own established
    /// pattern, see `requests_before_start_pump_stage_and_drain_in_arrival_order`)
    /// gives that near-instant attempt (one decode, one mutex, one
    /// `try_send`) a wide, deliberately generous margin before the drain
    /// can free the slot back up.
    #[test]
    fn full_channel_on_view_vim_enter_delivers_fatal_reason_naming_the_method() {
        let (_h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel::<Msg>(1);
        let _dpump = pump.attach_sink(tx.clone());

        write_request(&mut peer_write, 1, "barrier_method");
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        assert_eq!(
            RpcMessage::from_value(v).unwrap(),
            RpcMessage::Response {
                msgid: 1,
                error: Value::from("method not supported"),
                result: Value::Nil,
            },
            "barrier request must get the ordinary auto-reply before the \
             reader is trusted to be idle and waiting for the next message"
        );

        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");
        write_request(&mut peer_write, 99, "view_vim_enter");
        std::thread::sleep(Duration::from_millis(50));

        assert!(
            matches!(
                rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
                    .unwrap(),
                Msg::Resized { .. }
            ),
            "dummy fill must be the first message drained"
        );
        let stopped = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .expect("EngineStopped must arrive once the dummy is drained");
        let Msg::EngineStopped {
            reason: Some(reason),
            ..
        } = stopped
        else {
            unreachable!("expected EngineStopped carrying a reason, got {stopped:?}");
        };
        assert!(
            reason.contains("view_vim_enter"),
            "fatal reason must name the method that could not be routed: {reason}"
        );
    }

    /// A stream that panics on its first read, once `go` is signalled.
    struct PanicsOnRead(mpsc::Receiver<()>);

    impl Read for PanicsOnRead {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            panic!("the stream fails");
        }
    }

    /// A pipe that panics on every write.
    struct PanicsOnWrite;

    impl Write for PanicsOnWrite {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            panic!("the pipe fails");
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A panic in the reader ends the connection the way the stream ending
    /// does: the loop hears the engine stopped, with a reason, and the
    /// handle reads closed.
    #[test]
    fn a_reader_that_panics_stops_the_engine_and_closes_the_handle() {
        let _watchdog = view_test_support::watchdog();
        let (go, wait) = mpsc::channel();
        let pump = PumpShared::new();
        let (tx, rx) = mpsc::sync_channel::<Msg>(4);
        let _dpump = pump.attach_sink(tx);
        let h = EngineHandle::start_pumped(
            PanicsOnRead(wait),
            std::io::sink(),
            Arc::clone(&pump),
            #[cfg(any(unix, windows))]
            None,
        );
        go.send(()).unwrap();
        let stopped = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .expect("the reader's panic stops the engine");
        assert!(
            matches!(
                &stopped,
                Msg::EngineStopped { reason: Some(reason), .. }
                    if reason == "this session stopped hearing from the editor"
            ),
            "{stopped:?}"
        );
        assert!(matches!(
            h.request("nvim_get_mode", vec![]),
            Err(EngineError::Closed)
        ));
        assert!(h.is_closed());
    }

    /// A panic in the writer fails the request it was writing and closes
    /// the handle.
    #[test]
    fn a_writer_that_panics_fails_its_request_and_closes_the_handle() {
        let _watchdog = view_test_support::watchdog();
        let (our_read, _peer_write) = std::io::pipe().unwrap();
        let (h, _n) = EngineHandle::start(our_read, PanicsOnWrite);
        assert!(matches!(
            h.request("nvim_get_mode", vec![]),
            Err(EngineError::Closed)
        ));
        assert!(h.is_closed());
    }

    #[test]
    fn requests_before_start_pump_stage_and_drain_in_arrival_order() {
        let (_h, pump, _peer_read, mut peer_write) = pumped_peer();

        // both requests arrive before any sink is attached: startup
        // registers the VimEnter autocmd before the runtime loop starts,
        // so a fast peer can fire more than one before start_pump runs
        write_request(&mut peer_write, 1, "view_vim_enter");
        write_request(&mut peer_write, 2, "view_vim_enter");
        // give the reader thread a chance to actually decode both before
        // the sink attaches, so this exercises the pre-sink FIFO and not a
        // race that happens to land after attach
        std::thread::sleep(Duration::from_millis(50));

        let (tx, rx) = mpsc::sync_channel(64);
        let (_dpump, cutover) = pump.attach_sink(tx);

        let msgid_of = |m: &Msg| match m {
            Msg::EngineRequest(EngineRequest::VimEnter { token, .. }) => token.msgid,
            other => unreachable!("expected Msg::EngineRequest(VimEnter), got {other:?}"),
        };
        assert_eq!(cutover.presink.len(), 2);
        assert_eq!(
            msgid_of(&cutover.presink[0]),
            1,
            "arrival order not preserved"
        );
        assert_eq!(
            msgid_of(&cutover.presink[1]),
            2,
            "arrival order not preserved"
        );
        // attach_sink returns staged state instead of sending it: nothing
        // ever reaches a channel with no consumer yet
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn request_gets_matching_response() {
        let (h, _n) = fake_peer(|msgid, method| RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::from(method.to_owned()),
        });
        let out = h.request("nvim_get_api_info", vec![]).unwrap();
        assert_eq!(out, Value::from("nvim_get_api_info"));
    }

    #[test]
    fn remote_error_surfaces_as_engine_error() {
        let (h, _n) = fake_peer(|msgid, _| RpcMessage::Response {
            msgid,
            error: Value::from("boom"),
            result: Value::Nil,
        });
        assert!(matches!(
            h.request("x", vec![]),
            Err(EngineError::Remote(_))
        ));
    }

    /// Reproduces a critical hang: the reader thread can exit (here,
    /// because its notification receiver was dropped, causing the very
    /// next `notif_tx.send` to fail) while the peer connection
    /// itself is still open and healthy. A `request()` issued after that
    /// point must observe `Closed` instead of blocking forever waiting for
    /// a response nothing will ever deliver. Against the pre-fix code
    /// (no `closed` flag shared with the pending map), this test hangs
    /// past the 2s watchdog budget instead of failing normally.
    #[test]
    fn request_after_reader_exit_returns_closed_not_hang() {
        let (peer_read, our_write) = std::io::pipe().unwrap();
        let (our_read, mut peer_write) = std::io::pipe().unwrap();
        // peer thread: keep draining whatever the handle writes so that no
        // write ever blocks on a full pipe; the peer never answers anything
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(peer_read);
            while rmpv::decode::read_value(&mut r).is_ok() {}
        });

        let (h, n) = EngineHandle::start(our_read, our_write);
        // drop the receiver before any notification is ever sent, so the
        // reader thread's first forwarding attempt after this point is
        // guaranteed to observe a disconnected channel
        drop(n);

        let notif = RpcMessage::Notification {
            method: "redraw".into(),
            params: vec![],
        };
        rmpv::encode::write_value(&mut peer_write, &notif.to_value()).unwrap();
        peer_write.flush().unwrap();

        // request() has no timeout of its own; run it on a watchdog thread
        // so a regression to the old hang fails this test loudly (after 2s)
        // instead of stalling the whole suite forever
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(h.request("nvim_get_api_info", vec![]));
        });
        let outcome = rx.recv_timeout(view_test_support::host_deadline(
            std::time::Duration::from_secs(2),
        ));
        assert!(
            outcome.is_ok(),
            "request() hung after reader exit instead of returning Closed"
        );
        assert!(
            matches!(outcome.unwrap(), Err(EngineError::Closed)),
            "expected Closed after reader exit"
        );
    }

    /// An incoming `Request` from the peer (e.g. a blocking
    /// `rpcrequest` from nvim's init.lua) must get an immediate reply, or
    /// the peer's main loop blocks forever waiting for one and every
    /// subsequent call from this side deadlocks against it. Incoming
    /// requests are not dispatched to real handlers; the reply is a typed
    /// "method not supported" error.
    #[test]
    fn incoming_request_gets_method_not_supported_response() {
        let (peer_read, our_write) = std::io::pipe().unwrap();
        let (our_read, mut peer_write) = std::io::pipe().unwrap();
        let (h, _n) = EngineHandle::start(our_read, our_write);

        let req = RpcMessage::Request {
            msgid: 42,
            method: "some_client_bound_call".into(),
            params: vec![],
        };
        rmpv::encode::write_value(&mut peer_write, &req.to_value()).unwrap();
        peer_write.flush().unwrap();

        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let resp = RpcMessage::from_value(v).unwrap();
        assert_eq!(
            resp,
            RpcMessage::Response {
                msgid: 42,
                error: Value::from("method not supported"),
                result: Value::Nil,
            }
        );
        // keep the handle alive for the duration of the read above
        drop(h);
    }

    /// Non-msgpack bytes on the wire make `rmpv::decode::read_value` return
    /// `Err`, which the reader loop's `while let Ok(..)` already treats as
    /// end-of-stream. Both an already-in-flight request and any request
    /// issued afterward must resolve to `Closed` rather than hang.
    #[test]
    fn garbage_on_wire_closes_in_flight_and_future_requests() {
        let (peer_read, our_write) = std::io::pipe().unwrap();
        let (our_read, mut peer_write) = std::io::pipe().unwrap();
        // peer thread: drain writes but never answer, so the in-flight
        // request below stays pending until the garbage bytes land
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(peer_read);
            while rmpv::decode::read_value(&mut r).is_ok() {}
        });

        let (h, _n) = EngineHandle::start(our_read, our_write);

        let h2 = h.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(h2.request("nvim_eval", vec![]));
        });

        // give the in-flight request time to land before corrupting the
        // wire: a str8 marker (0xd9) claims a 255-byte string that never
        // follows, then closing the write end forces an EOF mid-read,
        // which read_value surfaces as a decode Err rather than blocking
        // forever waiting for bytes that will never arrive
        std::thread::sleep(std::time::Duration::from_millis(50));
        peer_write.write_all(&[0xd9, 0xff]).unwrap();
        peer_write.flush().unwrap();
        drop(peer_write);

        let in_flight = rx.recv_timeout(view_test_support::host_deadline(
            std::time::Duration::from_secs(2),
        ));
        assert!(
            in_flight.is_ok(),
            "in-flight request() hung after garbage on the wire"
        );
        assert!(matches!(in_flight.unwrap(), Err(EngineError::Closed)));

        let future = h.request("nvim_eval", vec![]);
        assert!(matches!(future, Err(EngineError::Closed)));
    }

    #[test]
    fn decode_preview_reply_loaded_false_carries_no_lines() {
        // wire-verified, docs/picker-preview-wire-capture.md case 1/4:
        // {'loaded': False} with no 'lines' key at all
        let result = Value::Map(vec![(Value::from("loaded"), Value::from(false))]);
        assert_eq!(decode_preview_reply(&result), (false, Vec::new()));
    }

    #[test]
    fn decode_preview_reply_loaded_true_decodes_modified_buffer_lines() {
        // wire-verified, docs/picker-preview-wire-capture.md case 3 (the
        // load-bearing one): a modified-but-unsaved buffer's in-memory
        // content, not the still-unmodified file on disk
        let result = Value::Map(vec![
            (Value::from("loaded"), Value::from(true)),
            (
                Value::from("lines"),
                Value::Array(vec![
                    Value::from("modified line one"),
                    Value::from("modified line two"),
                    Value::from("modified line three"),
                ]),
            ),
        ]);
        assert_eq!(
            decode_preview_reply(&result),
            (
                true,
                vec![
                    "modified line one".to_string(),
                    "modified line two".to_string(),
                    "modified line three".to_string(),
                ]
            )
        );
    }

    #[test]
    fn decode_preview_reply_non_map_result_decodes_to_not_loaded() {
        assert_eq!(decode_preview_reply(&Value::Nil), (false, Vec::new()));
    }

    #[test]
    fn decode_load_hidden_reply_first_call_reports_created_true() {
        // wire-verified, docs/hidden-buffer-wire-capture.md case 3, first call
        let result = Value::Map(vec![
            (Value::from("buf"), Value::from(2u64)),
            (Value::from("created"), Value::from(true)),
            (Value::from("changedtick"), Value::from(2u64)),
        ]);
        assert_eq!(
            decode_load_hidden_reply(&result),
            (Some(view_core::msg::BufferHandle(2)), Created::Yes, 2)
        );
    }

    #[test]
    fn decode_load_hidden_reply_second_call_same_path_reports_created_false() {
        // wire-verified, docs/hidden-buffer-wire-capture.md case 3, second
        // call: identical handle, created flips to false
        let result = Value::Map(vec![
            (Value::from("buf"), Value::from(2u64)),
            (Value::from("created"), Value::from(false)),
            (Value::from("changedtick"), Value::from(2u64)),
        ]);
        assert_eq!(
            decode_load_hidden_reply(&result),
            (Some(view_core::msg::BufferHandle(2)), Created::No, 2)
        );
    }

    #[test]
    fn decode_load_hidden_reply_zero_handle_decodes_to_no_buffer() {
        // wire-verified, docs/hidden-buffer-wire-capture.md: a directory (or
        // any refused path) answers `buf = 0`, the chunk's own "refused"
        // sentinel, never nvim's "current buffer" meaning of the same value
        let result = Value::Map(vec![
            (Value::from("buf"), Value::from(0u64)),
            (Value::from("created"), Value::from(false)),
            (Value::from("changedtick"), Value::from(0u64)),
        ]);
        assert_eq!(decode_load_hidden_reply(&result), (None, Created::No, 0));
    }

    #[test]
    fn decode_load_hidden_reply_non_map_result_decodes_to_no_buffer() {
        assert_eq!(
            decode_load_hidden_reply(&Value::Nil),
            (None, Created::No, 0)
        );
    }

    #[test]
    fn decode_float_rows_reply_carries_the_lines() {
        // the capture's own float, as
        // docs/surface-float-wire-capture.md records its buffer lines
        let result = Value::Map(vec![(
            Value::from("lines"),
            Value::Array(vec![
                Value::from(" preflight      Text   "),
                Value::from(" prefabricated  Text   "),
            ]),
        )]);
        assert_eq!(
            decode_float_rows_reply(&result),
            vec![
                " preflight      Text   ".to_string(),
                " prefabricated  Text   ".to_string()
            ]
        );
    }

    #[test]
    fn decode_float_rows_reply_degrades_a_reply_it_cannot_read_to_no_lines() {
        // no lines is the degrade that gives the window back and raises the
        // notice, so a reply this decoder cannot read can never be read as
        // an account of what that window was drawing
        assert_eq!(decode_float_rows_reply(&Value::Nil), Vec::<String>::new());
    }

    #[test]
    fn decode_accent_probe_reply_reads_each_level_and_leaves_a_missing_one_unset() {
        let result = Value::Map(vec![
            (Value::from("function"), Value::from(0x0050_FA7B)),
            (Value::from("error"), Value::from(0x00FF_5555)),
            (Value::from("warn"), Value::from(0x00F1_FA8C)),
            (Value::from("info"), Value::from(0x008B_E9FD)),
            (Value::from("constant"), Value::from(0x00BD_93F9)),
            (Value::from("preproc"), Value::from(0x00FF_B86C)),
        ]);
        assert_eq!(
            decode_accent_probe_reply(&result),
            (
                Some(0x0050_FA7B),
                None,
                view_core::hl::LevelColors {
                    error: Some(0x00FF_5555),
                    warn: Some(0x00F1_FA8C),
                    info: Some(0x008B_E9FD),
                    hint: None,
                },
                view_core::hl::SyntaxColors {
                    constant: Some(0x00BD_93F9),
                    preproc: Some(0x00FF_B86C),
                    comment: None,
                }
            )
        );
    }

    #[test]
    fn decode_hl_probe_reply_transparent_fixture_has_fg_only() {
        // wire-verified against a real `nvim --embed`, `hi Normal
        // guifg=#f8f8f2` with no `guibg` set (this machine's own config):
        // `nvim_get_hl(0,{name='Normal'})` -> `{fg = 16316658}`
        let result = Value::Map(vec![(Value::from("fg"), Value::from(16316658))]);
        assert_eq!(decode_hl_probe_reply(&result), (Some(16316658), None));
    }

    #[test]
    fn decode_hl_probe_reply_explicit_bg_fixture_has_both_keys() {
        // wire-verified: `hi Normal guibg=#282a36` (on top of the same
        // guifg) -> `{fg = 16316658, bg = 2632246}`; 2632246 == 0x282a36
        let result = Value::Map(vec![
            (Value::from("fg"), Value::from(16316658)),
            (Value::from("bg"), Value::from(2632246)),
        ]);
        assert_eq!(
            decode_hl_probe_reply(&result),
            (Some(16316658), Some(2_632_246))
        );
    }

    /// A genuinely-black theme (`guibg=#000000`) must decode `bg = Some(0)`,
    /// not `None`: the probe's whole point is that key *presence*
    /// disambiguates this from the transparent fixture above, not the
    /// numeric value.
    #[test]
    fn decode_hl_probe_reply_bg_zero_key_present_decodes_to_some_zero() {
        let result = Value::Map(vec![
            (Value::from("fg"), Value::from(16316658)),
            (Value::from("bg"), Value::from(0)),
        ]);
        assert_eq!(decode_hl_probe_reply(&result), (Some(16316658), Some(0)));
    }

    #[test]
    fn decode_hl_probe_reply_non_map_result_decodes_to_none_none() {
        assert_eq!(decode_hl_probe_reply(&Value::Nil), (None, None));
    }

    #[test]
    fn probe_default_hl_sends_the_pinned_wire_shape() {
        let (h, _pump, peer_read, _peer_write) = pumped_peer();
        h.probe_default_hl(3).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { method, params, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };
        assert_eq!(method, "nvim_get_hl");
        assert_eq!(params[0], Value::from(0));
        let Value::Map(opts) = &params[1] else {
            unreachable!("expected a map, got {:?}", params[1]);
        };
        assert_eq!(opts, &vec![(Value::from("name"), Value::from("Normal"))]);
    }

    /// End-to-end through the reader thread's own routing: a transparent-
    /// config reply (fg-only, see `decode_hl_probe_reply`'s fixture doc)
    /// arrives as a `Msg::HlProbeReply` with `bg: None` on the pump's sink,
    /// tagged with the exact generation the probe was issued for.
    #[test]
    fn probe_reply_for_transparent_normal_routes_hlprobereply_with_no_bg() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.probe_default_hl(5).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };

        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Map(vec![(Value::from("fg"), Value::from(16316658))]),
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::HlProbeReply { generation, fg, bg } = msg else {
            unreachable!("expected HlProbeReply, got {msg:?}");
        };
        assert_eq!(generation, 5);
        assert_eq!(fg, Some(16316658));
        assert_eq!(bg, None);
    }

    /// The counterpart fixture: an explicit-bg reply routes `bg:
    /// Some(0x282a36)`, proving a genuinely-colored (including genuinely
    /// black) background survives the round trip rather than being
    /// conflated with the unset case.
    #[test]
    fn probe_reply_for_explicit_bg_routes_hlprobereply_with_bg_present() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.probe_default_hl(9).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };

        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Map(vec![
                (Value::from("fg"), Value::from(16316658)),
                (Value::from("bg"), Value::from(2_632_246)),
            ]),
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::HlProbeReply { generation, fg, bg } = msg else {
            unreachable!("expected HlProbeReply, got {msg:?}");
        };
        assert_eq!(generation, 9);
        assert_eq!(fg, Some(16316658));
        assert_eq!(bg, Some(0x282a36));
    }

    /// A remote error on the probe request must resolve the generation
    /// (never leave it permanently unconfirmed) by degrading to "confirmed
    /// unset" -- the safe default -- rather than dropping the reply
    /// entirely.
    #[test]
    fn probe_reply_with_remote_error_degrades_to_confirmed_unset() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.probe_default_hl(1).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };

        let reply = RpcMessage::Response {
            msgid,
            error: Value::from("boom"),
            result: Value::Nil,
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::HlProbeReply { generation, fg, bg } = msg else {
            unreachable!("expected HlProbeReply, got {msg:?}");
        };
        assert_eq!(generation, 1);
        assert_eq!(fg, None);
        assert_eq!(bg, None);
    }

    /// Every diagnostic line this test binary's engines wrote, once
    /// [`capture_diagnostics`] has installed the sink.
    pub(crate) static DIAGNOSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Installs the sink [`DIAGNOSED`] collects from.
    pub(crate) fn capture_diagnostics() {
        crate::set_diagnostics(|line| {
            DIAGNOSED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(line.to_owned());
        });
    }

    /// A failed buffer-list request still resolves its generation, with an
    /// empty list so the picker never waits on it, and leaves a log line
    /// naming the request and nvim's error text.
    #[test]
    fn a_failed_buffer_list_resolves_empty_and_is_logged() {
        capture_diagnostics();
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.request_buffer_list("nvim_exec_lua", vec![], 4711)
            .unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };
        let reply = RpcMessage::Response {
            msgid,
            error: Value::from("Wrong number of arguments"),
            result: Value::Nil,
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::PickerBuffers {
            generation,
            buffers,
        } = msg
        else {
            unreachable!("expected PickerBuffers, got {msg:?}");
        };
        assert_eq!(generation, 4711);
        assert!(buffers.is_empty(), "a failed request listed {buffers:?}");
        let logged = DIAGNOSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(
            logged.iter().any(|line| line.contains("4711")
                && line.contains("BufferList")
                && line.contains("Wrong number of arguments")),
            "the failed buffer list left no log line naming it: {logged:?}"
        );
    }

    /// End-to-end through the reader thread's own routing: a `load_hidden`
    /// reply names a real handle, routes as `Msg::HiddenBufferLoaded`, and
    /// leaves exactly one hold recorded -- releasing it once must delete
    /// (return the buffer); releasing an already-empty path again must not.
    #[test]
    fn a_single_load_hidden_reply_leaves_exactly_one_hold_to_release() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.load_hidden(&abs("one.rs"), 3).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };
        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Map(vec![
                (Value::from("buf"), Value::from(2u64)),
                (Value::from("created"), Value::from(true)),
                (Value::from("changedtick"), Value::from(2u64)),
            ]),
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::HiddenBufferLoaded {
            generation,
            buf,
            created,
            changedtick,
            ..
        } = msg
        else {
            unreachable!("expected HiddenBufferLoaded, got {msg:?}");
        };
        assert_eq!(generation, 3);
        assert_eq!(buf, Some(view_core::msg::BufferHandle(2)));
        assert!(created);
        assert_eq!(changedtick, 2);

        assert_eq!(
            h.note_hidden_release(&abs("one.rs")),
            Some(view_core::msg::BufferHandle(2)),
            "the one hold this reply recorded must delete on its one release"
        );
        assert_eq!(
            h.note_hidden_release(&abs("one.rs")),
            None,
            "a path with no recorded hold left must not report a buffer to delete"
        );
    }

    /// A `release_hidden` call issued before its matching `load_hidden`'s
    /// own reply has even been read off the wire must not orphan the hold.
    /// `load_hidden` takes the hold synchronously at issue time (see
    /// `EngineHandle::note_hidden_acquire`), so the release below always has
    /// a count to decrement -- but the buffer is still unknown at that
    /// point, so it can only leave a zero-count, buffer-unknown entry rather
    /// than delete anything itself. The reader thread finishes the job once
    /// the late reply lands: `resolve_hidden_hold` sees the count already at
    /// zero and reports a buffer to delete, and the reader thread issues
    /// `RELEASE_HIDDEN_CHUNK` for it directly, since no future
    /// `release_hidden` call is ever coming to do it.
    #[test]
    fn a_release_issued_before_its_loads_reply_lands_still_deletes_once_the_reply_arrives() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);
        let mut r = std::io::BufReader::new(peer_read);

        h.load_hidden(&abs("race.rs"), 30).unwrap();
        // released before the load's own request has even been read off the
        // wire below -- the exact overtaking ordering the hold's issue-time
        // acquire exists to survive
        assert!(
            h.release_hidden(&abs("race.rs")).is_ok(),
            "a release with no buffer known yet must not touch the wire at all"
        );

        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, method, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected the load's own Request");
        };
        assert_eq!(method, "nvim_exec_lua", "expected the load_hidden request");

        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Map(vec![
                (Value::from("buf"), Value::from(9u64)),
                (Value::from("created"), Value::from(true)),
                (Value::from("changedtick"), Value::from(1u64)),
            ]),
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        // the late reply's own resolve finds the hold already at zero and
        // must issue the delete itself
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Notification { method, params } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected the reader thread's own delete notification");
        };
        assert_eq!(method, "nvim_exec_lua");
        assert_eq!(
            params.first().and_then(Value::as_str),
            Some(crate::nvim_api::RELEASE_HIDDEN_CHUNK),
            "the reader thread must issue RELEASE_HIDDEN_CHUNK, not some other call"
        );
        let args = params
            .get(1)
            .and_then(Value::as_array)
            .expect("second positional arg is the vararg array");
        assert_eq!(
            args.first().and_then(Value::as_u64),
            Some(9),
            "the delete must target the buffer the late reply named"
        );

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        assert!(
            matches!(msg, Msg::HiddenBufferLoaded { buf: Some(_), .. }),
            "the late reply must still route to the pump even though its hold \
             was already gone by the time it arrived, got {msg:?}"
        );
    }

    /// The refcount half of the same contract: two `load_hidden` replies for
    /// the same path leave a hold count of two, so the first `release_hidden`
    /// must not report anything to delete -- only the second, decrementing
    /// to zero, does. Deleting on the first release (the bug this pins) would
    /// destroy a buffer a second holder still depends on.
    #[test]
    fn two_load_hidden_replies_for_the_same_path_require_two_releases_to_delete() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);
        let mut r = std::io::BufReader::new(peer_read);

        for generation in [10u64, 11u64] {
            h.load_hidden(&abs("two.rs"), generation).unwrap();
            let v = rmpv::decode::read_value(&mut r).unwrap();
            let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
                unreachable!("expected a Request");
            };
            let reply = RpcMessage::Response {
                msgid,
                error: Value::Nil,
                result: Value::Map(vec![
                    (Value::from("buf"), Value::from(4u64)),
                    (Value::from("created"), Value::from(generation == 10)),
                    (Value::from("changedtick"), Value::from(2u64)),
                ]),
            };
            rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
            peer_write.flush().unwrap();
            let msg = rx
                .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
                .unwrap();
            assert!(
                matches!(msg, Msg::HiddenBufferLoaded { buf: Some(_), .. }),
                "expected HiddenBufferLoaded with a handle, got {msg:?}"
            );
        }

        assert_eq!(
            h.note_hidden_release(&abs("two.rs")),
            None,
            "the first release of two holders must not delete -- one holder remains"
        );
        assert_eq!(
            h.note_hidden_release(&abs("two.rs")),
            Some(view_core::msg::BufferHandle(4)),
            "the second release, decrementing to zero, must report the buffer to delete"
        );
    }

    /// A refused or errored `load_hidden` reply names no buffer, and in the
    /// ordinary (non-race) ordering `release_hidden` runs after that reply
    /// has already landed -- `hold.buf` stays `None` forever, so without
    /// tracking that the reply itself arrived, `take_hidden_delete` would
    /// bail on every call for this path and the entry would sit in the map
    /// for the rest of the connection's life. `resolve_hidden_hold` marking
    /// the hold `answered` regardless of what it decoded is what lets the
    /// zero-count, buffer-unknown entry be removed once `release_hidden`
    /// brings the count down, rather than waiting forever for a buffer that
    /// is never coming.
    #[test]
    fn a_refused_loads_entry_is_removed_once_its_one_release_lands() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);
        let mut r = std::io::BufReader::new(peer_read);

        h.load_hidden(&abs("refused.rs"), 40).unwrap();
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };
        let reply = RpcMessage::Response {
            msgid,
            error: Value::from("boom"),
            result: Value::Nil,
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        assert!(
            matches!(msg, Msg::HiddenBufferLoaded { buf: None, .. }),
            "an error reply must still route as HiddenBufferLoaded with no buffer, got {msg:?}"
        );

        assert_eq!(
            h.note_hidden_release(&abs("refused.rs")),
            None,
            "a refused load has no buffer to delete"
        );
        assert!(
            !h.hidden_bufs
                .lock()
                .unwrap()
                .contains_key(&abs("refused.rs")),
            "the entry must be removed once its one release lands, not left \
             behind for the rest of the connection's life"
        );
    }

    /// The ordering `note_hidden_acquire_failed` used to get wrong: a first
    /// `load_hidden` for a path is still in flight (its request on the wire,
    /// no reply yet) when a second `load_hidden` for the *same* path fails
    /// to reach the wire at all (the connection closes between the two).
    /// Gating removal on `hold.buf.is_none()` (the predicate this pins
    /// against) cannot tell that still-in-flight first call apart from
    /// "nothing is ever coming" and deletes the shared entry out from under
    /// it; gating on `!hold.answered` (what `note_hidden_acquire_failed` now
    /// shares with `note_hidden_release`/`resolve_hidden_hold` via
    /// `take_hidden_delete`) leaves it for the first call's reply, which
    /// still lands afterward and must resolve and remove it normally.
    #[test]
    fn a_second_loads_send_failure_does_not_orphan_the_first_loads_still_pending_reply() {
        let (h, _pump, peer_read, peer_write) = pumped_peer();
        let path = &abs("orphan-guard-r3.rs");

        h.load_hidden(path, 50).unwrap();
        // brings the first load's hold to a zero count with no reply landed
        // yet -- the exact state `note_hidden_acquire_failed`'s old
        // `hold.buf.is_none()` gate could not tell apart from "nothing is
        // ever coming"
        assert!(
            h.release_hidden(path).is_ok(),
            "a release with no buffer known yet must not touch the wire at all"
        );

        // severs both directions so the reader thread's own EOF closes the
        // connection deterministically, the same pattern
        // `is_closed_reads_true_by_the_time_a_pending_waiter_has_been_failed`
        // uses -- a blocking call on the now-dead connection cannot return
        // until that close has actually happened
        drop(peer_write);
        drop(peer_read);
        let err = h.request("nvim_get_mode", vec![]).unwrap_err();
        assert!(matches!(err, EngineError::Closed), "{err:?}");
        assert!(h.is_closed());

        // a second, unrelated load_hidden for the same path: its own
        // request never reaches the wire (the connection is already
        // closed), driving `note_hidden_acquire_failed` for a path whose
        // first load is still unanswered
        assert!(
            matches!(h.load_hidden(path, 51), Err(EngineError::Closed)),
            "a load_hidden on a closed connection must fail deterministically"
        );
        assert!(
            h.hidden_bufs.lock().unwrap().contains_key(path),
            "the first load's still-unanswered hold must survive the second \
             load's unrelated send failure"
        );
    }

    #[test]
    fn request_heartbeat_sends_the_pinned_wire_shape() {
        let (h, _pump, peer_read, _peer_write) = pumped_peer();
        h.request_heartbeat(3).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { method, params, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };
        assert_eq!(method, "nvim_get_mode");
        assert!(params.is_empty(), "{params:?}");
    }

    /// End-to-end through the reader thread's own routing: the
    /// acknowledgement arrives on the pump's sink tagged with the exact
    /// generation the probe was issued for, which is the whole payload a
    /// liveness watch reads.
    #[test]
    fn heartbeat_reply_routes_heartbeatreply_with_the_generation_it_was_issued_for() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.request_heartbeat(7).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };

        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Map(vec![
                (Value::from("mode"), Value::from("n")),
                (Value::from("blocking"), Value::from(false)),
            ]),
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::HeartbeatReply { generation } = msg else {
            unreachable!("expected HeartbeatReply, got {msg:?}");
        };
        assert_eq!(generation, 7);
    }

    /// The arming is a request so that a chunk which never armed is heard:
    /// nothing else on the wire says so -- an error inside `nvim_exec_lua`
    /// reaches neither `:messages` nor `v:errmsg` -- and view holds a float
    /// off the screen until this question is answered.
    #[test]
    fn an_error_arming_the_sink_reading_answers_that_nobody_stands_there() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.read_notify_sink(7).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, method, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("the arming is a request, not a notification");
        };
        assert_eq!(method, "nvim_exec_lua");

        let reply = RpcMessage::Response {
            msgid,
            error: Value::from("Vim:E5108: Error executing lua"),
            result: Value::Nil,
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::NotifySinkRead { foreign } = msg else {
            unreachable!("expected NotifySinkRead, got {msg:?}");
        };
        assert!(
            !foreign,
            "a reading that never armed found nobody standing there"
        );

        // and a success reply carries nothing the `notify_sink`
        // notifications do not: routing one would answer the reading before
        // it has been taken, which is the same wrong answer with better
        // manners
        h.read_notify_sink(7).unwrap();
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };
        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Nil,
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            rx.try_recv().is_err(),
            "an armed reading answers with its own notification, not with its ack"
        );
    }

    /// An engine that answers with an error answered: the reply resolves
    /// the generation exactly as a successful one does, since the probe
    /// asks whether anything comes back at all and this did.
    #[test]
    fn a_heartbeat_reply_carrying_a_remote_error_still_acknowledges_the_generation() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        h.request_heartbeat(2).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected a Request");
        };

        let reply = RpcMessage::Response {
            msgid,
            error: Value::from("boom"),
            result: Value::Nil,
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::HeartbeatReply { generation } = msg else {
            unreachable!("expected HeartbeatReply, got {msg:?}");
        };
        assert_eq!(generation, 2);
    }

    /// The lock-free reading and the locked one never disagree: by the time
    /// a drained waiter has been told the connection is closed, the flag an
    /// observer reads without the lock already says so.
    #[test]
    fn is_closed_reads_true_by_the_time_a_pending_waiter_has_been_failed() {
        let (h, _pump, peer_read, peer_write) = pumped_peer();
        assert!(!h.is_closed());
        drop(peer_write);
        drop(peer_read);
        let err = h.request("nvim_get_mode", vec![]).unwrap_err();
        assert!(matches!(err, EngineError::Closed), "{err:?}");
        assert!(h.is_closed());
    }

    /// The reader routes a bridge notification the whole way through to the
    /// runtime's sink, not merely as far as a decoder: the wire method name
    /// and the event name are two separate strings a refactor can drift
    /// apart, and nothing else in the build would notice.
    #[test]
    fn a_bridge_colorscheme_notification_reaches_the_sink_as_a_typed_message() {
        let (_h, pump, _peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);

        let notif = RpcMessage::Notification {
            method: "view_bridge".into(),
            params: vec![Value::from("colorscheme"), Value::from("dracula")],
        };
        rmpv::encode::write_value(&mut peer_write, &notif.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::ColorSchemeChanged { name } = msg else {
            unreachable!("expected ColorSchemeChanged, got {msg:?}");
        };
        assert_eq!(name, "dracula");
    }

    /// A scheme's reading reaches the runtime inside the batch whose
    /// highlights it belongs with. nvim writes the `ColorScheme`
    /// notification ahead of the redraw that repaints the scheme, and a
    /// reading sent on as a message of its own is applied, and painted,
    /// on whichever side of that batch the loop happens to drain it.
    #[test]
    fn a_colorscheme_reading_is_drained_with_the_redraw_that_follows_it() {
        let (_h, pump, _peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let (dpump, _cutover) = pump.attach_sink(tx);
        let reading = Value::Map(vec![
            (Value::from("fg"), Value::from(0xff_d700)),
            (Value::from("function"), Value::from(0xff_ffff)),
        ]);
        for notif in [
            RpcMessage::Notification {
                method: "view_bridge".into(),
                params: vec![Value::from("colorscheme"), Value::from("blue"), reading],
            },
            RpcMessage::Notification {
                method: "redraw".into(),
                params: vec![
                    Value::Array(vec![
                        Value::from("default_colors_set"),
                        Value::Array(vec![
                            Value::from(0xff_d700),
                            Value::from(0x87),
                            Value::from(-1),
                            Value::from(0),
                            Value::from(0),
                        ]),
                    ]),
                    Value::Array(vec![Value::from("flush"), Value::Array(Vec::new())]),
                ],
            },
        ] {
            rmpv::encode::write_value(&mut peer_write, &notif.to_value()).unwrap();
        }
        peer_write.flush().unwrap();

        let deadline = view_test_support::host_deadline(Duration::from_secs(2));
        let mut drained = Vec::new();
        while !drained.contains(&UiEvent::Flush) {
            let _ = rx.recv_timeout(deadline).unwrap();
            drained.extend(dpump.take_damage());
        }
        assert_eq!(
            drained,
            vec![
                UiEvent::SchemeRead(view_core::hl::SchemeReading {
                    fg: Some(0xff_d700),
                    function_fg: Some(0xff_ffff),
                    ..Default::default()
                }),
                UiEvent::DefaultColorsSet {
                    fg: Some(0xff_d700),
                    bg: Some(0x87),
                    sp: None,
                },
                UiEvent::Flush,
            ],
            "the reading and the batch it precedes drain as one"
        );
    }

    /// The launch reading reaches the redraw stream and is logged as no
    /// event the decoder refused: it has no message to decode into, and a
    /// line per launch saying so would point a triage read at nothing.
    #[test]
    fn a_launch_reading_is_folded_and_not_logged_as_undecoded() {
        capture_diagnostics();
        let (_h, pump, _peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let (dpump, _cutover) = pump.attach_sink(tx);
        for notif in [
            RpcMessage::Notification {
                method: "view_bridge".into(),
                params: vec![
                    Value::from("launch_scheme"),
                    Value::from("default"),
                    Value::Map(Vec::new()),
                ],
            },
            RpcMessage::Notification {
                method: "redraw".into(),
                params: vec![Value::Array(vec![
                    Value::from("flush"),
                    Value::Array(Vec::new()),
                ])],
            },
        ] {
            rmpv::encode::write_value(&mut peer_write, &notif.to_value()).unwrap();
        }
        peer_write.flush().unwrap();

        let deadline = view_test_support::host_deadline(Duration::from_secs(2));
        let mut drained = Vec::new();
        while !drained.contains(&UiEvent::Flush) {
            let _ = rx.recv_timeout(deadline).unwrap();
            drained.extend(dpump.take_damage());
        }
        assert_eq!(
            drained,
            vec![
                UiEvent::SchemeRead(view_core::hl::SchemeReading::default()),
                UiEvent::Flush,
            ]
        );
        let logged = DIAGNOSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(
            !logged.iter().any(|line| line.contains("launch_scheme")),
            "the folded launch reading was logged as undecoded: {logged:?}"
        );
    }

    /// The two events that carry a reading decode one: `colorscheme`, and
    /// `launch_scheme`, the reading `VimEnter` sends for the scheme the
    /// config left in force. No other event does, and neither does a
    /// payload that is not a reading.
    #[test]
    fn only_a_scheme_event_with_a_reading_decodes_one() {
        let read = |params: &[Value]| decode_scheme_reading(params);
        let reading = || Value::Map(vec![(Value::from("function"), Value::from(0xff_ffff))]);
        let decoded = Some(UiEvent::SchemeRead(view_core::hl::SchemeReading {
            function_fg: Some(0xff_ffff),
            ..Default::default()
        }));
        for event in ["colorscheme", "launch_scheme"] {
            assert_eq!(
                read(&[Value::from(event), Value::from("blue"), reading()]),
                decoded,
                "`{event}` carries a reading"
            );
        }
        assert!(read(&[Value::from("colorscheme"), Value::from("blue")]).is_none());
        assert!(read(&[Value::from("colorscheme"), Value::from("blue"), Value::Nil]).is_none());
        assert!(
            read(&[
                Value::from("colorscheme"),
                Value::from("blue"),
                Value::Array(vec![Value::from(1)])
            ])
            .is_none(),
            "an array holding anything is no reading"
        );
        assert!(read(&[Value::from("buffer"), Value::from("a.rs"), reading()]).is_none());
        assert_eq!(
            read(&[
                Value::from("colorscheme"),
                Value::from("blue"),
                Value::Array(Vec::new())
            ]),
            Some(UiEvent::SchemeRead(view_core::hl::SchemeReading::default())),
            "a reading with every key missing is every colour unset"
        );
    }

    /// The positive control for the guard below: a buffer with a recorded
    /// generation decodes to `Msg::BufTextChanged` stamped with that exact
    /// generation, proving the map lookup itself works before the next test
    /// proves what happens when it misses.
    #[test]
    fn a_buf_lines_event_for_an_attached_buffer_decodes_stamped_with_its_generation() {
        let attached: Mutex<HashMap<u64, AttachedBuf>> = Mutex::new(HashMap::from([(
            1,
            AttachedBuf {
                generation: 42,
                desynced: false,
            },
        )]));
        let params = vec![
            Value::Ext(0, vec![1]),
            Value::from(9u64),
            Value::from(0u64),
            Value::from(1u64),
            Value::Array(vec![Value::from("x")]),
            Value::from(false),
        ];

        let msg = decode_buf_lines_event(&params, &attached);

        let Some(Msg::BufTextChanged {
            buf,
            generation,
            desynced,
            ..
        }) = msg
        else {
            unreachable!("expected a decoded BufTextChanged, got {msg:?}");
        };
        assert_eq!(buf, view_core::msg::BufferHandle(1));
        assert_eq!(generation, 42);
        assert!(!desynced, "a clean entry must decode with desynced: false");
    }

    /// The mutation-check disconfirm: a buffer with NO recorded generation
    /// -- never attached, or attached and then detached before this event
    /// arrived -- must decode to nothing, never fall back to a default
    /// generation. A stray event racing a detach is exactly the race
    /// `decode_buf_lines_event`'s own doc names; this proves the guard that
    /// defends against it actually drops the event instead of resurrecting
    /// it under a made-up generation.
    #[test]
    fn a_buf_lines_event_for_a_buffer_with_no_recorded_generation_decodes_to_nothing() {
        let attached: Mutex<HashMap<u64, AttachedBuf>> = Mutex::new(HashMap::new());
        let params = vec![
            Value::Ext(0, vec![1]),
            Value::from(9u64),
            Value::from(0u64),
            Value::from(1u64),
            Value::Array(vec![Value::from("x")]),
            Value::from(false),
        ];

        assert!(
            decode_buf_lines_event(&params, &attached).is_none(),
            "an event for a buffer with no recorded generation must decode to nothing"
        );
    }

    /// A malformed event (`lastline` arriving as `-1`, which `.as_u64()`
    /// refuses) for a buffer that IS attached must not merely drop silently
    /// -- it marks the entry desynced, so the next successfully decoded
    /// event for this same buffer owns up to the gap instead of folding in
    /// as if nothing was missed.
    #[test]
    fn a_malformed_event_on_an_attached_buffer_marks_it_desynced_for_the_next_event() {
        let attached: Mutex<HashMap<u64, AttachedBuf>> = Mutex::new(HashMap::from([(
            1,
            AttachedBuf {
                generation: 7,
                desynced: false,
            },
        )]));
        let malformed_params = vec![
            Value::Ext(0, vec![1]),
            Value::from(9u64),
            Value::from(0u64),
            Value::Integer((-1i64).into()),
            Value::Array(vec![Value::from("x")]),
            Value::from(false),
        ];
        assert!(
            decode_buf_lines_event(&malformed_params, &attached).is_none(),
            "a malformed event still decodes to nothing for THIS event"
        );

        let clean_params = vec![
            Value::Ext(0, vec![1]),
            Value::from(10u64),
            Value::from(0u64),
            Value::from(1u64),
            Value::Array(vec![Value::from("y")]),
            Value::from(false),
        ];
        let msg = decode_buf_lines_event(&clean_params, &attached);
        let Some(Msg::BufTextChanged { desynced, .. }) = msg else {
            unreachable!("expected a decoded BufTextChanged, got {msg:?}");
        };
        assert!(
            desynced,
            "the event following a decode failure must carry desynced: true"
        );

        let msg2 = decode_buf_lines_event(&clean_params, &attached);
        let Some(Msg::BufTextChanged {
            desynced: desynced2,
            ..
        }) = msg2
        else {
            unreachable!("expected a decoded BufTextChanged, got {msg2:?}");
        };
        assert!(
            !desynced2,
            "the desync flag must clear once a delivered event has carried it"
        );
    }

    /// nvim announces an attach with the buffer's tick as soon as the
    /// notify reaches it, and a busy host can deliver that announcement
    /// before the thread that sent the notify runs again. The generation
    /// has to be recorded by then, or the reader finds no entry and drops
    /// the announcement, and a review never learns the tick it attached at.
    #[test]
    fn an_announcement_answering_the_attach_at_once_is_delivered() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);
        let mut r = std::io::BufReader::new(peer_read);

        h.buf_attach_then(view_core::msg::BufferHandle(1), 7, || {
            let notify = RpcMessage::from_value(rmpv::decode::read_value(&mut r).unwrap());
            assert!(
                matches!(
                    notify,
                    Ok(RpcMessage::Notification { ref method, .. })
                        if method == "nvim_buf_attach"
                ),
                "the attach notify reaches the peer first, got {notify:?}"
            );
            let announcement = RpcMessage::Notification {
                method: "nvim_buf_changedtick_event".into(),
                params: vec![Value::Ext(0, vec![1]), Value::from(4u64)],
            };
            rmpv::encode::write_value(&mut peer_write, &announcement.to_value()).unwrap();
            peer_write.flush().unwrap();
            // The reader answers requests in arrival order, so this reply
            // means the announcement before it has been decoded.
            write_request(&mut peer_write, 1, "barrier_method");
            let reply = RpcMessage::from_value(rmpv::decode::read_value(&mut r).unwrap());
            assert!(
                matches!(reply, Ok(RpcMessage::Response { msgid: 1, .. })),
                "the barrier gets its auto-reply, got {reply:?}"
            );
        })
        .unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        assert!(
            matches!(
                msg,
                Msg::BufTextChanged {
                    generation: 7,
                    changedtick: 4,
                    ..
                }
            ),
            "the announcement arrives stamped with the attach's generation, \
             got {msg:?}"
        );
    }

    /// Writes each of `events` as a notification, then a request whose
    /// reply means the reader has decoded and routed every one of them.
    fn write_events_then_barrier(
        r: &mut impl std::io::Read,
        peer_write: &mut impl Write,
        events: &[(&str, Vec<Value>)],
    ) {
        for (method, params) in events {
            let notif = RpcMessage::Notification {
                method: (*method).into(),
                params: params.clone(),
            };
            rmpv::encode::write_value(peer_write, &notif.to_value()).unwrap();
        }
        write_request(peer_write, 1, "barrier_method");
        loop {
            let v = RpcMessage::from_value(rmpv::decode::read_value(r).unwrap());
            if matches!(v, Ok(RpcMessage::Response { msgid: 1, .. })) {
                break;
            }
        }
    }

    /// nvim confirms a detach view sent with `nvim_buf_detach_event`, and
    /// the confirmation can reach the reader after the next attach of the
    /// same buffer is recorded. It answers the old attach and leaves the
    /// new one live.
    #[test]
    fn a_detach_confirmation_after_the_next_attach_leaves_that_attach_live() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);
        let mut r = std::io::BufReader::new(peer_read);
        let buf = view_core::msg::BufferHandle(1);

        h.note_buf_attach(1, 7);
        h.buf_detach(buf).unwrap();
        h.buf_attach(buf, 8).unwrap();
        write_events_then_barrier(
            &mut r,
            &mut peer_write,
            &[
                ("nvim_buf_detach_event", vec![Value::Ext(0, vec![1])]),
                (
                    "nvim_buf_changedtick_event",
                    vec![Value::Ext(0, vec![1]), Value::from(5u64)],
                ),
            ],
        );

        let routed: Vec<Msg> = rx.try_iter().collect();
        assert!(
            matches!(
                routed.as_slice(),
                [Msg::BufTextChanged {
                    generation: 8,
                    changedtick: 5,
                    ..
                }]
            ),
            "only the new attach's announcement arrives, got {routed:?}"
        );
    }

    /// nvim sends no confirmation for a detach of a buffer it holds no
    /// subscription for (`buf_updates_unregister` returns early), so such a
    /// detach owes nothing and a later detach nvim makes on its own is
    /// still reported.
    #[test]
    fn a_detach_of_a_buffer_never_attached_owes_no_confirmation() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel(64);
        let _dpump = pump.attach_sink(tx);
        let mut r = std::io::BufReader::new(peer_read);
        let buf = view_core::msg::BufferHandle(1);

        h.buf_detach(buf).unwrap();
        h.buf_attach(buf, 8).unwrap();
        write_events_then_barrier(
            &mut r,
            &mut peer_write,
            &[("nvim_buf_detach_event", vec![Value::Ext(0, vec![1])])],
        );

        let routed: Vec<Msg> = rx.try_iter().collect();
        assert!(
            matches!(routed.as_slice(), [Msg::BufDetached { generation: 8, .. }]),
            "nvim's own detach of the new attach is reported, got {routed:?}"
        );
    }

    /// An attach whose notify cannot be sent leaves no record: nvim never
    /// heard of it, so nothing would ever detach it.
    #[test]
    fn an_attach_that_cannot_be_sent_records_nothing() {
        let (h, _pump, peer_read, _peer_write) = pumped_peer();
        drop(peer_read);
        let err = h
            .request("nvim_get_mode", vec![])
            .expect_err("a request down a pipe with no reader cannot be answered");
        assert!(matches!(err, EngineError::Closed), "got {err:?}");

        let attached = h.buf_attach_then(view_core::msg::BufferHandle(1), 7, || {
            panic!("sent on a closed connection")
        });

        assert!(
            matches!(attached, Err(EngineError::Closed)),
            "got {attached:?}"
        );
        assert!(
            !h.attached_bufs.lock().unwrap().contains_key(&1),
            "the failed attach left its record behind"
        );
    }

    /// The drop-at-sink half of the desync contract, not merely the
    /// decode-failure half the tests above cover: a `nvim_buf_lines_event`
    /// that decodes cleanly but loses its `try_send` race against a full
    /// sink must still mark the entry desynced. This drives the actual
    /// reader thread's `route_msg`-failure branch through a genuinely full
    /// `PumpShared` sink (the established idiom from
    /// `full_channel_on_view_vim_enter_delivers_fatal_reason_naming_the_method`),
    /// unlike the tests above which call `decode_buf_lines_event` directly
    /// and so can never observe this branch at all.
    #[test]
    fn a_buf_lines_event_dropped_by_a_full_sink_marks_the_buffer_desynced_for_the_next_delivered_event(
    ) {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        h.note_buf_attach(1, 7);
        let (tx, rx) = mpsc::sync_channel::<Msg>(1);
        let _dpump = pump.attach_sink(tx.clone());

        write_request(&mut peer_write, 1, "barrier_method");
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        assert_eq!(
            RpcMessage::from_value(v).unwrap(),
            RpcMessage::Response {
                msgid: 1,
                error: Value::from("method not supported"),
                result: Value::Nil,
            },
            "barrier request must get the ordinary auto-reply before the \
             reader is trusted to be idle and waiting for the next message"
        );

        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");

        let dropped_notif = RpcMessage::Notification {
            method: "nvim_buf_lines_event".into(),
            params: vec![
                Value::Ext(0, vec![1]),
                Value::from(9u64),
                Value::from(0u64),
                Value::from(1u64),
                Value::Array(vec![Value::from("dropped")]),
                Value::from(false),
            ],
        };
        rmpv::encode::write_value(&mut peer_write, &dropped_notif.to_value()).unwrap();
        peer_write.flush().unwrap();
        std::thread::sleep(Duration::from_millis(50));

        assert!(
            matches!(
                rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
                    .unwrap(),
                Msg::Resized { .. }
            ),
            "dummy fill must be the first message drained, proving the real \
             event above genuinely lost its try_send race instead of landing \
             in the channel"
        );

        let clean_notif = RpcMessage::Notification {
            method: "nvim_buf_lines_event".into(),
            params: vec![
                Value::Ext(0, vec![1]),
                Value::from(10u64),
                Value::from(0u64),
                Value::from(1u64),
                Value::Array(vec![Value::from("clean")]),
                Value::from(false),
            ],
        };
        rmpv::encode::write_value(&mut peer_write, &clean_notif.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::BufTextChanged { desynced, .. } = msg else {
            unreachable!("expected BufTextChanged, got {msg:?}");
        };
        assert!(
            desynced,
            "the event following a drop-at-sink must carry desynced: true, the \
             same as a decode failure would"
        );
    }

    /// The must-deliver half of `Msg::BufDetached`'s contract: a nvim-
    /// initiated detach that loses its `try_send` race against a full sink
    /// must not be dropped the way `Msg::BufTextChanged` tolerates (there is
    /// no "next event for this buffer" once the map entry is gone -- see
    /// `PumpShared::route_buf_detached`'s own doc comment). It is parked
    /// instead, and the very next routing attempt of ANY message -- not
    /// only another detach -- must flush it first, ahead of whatever that
    /// other message is.
    #[test]
    fn a_dropped_buf_detached_is_parked_and_flushed_by_the_next_routed_message() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        h.note_buf_attach(1, 7);
        let (tx, rx) = mpsc::sync_channel::<Msg>(1);
        let _dpump = pump.attach_sink(tx.clone());

        write_request(&mut peer_write, 1, "barrier_method");
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        assert_eq!(
            RpcMessage::from_value(v).unwrap(),
            RpcMessage::Response {
                msgid: 1,
                error: Value::from("method not supported"),
                result: Value::Nil,
            },
            "barrier request must get the ordinary auto-reply before the \
             reader is trusted to be idle and waiting for the next message"
        );

        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");

        let detach_notif = RpcMessage::Notification {
            method: "nvim_buf_detach_event".into(),
            params: vec![Value::Ext(0, vec![1])],
        };
        rmpv::encode::write_value(&mut peer_write, &detach_notif.to_value()).unwrap();
        peer_write.flush().unwrap();
        std::thread::sleep(Duration::from_millis(50));

        assert!(
            matches!(
                rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
                    .unwrap(),
                Msg::Resized { .. }
            ),
            "dummy fill must be the first message drained, proving the detach \
             above genuinely lost its try_send race instead of landing in the \
             channel"
        );

        // any other routed message -- a view_bridge notification, nothing
        // to do with buffers or detaches -- must still flush the parked
        // BufDetached first, ahead of itself
        let bridge_notif = RpcMessage::Notification {
            method: "view_bridge".into(),
            params: vec![Value::from("colorscheme"), Value::from("dracula")],
        };
        rmpv::encode::write_value(&mut peer_write, &bridge_notif.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::BufDetached { buf, generation } = msg else {
            unreachable!("expected the parked Msg::BufDetached to be flushed first, got {msg:?}");
        };
        assert_eq!(buf, view_core::msg::BufferHandle(1));
        assert_eq!(generation, 7);
    }

    /// The same must-deliver contract for an agent's filesystem answer,
    /// pinned at the *dispatch arm* rather than at `route_ai_fs` itself:
    /// `route_msg` in that arm compiles, keeps the whole never-drop
    /// mechanism covered, and still discards the answer the moment the
    /// sink is full -- which is precisely when a grid flood makes it
    /// full. The agent then waits on a JSON-RPC request nothing
    /// re-issues, and the hidden buffer behind it is held for the rest of
    /// the run.
    #[test]
    fn a_dropped_ai_fs_reply_is_parked_and_flushed_by_the_next_routed_message() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel::<Msg>(1);
        let _dpump = pump.attach_sink(tx.clone());

        h.request_ai_fs("nvim_exec_lua", vec![], 77, false).unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected the fs request to reach the peer");
        };

        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");

        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Map(vec![
                (Value::from("ok"), Value::from(true)),
                (
                    Value::from("lines"),
                    Value::Array(vec![Value::from("alpha")]),
                ),
                (Value::from("eol"), Value::from(true)),
            ]),
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();
        std::thread::sleep(Duration::from_millis(50));

        assert!(
            matches!(
                rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
                    .unwrap(),
                Msg::Resized { .. }
            ),
            "dummy fill must be the first message drained, proving the answer \
             above genuinely lost its try_send race instead of landing in the \
             channel"
        );

        let bridge_notif = RpcMessage::Notification {
            method: "view_bridge".into(),
            params: vec![Value::from("colorscheme"), Value::from("dracula")],
        };
        rmpv::encode::write_value(&mut peer_write, &bridge_notif.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::AiFsReadReply { request_id, result } = msg else {
            unreachable!("expected the parked Msg::AiFsReadReply to be flushed first, got {msg:?}");
        };
        assert_eq!(request_id, 77);
        assert_eq!(result.unwrap(), "alpha\n");
    }

    /// The same must-deliver contract for `Msg::CheckTimeReply`: a dropped
    /// reply here is a missed conflict, not merely a stale one (see
    /// `PumpShared::route_checktime`'s own doc), so it must survive a full
    /// sink the identical way an agent's filesystem answer does.
    #[test]
    fn a_dropped_checktime_reply_is_parked_and_flushed_by_the_next_routed_message() {
        let (h, pump, peer_read, mut peer_write) = pumped_peer();
        let (tx, rx) = mpsc::sync_channel::<Msg>(1);
        let _dpump = pump.attach_sink(tx.clone());

        h.checktime(91, &["conflict.rs".to_string()], false)
            .unwrap();
        let mut r = std::io::BufReader::new(peer_read);
        let v = rmpv::decode::read_value(&mut r).unwrap();
        let RpcMessage::Request { msgid, .. } = RpcMessage::from_value(v).unwrap() else {
            unreachable!("expected the checktime request to reach the peer");
        };

        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");

        let reply = RpcMessage::Response {
            msgid,
            error: Value::Nil,
            result: Value::Map(vec![(
                Value::from("results"),
                Value::Array(vec![Value::Map(vec![
                    (Value::from("found"), Value::from(true)),
                    (Value::from("fired"), Value::from(true)),
                ])]),
            )]),
        };
        rmpv::encode::write_value(&mut peer_write, &reply.to_value()).unwrap();
        peer_write.flush().unwrap();
        std::thread::sleep(Duration::from_millis(50));

        assert!(
            matches!(
                rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
                    .unwrap(),
                Msg::Resized { .. }
            ),
            "dummy fill must be the first message drained, proving the reply \
             above genuinely lost its try_send race instead of landing in the \
             channel"
        );

        let bridge_notif = RpcMessage::Notification {
            method: "view_bridge".into(),
            params: vec![Value::from("colorscheme"), Value::from("dracula")],
        };
        rmpv::encode::write_value(&mut peer_write, &bridge_notif.to_value()).unwrap();
        peer_write.flush().unwrap();

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(2)))
            .unwrap();
        let Msg::CheckTimeReply {
            request_id,
            results,
        } = msg
        else {
            unreachable!(
                "expected the parked Msg::CheckTimeReply to be flushed first, got {msg:?}"
            );
        };
        assert_eq!(request_id, 91);
        assert_eq!(
            results,
            vec![(
                std::path::PathBuf::from("conflict.rs"),
                view_core::msg::CheckTimeOutcome::Conflict
            )]
        );
    }

    /// A trigger the bridge carries for a consumer this build does not have
    /// yet must be dropped, not routed as something else: the registration
    /// is deliberately wider than the set of consumers.
    #[test]
    fn a_bridge_event_with_no_consumer_decodes_to_nothing() {
        assert!(
            decode_bridge_event(&[Value::from("not-an-event"), Value::from("x")]).is_none(),
            "an unrecognized event has no consumer in this build and must not route"
        );
    }

    #[test]
    fn a_bridge_diagnostics_event_decodes_error_and_warning_counts() {
        let decoded =
            decode_bridge_event(&[Value::from("diagnostics"), Value::from(2), Value::from(1)]);
        assert!(
            matches!(
                decoded,
                Some(Msg::DiagnosticsChanged {
                    errors: 2,
                    warnings: 1
                })
            ),
            "got {decoded:?}"
        );
    }

    /// The registration's two answers, off one reply: the claim rows and the
    /// `:` reading the palette's speculation is gated on.
    #[test]
    fn a_mapping_reply_decodes_its_claims_and_its_colon_reading() {
        let reply = Value::Map(vec![
            (
                Value::from(crate::nvim_api::MAPPINGS_CLAIMS_KEY),
                Value::Array(vec![Value::Map(vec![
                    (Value::from("feature"), Value::from("picker")),
                    (Value::from("lhs"), Value::from("<leader>ff")),
                    (Value::from("had_user_mapping"), Value::from(true)),
                    (Value::from("keys"), Value::from("<Space>ff")),
                ])]),
            ),
            (
                Value::from(crate::nvim_api::MAPPINGS_COLON_KEY),
                Value::from(true),
            ),
        ]);

        let report = super::decode::decode_mapping_report(&reply);

        assert_eq!(report.claimed.len(), 1);
        assert_eq!(report.claimed[0].lhs, "<leader>ff");
        assert_eq!(report.claimed[0].keys.as_deref(), Some("<Space>ff"));
        assert!(report.colon_mapped);
    }

    /// A claim's verb and the mapping it displaced, and whose each of the
    /// user's own keys is, decode from the rows the chunk writes. A row
    /// with no label is no owner, and keeps its place.
    #[test]
    fn a_mapping_reply_decodes_verbs_and_owners() {
        let owner = |label: &str, script: &str| {
            Value::Map(vec![
                (Value::from("label"), Value::from(label)),
                (Value::from("script"), Value::from(script)),
            ])
        };
        let row = |lhs: &str, label: &str, buffer: bool| {
            Value::Map(vec![
                (Value::from("lhs"), Value::from(lhs)),
                (Value::from("label"), Value::from(label)),
                (Value::from("buffer"), Value::from(buffer)),
            ])
        };
        let reply = Value::Map(vec![
            (
                Value::from(crate::nvim_api::MAPPINGS_CLAIMS_KEY),
                Value::Array(vec![Value::Map(vec![
                    (Value::from("feature"), Value::from("picker")),
                    (Value::from("lhs"), Value::from("<leader>fg")),
                    (Value::from("verb"), Value::from("grep")),
                    (
                        Value::from("displaced"),
                        owner("Live grep", "lua/keys.lua:3"),
                    ),
                ])]),
            ),
            (
                Value::from(crate::nvim_api::MAPPINGS_USER_KEYS_KEY),
                Value::Array(vec![Value::from("gd"), Value::from("<Space>x")]),
            ),
            (
                Value::from("user_owners"),
                Value::Array(vec![
                    row("<Space>x", "Explore", false),
                    owner("no lhs", "lua/lsp.lua:9"),
                    Value::Map(Vec::new()),
                    row("gd", "Goto definition", true),
                ]),
            ),
        ]);

        let report = super::decode::decode_mapping_report(&reply);

        let claim = &report.claimed[0];
        assert_eq!(claim.verb, "grep");
        let displaced = claim.displaced.as_ref().expect("a displaced owner");
        assert_eq!(displaced.label, "Live grep");
        assert_eq!(displaced.script.as_deref(), Some("lua/keys.lua:3"));
        let owners: Vec<_> = report
            .user_keys
            .owners
            .iter()
            .map(|(lhs, owner)| (lhs.as_str(), owner.label.as_str(), owner.buffer))
            .collect();
        assert_eq!(
            owners,
            [
                ("<Space>x", "Explore", false),
                ("gd", "Goto definition", true)
            ],
            "each row pairs with its own lhs, in whatever order the reply \
             holds them, and a row that names no key is dropped"
        );
        let short = Value::Map(vec![
            (
                Value::from(crate::nvim_api::MAPPINGS_USER_KEYS_KEY),
                Value::Array(vec![Value::from("<Space>x"), Value::from("gd")]),
            ),
            (
                Value::from("user_owners"),
                Value::Array(vec![row("gd", "Goto definition", false)]),
            ),
        ]);
        let keys = super::decode::decode_mapping_report(&short).user_keys;
        assert_eq!(keys.owners.len(), 1, "a reply shorter than its keys");
        assert_eq!(keys.owners[0].0, "gd");
    }

    /// A reply carrying no `:` reading at all answers `false`, which is the
    /// reading that leaves the palette speculating: never speculating is the
    /// whole feature withheld on every config, where speculating wrongly
    /// costs the withdraw window on the ones that do map `:`.
    #[test]
    fn a_mapping_reply_missing_its_colon_reading_reads_as_unmapped() {
        let reply = Value::Map(vec![(
            Value::from(crate::nvim_api::MAPPINGS_CLAIMS_KEY),
            Value::Array(Vec::new()),
        )]);

        let report = super::decode::decode_mapping_report(&reply);

        assert!(report.claimed.is_empty());
        assert!(!report.colon_mapped);
    }

    /// The user's own keys decode with `'timeoutlen'`; a negative one says
    /// `'timeout'` is off, and a reply carrying none reads as nvim's
    /// default.
    #[test]
    fn a_mapping_reply_carries_the_users_own_keys_and_timeoutlen() {
        let reply = |timeoutlen: Option<i64>| {
            let mut pairs = vec![(
                Value::from(crate::nvim_api::MAPPINGS_USER_KEYS_KEY),
                Value::Array(vec![Value::from("<Space>fg"), Value::from(3)]),
            )];
            if let Some(ms) = timeoutlen {
                pairs.push((
                    Value::from(crate::nvim_api::MAPPINGS_TIMEOUT_KEY),
                    Value::from(ms),
                ));
            }
            Value::Map(pairs)
        };
        let report = super::decode::decode_mapping_report(&reply(Some(300)));
        assert_eq!(report.user_keys.keys, ["<Space>fg"]);
        assert_eq!(
            report.user_keys.timeoutlen,
            Some(Duration::from_millis(300))
        );
        let report = super::decode::decode_mapping_report(&reply(Some(-1)));
        assert_eq!(report.user_keys.timeoutlen, None);
        let report = super::decode::decode_mapping_report(&reply(None));
        assert_eq!(
            report.user_keys.timeoutlen,
            Some(view_core::msg::DEFAULT_TIMEOUTLEN)
        );
    }

    /// nvim's default `'timeoutlen'` is written once, in `view_core::msg`,
    /// and the decoder reads it from there, so the two cannot part.
    #[test]
    fn the_decoder_spells_no_timeoutlen_of_its_own() {
        let decoder = include_str!("handle/decode.rs");
        let copies: Vec<&str> = decoder
            .lines()
            .filter(|line| {
                line.contains("from_millis(1000)")
                    || (line.contains("timeoutlen") && line.contains("1000"))
                    || line.contains("from_secs(1)")
            })
            .collect();
        assert!(copies.is_empty(), "{copies:#?}");
    }

    /// The late re-read: a plugin that loaded after the registration and
    /// mapped `:` reports on the bridge, and that closes the gate.
    #[test]
    fn a_bridge_colon_mapped_event_decodes_the_late_reading() {
        let decoded = decode_bridge_event(&[Value::from("colon_mapped"), Value::from(true)]);
        assert!(
            matches!(decoded, Some(Msg::ColonMappingRead { mapped: true })),
            "got {decoded:?}"
        );
    }

    /// The user's keys read again after registration arrive on the bridge
    /// in the shape a registration's reply carries them, the command-line
    /// mappings beside them.
    #[test]
    fn a_bridge_user_keys_event_decodes_the_late_reading() {
        let row = |lhs: &str, abbr: bool| {
            Value::Map(vec![
                (Value::from("lhs"), Value::from(lhs)),
                (Value::from("rhs"), Value::from("View ai open")),
                (Value::from("abbr"), Value::from(abbr)),
                (Value::from("noremap"), Value::from(true)),
                (Value::from("expr"), Value::from(false)),
                (Value::from("nowait"), Value::from(!abbr)),
                (Value::from("buffer"), Value::from(abbr)),
            ])
        };
        let decoded = decode_bridge_event(&[
            Value::from("user_keys"),
            Value::Array(vec![Value::from("<Space>fg")]),
            Value::from(300),
            Value::Array(vec![row("vo", true), Value::from(3), row("vv", false)]),
        ]);
        let Some(Msg::UserMappingsRead {
            keys,
            timeoutlen,
            cmdline,
            ..
        }) = &decoded
        else {
            unreachable!("got {decoded:?}");
        };
        assert_eq!(keys, &["<Space>fg"]);
        assert_eq!(*timeoutlen, Some(Duration::from_millis(300)));
        let read: Vec<_> = cmdline
            .iter()
            .map(|map| {
                (
                    map.lhs.as_str(),
                    map.rhs.as_str(),
                    map.abbr,
                    map.noremap,
                    map.nowait,
                    map.buffer,
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                ("vo", "View ai open", true, true, false, true),
                ("vv", "View ai open", false, true, true, false)
            ]
        );

        // a config with no command-line mapping sends an empty Lua table,
        // which crosses as a map
        let decoded = decode_bridge_event(&[
            Value::from("user_keys"),
            Value::Array(Vec::new()),
            Value::from(300),
            Value::Map(Vec::new()),
        ]);
        assert!(
            matches!(&decoded, Some(Msg::UserMappingsRead { cmdline, .. }) if cmdline.is_empty()),
            "got {decoded:?}"
        );
    }

    /// The name the open chunk sends the taken window under, and the
    /// surface id and window it carries: a payload naming no surface of
    /// view's own decodes to nothing, so no pane is released at random.
    #[test]
    fn a_bridge_native_window_taken_event_decodes_the_surface() {
        let decoded = decode_bridge_event(&[
            Value::from("native_window_taken"),
            Value::from("tree"),
            Value::from(1001),
        ]);
        assert!(
            matches!(
                decoded,
                Some(Msg::NativeWindowTaken {
                    surface: view_core::native::geometry::NativeSurface::Tree,
                    win: view_core::events::WinHandle(1001),
                })
            ),
            "got {decoded:?}"
        );
        assert!(
            decode_bridge_event(&[
                Value::from("native_window_taken"),
                Value::from("not-a-surface"),
                Value::from(1001),
            ])
            .is_none(),
            "a payload naming no surface released one anyway"
        );
    }

    /// The event names the Lua in `src/nvim_api.rs` and `src/nvim_api/`
    /// sends on `view_bridge`, sorted and deduplicated: each
    /// `'view_bridge', '<name>'` in an `rpcnotify`, a `send` or a
    /// `send_own`, and each
    /// literal passed to a local function that forwards its parameter as
    /// the name. An `rpcnotify`
    /// naming its event any other way panics, so a new shape is read here
    /// before its event can go unclassified.
    fn bridge_sender_names() -> Vec<String> {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let mut paths = vec![std::path::PathBuf::from(format!("{root}/nvim_api.rs"))];
        paths.extend(
            std::fs::read_dir(format!("{root}/nvim_api"))
                .expect("src/nvim_api is readable")
                .map(|entry| entry.expect("a readable entry").path()),
        );
        let mut names = Vec::new();
        for path in paths {
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
                .replace("\\\"", "'")
                .replace('"', "'");
            // a test below the boundary quotes a sender to assert on it
            let source = source
                .split_once("#[cfg(test)]\nmod tests")
                .map_or(source.as_str(), |(above, _)| above);
            for (at, _) in source.match_indices("'view_bridge',") {
                // `send(...)` and `send_own(...)` notify the views the
                // record names
                let in_notify = source[..at].ends_with("send(")
                    || source[..at].ends_with("send_own(")
                    || source[..at]
                        .rfind("rpcnotify")
                        .is_some_and(|call| !source[call..at].contains(')'));
                // the autocommand group carries the channel's name
                if source[..at].ends_with("nvim_create_augroup(") {
                    continue;
                }
                assert!(
                    in_notify,
                    "{}: the view_bridge literal at byte {at} is in no \
                     rpcnotify call this walk can read",
                    path.display()
                );
                let rest = source[at + "'view_bridge',".len()..].trim_start();
                if let Some(literal) = rest.strip_prefix('\'') {
                    names.push(literal.split('\'').next().unwrap_or("").to_owned());
                    continue;
                }
                let param: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                let wrapper = source[..at]
                    .rfind("local function ")
                    .map(|def| &source[def + "local function ".len()..at])
                    .and_then(|def| def.split_once('('))
                    .filter(|(_, params)| {
                        params
                            .split(')')
                            .next()
                            .is_some_and(|list| list.split(',').any(|p| p.trim() == param))
                    })
                    .map(|(name, _)| name.trim().to_owned())
                    .unwrap_or_else(|| {
                        panic!(
                            "{}: the view_bridge sender at byte {at} names \
                             its event neither as a literal nor through a \
                             local function's parameter",
                            path.display()
                        )
                    });
                for (call, _) in source.match_indices(&format!("{wrapper}('")) {
                    let called = source[..call]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
                    if !called {
                        continue;
                    }
                    let literal = &source[call + wrapper.len() + 2..];
                    names.push(literal.split('\'').next().unwrap_or("").to_owned());
                }
            }
        }
        names.sort_unstable();
        names.dedup();
        names
    }

    /// Every event the Lua sends on `view_bridge` is classified here as
    /// never-drop or best-effort, and routed through a full channel to show
    /// it. A new sender fails until it is listed, so a message nvim sends
    /// once is never left on the route that drops it.
    #[test]
    fn every_bridge_event_is_classified_as_never_drop_or_best_effort() {
        fn s(value: impl Into<Value>) -> Value {
            value.into()
        }
        let v = |items: &[Value]| items.to_vec();
        let float = vec![
            s("float"),
            s(1003),
            s(2),
            s(26.0),
            s(0),
            s(20),
            s(2),
            s(1001),
            s("cmp_menu"),
            s(""),
            s("NW"),
            s(false),
        ];
        let layout = vec![
            s("layout"),
            s(1),
            s(1),
            s(0),
            s(1),
            s(20),
            s(3),
            Value::Array(Vec::new()),
        ];
        // a best-effort row names what sends its state again, so a dropped
        // one is stale only until the next of those
        let events: Vec<(&str, Vec<Value>, bool)> = vec![
            ("colorscheme", v(&[s("colorscheme"), s("x")]), true),
            (
                "colorscheme_failed",
                v(&[s("colorscheme_failed"), s("x")]),
                true,
            ),
            // DiagnosticChanged re-arms the window report, which carries the
            // counts, and every WinEnter and BufEnter sends it again
            ("diagnostics", v(&[s("diagnostics"), s(1), s(2)]), false),
            ("replay_flushed", v(&[s("replay_flushed"), s(1)]), true),
            ("replay_ran", v(&[s("replay_ran"), s(1)]), true),
            ("settle_started", v(&[s("settle_started"), s(1)]), true),
            (
                "startup_prompt",
                v(&[s("startup_prompt"), s(1), s("input")]),
                true,
            ),
            ("settled", v(&[s("settled"), s(10), s(false)]), true),
            ("open", v(&[s("open"), s("/a.png")]), true),
            ("open_settled", v(&[s("open_settled"), s("/a.png")]), true),
            (
                "native_window_closed",
                v(&[s("native_window_closed"), s(1000)]),
                true,
            ),
            (
                "open_pattern_skipped",
                v(&[s("open_pattern_skipped"), s("BufWinEnter"), s("["), s("g")]),
                true,
            ),
            // read again on every BufEnter, DirChanged and FocusGained
            ("git", v(&[s("git"), s("main")]), false),
            // sent again on every BufEnter, BufFilePost, BufWritePost and
            // BufModifiedSet, changed or not
            ("buffer", v(&[s("buffer"), s("a"), s(true)]), false),
            // sent again for the current window on every WinEnter, BufEnter
            // and BufModifiedSet, changed or not
            ("window", window_payload(0), false),
            // the whole list, sent again on every BufAdd, BufDelete, BufEnter
            // and BufModifiedSet
            (
                "buffers",
                v(&[s("buffers"), Value::Array(Vec::new())]),
                false,
            ),
            ("ttimeout", v(&[s("ttimeout"), s("5")]), true),
            ("showtabline", v(&[s("showtabline"), s(2)]), true),
            ("layout", layout, true),
            // every float is reported again on each throttled scan
            ("float", float, false),
            (
                "native_window_taken",
                v(&[s("native_window_taken"), s("tree"), s(1001)]),
                true,
            ),
            (
                "native_window_gone",
                v(&[s("native_window_gone"), s(1001)]),
                true,
            ),
            (
                "channel_held",
                v(&[s("channel_held"), s("winhl"), s("x")]),
                true,
            ),
            ("notify_sink", v(&[s("notify_sink"), s(true)]), true),
            ("line_ran", v(&[s("line_ran"), s("View x")]), true),
            (
                "line_report_restored",
                v(&[s("line_report_restored"), s(1)]),
                true,
            ),
            ("views_attached", v(&[s("views_attached"), s(2)]), true),
            ("colon_mapped", v(&[s("colon_mapped"), s(true)]), true),
            (
                "user_keys",
                v(&[
                    s("user_keys"),
                    Value::Array(Vec::new()),
                    s(300),
                    Value::Map(Vec::new()),
                ]),
                true,
            ),
            (
                "user_owners",
                v(&[s("user_owners"), Value::Array(Vec::new())]),
                true,
            ),
            (
                "far_tree",
                v(&[
                    s("far_tree"),
                    s(1),
                    s("/r"),
                    Value::Array(Vec::new()),
                    s("whole"),
                ]),
                true,
            ),
            (
                "far_git",
                v(&[s("far_git"), s(1), s(""), s(false), s("")]),
                true,
            ),
            (
                "far_files",
                v(&[
                    s("far_files"),
                    s(1),
                    s("/r"),
                    Value::Array(Vec::new()),
                    s("whole"),
                ]),
                true,
            ),
            (
                "far_grep",
                v(&[
                    s("far_grep"),
                    s(1),
                    s("/r"),
                    Value::Array(Vec::new()),
                    Value::Map(Vec::new()),
                    Value::Nil,
                    s(true),
                ]),
                true,
            ),
            (
                "far_preview",
                v(&[s("far_preview"), s(1), Value::Nil]),
                true,
            ),
            ("far_create", v(&[s("far_create"), s(1), s(true)]), true),
            ("far_delete", v(&[s("far_delete"), s(1), s(false)]), true),
            // each throttled scan ends with one
            ("float_sweep", v(&[s("float_sweep")]), false),
        ];

        // the launch reading rides the redraw stream, which drops nothing,
        // and decodes to no message: a `ColorSchemeChanged` would rewrite
        // the theme cache on every launch
        let launch = v(&[s("launch_scheme"), s("default"), Value::Map(Vec::new())]);
        assert!(decode_scheme_reading(&launch).is_some());
        assert!(decode_bridge_event(&launch).is_none());
        let mut listed: Vec<&str> = events
            .iter()
            .map(|(name, ..)| *name)
            .chain(["launch_scheme"])
            .collect();
        listed.sort_unstable();
        let sent = bridge_sender_names();
        assert!(!sent.is_empty(), "no bridge sender read from the Lua");
        assert_eq!(listed, sent, "classify every bridge event here");

        let mut misrouted = Vec::new();
        for (name, params, never_drop) in events {
            let msg = decode_bridge_event(&params).unwrap_or_else(|| panic!("{name} decodes"));
            let shared = crate::damage::PumpShared::new();
            let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
            let (pump, _cutover) = shared.attach_sink(tx);
            shared
                .route_msg(Msg::Resized {
                    width: 9,
                    height: 9,
                })
                .expect("the channel has room for the fill");
            shared.route_bridge(msg);
            let mut arrived = false;
            for _ in 0..3 {
                arrived |= matches!(rx.try_recv(), Ok(msg) if !matches!(msg, Msg::Resized { .. }));
                pump.retry_deferred();
            }
            if arrived != never_drop {
                misrouted.push(name);
            }
        }
        assert!(
            misrouted.is_empty(),
            "routed against the table: {misrouted:?}"
        );
    }

    /// The notification the shipped hand-off chunk sent a real nvim 0.12.4
    /// for `:edit pic.png` (`docs/open-handoff-wire-capture.md`), as the
    /// bytes read off the channel.
    #[test]
    fn a_captured_bridge_open_event_decodes_to_the_path_it_names() {
        const CAPTURED: &str = "9302ab766965775f62726964676592a46f70656ed93c2f726f6f742f2e\
            636c617564652f746d702f73372f6d656469612f6669782f68616e646f66662f\
            726f6f742d3436373631706d762f7069632e706e67";
        let bytes: Vec<u8> = (0..CAPTURED.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&CAPTURED[at..at + 2], 16).unwrap())
            .collect();
        let notification = rmpv::decode::read_value(&mut bytes.as_slice()).unwrap();
        let [kind, method, params] = notification.as_array().unwrap().as_slice() else {
            unreachable!("got {notification:?}");
        };
        assert_eq!(
            (kind.as_u64(), method.as_str()),
            (Some(2), Some("view_bridge"))
        );
        let decoded = decode_bridge_event(params.as_array().unwrap());
        assert!(
            matches!(
                &decoded,
                Some(Msg::OpenHandedOver { path, .. })
                    if path == std::path::Path::new(
                        "/root/.claude/tmp/s7/media/fix/handoff/root-46761pmv/pic.png"
                    )
            ),
            "got {decoded:?}"
        );
    }

    #[test]
    fn a_bridge_open_pattern_skipped_event_decodes_its_autocmd() {
        let decoded = decode_bridge_event(&[
            Value::from("open_pattern_skipped"),
            Value::from("BufWinEnter"),
            Value::from("["),
            Value::from("broken"),
        ]);
        assert!(
            matches!(
                &decoded,
                Some(Msg::OpenPatternSkipped { event, pattern, group })
                    if event == "BufWinEnter" && pattern == "[" && group == "broken"
            ),
            "got {decoded:?}"
        );
    }

    #[test]
    fn a_bridge_git_event_decodes_the_branch_name() {
        let decoded = decode_bridge_event(&[Value::from("git"), Value::from("main")]);
        assert!(
            matches!(decoded, Some(Msg::GitBranchChanged { ref branch }) if branch == "main"),
            "got {decoded:?}"
        );
    }

    #[test]
    fn a_bridge_buffer_event_decodes_the_name_and_modified_flag() {
        let decoded = decode_bridge_event(&[
            Value::from("buffer"),
            Value::from("statusline.rs"),
            Value::from(true),
            Value::from("rust"),
        ]);
        assert!(
            matches!(
                decoded,
                Some(Msg::BufferChanged { ref name, modified: true, ref filetype })
                    if name == "statusline.rs" && filetype == "rust"
            ),
            "got {decoded:?}"
        );
    }

    /// Every field of the window trigger's payload reaches the message,
    /// in the order `REGISTER_WINDOW_STATUS_CHUNK` sends them.
    ///
    /// Positional and same-typed: `buf`, `row`, `col`, `errors` and
    /// `warnings` and `lines` are all plain counts, so a pair swapped
    /// anywhere along the fourteen arguments decodes without complaint and
    /// paints a cursor position that is really a diagnostic count. Every
    /// value here is distinct for that reason, and so are the two strings.
    #[test]
    fn a_window_trigger_decodes_every_field_it_carries() {
        let decoded = decode_bridge_event(&window_payload(1));
        let Some(Msg::WindowStatus { win, status }) = decoded else {
            unreachable!("the window trigger decoded to {decoded:?}")
        };
        assert_eq!(win, view_core::events::WinHandle(1001));
        assert_eq!(status.buf, 7);
        assert_eq!(status.name, "model.rs");
        assert!(status.modified);
        assert_eq!((status.row, status.col), (42, 13));
        assert_eq!((status.errors, status.warnings), (2, 5));
        assert_eq!(status.lines, 90);
        assert_eq!(status.kind, view_core::model::TileKind::LocationList);
        let Some(Msg::WindowStatus { status, .. }) = decode_bridge_event(&window_payload(0)) else {
            unreachable!("a quickfix window decoded to nothing")
        };
        assert_eq!(status.kind, view_core::model::TileKind::Quickfix);
        // `winfixwidth` is the last field, and it is what makes a `nofile`
        // window a sidebar
        let mut payload = window_payload(0);
        payload[9] = Value::from("nofile");
        payload[13] = Value::from(true);
        let Some(Msg::WindowStatus { status, .. }) = decode_bridge_event(&payload) else {
            unreachable!("a fixed-width nofile window decoded to nothing")
        };
        assert_eq!(
            status.kind,
            view_core::model::TileKind::Sidebar {
                filetype: "qf".to_string()
            }
        );
    }

    /// The window trigger's fourteen params for a quickfix window, a
    /// location list where `loclist` is 1, in a window with no
    /// `winfixwidth`.
    fn window_payload(loclist: u64) -> Vec<Value> {
        vec![
            Value::from("window"),
            Value::from(1001_u64),
            Value::from(7_u64),
            Value::from("model.rs"),
            Value::from(true),
            Value::from(42_u64),
            Value::from(13_u64),
            Value::from(2_u64),
            Value::from(5_u64),
            Value::from("quickfix"),
            Value::from("qf"),
            Value::from(loclist),
            Value::from(90_u64),
            Value::from(false),
        ]
    }

    /// A payload one field short is a chunk this build does not know,
    /// which drops, so no position is decoded out of the wrong argument.
    #[test]
    fn a_short_window_trigger_payload_decodes_to_nothing() {
        let mut payload = window_payload(0);
        payload.pop();
        let decoded = decode_bridge_event(&payload);
        assert!(decoded.is_none(), "got {decoded:?}");
    }

    /// The replay's answer carries the flush's generation as a number.
    #[test]
    fn a_bridge_replay_flushed_event_decodes_its_generation() {
        let event = [Value::from("replay_flushed"), Value::from(7)];
        let decoded = decode_bridge_event(&event);
        assert!(
            matches!(decoded, Some(Msg::ReplayFlushed { generation: 7 })),
            "got {decoded:?}"
        );
    }

    /// The start of a flush's callback and of a settle carry their
    /// generation, and a settle carries its milliseconds and whether it
    /// reached its cap.
    #[test]
    fn a_bridge_replay_start_and_settle_time_decode() {
        let ran = decode_bridge_event(&[Value::from("replay_ran"), Value::from(8)]);
        assert!(
            matches!(ran, Some(Msg::ReplayRan { generation: 8 })),
            "got {ran:?}"
        );
        let started = decode_bridge_event(&[Value::from("settle_started"), Value::from(9)]);
        assert!(
            matches!(started, Some(Msg::SettleStarted { generation: 9 })),
            "got {started:?}"
        );
        let settled =
            decode_bridge_event(&[Value::from("settled"), Value::from(1250), Value::from(true)]);
        assert!(
            matches!(settled, Some(Msg::EngineSettled { after, capped: true, prompted: None }) if after.as_millis() == 1250),
            "got {settled:?}"
        );
        let prompted = decode_bridge_event(&[
            Value::from("settled"),
            Value::from(40),
            Value::from(false),
            Value::from("confirm"),
        ]);
        assert!(
            matches!(&prompted, Some(Msg::EngineSettled { prompted: Some(kind), .. }) if kind == "confirm"),
            "got {prompted:?}"
        );
        let prompt = decode_bridge_event(&[
            Value::from("startup_prompt"),
            Value::from(9),
            Value::from("input"),
        ]);
        assert!(
            matches!(&prompt, Some(Msg::StartupPrompt { generation: 9, kind }) if kind == "input"),
            "got {prompt:?}"
        );
    }

    /// The escape timing, whose payload is a string because the chunk
    /// resolves nvim's own two sentinels into it and the wire carries only
    /// the resolved count. Zero is the answer both of them resolve to, and
    /// the reader forces a short run on the pass that read it.
    #[test]
    fn a_bridge_ttimeout_event_decodes_a_wait_and_its_zero() {
        let decoded = decode_bridge_event(&[Value::from("ttimeout"), Value::from("120")]);
        assert!(
            matches!(decoded, Some(Msg::EscapeTimeout(within))
                if within == std::time::Duration::from_millis(120)),
            "got {decoded:?}"
        );
        let at_once = decode_bridge_event(&[Value::from("ttimeout"), Value::from("0")]);
        assert!(
            matches!(at_once, Some(Msg::EscapeTimeout(within))
                if within == std::time::Duration::ZERO),
            "zero is what both of nvim's sentinels resolve to, not an \
             absent wait: {at_once:?}"
        );
        for payload in ["", "-1"] {
            assert!(
                decode_bridge_event(&[Value::from("ttimeout"), Value::from(payload)]).is_none(),
                "a payload the chunk cannot have sent leaves the \
                 reader's own timing in place: {payload:?}"
            );
        }
    }

    /// A `layout` report in the order `layout_report_lua!` sends it: the
    /// tabpage, the generation, the zoomed window, the current window,
    /// `winwidth` before `winheight`, and each window's id, columns, rows,
    /// position, frame (`row`, `col` or none) and squeeze.
    #[test]
    fn a_bridge_layout_event_decodes_in_the_order_it_is_sent() {
        use view_core::native::placement::Frame;
        let decoded = decode_bridge_event(&[
            Value::from("layout"),
            Value::from(1u64),
            Value::from(7u64),
            Value::from(1000u64),
            Value::from(1001u64),
            Value::from(20u64),
            Value::from(3u64),
            Value::Array(vec![
                Value::Array(vec![
                    Value::from(1000u64),
                    Value::from(78u64),
                    Value::from(24u64),
                    Value::from(0u64),
                    Value::from(0u64),
                    Value::from("row"),
                    Value::from(false),
                    Value::from(true),
                ]),
                Value::Array(vec![
                    Value::from(1001u64),
                    Value::from(1u64),
                    Value::from(70_000u64),
                    Value::from(2u64),
                    Value::from(79u64),
                    Value::from(""),
                    Value::from(true),
                    Value::from(false),
                ]),
                Value::Array(vec![
                    Value::from(1002u64),
                    Value::from(40u64),
                    Value::from(10u64),
                    Value::from(14u64),
                    Value::from(0u64),
                    Value::from("col"),
                    Value::from(false),
                    Value::from(false),
                ]),
            ]),
        ]);
        let Some(Msg::LayoutReported(report)) = decoded else {
            panic!("got {decoded:?}");
        };
        assert_eq!(
            (report.tab, report.generation, report.zoom, report.current),
            (1, 7, 1000, 1001)
        );
        assert_eq!(report.focus, (20, 3));
        let windows: Vec<_> = report
            .windows
            .iter()
            .map(|w| {
                (
                    w.win,
                    w.width,
                    w.height,
                    w.row,
                    w.col,
                    w.narrowest,
                    w.shortest,
                    w.frame,
                )
            })
            .collect();
        assert_eq!(
            windows,
            [
                (1000, 78, 24, 0, 0, false, true, Some(Frame::Row)),
                (1001, 1, u16::MAX, 2, 79, true, false, None),
                (1002, 40, 10, 14, 0, false, false, Some(Frame::Column))
            ],
            "a size past u16 is clamped"
        );
    }

    /// The scan's end marker, which carries no argument at all -- the one
    /// bridge event that does, and the reason the decoder answers it ahead
    /// of the split every other event's payload needs.
    #[test]
    fn a_bridge_float_sweep_decodes_without_an_argument() {
        assert!(matches!(
            decode_bridge_event(&[Value::from("float_sweep")]),
            Some(Msg::FloatSweep)
        ));
        assert!(
            decode_bridge_event(&[Value::from("colorscheme")]).is_none(),
            "no other event is legible without its payload"
        );
    }

    /// nvim-cmp's cmdline menu exactly as `docs/surface-float-wire-capture.md`
    /// records it, through the chunk's own argument order. The anchor is
    /// carried because dropping it moves an `NE`-anchored float half a
    /// screen, `row`/`col` are read from both wire numeric types because
    /// nvim types them `Float`, and the `hide` flag rides along because a
    /// float view has taken over is still walked by every later scan --
    /// that walk is what re-reads its rows as the prefix narrows.
    #[test]
    fn a_bridge_float_event_decodes_the_window_geometry_and_its_identity() {
        let decoded = decode_bridge_event(&[
            Value::from("float"),
            Value::from(1003),
            Value::from(2),
            Value::from(26.0),
            Value::from(0),
            Value::from(20),
            Value::from(2),
            Value::from(1001),
            Value::from("cmp_menu"),
            Value::from(""),
            Value::from("NW"),
            Value::from(false),
        ]);
        assert!(
            matches!(&decoded, Some(Msg::FloatObserved(_))),
            "got {decoded:?}"
        );
        let Some(Msg::FloatObserved(float)) = decoded else {
            return;
        };
        assert_eq!((float.win, float.buf), (1003, 2));
        assert_eq!((float.row, float.col), (26, 0));
        assert_eq!((float.width, float.height), (20, 2));
        assert_eq!(float.zindex, 1001);
        assert_eq!(float.identity(), Some("cmp_menu"));
        assert_eq!(
            float.anchor,
            view_core::native::surfaces::FloatAnchor::NorthWest
        );
        assert!(!float.hidden, "the capture's menu was on screen");
    }

    /// The same window once view's own hide has landed: still walked, still
    /// reported, and saying so.
    #[test]
    fn a_bridge_float_event_reports_a_window_view_has_already_hidden() {
        let decoded = decode_bridge_event(&[
            Value::from("float"),
            Value::from(1003),
            Value::from(2),
            Value::from(26.0),
            Value::from(0),
            Value::from(20),
            Value::from(2),
            Value::from(1001),
            Value::from("cmp_menu"),
            Value::from(""),
            Value::from("NW"),
            Value::from(true),
        ]);
        assert!(
            matches!(&decoded, Some(Msg::FloatObserved(_))),
            "a hidden float is still a sighting, got {decoded:?}"
        );
        let Some(Msg::FloatObserved(float)) = decoded else {
            return;
        };
        assert!(float.hidden);
    }

    #[test]
    fn a_bridge_float_event_missing_a_field_is_malformed_rather_than_guessed() {
        assert!(
            decode_bridge_event(&[
                Value::from("float"),
                Value::from(1003),
                Value::from(2),
                Value::from(26),
                Value::from(0),
            ])
            .is_none(),
            "a partial sighting names a rect nobody observed"
        );
    }

    /// nvim reports no name at all for a scheme cleared with `:colorscheme
    /// default` in some paths. The switch still happened, so the message
    /// must still arrive -- a consumer keys off the event, not the name.
    #[test]
    fn a_bridge_colorscheme_without_a_usable_name_still_reports_the_switch() {
        let decoded = decode_bridge_event(&[Value::from("colorscheme"), Value::Nil]);
        assert!(
            matches!(decoded, Some(Msg::ColorSchemeChanged { ref name }) if name.is_empty()),
            "a switch with no readable name must still report the switch, got {decoded:?}"
        );
        assert!(
            decode_bridge_event(&[Value::from("colorscheme")]).is_none(),
            "a notification missing its payload entirely is malformed, not a switch"
        );
    }

    /// The failure the applying chunk reports is a different message from
    /// the switch the autocmd reports, on the same method: a session that
    /// read the two as one would tell a user their scheme was applied at
    /// the moment it was refused.
    #[test]
    fn a_refused_colorscheme_decodes_to_the_missing_message_not_the_switch() {
        let decoded = decode_bridge_event(&[
            Value::from("colorscheme_failed"),
            Value::from("nonexistent-scheme"),
        ]);
        assert!(
            matches!(decoded, Some(Msg::ColorSchemeMissing { ref name })
                if name == "nonexistent-scheme"),
            "got {decoded:?}"
        );
    }

    #[test]
    fn the_vim_enter_leader_is_the_configs_or_nvims_own() {
        assert_eq!(decode_leader(&[Value::from(",")]), ",");
        assert_eq!(decode_leader(&[Value::from(" ")]), " ");
        for params in [vec![], vec![Value::Nil], vec![Value::from("")]] {
            assert_eq!(decode_leader(&params), "\\", "{params:?}");
        }
    }

    #[test]
    fn a_clipboard_get_with_a_valid_register_decodes_to_the_request() {
        let token = ReplyToken { msgid: 5 };
        let decoded = decode_clipboard_get(token, &[Value::from("+")]);
        assert!(matches!(
            decoded,
            Some(Msg::EngineRequest(EngineRequest::ClipboardGet {
                token: t,
                register: '+',
            })) if t.msgid == 5
        ));
    }

    #[test]
    fn a_clipboard_get_with_a_missing_or_malformed_register_decodes_to_nothing() {
        let token = ReplyToken { msgid: 6 };
        assert!(
            decode_clipboard_get(token, &[]).is_none(),
            "no params at all must not guess a register"
        );
        assert!(
            decode_clipboard_get(token, &[Value::Nil]).is_none(),
            "a non-string register must not decode"
        );
        assert!(
            decode_clipboard_get(token, &[Value::from("")]).is_none(),
            "an empty register string has no char to take"
        );
    }

    #[test]
    fn a_clipboard_set_with_valid_params_decodes_to_the_request_with_its_regtype() {
        let token = ReplyToken { msgid: 7 };
        let decoded = decode_clipboard_set(
            token,
            &[
                Value::from("*"),
                Value::Array(vec![Value::from("a"), Value::from("b")]),
                Value::from("V"),
            ],
        );
        let Some(Msg::EngineRequest(EngineRequest::ClipboardSet {
            token: t,
            register,
            lines,
            regtype,
        })) = decoded
        else {
            unreachable!("expected a decoded ClipboardSet, got {decoded:?}");
        };
        assert_eq!(t.msgid, 7);
        assert_eq!(register, '*');
        assert_eq!(lines, vec!["a", "b"]);
        assert_eq!(regtype, RegisterType::Linewise);
    }

    #[test]
    fn a_clipboard_set_with_one_undecodable_line_drops_the_whole_request() {
        let token = ReplyToken { msgid: 8 };
        let decoded = decode_clipboard_set(
            token,
            &[
                Value::from("+"),
                Value::Array(vec![Value::from("a"), Value::Nil]),
                Value::from("v"),
            ],
        );
        assert!(
            decoded.is_none(),
            "one undecodable line must drop the whole request, not silently truncate it"
        );
    }

    #[test]
    fn a_clipboard_set_missing_its_regtype_decodes_to_nothing() {
        let token = ReplyToken { msgid: 9 };
        let decoded = decode_clipboard_set(
            token,
            &[Value::from("+"), Value::Array(vec![Value::from("a")])],
        );
        assert!(
            decoded.is_none(),
            "a request with no regtype param at all must not guess one"
        );
    }

    #[test]
    fn a_clipboard_set_with_an_unrecognized_regtype_string_defaults_to_charwise() {
        let token = ReplyToken { msgid: 10 };
        let decoded = decode_clipboard_set(
            token,
            &[
                Value::from("+"),
                Value::Array(vec![Value::from("a")]),
                Value::from("b"),
            ],
        );
        let Some(Msg::EngineRequest(EngineRequest::ClipboardSet { regtype, .. })) = decoded else {
            unreachable!("expected a decoded ClipboardSet, got {decoded:?}");
        };
        assert_eq!(
            regtype,
            RegisterType::Charwise,
            "an unrecognized regtype (e.g. blockwise 'b') must degrade to charwise, not drop the copy"
        );
    }
}
