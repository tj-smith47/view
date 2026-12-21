//! Damage coalescing for the reader thread: folds decoded `redraw` batches
//! into a compacted buffer under one lock, and stages the small set of
//! non-coalescible engine-initiated `Msg`s until the runtime loop attaches
//! its bounded channel.
//!
//! # Bounded channel contract
//!
//! The runtime's `Msg` channel (created by the runtime, size 64) carries
//! four kinds of traffic with different loss tolerances:
//!
//! - **Coalescible**: `Msg::RedrawReady`. A `try_send` that fails because the
//!   channel is full means this fold's token never reached the channel, so
//!   `PumpShared::fold_redraw` disarms `DamageBuffer`'s `pending` flag
//!   back to `false` instead of leaving it armed for a token that was never
//!   sent. Staged damage is therefore always in exactly one of three states:
//!   a token already queued in the channel, a disarmed flag that the next
//!   fold will re-arm and retry, or an awake consumer already draining (once
//!   the runtime loop's residue drain exists, it can pick up staged damage
//!   with no token at all). No fold ever leaves damage staged with no path
//!   left to reach the consumer.
//! - **Non-coalescible, retriable-by-caller**: `Msg::EngineRequest`. A failed
//!   `try_send` here means the runtime loop is gone or wedged behind a full
//!   channel; there is no compaction that can recover a dropped request, and
//!   a dropped `EngineRequest` leaves the peer (nvim) blocked on its
//!   `rpcrequest` forever. The reader thread treats this as fatal: it stops
//!   reading further messages from the wire.
//! - **Non-coalescible, terminal**: `Msg::EngineStopped`. Sent with a
//!   blocking `send`, not `try_send`: the reader thread is already exiting
//!   when it sends this, so blocking costs nothing it was not already
//!   paying, while dropping it on a momentarily-full channel would be an
//!   unrecoverable correctness bug rather than a tolerable loss -- the pump
//!   retains a `SyncSender` clone for the channel's lifetime, so a lost
//!   `EngineStopped` also means the runtime's `recv()` never disconnects,
//!   hanging forever with no message left to wake it. If the sink is already
//!   disconnected, `send` returns `Err` immediately (nothing left to block
//!   on); that failure is safe to ignore, since a disconnected receiver has
//!   nothing left to signal.
//! - **Non-coalescible, retriable-by-pump**: `Msg::HlProbeReply`. Neither
//!   fatal nor droppable: the reader thread must not block, but a lost reply
//!   silently strands the theme's confirmed background for the rest of the
//!   session, since only a later colorscheme change issues a fresh probe.
//!   `PumpShared::route_probe_reply` therefore holds a refused reply in a
//!   single slot, and every later routing attempt retries it. One slot, not
//!   a queue: a newer generation's answer supersedes an older one outright.
//!
//! # Lock design
//!
//! The `pending` wakeup flag lives inside the same [`Mutex`] as the staged
//! events, not in a separate atomic. Folding and arming the flag happen
//! under one lock hold (`DamageBuffer::fold_batch`); clearing the flag and
//! draining the buffer happen under another single lock hold
//! (`DamageBuffer::take`). A design with the flag outside the buffer's
//! lock can lose a wakeup: a fold landing between the drain and the flag
//! clear would see `pending == true` already and skip sending a token, yet
//! the drain that already ran never observed that fold's event, leaving it
//! staged with nothing to wake the consumer for it.
//!
//! # Barrier
//!
//! A message routed behind a barrier is an invocation
//! (`Msg::FeatureInvoke`), a picture's hand-off (`Msg::OpenHandedOver`) or
//! its callback's word (`Msg::OpenSettled`); the rest of this file calls
//! it a barred message. An invocation ends a held `:View` line, and nvim
//! redraws the screen as it leaves that line, so a redraw nvim sent after
//! the invocation read before it can release the held keys into the
//! buffer. Paint is held from a hand-off until a flush after its
//! callback's word, so a frame read across the hand-off paints the window
//! the hold covers, and one read across the word leaves the hold standing
//! to its bound. The runtime's drain keeps the wire order:
//!
//! 1. The reader, routing a barred message, records a barrier at the end
//!    of the flushed prefix staged so far, then sends the message tagged
//!    with this connection's generation. A send the full channel refused
//!    waits on the never-drop queue with its barrier standing, and a retry
//!    sends it.
//! 2. [`DamagePump::take_damage_folded`] drains up to the oldest barrier
//!    and no further. What stands past it stays staged with `pending`
//!    armed, since the barred message, in the channel or on its way there,
//!    is the wakeup for it.
//! 3. The runtime passes every message it receives through
//!    [`DamagePump::admit`]. For a barred message of this connection, that
//!    drains whatever still stands before the oldest barrier, for the
//!    runtime to apply ahead of the message, and removes the barrier.
//! 4. The runtime's drain after the barred message takes the rest.
//!
//! Barriers pair in channel order with barred messages of their own
//! generation, one each. A barred message an engine being replaced routed
//! can still be queued once the replacement's pump is live, and it
//! removes no barrier there. A drain
//! that ignores them ([`DamagePump::take_damage`]) moves a barrier it
//! passes to the front of the buffer, so the pairing holds for a consumer
//! that uses both. Compaction never crosses a flushed prefix
//! (`DamageBuffer::compaction_start`), and a barrier always stands at
//! the end of one, so no event past a barrier marks one before it dead.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::TrySendError;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use view_core::sink::MsgSink;

use view_core::events::UiEvent;
use view_core::msg::Msg;

/// One event staged in a [`DamageBuffer`], tombstoned rather than physically
/// removed when compaction supersedes it: removal-by-index would shift the
/// [`DamageBuffer::flush_index`] boundary on every drop, while a tombstone
/// (`alive = false`) is filtered out at drain time and leaves every other
/// index stable.
struct StagedEvent {
    event: UiEvent,
    alive: bool,
    /// The owning grid's `barrier_epoch` at staging time (0 for non-grid
    /// events). See [`GridEpochs`].
    barrier_epoch: u64,
    /// The owning grid's `scroll_epoch` at staging time (0 for non-grid
    /// events). See [`GridEpochs`].
    scroll_epoch: u64,
}

/// Per-grid compaction-barrier counters. `barrier_epoch` bumps only on
/// `GridResize` and gates every drop rule (a resize is a full barrier: a
/// `GridClear`'s cell-content drop and a `GridLine`'s full-coverage elision
/// both refuse to touch anything staged at an older `barrier_epoch`).
/// `scroll_epoch` bumps on `GridResize` and `GridScroll` and additionally
/// gates `GridLine` elision specifically: a scroll relocates earlier rows,
/// so a later same-row write must not assume it supersedes content staged
/// before the scroll.
#[derive(Default, Clone, Copy)]
struct GridEpochs {
    barrier_epoch: u64,
    scroll_epoch: u64,
}

/// The grid id a [`UiEvent`] targets, or `None` for events with no grid
/// (highlight, mode, cmdline, message, tabline, popupmenu, `Flush`,
/// `Unknown`).
///
/// `WinViewport` and `WinViewportMargins` are deliberately in the second
/// group despite carrying a grid id: every rule keyed on this answer drops
/// or elides *cell content*, and neither a viewport report nor its margins
/// is cell content. Answering with their grid would only expose them to
/// those rules, and a dropped viewport is a retirement `native::speculate`
/// never gets to make.
fn grid_of(ev: &UiEvent) -> Option<u64> {
    match ev {
        UiEvent::GridResize { grid, .. }
        | UiEvent::GridLine { grid, .. }
        | UiEvent::GridCursorGoto { grid, .. }
        | UiEvent::GridScroll { grid, .. }
        | UiEvent::GridClear { grid } => Some(*grid),
        _ => None,
    }
}

/// Total cell width a `GridLine` run covers, i.e. the sum of every cell's
/// `repeat`. Saturating: a malformed wire value cannot overflow this into a
/// false "does not cover" verdict that would then wrongly retain a run that
/// really is superseded (retaining is always safe; the reverse is not).
fn grid_line_span(cells: &[view_core::events::GridCell]) -> u64 {
    cells
        .iter()
        .fold(0u64, |acc, c| acc.saturating_add(c.repeat))
}

/// Coalesced `redraw` damage plus the wakeup flag guarding it (see module
/// docs for why the flag lives here instead of a separate atomic).
///
/// Compaction never reorders events for the same cell and never drops an
/// event unless a later staged event already accounts for its entire
/// effect; over-retaining is always legal (a `Grid` is idempotent under
/// repeated painting), under-retaining never is.
#[derive(Default)]
pub(crate) struct DamageBuffer {
    staged: Vec<StagedEvent>,
    /// Index (inclusive) of the most recently staged `Flush` in `staged`,
    /// or `None` if nothing paintable has been staged since the last drain.
    flush_index: Option<usize>,
    grids: HashMap<u64, GridEpochs>,
    pending: bool,
    /// When the fold that staged the `Flush` at `flush_index` ran: the end
    /// of that batch's decode on the reader thread rather than the moment a
    /// consumer got round to draining them. A large batch's own decode sits
    /// inside the reading, since the whole `Vec` is built before the fold is
    /// called at all. `None` while nothing has reached a `Flush`.
    flushed_at: Option<Instant>,
    /// The reading [`take`](Self::take) handed its caller, kept so a caller
    /// that drains and then asks can still be answered in the same lock.
    drained_at: Option<Instant>,
    /// One per barred message routed and not yet delivered, oldest first
    /// (see the module docs' barrier).
    barriers: VecDeque<Barrier>,
    /// The number the reader gave the batch that staged the `Flush` at
    /// `flush_index`.
    #[cfg(all(unix, feature = "bench-taps"))]
    flushed_batch: u64,
    /// The batch number of the last `Flush` a drain that took anything
    /// carried.
    #[cfg(all(unix, feature = "bench-taps"))]
    drained_batch: u64,
}

/// Where a barred message (see the module docs' barrier) was routed among
/// the staged events.
#[derive(Clone, Copy)]
struct Barrier {
    /// The length of the flushed prefix staged before it.
    end: usize,
    /// When the fold that staged the `Flush` ending that prefix ran.
    flushed_at: Option<Instant>,
    /// The number the reader gave the batch that staged that `Flush`.
    #[cfg(all(unix, feature = "bench-taps"))]
    flushed_batch: u64,
}

impl DamageBuffer {
    /// Folds one decoded `redraw` batch (all events from a single
    /// notification), applying compaction, then arms the pending flag.
    ///
    /// Returns `true` iff this call transitioned the flag `false` -> `true`;
    /// the caller sends `Msg::RedrawReady` iff this returns `true` (already
    /// pending means a token is already in flight or will be re-sent by
    /// [`take`](Self::take)'s next caller).
    pub(crate) fn fold_batch(&mut self, events: impl IntoIterator<Item = UiEvent>) -> bool {
        // one reading per batch, taken before the fold rather than after
        // it: what a consumer asks this for is when the batch arrived, and
        // the fold's own cost would otherwise sit inside the gap it is
        // later read against. The decode that ran ahead of this call still
        // does
        let folded_at = Instant::now();
        for ev in events {
            self.fold_one(ev, folded_at);
        }
        if self.pending {
            false
        } else {
            self.pending = true;
            true
        }
    }

    /// Index of the first `staged` slot compaction is allowed to touch: the
    /// slot after the most recently staged `Flush`, or `0` if nothing has
    /// been flushed since the last drain. The flushed prefix (everything at
    /// or before `flush_index`) is a batch [`take`](Self::take) may drain at
    /// any time, on any thread, independent of what folds after it; letting
    /// a later, still-unflushed event tombstone something in that prefix
    /// would let `take()` return a frame that never existed on the wire (an
    /// event dropped for a reason the drained batch itself gives no
    /// evidence of).
    fn compaction_start(&self) -> usize {
        self.flush_index.map_or(0, |i| i + 1)
    }

    fn fold_one(&mut self, ev: UiEvent, folded_at: Instant) {
        let boundary = self.compaction_start();
        match &ev {
            UiEvent::GridResize { grid, .. } => {
                let e = self.grids.entry(*grid).or_default();
                e.barrier_epoch = e.barrier_epoch.saturating_add(1);
                e.scroll_epoch = e.scroll_epoch.saturating_add(1);
            }
            UiEvent::GridScroll { grid, .. } => {
                let e = self.grids.entry(*grid).or_default();
                e.scroll_epoch = e.scroll_epoch.saturating_add(1);
            }
            UiEvent::GridClear { grid } => {
                let epochs = self.grids.entry(*grid).or_default();
                let barrier = epochs.barrier_epoch;
                for s in &mut self.staged[boundary..] {
                    if !s.alive || s.barrier_epoch != barrier {
                        // dead already, or staged before an intervening
                        // resize barrier that protects it from this clear
                        continue;
                    }
                    let same_grid_cell_content = matches!(
                        &s.event,
                        UiEvent::GridLine { grid: g, .. }
                        | UiEvent::GridScroll { grid: g, .. }
                        | UiEvent::GridClear { grid: g }
                            if *g == *grid
                    );
                    if same_grid_cell_content {
                        s.alive = false;
                    }
                }
            }
            UiEvent::GridLine {
                grid,
                row,
                col_start,
                cells,
            } => {
                let epochs = self.grids.entry(*grid).or_default();
                let (barrier, scroll) = (epochs.barrier_epoch, epochs.scroll_epoch);
                let new_start = *col_start;
                let new_end = col_start.saturating_add(grid_line_span(cells));
                for s in &mut self.staged[boundary..] {
                    if !s.alive || s.barrier_epoch != barrier || s.scroll_epoch != scroll {
                        // dead, or staged before an intervening resize/scroll
                        // barrier: a scroll or resize may have relocated the
                        // row this old run painted, so its content is not
                        // provably superseded by a same-row-number write now
                        continue;
                    }
                    let UiEvent::GridLine {
                        grid: g2,
                        row: r2,
                        col_start: c2,
                        cells: cells2,
                    } = &s.event
                    else {
                        continue;
                    };
                    if *g2 != *grid || *r2 != *row {
                        continue;
                    }
                    let old_start = *c2;
                    let old_end = c2.saturating_add(grid_line_span(cells2));
                    if new_start <= old_start && new_end >= old_end {
                        s.alive = false;
                    }
                }
            }
            _ => {}
        }

        let (barrier_epoch, scroll_epoch) = grid_of(&ev)
            .map(|g| {
                let e = self.grids.entry(g).or_default();
                (e.barrier_epoch, e.scroll_epoch)
            })
            .unwrap_or_default();
        let is_flush = matches!(ev, UiEvent::Flush);
        self.staged.push(StagedEvent {
            event: ev,
            alive: true,
            barrier_epoch,
            scroll_epoch,
        });
        if is_flush {
            self.flush_index = Some(self.staged.len() - 1);
            self.flushed_at = Some(folded_at);
            #[cfg(all(unix, feature = "bench-taps"))]
            {
                self.flushed_batch = crate::tap::parsed_batch();
            }
        }
    }

    /// Clears the pending flag and drains every staged event up to and
    /// including the last staged `Flush`, in this one lock acquisition.
    /// Events staged after that `Flush` (a batch still in progress) are
    /// left in place for the next call. Returns an empty `Vec` if nothing
    /// has reached a `Flush` yet.
    ///
    /// Passes every barrier: one it drains past moves to the front.
    pub(crate) fn take(&mut self) -> Vec<UiEvent> {
        self.pending = false;
        self.drained_at = None;
        let Some(flush_idx) = self.flush_index else {
            return Vec::new();
        };
        let flushed_at = self.flushed_at;
        #[cfg(all(unix, feature = "bench-taps"))]
        {
            self.drained_batch = self.flushed_batch;
        }
        self.drain_to(flush_idx + 1, flushed_at)
    }

    /// [`take`](Self::take), stopping at the oldest barrier. Where flushed
    /// events stand past it, `pending` stays armed: the barred message in
    /// the channel is the wakeup for them.
    pub(crate) fn take_to_barrier(&mut self) -> Vec<UiEvent> {
        let Some(&barrier) = self
            .barriers
            .front()
            .filter(|barrier| barrier.end < self.compaction_start())
        else {
            return self.take();
        };
        self.pending = true;
        self.drained_at = None;
        #[cfg(all(unix, feature = "bench-taps"))]
        if barrier.end > 0 {
            self.drained_batch = barrier.flushed_batch;
        }
        self.drain_to(barrier.end, barrier.flushed_at)
    }

    /// Records a barrier where a barred message (see the module docs'
    /// barrier) is being routed.
    pub(crate) fn raise_barrier(&mut self) {
        self.barriers.push_back(Barrier {
            end: self.compaction_start(),
            flushed_at: self.flushed_at,
            #[cfg(all(unix, feature = "bench-taps"))]
            flushed_batch: self.flushed_batch,
        });
    }

    /// Removes the oldest barrier once its barred message has been received,
    /// draining what still stands before it for the receiver to apply
    /// first.
    pub(crate) fn pass_barrier(&mut self) -> Vec<UiEvent> {
        self.drained_at = None;
        let Some(barrier) = self.barriers.pop_front() else {
            return Vec::new();
        };
        #[cfg(all(unix, feature = "bench-taps"))]
        if barrier.end > 0 {
            self.drained_batch = barrier.flushed_batch;
        }
        self.drain_to(barrier.end, barrier.flushed_at)
    }

    /// Drains the first `end` staged events, which end at a `Flush`, and
    /// moves every index into `staged` down by `end`.
    fn drain_to(&mut self, end: usize, flushed_at: Option<Instant>) -> Vec<UiEvent> {
        if end == 0 {
            return Vec::new();
        }
        self.drained_at = flushed_at;
        self.flush_index = self.flush_index.and_then(|i| i.checked_sub(end));
        if self.flush_index.is_none() {
            self.flushed_at = None;
        }
        for barrier in &mut self.barriers {
            barrier.end = barrier.end.saturating_sub(end);
        }
        self.staged
            .drain(..end)
            .filter(|s| s.alive)
            .map(|s| s.event)
            .collect()
    }

    /// When the fold that staged the batch the last [`take`](Self::take)
    /// returned ran. `None` after a `take` that drained nothing.
    pub(crate) fn drained_at(&self) -> Option<Instant> {
        self.drained_at
    }

    /// Whether damage is currently staged and armed (a fold has happened
    /// since the last `take`), which stays true across a sink attaching, so
    /// damage that arrived before there was anywhere to send a token is
    /// still reported afterwards.
    pub(crate) fn is_pending(&self) -> bool {
        self.pending
    }

    /// Whether any event is standing in the buffer, flushed or not. Distinct
    /// from [`is_pending`](Self::is_pending), which is the wakeup flag and is
    /// cleared by every [`take`](Self::take) including one that drained
    /// nothing: after a `take` with no `Flush` reached, the events folded
    /// before it are still here while the flag reads false.
    pub(crate) fn has_staged(&self) -> bool {
        !self.staged.is_empty()
    }

    /// Folds the `pending` flag back to `false` after a fold's
    /// `RedrawReady` token failed to reach the channel (see module docs'
    /// bounded channel contract). Never touches `staged`: the damage itself
    /// is not lost, only the wakeup for it, and a later fold re-arms the
    /// flag and retries the send.
    pub(crate) fn disarm_pending(&mut self) {
        self.pending = false;
    }
}

/// The sink half of [`PumpShared`]: the runtime's channel once installed,
/// plus the arrival-order FIFO of non-coalescible `Msg`s staged before it
/// was.
#[derive(Default)]
struct Route {
    sink: Option<Arc<dyn MsgSink + Send + Sync>>,
    presink: VecDeque<Msg>,
    /// The newest `Msg::HlProbeReply` an attached-but-full sink refused,
    /// held for the next routing attempt to retry.
    ///
    /// One slot rather than a queue: only the newest probe generation's
    /// answer can still be the right one, so an older held reply is
    /// superseded rather than kept.
    deferred_probe: Option<Msg>,
    /// The newest `Msg::HeartbeatReply` an attached-but-full sink refused,
    /// held for the next routing attempt to retry.
    ///
    /// One slot rather than a queue, on the same terms as
    /// [`Route::deferred_probe`]: only the newest generation's
    /// acknowledgement can still move a liveness verdict, and an older held
    /// one is superseded rather than kept. Held rather than dropped because
    /// a discarded acknowledgement is indistinguishable from an engine that
    /// never answered, which is exactly the reading that raises a wedge.
    deferred_heartbeat: Option<Msg>,
    /// The `Msg::StartupMessages` an attached-but-full sink refused, held
    /// for the next routing attempt to retry.
    ///
    /// Its own slot for the reason [`PumpShared::route_startup_messages`] gives:
    /// it and the claim report arrive from one reply, and nvim is asked for
    /// the startup messages exactly once.
    deferred_startup_messages: Option<Msg>,
    /// The `Msg::NotifySinkRead` an attached-but-full sink refused, held
    /// for the next routing attempt to retry.
    ///
    /// Its own slot for [`Route::deferred_startup_messages`]'s reason: it
    /// arrives from the same one reply, which is issued once per
    /// connection, so a shared slot would let one of the three write over
    /// another for good.
    deferred_notify_sink: Option<Msg>,
    /// The newest `Msg::PickerBuffers` an attached-but-full sink refused,
    /// held for the next routing attempt to retry.
    ///
    /// One slot, on the same terms as [`Route::deferred_probe`]: a picker
    /// issues at most one `RpcCall::ListBuffers` per open, so only the
    /// latest generation's answer can still be the one a live picker is
    /// waiting on.
    deferred_buffer_list: Option<Msg>,
    /// The newest `Msg::HiddenBufferLoaded` an attached-but-full sink
    /// refused, held for the next routing attempt to retry.
    ///
    /// One slot, on the same terms as [`Route::deferred_buffer_list`]: a
    /// diff review resolves its buffer once per proposal and stamps the
    /// request with its own generation, so only the latest generation's
    /// answer can still be the one a live review is waiting on.
    deferred_hidden_buffer_loaded: Option<Msg>,
    /// The newest `Msg::PickerPreviewReply` an attached-but-full sink
    /// refused, held for the next routing attempt to retry.
    ///
    /// One slot, on the same terms as [`Route::deferred_buffer_list`]: only
    /// the latest preview generation's answer is still the one a live
    /// picker is waiting on, and an older held reply is superseded rather
    /// than kept.
    deferred_preview: Option<Msg>,
    /// The newest `Msg::FloatRows` an attached-but-full sink refused, held
    /// for the next routing attempt to retry.
    ///
    /// One slot, on the same terms as [`Route::deferred_preview`]: the rows
    /// an absorbed float is showing right now are the only ones worth
    /// painting, and an older held read is superseded rather than kept.
    deferred_float_rows: Option<Msg>,
    /// The `Msg::TreeRenameReply` an attached-but-full sink refused, held
    /// for the next routing attempt to retry.
    ///
    /// One slot: the tree issues at most one rename at a time (a second
    /// rename cannot be started while the first is still in flight, since
    /// there is only ever one selected row to act on), so there is never
    /// more than one outstanding reply to hold.
    deferred_rename: Option<Msg>,
    /// The `Msg::TreeCreatePromptReply` an attached-but-full sink refused,
    /// held for the next routing attempt to retry.
    ///
    /// One slot, on the same terms as [`Route::deferred_rename`]: the tree
    /// issues at most one create prompt at a time.
    deferred_create_prompt: Option<Msg>,
    /// The `Msg::TreeRenamePromptReply` an attached-but-full sink refused,
    /// held for the next routing attempt to retry.
    ///
    /// One slot, on the same terms as [`Route::deferred_rename`]: the tree
    /// issues at most one rename prompt at a time, for the same
    /// one-selected-row reason `deferred_rename` documents.
    deferred_rename_prompt: Option<Msg>,
    /// The `Msg::TreeDeleteConfirmReply` an attached-but-full sink refused,
    /// held for the next routing attempt to retry.
    ///
    /// One slot, on the same terms as [`Route::deferred_rename`]: the tree
    /// issues at most one delete confirmation at a time.
    deferred_delete_confirm: Option<Msg>,
    /// The `Msg::SwapRecovered` an attached-but-full sink refused, held for
    /// the next routing attempt to retry.
    ///
    /// One slot, and never superseded: the probe behind it is issued once
    /// per connection, so a held answer is the only one this session will
    /// ever get. Dropping it would leave a user editing text the file on
    /// disk does not contain with nothing on screen saying where it came
    /// from, and the report nvim wrote about it still covering the buffer.
    deferred_swap_recovery: Option<Msg>,
    /// Every `Msg::BufDetached` and agent filesystem answer an
    /// attached-but-full sink refused, held for the next routing attempt to
    /// retry.
    ///
    /// A queue, not a single slot like the `deferred_*` fields above: each
    /// carries a distinct event, so a second one arriving while the first
    /// is still parked must never evict it the way a superseded probe reply
    /// would. There is no "next event for this buffer" to re-carry a lost
    /// `Msg::BufDetached` the way `Msg::BufTextChanged::desynced` recovers
    /// a lost text-change (see its own doc comment) -- once the local
    /// attach-generation entry is removed, this is the only remaining copy
    /// -- and a lost `Msg::AiFsReadReply`/`Msg::AiFsWriteReply` leaves the
    /// agent that asked blocked on a request nothing else will ever settle.
    /// A `Msg::MappingsClaimed` waits here too: a session sends a
    /// registration at takeover, one for the desktop chords and one per
    /// reissue, and the runtime counts the replies to know when the chords
    /// are mapped. Every one queued here is eventually delivered, the
    /// oldest as well as the newest. The window-open answers wait here as
    /// well, since each surface waits on its own, and so do nvim's answers
    /// to `ConfirmWindowLeave`, each carrying its request's number.
    ///
    /// One queue for every kind: they share the never-drop,
    /// never-reorder contract, and separate queues would let a message in
    /// one overtake a message in another, which nothing wants.
    deferred_queued: VecDeque<Msg>,
}

/// Declares [`Held`] and its `ALL` from one list, so a slot added to the
/// enum is one `retry_deferred` visits.
macro_rules! held_slots {
    ($($slot:ident),+ $(,)?) => {
        /// Which never-drop slot a refused `Msg` waits in.
        #[derive(Debug, Clone, Copy)]
        enum Held {
            $($slot),+
        }

        impl Held {
            const ALL: &'static [Self] = &[$(Self::$slot),+];
        }
    };
}

held_slots!(
    Probe,
    Heartbeat,
    StartupMessages,
    NotifySink,
    BufferList,
    HiddenBufferLoaded,
    Preview,
    FloatRows,
    Rename,
    CreatePrompt,
    RenamePrompt,
    DeleteConfirm,
    SwapRecovery,
);

impl Route {
    fn slot(&mut self, which: Held) -> &mut Option<Msg> {
        match which {
            Held::Probe => &mut self.deferred_probe,
            Held::Heartbeat => &mut self.deferred_heartbeat,
            Held::StartupMessages => &mut self.deferred_startup_messages,
            Held::NotifySink => &mut self.deferred_notify_sink,
            Held::BufferList => &mut self.deferred_buffer_list,
            Held::HiddenBufferLoaded => &mut self.deferred_hidden_buffer_loaded,
            Held::Preview => &mut self.deferred_preview,
            Held::FloatRows => &mut self.deferred_float_rows,
            Held::Rename => &mut self.deferred_rename,
            Held::CreatePrompt => &mut self.deferred_create_prompt,
            Held::RenamePrompt => &mut self.deferred_rename_prompt,
            Held::DeleteConfirm => &mut self.deferred_delete_confirm,
            Held::SwapRecovery => &mut self.deferred_swap_recovery,
        }
    }

    /// Re-attempts every held message, putting each back if the sink is
    /// still full. Independent of whatever the caller is routing: these
    /// landing or not says nothing about that send.
    fn retry_deferred(&mut self) {
        for &which in Held::ALL {
            let Some(msg) = self.slot(which).take() else {
                continue;
            };
            let Some(sink) = self.sink.clone() else {
                *self.slot(which) = Some(msg);
                continue;
            };
            self.hold_if_refused(which, sink.try_send(msg));
        }
        self.retry_deferred_queued();
    }

    /// Re-attempts every never-drop queued message, in arrival order,
    /// stopping at the first the sink still refuses: a still-full sink
    /// would also refuse everything queued behind it, and sending a later
    /// one first would misreport which buffer detached before which.
    /// Cheap when nothing is parked (the overwhelmingly common case, since
    /// `Route` is shared with every ordinary `route_msg`/`fold_redraw`
    /// call the reader thread makes): one `VecDeque::is_empty` check,
    /// nothing else.
    fn retry_deferred_queued(&mut self) {
        if self.deferred_queued.is_empty() {
            return;
        }
        let Some(sink) = self.sink.clone() else {
            return;
        };
        while let Some(msg) = self.deferred_queued.pop_front() {
            if let Err(TrySendError::Full(msg)) = sink.try_send(msg) {
                self.deferred_queued.push_front(msg);
                break;
            }
        }
    }

    /// Whether any message waits for a retry.
    fn parked(&mut self) -> bool {
        !self.deferred_queued.is_empty()
            || Held::ALL.iter().any(|which| self.slot(*which).is_some())
    }

    /// Holds a `try_send` result's message when the sink was merely full,
    /// and lets it go when the sink is disconnected: the runtime loop that
    /// would have painted the answer is gone, so there is nothing left for
    /// a later attempt to reach.
    fn hold_if_refused(&mut self, which: Held, sent: Result<(), TrySendError<Msg>>) {
        match sent {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(msg)) => *self.slot(which) = Some(msg),
        }
    }
}

/// State shared between the reader thread (which folds redraws and routes
/// non-coalescible `Msg`s) and the runtime-facing [`DamagePump`] handle.
/// Exists from `Engine::spawn`, before any sink is attached, so damage and
/// requests that arrive in the setup window between spawn and
/// `Engine::start_pump` are never lost: they stage in [`DamageBuffer`] and
/// [`Route::presink`] respectively, and `attach_sink` catches both up.
pub(crate) struct PumpShared {
    damage: Mutex<DamageBuffer>,
    route: Mutex<Route>,
    /// Whether `route` holds a message a full sink refused. Written only
    /// under the `route` lock, so the loop reads one atomic per message
    /// and takes the lock only when there is something to retry.
    parked: AtomicBool,
    generation: u64,
    /// The buffer's last drained batch number, copied out at each drain so
    /// the loop can tap it without taking the lock the reader folds under.
    #[cfg(all(unix, feature = "bench-taps"))]
    drained_batch: AtomicU64,
}

/// Hands every pump -- and so every connection, since a pump is built once
/// per [`crate::process::Engine::spawn`] -- an id no other connection in
/// this process has held.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

impl PumpShared {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            damage: Mutex::new(DamageBuffer::default()),
            route: Mutex::new(Route::default()),
            parked: AtomicBool::new(false),
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            #[cfg(all(unix, feature = "bench-taps"))]
            drained_batch: AtomicU64::new(0),
        })
    }

    /// This connection's generation: the tag every terminal message it
    /// routes carries, so a loop holding a replacement can tell a stop that
    /// describes the engine it is running from one that describes the
    /// engine it replaced.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Folds a decoded `redraw` batch and, iff this fold transitions the
    /// pending flag, sends `Msg::RedrawReady` through the installed sink.
    /// A no-op send when no sink is installed yet: [`attach_sink`]'s
    /// catch-up check picks up the still-armed flag.
    ///
    /// [`attach_sink`]: Self::attach_sink
    pub(crate) fn fold_redraw(&self, events: impl IntoIterator<Item = UiEvent>) {
        let transitioned = {
            let mut buf = self.damage.lock().unwrap_or_else(PoisonError::into_inner);
            buf.fold_batch(events)
        };
        if !transitioned {
            return;
        }
        let sink = {
            let mut route = self.route.lock().unwrap_or_else(PoisonError::into_inner);
            // the frequent routing attempt, and so the one that actually
            // carries a held message through once the runtime loop starts
            // draining again
            route.retry_deferred();
            route.sink.clone()
        };
        let Some(sink) = sink else {
            return;
        };
        if sink.try_send(Msg::RedrawReady).is_err() {
            // the token for this transition never reached the channel: fold
            // the flag back to false so a later fold sees false -> true
            // again and retries the send, instead of believing a token is
            // already in flight for a send that never happened. Racing this
            // against a concurrent take()/fold() that has since legitimately
            // re-armed pending is safe: the worst case is one redundant
            // extra send, which is always legal (see module docs).
            let mut buf = self.damage.lock().unwrap_or_else(PoisonError::into_inner);
            buf.disarm_pending();
        }
    }

    /// Routes a non-coalescible, caller-retriable `Msg` (`EngineRequest`) to
    /// the sink if attached, or stages it in the arrival-order FIFO
    /// otherwise. `Err` means the sink is attached but rejected the send
    /// (full or disconnected); see module docs for why the reader treats
    /// this as fatal.
    pub(crate) fn route_msg(&self, msg: Msg) -> Result<(), ()> {
        let mut route = self.route.lock().unwrap_or_else(PoisonError::into_inner);
        route.retry_deferred();
        match &route.sink {
            Some(sink) => sink.try_send(msg).map_err(|_| ()),
            None => {
                route.presink.push_back(msg);
                Ok(())
            }
        }
    }

    /// Routes a `Msg::FeatureInvoke` tagged with this connection's
    /// generation on the never-drop queue, behind a barrier at the damage
    /// staged so far (see the module docs' barrier). nvim sends
    /// it once, with nothing that sends it again, so it is never dropped: a
    /// dropped one is a `:View` command the person typed that does nothing
    /// and says nothing. Before a sink is attached it stages with no barrier:
    /// the loop that drains in order is not running yet.
    pub(crate) fn route_invocation(&self, feature: String, verb: String) {
        self.route_behind_barrier(Msg::FeatureInvoke {
            generation: Some(self.generation),
            feature,
            verb,
        });
    }

    /// Routes a message behind a barrier at the damage staged so far, on
    /// the terms [`route_invocation`](Self::route_invocation) states. One
    /// whose [`barrier_generation`] is not this connection's raises none
    /// and is routed on the never-drop queue alone, since
    /// [`DamagePump::admit`] would never pass a barrier raised for it.
    fn route_behind_barrier(&self, msg: Msg) {
        if barrier_generation(&msg) != Some(self.generation) {
            self.route_queued(msg);
            return;
        }
        {
            let mut route = self.route.lock().unwrap_or_else(PoisonError::into_inner);
            if route.sink.is_none() {
                route.presink.push_back(msg);
                return;
            }
        }
        // raised before the send: the runtime can receive the message the
        // moment it is sent, and a parked one keeps it until it lands
        self.damage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .raise_barrier();
        self.route_queued(msg);
    }

    /// Routes a `Msg::BufDetached` without ever dropping it on a full sink.
    ///
    /// Unlike `route_msg`'s `Err`, which the reader thread treats as fatal
    /// (see module docs), and unlike `Msg::BufTextChanged`'s own
    /// drop-and-desync contract (there is always "the next event for this
    /// buffer" to own up to a lost text-change), a detach has no such
    /// recovery: the local attach-generation entry is already removed by
    /// the time this is called, so there is no "this buffer's next event"
    /// left to carry a lost `Msg::BufDetached` forward. A refused send is
    /// queued in [`Route::deferred_queued`] instead, retried at the
    /// head of every subsequent `route_msg`/`route_buf_detached` call and
    /// every `fold_redraw` (the reader thread's most frequent routing
    /// attempt of all, per [`fold_redraw`](Self::fold_redraw)'s own doc).
    pub(crate) fn route_buf_detached(&self, msg: Msg) {
        self.route_queued(msg);
    }

    /// Routes a `Msg::AiFsReadReply`/`Msg::AiFsWriteReply` without ever
    /// dropping it on a full sink, on the identical never-drop,
    /// never-reorder terms [`route_buf_detached`](Self::route_buf_detached)
    /// states.
    ///
    /// A dropped filesystem answer is the worst loss in this file: the
    /// agent that asked is blocked on the JSON-RPC request it belongs to,
    /// nothing re-issues it, and no later message carries the answer
    /// forward -- the agent simply waits for the rest of the session.
    pub(crate) fn route_ai_fs(&self, msg: Msg) {
        self.route_queued(msg);
    }

    /// Routes a `Msg::CheckTimeReply` without ever dropping it on a full
    /// sink, on the identical never-drop, never-reorder terms
    /// [`route_ai_fs`](Self::route_ai_fs) states.
    ///
    /// A dropped reply here is a missed conflict: the watcher saw a write
    /// nothing else observed, and if this answer never reaches `update()`
    /// the modified buffer it names is left silently diverged from disk,
    /// with nothing left to raise the prompt that was the whole point of
    /// the round trip.
    pub(crate) fn route_checktime(&self, msg: Msg) {
        self.route_queued(msg);
    }

    /// Routes a `Msg::ReplayFlushed`, `Msg::ReplayRan`,
    /// `Msg::SettleStarted` or `Msg::StartupPrompt` on the never-drop,
    /// never-reorder terms [`route_ai_fs`](Self::route_ai_fs) states: a
    /// dropped answer leaves the drain open, and every review, DVR and
    /// agent list verb dropped, for the rest of the session, a dropped start
    /// leaves the drain bounded from its send, and a dropped settle start or
    /// startup prompt leaves the replay to its ceiling.
    pub(crate) fn route_replay_flushed(&self, msg: Msg) {
        self.route_queued(msg);
    }

    /// Routes one decoded `view_bridge` notification best-effort, as
    /// [`route_msg`](Self::route_msg) does: nvim is not blocked on an
    /// autocommand's notification, and most consumers recompute from live
    /// state on the next frame. A message nvim sends once, with nothing
    /// that sends it again, is never dropped.
    pub(crate) fn route_bridge(&self, msg: Msg) {
        match msg {
            // the probe sends this only when the answer changed, so a
            // refused one is the session's last word on where its notices
            // belong
            Msg::NotifySinkRead { .. } => self.route_notify_sink(msg),
            Msg::ReplayFlushed { .. }
            | Msg::ReplayRan { .. }
            | Msg::SettleStarted { .. }
            | Msg::StartupPrompt { .. } => self.route_replay_flushed(msg),
            // the picker's matcher fills the channel with a blocking send
            // while it streams, and a dropped report leaves a kept line that
            // every later report of its text is credited to, so each `:View`
            // line of that text holds the keys behind it to the bound
            Msg::CommandLineRan { .. } | Msg::LineReportRestored { .. } => self.route_queued(msg),
            // paint is held from a hand-off until a flush after its
            // callback's word, so a frame drained across either one paints
            // the window the hold covers, or leaves the hold to its bound
            Msg::OpenHandedOver { path, .. } => self.route_behind_barrier(Msg::OpenHandedOver {
                generation: Some(self.generation),
                path,
            }),
            Msg::OpenSettled { .. } => self.route_behind_barrier(Msg::OpenSettled {
                generation: Some(self.generation),
            }),
            // once per window, after the open's answer on the same queue,
            // and a dropped one leaves the surface opening for good
            Msg::NativeWindowGone { win, .. } => self.route_queued(Msg::NativeWindowGone {
                win,
                generation: Some(self.generation),
            }),
            // sent only when a view joins or leaves the server, and a dropped
            // one leaves this view acting on keys typed in another view, or
            // ignoring its own
            Msg::ViewsAttached { .. } => self.route_queued(msg),
            // sent at registration and again only when the option changes,
            // or once per window taken: a dropped one leaves view's tabline
            // row, escape wait or surface stale until the user acts
            Msg::ShowTablineChanged { .. }
            | Msg::EscapeTimeout(_)
            | Msg::NativeWindowTaken { .. }
            | Msg::NativeWindowClosed { .. } => self.route_queued(msg),
            // once per scheme switch, skipped autocmd, failed apply, launch
            // settle or channel set back, and a layout report
            // sends nothing while the layout matches the last one sent
            Msg::ColorSchemeChanged { .. }
            | Msg::ColorSchemeMissing { .. }
            | Msg::OpenPatternSkipped { .. }
            | Msg::EngineSettled { .. }
            | Msg::ChannelHeld { .. }
            | Msg::LayoutReported(_) => self.route_queued(msg),
            // one answer per request, or one batch of a search, and a dropped
            // one leaves the tree or the picker waiting on a generation
            // nothing will answer
            Msg::FarTreeListing { .. }
            | Msg::FarPickerFiles { .. }
            | Msg::FarGrepLines { .. }
            | Msg::PickerPreviewFile { .. }
            | Msg::TreeGitResult { .. }
            | Msg::TreeCreateFileResult { .. }
            | Msg::TreeDeleteFileResult { .. } => self.route_queued(msg),
            // sent only when they moved, so nothing re-sends a refused one
            Msg::UserMappingsRead { .. }
            | Msg::UserMappingOwners { .. }
            | Msg::ColonMappingRead { .. } => self.route_claims(msg),
            msg => {
                let _ = self.route_msg(msg);
            }
        }
    }

    fn route_queued(&self, msg: Msg) {
        let mut route = self.route.lock().unwrap_or_else(PoisonError::into_inner);
        route.retry_deferred();
        if !route.deferred_queued.is_empty() {
            // an older message is still stuck behind a full sink; queue
            // behind it rather than risk this one landing out of order
            route.deferred_queued.push_back(msg);
            self.parked.store(true, Ordering::Release);
            return;
        }
        let Some(sink) = route.sink.clone() else {
            route.presink.push_back(msg);
            return;
        };
        if let Err(TrySendError::Full(msg)) = sink.try_send(msg) {
            route.deferred_queued.push_back(msg);
        }
        self.parked.store(route.parked(), Ordering::Release);
    }

    /// Routes an `Msg::HlProbeReply` without ever dropping it on a full
    /// sink, and without blocking.
    ///
    /// A dropped probe reply fails silently and for the rest of the session:
    /// `Theme::from_hl` trusts a confirmed background only while its
    /// generation matches the live probe generation, so a lost reply leaves
    /// a real `guibg=#000000` painting as though the background were unset
    /// until some later colorscheme change happens to issue a fresh probe.
    /// Blocking is not the alternative -- this runs on the RPC reader
    /// thread, which must never block -- so a refused reply waits in
    /// [`Route::deferred_probe`] for the next routing attempt to carry it.
    pub(crate) fn route_probe_reply(&self, msg: Msg) {
        self.route_held(msg, Held::Probe);
    }

    /// Routes a `Msg::HeartbeatReply` without ever dropping it on a full
    /// sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped acknowledgement reads as an engine that did not answer,
    /// and enough of them in a row read as a wedge: the one failure this
    /// reply exists to report would then be reported about a connection
    /// that was healthy the whole time.
    pub(crate) fn route_heartbeat(&self, msg: Msg) {
        self.route_held(msg, Held::Heartbeat);
    }

    /// Routes a `Msg::MappingsClaimed`, the `Msg::UserMappingsRead` and
    /// `Msg::UserMappingOwners` the same reply carries, or any mapping
    /// reading the bridge re-sends when it moves, without ever dropping or
    /// reordering it on a full sink, and without blocking, on the terms
    /// [`route_buf_detached`](Self::route_buf_detached) states.
    ///
    /// A dropped claim report is silent and permanent: nothing re-issues
    /// the answer, a user whose `<leader>ff` view has just taken over would
    /// never be told which switch gives it back, and input held until the
    /// desktop chords are mapped would stay held. A dropped reading of the
    /// user's own keys leaves them unreachable from the windowed tree.
    pub(crate) fn route_claims(&self, msg: Msg) {
        self.route_queued(msg);
    }

    /// Routes a `Msg::StartupMessages` without ever dropping it on a full
    /// sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// Its own slot: it arrives from the same reply as the claim report
    /// and the notify-sink reading, so a slot shared with either would
    /// hold one and then have another write over it. A dropped startup
    /// dump is silent and permanent -- nvim is asked once, at `VimEnter`
    /// -- and the standing notice would go on promising a history that
    /// never got them.
    pub(crate) fn route_startup_messages(&self, msg: Msg) {
        self.route_held(msg, Held::StartupMessages);
    }

    /// Routes a `Msg::NotifySinkRead` without ever dropping it on a full
    /// sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped reading is silent: the takeover reads `vim.notify` once
    /// per connection and the probe re-sends only when the answer changes,
    /// so nothing re-issues a refused one, and the safe default it would
    /// fall back to paints a toast over the notifier the session handed the
    /// surface to.
    pub(crate) fn route_notify_sink(&self, msg: Msg) {
        self.route_held(msg, Held::NotifySink);
    }

    /// Routes a `Msg::PickerBuffers` without ever dropping it on a full
    /// sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped buffer list is silent for the rest of that picker session:
    /// nothing re-issues `RpcCall::ListBuffers` on its own, so a refused
    /// reply that was simply discarded would leave `Source::Buffers` picker
    /// showing no rows with no way for the user to tell "empty" apart from
    /// "lost".
    pub(crate) fn route_buffer_list(&self, msg: Msg) {
        self.route_held(msg, Held::BufferList);
    }

    /// Routes a `Msg::NativeWindowOpened` without ever dropping it on a
    /// full sink, and without blocking, on the same terms as
    /// [`route_buffer_list`](Self::route_buffer_list).
    ///
    /// A dropped handle leaves the window standing with nothing painting
    /// into it: the pane stays an ordinary window, and the surface the user
    /// opened never appears.
    pub(crate) fn route_native_window(&self, msg: Msg) {
        // queued in arrival order: each surface waits on its own answer, so
        // one surface's answer must not take the place of another's
        self.route_queued(msg);
    }

    /// Routes a `Msg::HiddenBufferLoaded` without ever dropping it on a full
    /// sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped resolve reply strands the diff review that asked for it:
    /// nothing re-issues `RpcCall::LoadHidden` on its own, so the review
    /// would sit forever with no buffer bound, unable to attach and unable
    /// to write a hunk the user accepts.
    pub(crate) fn route_hidden_buffer_loaded(&self, msg: Msg) {
        self.route_held(msg, Held::HiddenBufferLoaded);
    }

    /// Routes a `Msg::SwapRecovered` without ever dropping it on a full sink,
    /// and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped answer is silent and permanent: the probe is issued once per
    /// connection, off that connection's own `VimEnter`, so nothing re-asks.
    /// What would be lost is both halves of the recovery's account of itself
    /// -- the notice, and the redraw that takes nvim's report off the buffer.
    pub(crate) fn route_swap_recovery(&self, msg: Msg) {
        self.route_held(msg, Held::SwapRecovery);
    }

    /// Routes a `Msg::WindowLeft` without ever dropping it on a full sink,
    /// and without blocking, in order with the window-open answers and the
    /// other queued messages. Each answer carries its request's number, so
    /// none supersedes another, and one taken out of order would settle a
    /// leave against a window not yet open.
    pub(crate) fn route_window_left(&self, msg: Msg) {
        self.route_queued(msg);
    }

    /// Routes a `Msg::GridRequestRefused` without ever dropping it on a
    /// full sink, and without blocking, on the terms
    /// [`route_buf_detached`](Self::route_buf_detached) states.
    ///
    /// nvim answers a refused request once and nothing sends it again, so
    /// a dropped refusal leaves the window's text laid out at the size
    /// nvim held before until a placement event happens to ask.
    pub(crate) fn route_grid_refused(&self, msg: Msg) {
        self.route_queued(msg);
    }

    /// Routes a `Msg::PickerPreviewReply` without ever dropping it on a full
    /// sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped preview reply is silent for the rest of that picker
    /// session: nothing re-issues `RpcCall::PreviewBufferWindow` on its own,
    /// so a refused reply that was simply discarded would leave the preview
    /// pane showing stale or empty content with no way for the user to tell
    /// "genuinely empty" apart from "lost".
    pub(crate) fn route_preview(&self, msg: Msg) {
        self.route_held(msg, Held::Preview);
    }

    /// Routes a `Msg::FloatRows` without ever dropping it on a full sink,
    /// and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped rows reply is the one the palette cannot tell apart from a
    /// menu with nothing in it: the absorption already hid the plugin's own
    /// window, so the user would be reading an empty palette while the
    /// candidates stood in a buffer nobody is painting, until the next scan
    /// happened to ask again.
    pub(crate) fn route_float_rows(&self, msg: Msg) {
        self.route_held(msg, Held::FloatRows);
    }

    /// Routes a `Msg::TreeRenameReply` without ever dropping it on a full
    /// sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped rename reply is the one this crate cannot afford to lose
    /// silently: the on-disk rename has already happened by the time this
    /// fires, so a lost reply would leave the tree's rescan (and, on
    /// failure, the notice telling the user why nothing moved) permanently
    /// un-triggered rather than merely stale.
    pub(crate) fn route_rename(&self, msg: Msg) {
        self.route_held(msg, Held::Rename);
    }

    /// Routes a `Msg::TreeCreatePromptReply` without ever dropping it on a
    /// full sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped reply here leaves the create prompt open with no path
    /// forward: nothing re-issues the `RpcCall::TreeCreatePrompt` on its
    /// own, so the user's typed name would simply vanish.
    pub(crate) fn route_create_prompt(&self, msg: Msg) {
        self.route_held(msg, Held::CreatePrompt);
    }

    /// Routes a `Msg::TreeRenamePromptReply` without ever dropping it on a
    /// full sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped reply here leaves the rename prompt open with no path
    /// forward, on the same terms as [`route_create_prompt`](Self::route_create_prompt).
    pub(crate) fn route_rename_prompt(&self, msg: Msg) {
        self.route_held(msg, Held::RenamePrompt);
    }

    /// Routes a `Msg::TreeDeleteConfirmReply` without ever dropping it on a
    /// full sink, and without blocking, on the same terms as
    /// [`route_probe_reply`](Self::route_probe_reply).
    ///
    /// A dropped reply here is the one this crate cannot afford to lose
    /// silently: `vim.fn.confirm` has already returned by the time this
    /// fires, so a lost reply would leave the user's choice permanently
    /// un-acted-on rather than merely stale.
    pub(crate) fn route_delete_confirm(&self, msg: Msg) {
        self.route_held(msg, Held::DeleteConfirm);
    }

    fn route_held(&self, msg: Msg, which: Held) {
        let mut route = self.route.lock().unwrap_or_else(PoisonError::into_inner);
        route.retry_deferred();
        let Some(sink) = route.sink.clone() else {
            route.presink.push_back(msg);
            return;
        };
        route.hold_if_refused(which, sink.try_send(msg));
        self.parked.store(route.parked(), Ordering::Release);
    }

    /// Routes this connection's terminal `Msg::EngineStopped`, stamped with
    /// [`generation`](Self::generation), with a blocking `send` rather than
    /// `try_send` (see module docs' bounded channel contract for why a
    /// dropped `EngineStopped` is unrecoverable, unlike a dropped
    /// `RedrawReady`). Stages it in the arrival-order FIFO if no sink is
    /// attached yet, same as [`route_msg`](Self::route_msg).
    ///
    /// The stamp is what makes a restart safe. Every connection this process
    /// opens shares one loop channel, and the reader of a connection being
    /// replaced posts its stop *after* the replacement is live -- the
    /// teardown a restart performs is what produces that stop. Unstamped, a
    /// loop reading it would resolve it against the engine it is now running
    /// and tear down the replacement it had just brought up.
    pub(crate) fn route_engine_stopped(&self, reason: Option<String>) {
        self.route_terminal(Msg::EngineStopped {
            generation: self.generation,
            reason,
        });
    }

    fn route_terminal(&self, msg: Msg) {
        let mut route = self.route.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(sink) = route.sink.clone() else {
            route.presink.push_back(msg);
            return;
        };
        drop(route);
        // blocks only if the channel is momentarily full; the reader thread
        // calling this is already exiting and has nothing else left to do.
        // Err means the receiver end is already gone, which has nothing
        // left to signal either.
        let _ = sink.send(msg);
    }

    /// Installs `sink` and returns what was already staged before this call existed, instead of
    /// sending any of it: the presink FIFO's messages in arrival order, and whether damage was
    /// already pending. `sink` is not guaranteed to have a consumer draining it yet at the moment
    /// this call is made -- the runtime loop that eventually reads it can start well after this
    /// call returns -- so a send performed here has no bound on how long it can block: an
    /// unconsumed channel already holding other traffic (other producer threads send into the same
    /// channel, blocking) can fill up and wedge both senders permanently. Returning the staged
    /// state instead lets the caller resolve it through its own dispatch path once it knows a
    /// consumer exists, exactly the way [`DamagePump::take_damage`]'s `Msg::RedrawReady` catch-up
    /// is resolved by `runtime::run`'s loop. Routing installed by this call for *steady-state*
    /// traffic afterward ([`fold_redraw`](Self::fold_redraw), [`route_msg`](Self::route_msg),
    /// [`route_terminal`](Self::route_terminal)) is unchanged: those still write into `sink`
    /// directly, because by the time they run, `sink`'s real consumer is guaranteed to already be
    /// draining it.
    pub(crate) fn attach_sink(
        self: &Arc<Self>,
        sink: impl MsgSink + Send + Sync + 'static,
    ) -> (DamagePump, SinkCutover) {
        let presink = {
            let mut route = self.route.lock().unwrap_or_else(PoisonError::into_inner);
            route.sink = Some(Arc::new(sink));
            route.presink.drain(..).collect()
        };
        let redraw_pending = {
            let buf = self.damage.lock().unwrap_or_else(PoisonError::into_inner);
            buf.is_pending()
        };
        (
            DamagePump {
                shared: Arc::clone(self),
            },
            SinkCutover {
                presink,
                redraw_pending,
            },
        )
    }

    fn staged(&self) -> bool {
        let buf = self.damage.lock().unwrap_or_else(PoisonError::into_inner);
        buf.has_staged()
    }

    fn take_damage(
        &self,
        drain: impl FnOnce(&mut DamageBuffer) -> Vec<UiEvent>,
    ) -> (Vec<UiEvent>, Option<Instant>) {
        self.take_damage_with(drain, crate::redraw_log::drained)
    }

    /// Drains the buffer through `drain` and hands the drained events to
    /// `log` once the damage lock is released.
    fn take_damage_with(
        &self,
        drain: impl FnOnce(&mut DamageBuffer) -> Vec<UiEvent>,
        log: impl FnOnce(&[UiEvent]),
    ) -> (Vec<UiEvent>, Option<Instant>) {
        let mut buf = self.damage.lock().unwrap_or_else(PoisonError::into_inner);
        let events = drain(&mut buf);
        let drained_at = buf.drained_at();
        #[cfg(all(unix, feature = "bench-taps"))]
        self.drained_batch
            .store(buf.drained_batch, Ordering::Relaxed);
        // the reader thread folds into this buffer, so a log write made
        // under its lock would hold the fold behind the log
        drop(buf);
        log(&events);
        (events, drained_at)
    }
}

/// The runtime-facing handle for draining compacted damage. Cheap to clone
/// via [`Engine::start_pump`](crate::process::Engine::start_pump)'s
/// `Arc`-backed state, though the runtime loop's call site only ever needs
/// one.
pub struct DamagePump {
    shared: Arc<PumpShared>,
}

/// What `PumpShared::attach_sink` found already staged before `sink`
/// existed, returned instead of sent so the caller can resolve it through
/// its own dispatch path against a channel that may not have a consumer
/// running yet. `presink` is in arrival order; `redraw_pending` mirrors
/// `DamageBuffer::is_pending` at the moment of the call, for the caller to
/// resolve via [`DamagePump::take_damage`] the same way `runtime::run`'s
/// loop resolves a live `Msg::RedrawReady`.
pub struct SinkCutover {
    pub presink: Vec<Msg>,
    pub redraw_pending: bool,
}

/// The generation of a message that stands behind a barrier (see the
/// module docs' barrier), the one predicate routing and
/// [`DamagePump::admit`] both read, so no barrier is raised that nothing
/// passes.
fn barrier_generation(msg: &Msg) -> Option<u64> {
    match msg {
        Msg::FeatureInvoke { generation, .. }
        | Msg::OpenHandedOver { generation, .. }
        | Msg::OpenSettled { generation } => *generation,
        _ => None,
    }
}

/// A received message as [`DamagePump::admit`] hands it back: `before`
/// is applied first, then `msg`.
#[must_use]
#[non_exhaustive]
pub struct Admitted {
    /// What nvim drew ahead of a barred message (see the module docs'
    /// barrier) and no drain had taken, with when the reader folded it.
    /// `None` for every other message, and where nothing stood before it.
    pub before: Option<(Vec<UiEvent>, Option<Instant>)>,
    pub msg: Msg,
}

impl Admitted {
    /// The queue for this admission, popped from the back: what nvim drew
    /// before a barred message is applied first, and the message itself
    /// after. The one ordering both `runtime::run`'s loop and a test driver
    /// replaying its admission need, kept beside `admit` so both call it.
    #[must_use]
    pub fn into_stack(self) -> Vec<Msg> {
        let mut queue = vec![self.msg];
        if let Some((before, _)) = self.before {
            queue.push(Msg::Redraw(before));
        }
        queue
    }
}

impl DamagePump {
    /// The number of the last parsed redraw batch whose `Flush` the most
    /// recent drain that took anything carried; zero before one did.
    #[cfg(all(unix, feature = "bench-taps"))]
    #[must_use]
    pub fn drained_batch(&self) -> u64 {
        self.shared.drained_batch.load(Ordering::Relaxed)
    }

    /// Clears the pending flag and drains every compacted event staged up
    /// to the last `Flush`, in one lock acquisition. Non-blocking: this
    /// never waits on the reader thread. Drains past a routed barred message
    /// (see the module docs' barrier), for a consumer that never admits
    /// one.
    #[must_use]
    pub fn take_damage(&self) -> Vec<UiEvent> {
        self.shared.take_damage(DamageBuffer::take).0
    }

    /// The runtime's drain: up to the last `Flush` staged before the oldest
    /// barred message (see the module docs' barrier) not yet passed through
    /// [`admit`](Self::admit), with the moment
    /// the reader thread folded the batch being returned -- the moment
    /// those bytes were on the wire, which is several milliseconds before a
    /// busy loop reaches them and is what a caller dating engine traffic
    /// wants. `None` where the drain returned nothing. One lock
    /// acquisition, as [`take_damage`](Self::take_damage) is.
    ///
    /// A batch that straddles a barred message takes the loop one more
    /// drain, after the message; with none in flight this is
    /// `take_damage`.
    #[must_use]
    pub fn take_damage_folded(&self) -> (Vec<UiEvent>, Option<Instant>) {
        self.shared.take_damage(DamageBuffer::take_to_barrier)
    }

    /// Takes a received message in the order the consumer applies it: for
    /// a barred message (see the module docs' barrier) this connection
    /// routed, what nvim drew before sending it that no drain has taken
    /// yet, then the message. Every message a consumer of
    /// [`take_damage_folded`](Self::take_damage_folded) receives passes
    /// through here, or the damage nvim draws after a barred message is
    /// never drained. Anything else, a barred message included whose
    /// generation is not this connection's, comes back alone with no damage
    /// lock taken.
    /// A message a full channel refused earlier is retried first, as
    /// [`retry_deferred`](Self::retry_deferred) states.
    pub fn admit(&self, msg: Msg) -> Admitted {
        // taking a message off the channel is what frees the room a refused
        // one needs, and an idle reader makes no routing attempt to carry it
        self.retry_deferred();
        let before = if barrier_generation(&msg) == Some(self.shared.generation) {
            let (events, folded_at) = self.shared.take_damage(DamageBuffer::pass_barrier);
            (!events.is_empty()).then_some((events, folded_at))
        } else {
            None
        };
        Admitted { before, msg }
    }

    /// Whether the reader has already staged a batch nobody has drained.
    ///
    /// For a caller dating a keystroke by the frame that answered it: a
    /// batch standing here when the key is written to the engine was folded
    /// before the engine had seen that key, so the frame it drives answers
    /// something else. One lock acquisition, and never on the paint path --
    /// [`take_damage`](Self::take_damage) is what that path calls.
    #[must_use]
    pub fn staged(&self) -> bool {
        self.shared.staged()
    }

    /// Re-attempts every message a full channel refused, the way the
    /// reader's next routing attempt would.
    ///
    /// [`admit`](Self::admit) runs it on every message the loop takes off
    /// the channel, since that is what frees the room a refused message
    /// needs, and the reader makes no routing attempt of its own while nvim
    /// is idle. One atomic load while nothing is parked, and one lock
    /// acquisition otherwise.
    pub fn retry_deferred(&self) {
        if !self.shared.parked.load(Ordering::Acquire) {
            return;
        }
        let mut route = self
            .shared
            .route
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        route.retry_deferred();
        self.shared.parked.store(route.parked(), Ordering::Release);
    }

    /// A pump on a connection of its own with `sink` attached, for a test
    /// that drives routing with no engine behind it.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn attached_for_test(sink: impl MsgSink + Send + Sync + 'static) -> Self {
        PumpShared::new().attach_sink(sink).0
    }

    /// Routes `msg` as the reader routes a registration reply, parking it
    /// when the sink is full.
    #[cfg(any(test, feature = "test-support"))]
    pub fn route_claims_for_test(&self, msg: Msg) {
        self.shared.route_claims(msg);
    }

    /// Routes `msg` as the reader routes a decoded `view_bridge` event.
    #[cfg(any(test, feature = "test-support"))]
    pub fn route_bridge_for_test(&self, msg: Msg) {
        self.shared.route_bridge(msg);
    }

    /// Folds `events` as the reader folds a decoded `redraw` batch.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fold_redraw_for_test(&self, events: Vec<UiEvent>) {
        self.shared.fold_redraw(events);
    }

    /// Routes a `:View feature verb` invocation as the reader routes one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn route_invocation_for_test(&self, feature: &str, verb: &str) {
        self.shared
            .route_invocation(feature.to_string(), verb.to_string());
    }
}

/// Deterministic synthetic "redraw storm" generator, and the fold+drain
/// entry point that exercises it against a real [`DamageBuffer`] -- the
/// hot path `benches/damage_fold.rs` measures. Gated behind the
/// `bench-support` feature as well as `cfg(test)`: an external bench binary
/// only ever sees this crate's `pub` items (the same boundary a downstream
/// consumer crosses), so benching the fold hot path against its own
/// generator needs *some* public surface, but neither belongs in
/// view-engine's default API -- only this module's own `#[cfg(test)]`
/// property tests (`compaction_preserves_final_grid_and_non_grid_subsequence`
/// and its multi-take sibling) and the `bench-support`-gated bench need it.
#[cfg(any(test, feature = "bench-support"))]
pub mod storm {
    use super::DamageBuffer;
    use view_core::events::{GridCell, UiEvent};

    fn cell(text: &str, repeat: u64) -> GridCell {
        GridCell {
            text: text.to_string(),
            hl_id: 0,
            repeat,
        }
    }

    /// A single-run `GridLine` covering `len` cells of `"x"` starting at
    /// `(row, col_start)` on grid 1: the storm generator's and the ordinary
    /// unit tests' shared building block for "some cell content changed
    /// here."
    #[must_use]
    pub fn line(row: u64, col_start: u64, len: u64) -> UiEvent {
        UiEvent::GridLine {
            grid: 1,
            row,
            col_start,
            cells: vec![cell("x", len)],
        }
    }

    /// Minimal xorshift64: no external randomness dependency for a
    /// hand-rolled generative test, deterministic per seed for reproducible
    /// failures (and reproducible bench inputs). `pub(super)`: this
    /// module's sibling `mod tests` reuses it (with its own, differently
    /// mixed seed) to schedule `fold`/`take` calls in
    /// `compaction_multi_take_schedule_matches_raw_at_each_flush_boundary`,
    /// a generative concern unrelated to the storm generator itself but
    /// sharing the same "no external randomness dependency" tradeoff.
    pub(super) struct Xorshift(u64);
    impl Xorshift {
        pub(super) fn new(seed: u64) -> Self {
            Self(seed)
        }
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        pub(super) fn below(&mut self, n: u64) -> u64 {
            self.next_u64() % n.max(1)
        }
    }

    const GRID_W: u64 = 6;
    const GRID_H: u64 = 4;

    fn gen_event(rng: &mut Xorshift) -> UiEvent {
        match rng.below(10) {
            0 => line(rng.below(GRID_H), rng.below(GRID_W), 1 + rng.below(GRID_W)),
            1 => UiEvent::GridScroll {
                grid: 1,
                top: 0,
                bot: GRID_H,
                left: 0,
                right: GRID_W,
                rows: if rng.below(2) == 0 { 1 } else { -1 },
            },
            2 => UiEvent::GridClear { grid: 1 },
            3 => UiEvent::GridCursorGoto {
                grid: 1,
                row: rng.below(GRID_H),
                col: rng.below(GRID_W),
            },
            4 => UiEvent::HlAttrDefine {
                id: rng.below(4),
                fg: Some(rng.below(0xff_ffff) as u32),
                bg: None,
                bold: rng.below(2) == 0,
                italic: false,
                underline: false,
                reverse: false,
            },
            5 => UiEvent::DefaultColorsSet {
                fg: Some(rng.below(0xff_ffff) as u32),
                bg: Some(rng.below(0xff_ffff) as u32),
                sp: None,
            },
            6 => UiEvent::ModeChange {
                mode: "insert".to_string(),
                mode_idx: rng.below(3),
            },
            7 => UiEvent::MsgShow {
                kind: "echomsg".to_string(),
                content: vec![(0, format!("m{}", rng.below(1000)))],
                replace_last: rng.below(2) == 0,
            },
            // deliberately a small range close to GRID_W/GRID_H rather than
            // an unrelated size: out-of-bounds cell ops are safe no-ops
            // (Grid::apply), but a resize wildly smaller than the row/col
            // range GridLine/GridCursorGoto generate would make most of
            // them land off-grid and exercise nothing
            8 => UiEvent::GridResize {
                grid: 1,
                width: 1 + rng.below(GRID_W + 2),
                height: 1 + rng.below(GRID_H + 2),
            },
            _ => UiEvent::Flush,
        }
    }

    /// Generates one deterministic synthetic redraw storm: a leading full
    /// grid resize, `len` random cell/scroll/clear/cursor/highlight/mode/
    /// message events, then a trailing `Flush` -- the same shape (mixed
    /// event kinds, scroll-interleaved, occasionally resize-barriered) a
    /// real edit-and-scroll session produces, without spawning nvim.
    #[must_use]
    pub fn gen_sequence(seed: u64, len: usize) -> Vec<UiEvent> {
        let mut rng = Xorshift::new(seed.wrapping_mul(2_685_821_657) | 1);
        let mut out = vec![UiEvent::GridResize {
            grid: 1,
            width: GRID_W,
            height: GRID_H,
        }];
        for _ in 0..len {
            out.push(gen_event(&mut rng));
        }
        out.push(UiEvent::Flush);
        out
    }

    /// Folds `events` through a fresh [`DamageBuffer`] and drains the
    /// compacted result: the fold+take pair `PumpShared::fold_redraw` and
    /// `DamagePump::take_damage` drive in production, exposed here since a
    /// bench binary (an external compilation unit) only ever reaches this
    /// crate's `pub` items -- `DamageBuffer` itself stays crate-private.
    #[must_use]
    pub fn fold_and_take(events: Vec<UiEvent>) -> Vec<UiEvent> {
        let mut buf = DamageBuffer::default();
        buf.fold_batch(events);
        buf.take()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::storm::{gen_sequence, line};
    use super::*;
    use view_core::model::Model;
    use view_core::update::update;

    /// `into_stack` pops the message first when nothing preceded it, and
    /// the earlier redraw first when something did.
    ///
    /// Disconfirm: pushing `self.msg` after the `before` branch fails the
    /// second assertion here (the invocation pops first).
    #[test]
    fn into_stack_orders_a_preceding_redraw_ahead_of_the_message() {
        let bare = Admitted {
            before: None,
            msg: Msg::RedrawReady,
        };
        let mut queue = bare.into_stack();
        assert!(matches!(queue.pop(), Some(Msg::RedrawReady)));
        assert!(queue.is_empty());

        let drawn = vec![UiEvent::Flush];
        let preceded = Admitted {
            before: Some((drawn.clone(), None)),
            msg: Msg::RedrawReady,
        };
        let mut queue = preceded.into_stack();
        assert!(matches!(queue.pop(), Some(Msg::Redraw(ref events)) if *events == drawn));
        assert!(matches!(queue.pop(), Some(Msg::RedrawReady)));
        assert!(queue.is_empty());
    }

    /// The drain releases the damage lock before it logs, so the reader
    /// thread's fold never waits on the redraw log.
    ///
    /// Disconfirm: calling `log` above `drop(buf)` fails here.
    #[test]
    fn the_drain_logs_after_releasing_the_damage_lock() {
        let shared = PumpShared::new();
        shared.fold_redraw(vec![line(0, 0, 3), UiEvent::Flush]);
        let mut logged = None;
        let (events, _) = shared.take_damage_with(DamageBuffer::take, |events| {
            assert!(
                shared.damage.try_lock().is_ok(),
                "the drain logs while it holds the damage lock"
            );
            logged = Some(events.len());
        });
        assert_eq!(logged, Some(events.len()));
        assert!(!events.is_empty());
    }

    #[test]
    fn take_damage_drains_up_to_last_flush_and_leaves_partial_staged() {
        let mut buf = DamageBuffer::default();
        buf.fold_batch(vec![line(0, 0, 3), UiEvent::Flush]);
        buf.fold_batch(vec![line(1, 0, 3)]); // no Flush yet: must stay staged
        let drained = buf.take();
        assert_eq!(drained, vec![line(0, 0, 3), UiEvent::Flush]);

        // the partial post-flush event is retained; a later Flush drains it
        buf.fold_batch(vec![UiEvent::Flush]);
        let drained2 = buf.take();
        assert_eq!(drained2, vec![line(1, 0, 3), UiEvent::Flush]);
    }

    #[test]
    fn take_damage_with_no_flush_yet_returns_empty_and_keeps_staged() {
        let mut buf = DamageBuffer::default();
        buf.fold_batch(vec![line(0, 0, 3)]);
        assert_eq!(buf.take(), Vec::<UiEvent>::new());
        buf.fold_batch(vec![UiEvent::Flush]);
        assert_eq!(buf.take(), vec![line(0, 0, 3), UiEvent::Flush]);
    }

    /// A drained batch is dated by the fold that staged its `Flush` -- when
    /// the bytes were read off the wire -- rather than by the drain, which
    /// is a loop pass or several later and is what a log writing the census
    /// from its own clock reports instead. A drain that reached no `Flush`
    /// dates nothing.
    #[test]
    fn a_drained_batch_carries_the_fold_that_staged_its_flush() {
        let mut buf = DamageBuffer::default();
        let before = Instant::now();
        buf.fold_batch(vec![line(0, 0, 3), UiEvent::Flush]);
        let after = Instant::now();
        // a later fold reaching no `Flush` leaves the drained batch's own
        // reading alone
        buf.fold_batch(vec![line(1, 0, 3)]);
        assert!(!buf.take().is_empty());
        let folded = buf
            .drained_at()
            .expect("the drained batch carries no reading");
        assert!(
            folded >= before && folded <= after,
            "the reading is not the fold's own"
        );

        assert_eq!(buf.take(), Vec::<UiEvent>::new());
        assert!(
            buf.drained_at().is_none(),
            "a drain that reached no flush dated a batch anyway"
        );
    }

    #[test]
    fn n_folds_without_a_drain_transition_the_flag_exactly_once() {
        let mut buf = DamageBuffer::default();
        let mut transitions = 0;
        for _ in 0..50 {
            if buf.fold_batch(vec![line(0, 0, 1), UiEvent::Flush]) {
                transitions += 1;
            }
        }
        assert_eq!(
            transitions, 1,
            "expected exactly one false->true transition across 50 undrained folds"
        );
        assert!(buf.is_pending());
    }

    #[test]
    fn fold_after_take_damage_returns_leaves_a_token_pending() {
        // reproduces the lost-wakeup shape a split flag/buffer design
        // allows: drain first (clearing pending under the same lock as the
        // drain), then fold, and the flag must already be armed again for
        // the next caller instead of requiring a second unrelated event to
        // discover it.
        let mut buf = DamageBuffer::default();
        assert!(buf.fold_batch(vec![line(0, 0, 1), UiEvent::Flush]));
        let _ = buf.take();
        assert!(!buf.is_pending(), "take() must clear the flag");

        let transitioned = buf.fold_batch(vec![line(1, 0, 1), UiEvent::Flush]);
        assert!(
            transitioned,
            "a fold landing after take() returned must re-arm the flag"
        );
        assert!(buf.is_pending());
    }

    #[test]
    fn an_unflushed_batch_still_reads_as_staged_after_a_drain_returned_empty() {
        // the wakeup flag and the buffer answer different questions: a fold
        // with no Flush in it arms `pending`, and the take that clears the
        // flag drains nothing, so a keystroke asking "was a batch folded
        // before the engine saw me" has to read the buffer.
        let mut buf = DamageBuffer::default();
        assert!(buf.fold_batch(vec![line(0, 0, 1)]));
        assert!(buf.take().is_empty());
        assert!(!buf.is_pending());
        assert!(
            buf.has_staged(),
            "the events folded before the empty drain are still staged"
        );

        buf.fold_batch(vec![UiEvent::Flush]);
        let _ = buf.take();
        assert!(!buf.has_staged(), "a flushed drain empties the buffer");
    }

    #[test]
    fn grid_line_replaces_fully_covered_earlier_run_same_row() {
        let mut buf = DamageBuffer::default();
        buf.fold_batch(vec![
            line(0, 0, 3),  // fully covered by the next write
            line(0, 0, 10), // supersedes it
            UiEvent::Flush,
        ]);
        let drained = buf.take();
        assert_eq!(
            drained,
            vec![line(0, 0, 10), UiEvent::Flush],
            "the fully-covered earlier run must be elided, not just retained"
        );
    }

    #[test]
    fn grid_scroll_is_a_compaction_barrier_for_earlier_same_row_runs() {
        let mut buf = DamageBuffer::default();
        let scroll = UiEvent::GridScroll {
            grid: 1,
            top: 0,
            bot: 10,
            left: 0,
            right: 10,
            rows: 1,
        };
        buf.fold_batch(vec![
            line(0, 0, 3),
            scroll.clone(),
            line(0, 0, 10), // same row number, but the scroll relocated it
            UiEvent::Flush,
        ]);
        let drained = buf.take();
        assert_eq!(
            drained,
            vec![line(0, 0, 3), scroll, line(0, 0, 10), UiEvent::Flush],
            "a GridScroll between two same-row runs must block elision"
        );
    }

    #[test]
    fn grid_resize_is_a_compaction_barrier_for_everything_before_it() {
        let mut buf = DamageBuffer::default();
        let resize = UiEvent::GridResize {
            grid: 1,
            width: 20,
            height: 20,
        };
        buf.fold_batch(vec![
            line(0, 0, 3),
            resize.clone(),
            line(0, 0, 10),
            UiEvent::GridClear { grid: 1 },
            UiEvent::Flush,
        ]);
        let drained = buf.take();
        // the pre-resize line survives both the later covering GridLine and
        // the later GridClear; the resize barrier protects it from both
        assert_eq!(
            drained,
            vec![
                line(0, 0, 3),
                resize,
                UiEvent::GridClear { grid: 1 },
                UiEvent::Flush,
            ],
        );
    }

    #[test]
    fn grid_clear_drops_earlier_cell_content_but_keeps_cursor_and_hl() {
        let mut buf = DamageBuffer::default();
        let goto = UiEvent::GridCursorGoto {
            grid: 1,
            row: 2,
            col: 3,
        };
        let hl = UiEvent::HlAttrDefine {
            id: 1,
            fg: None,
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        };
        let colors = UiEvent::DefaultColorsSet {
            fg: Some(1),
            bg: Some(2),
            sp: None,
        };
        buf.fold_batch(vec![
            line(0, 0, 3),
            goto.clone(),
            hl.clone(),
            colors.clone(),
            UiEvent::GridClear { grid: 1 },
            UiEvent::Flush,
        ]);
        let drained = buf.take();
        assert_eq!(
            drained,
            vec![
                goto,
                hl,
                colors,
                UiEvent::GridClear { grid: 1 },
                UiEvent::Flush,
            ],
            "GridClear must drop only the earlier cell-content GridLine"
        );
    }

    #[test]
    fn grid_clear_drops_across_an_intervening_scroll_unlike_grid_line_elision() {
        // GridScroll is a barrier for GridLine's same-row elision (see
        // grid_scroll_is_a_compaction_barrier_for_earlier_same_row_runs),
        // but GridClear resets every cell unconditionally, so its drop is
        // correct regardless of what a scroll did to those cells first: the
        // final state after Clear depends only on what is staged after it.
        let mut buf = DamageBuffer::default();
        let scroll = UiEvent::GridScroll {
            grid: 1,
            top: 0,
            bot: 10,
            left: 0,
            right: 10,
            rows: 1,
        };
        buf.fold_batch(vec![
            line(0, 0, 3),
            scroll,
            line(1, 0, 3),
            UiEvent::GridClear { grid: 1 },
            UiEvent::Flush,
        ]);
        let drained = buf.take();
        assert_eq!(
            drained,
            vec![UiEvent::GridClear { grid: 1 }, UiEvent::Flush],
            "GridClear must drop cell-content staged both before and after an intervening scroll"
        );
    }

    #[test]
    fn unflushed_line_does_not_tear_an_already_flushed_same_row_write() {
        // a later, still-unflushed GridLine must not elide an earlier run
        // that already reached a Flush. Without the
        // compaction_start() boundary, this fold's same-row full-coverage
        // check has no reason to distinguish the two batches (no resize or
        // scroll occurred between them) and would tombstone the flushed
        // row's content -- a frame that never existed on the wire.
        let mut buf = DamageBuffer::default();
        let resize = UiEvent::GridResize {
            grid: 1,
            width: 20,
            height: 20,
        };
        buf.fold_batch(vec![
            resize.clone(),
            line(0, 0, 5),
            line(2, 0, 5),
            UiEvent::Flush,
        ]);
        buf.fold_batch(vec![line(0, 0, 10)]); // fully covers row 0, but unflushed

        let drained = buf.take();
        assert_eq!(
            drained,
            vec![resize, line(0, 0, 5), line(2, 0, 5), UiEvent::Flush],
            "the flushed row-0 write must survive the later unflushed same-row fold"
        );

        // the unflushed line is still staged, retained for the next flush
        let drained2 = {
            buf.fold_batch(vec![UiEvent::Flush]);
            buf.take()
        };
        assert_eq!(drained2, vec![line(0, 0, 10), UiEvent::Flush]);
    }

    #[test]
    fn unflushed_grid_clear_does_not_drop_an_already_flushed_line() {
        // a later, still-unflushed GridClear must not drop an earlier run
        // that already reached a Flush. GridClear's
        // drop rule is barrier_epoch-gated, not flush-gated, so without the
        // compaction_start() boundary it would tombstone the flushed line
        // too (no resize happened between the two folds).
        let mut buf = DamageBuffer::default();
        let resize = UiEvent::GridResize {
            grid: 1,
            width: 20,
            height: 20,
        };
        buf.fold_batch(vec![resize.clone(), line(0, 0, 5), UiEvent::Flush]);
        buf.fold_batch(vec![UiEvent::GridClear { grid: 1 }]); // unflushed

        let drained = buf.take();
        assert_eq!(
            drained,
            vec![resize, line(0, 0, 5), UiEvent::Flush],
            "the flushed line must survive the later unflushed GridClear"
        );

        // the unflushed clear is still staged, retained for the next flush
        let drained2 = {
            buf.fold_batch(vec![UiEvent::Flush]);
            buf.take()
        };
        assert_eq!(
            drained2,
            vec![UiEvent::GridClear { grid: 1 }, UiEvent::Flush]
        );
    }

    #[test]
    fn ten_thousand_undrained_folds_produce_at_most_one_channel_token() {
        // watchdog: the pending-flag dedup plus non-blocking try_send means
        // this loop cannot legitimately block; a regression that made
        // fold_redraw block on a full channel would hang this join past the
        // budget instead of failing a normal assertion.
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let (_pump, _cutover) = shared.attach_sink(tx);
        let flood = std::thread::spawn(move || {
            for i in 0..10_000u64 {
                shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);
                let _ = i;
            }
        });
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = flood.join();
            let _ = done_tx.send(());
        });
        assert!(
            done_rx
                .recv_timeout(view_test_support::host_deadline(
                    std::time::Duration::from_secs(2)
                ))
                .is_ok(),
            "10,000 undrained folds did not complete: fold_redraw blocked"
        );
        let mut count = 0;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        assert!(
            count <= 1,
            "expected at most one deduped RedrawReady token, got {count}"
        );
    }

    #[test]
    fn failed_redraw_token_send_disarms_pending_flag_so_next_fold_retries() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx.clone());
        // fill the channel's one slot with a dummy Msg so this fold's
        // RedrawReady token has nowhere to land and try_send fails
        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");

        shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);
        assert!(matches!(rx.try_recv(), Ok(Msg::Resized { .. })));
        assert!(
            rx.try_recv().is_err(),
            "no RedrawReady token reached the channel from the failed send"
        );

        // a fold after the disarm must re-arm and retry, now there is room
        shared.fold_redraw(vec![line(1, 0, 1), UiEvent::Flush]);
        assert!(
            matches!(rx.try_recv(), Ok(Msg::RedrawReady)),
            "a fold after a disarmed flag must re-attempt the RedrawReady send"
        );

        // the damage from both folds was never lost, only its wakeup was
        let drained = pump.take_damage();
        assert_eq!(
            drained,
            vec![line(0, 0, 1), UiEvent::Flush, line(1, 0, 1), UiEvent::Flush]
        );
    }

    fn route_invoke(shared: &PumpShared) {
        shared.route_invocation("ai".to_string(), "open".to_string());
    }

    /// The next message on `rx`, which the test expects to be an
    /// invocation.
    fn received_invocation(rx: &std::sync::mpsc::Receiver<Msg>) -> Msg {
        let msg = rx.try_recv().expect("an invocation is queued");
        assert!(matches!(msg, Msg::FeatureInvoke { .. }), "{msg:?}");
        msg
    }

    /// What [`DamagePump::admit`] hands back ahead of `msg`, empty where it
    /// hands back nothing.
    fn admitted_before(pump: &DamagePump, msg: Msg) -> Vec<UiEvent> {
        pump.admit(msg)
            .before
            .map(|(events, _)| events)
            .unwrap_or_default()
    }

    /// The runtime's drain stops at the flush an invocation was routed
    /// behind, and the rest waits for the invocation to be admitted,
    /// whichever of the drain and the admission comes first. A clear and a
    /// covering line nvim sent after the invocation leave the line before
    /// it standing.
    #[test]
    fn the_runtimes_drain_never_passes_an_invocation_it_has_not_received() {
        let flush_a = || vec![line(0, 0, 3), UiEvent::Flush];
        let flush_b = || {
            vec![
                UiEvent::GridClear { grid: 1 },
                line(0, 0, 10),
                UiEvent::Flush,
            ]
        };
        for drained_first in [true, false] {
            let shared = PumpShared::new();
            let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
            let (pump, _cutover) = shared.attach_sink(tx);
            shared.fold_redraw(flush_a());
            route_invoke(&shared);
            shared.fold_redraw(flush_b());
            assert!(matches!(rx.try_recv(), Ok(Msg::RedrawReady)));
            let invocation = received_invocation(&rx);
            assert!(rx.try_recv().is_err(), "B is announced by the invocation");

            if drained_first {
                assert_eq!(pump.take_damage_folded().0, flush_a());
                assert!(
                    shared.damage.lock().unwrap().is_pending(),
                    "the rest is left pending behind the invocation"
                );
                assert_eq!(pump.take_damage_folded().0, Vec::<UiEvent>::new());
                assert_eq!(admitted_before(&pump, invocation), Vec::<UiEvent>::new());
            } else {
                assert_eq!(admitted_before(&pump, invocation), flush_a());
            }
            assert_eq!(
                pump.take_damage_folded().0,
                flush_b(),
                "drained first: {drained_first}"
            );
        }
    }

    /// A loop that takes a picture's hand-off and its callback's word only
    /// once nvim has drawn all three frames applies them in the order nvim
    /// sent them: the frame before the hand-off ahead of it, the window
    /// with the edited buffer between the two, and the buffer back after
    /// the word.
    #[test]
    fn the_runtimes_drain_keeps_a_hand_off_between_the_frames_around_it() {
        let frame = |row| vec![line(row, 0, 3), UiEvent::Flush];
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared.fold_redraw(frame(0));
        shared.route_bridge(Msg::OpenHandedOver {
            generation: None,
            path: std::path::PathBuf::from("/a.png"),
        });
        shared.fold_redraw(frame(1));
        shared.route_bridge(Msg::OpenSettled { generation: None });
        shared.fold_redraw(frame(2));
        let rows = |events: Vec<UiEvent>| {
            events
                .into_iter()
                .filter_map(|event| match event {
                    UiEvent::GridLine { row, .. } => Some(row.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut seen = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            let admitted = pump.admit(msg);
            seen.extend(
                admitted
                    .before
                    .map(|(events, _)| rows(events))
                    .unwrap_or_default(),
            );
            match admitted.msg {
                Msg::RedrawReady => seen.extend(rows(pump.take_damage_folded().0)),
                Msg::OpenHandedOver {
                    generation: Some(_),
                    ..
                } => seen.push("open".to_string()),
                Msg::OpenSettled {
                    generation: Some(_),
                } => seen.push("settled".to_string()),
                msg => seen.push(format!("{msg:?}")),
            }
            seen.extend(rows(pump.take_damage_folded().0));
        }
        assert_eq!(seen, ["0", "open", "1", "settled", "2"]);
    }

    /// `admit` hands an invocation back behind the redraw nvim sent before
    /// it, and any other message alone with the barrier left standing.
    #[test]
    fn admitting_an_invocation_applies_what_nvim_drew_before_it_first() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared.fold_redraw(vec![line(0, 0, 3), UiEvent::Flush]);
        route_invoke(&shared);
        shared.fold_redraw(vec![line(1, 0, 3), UiEvent::Flush]);
        assert!(matches!(rx.try_recv(), Ok(Msg::RedrawReady)));
        let invocation = received_invocation(&rx);

        let other = pump.admit(Msg::RedrawReady);
        assert!(other.before.is_none());
        assert!(matches!(other.msg, Msg::RedrawReady));

        let admitted = pump.admit(invocation);
        assert_eq!(
            admitted.before.map(|(events, _)| events),
            Some(vec![line(0, 0, 3), UiEvent::Flush])
        );
        assert!(matches!(admitted.msg, Msg::FeatureInvoke { .. }));
        assert_eq!(
            pump.take_damage_folded().0,
            vec![line(1, 0, 3), UiEvent::Flush]
        );
    }

    /// A message of a kind no barrier stands behind, routed through
    /// `route_behind_barrier`, raises none, so the next drain takes every
    /// frame staged.
    #[test]
    fn a_message_of_another_kind_raises_no_barrier() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared.fold_redraw(vec![line(0, 0, 3), UiEvent::Flush]);
        shared.route_behind_barrier(Msg::OpenPatternSkipped {
            event: "BufReadCmd".to_string(),
            pattern: "*.png".to_string(),
            group: "y".to_string(),
        });
        shared.fold_redraw(vec![line(1, 0, 3), UiEvent::Flush]);
        assert!(matches!(rx.try_recv(), Ok(Msg::RedrawReady)));
        assert!(matches!(rx.try_recv(), Ok(Msg::OpenPatternSkipped { .. })));
        assert_eq!(
            pump.take_damage_folded().0,
            vec![line(0, 0, 3), UiEvent::Flush, line(1, 0, 3), UiEvent::Flush]
        );
    }

    /// An invocation a replaced engine routed onto the shared channel,
    /// reaching the replacement's pump, leaves the replacement's barrier
    /// for the replacement's own invocation.
    #[test]
    fn an_invocation_from_a_replaced_engine_passes_no_barrier() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
        let replaced = PumpShared::new();
        let (_replaced_pump, _cutover) = replaced.attach_sink(tx.clone());
        let shared = PumpShared::new();
        let (pump, _cutover) = shared.attach_sink(tx);
        route_invoke(&replaced);
        let stale = received_invocation(&rx);

        shared.fold_redraw(vec![line(0, 0, 3), UiEvent::Flush]);
        route_invoke(&shared);
        shared.fold_redraw(vec![line(1, 0, 3), UiEvent::Flush]);
        assert!(matches!(rx.try_recv(), Ok(Msg::RedrawReady)));
        let own = received_invocation(&rx);

        let admitted = pump.admit(stale);
        assert!(admitted.before.is_none());
        assert!(matches!(admitted.msg, Msg::FeatureInvoke { .. }));
        assert_eq!(
            pump.take_damage_folded().0,
            vec![line(0, 0, 3), UiEvent::Flush]
        );
        assert_eq!(
            pump.take_damage_folded().0,
            Vec::<UiEvent>::new(),
            "the replacement's own invocation still holds its barrier"
        );
        assert_eq!(admitted_before(&pump, own), Vec::<UiEvent>::new());
        assert_eq!(
            pump.take_damage_folded().0,
            vec![line(1, 0, 3), UiEvent::Flush]
        );
    }

    /// A drain names the last parsed batch whose `Flush` it carried, so a
    /// reader of the taps can tell an application of older damage from the
    /// one that carries a batch parsed before it. A batch still waiting for
    /// its `Flush` is not named, and a drain stopped at an invocation's
    /// barrier names the batch the barrier stands behind.
    #[cfg(all(unix, feature = "bench-taps"))]
    #[test]
    fn a_drain_names_the_last_batch_whose_flush_it_carried() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
        let (pump, _cutover) = shared.attach_sink(tx);
        crate::tap::tap_redraw_parsed();
        let first = crate::tap::parsed_batch();
        shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);
        crate::tap::tap_redraw_parsed();
        let unflushed = crate::tap::parsed_batch();
        assert!(unflushed > first);
        shared.fold_redraw(vec![line(1, 0, 1)]);
        assert_eq!(pump.take_damage_folded().0.len(), 2);
        assert_eq!(pump.drained_batch(), first);

        crate::tap::tap_redraw_parsed();
        let behind = crate::tap::parsed_batch();
        shared.fold_redraw(vec![UiEvent::Flush]);
        route_invoke(&shared);
        crate::tap::tap_redraw_parsed();
        let after = crate::tap::parsed_batch();
        shared.fold_redraw(vec![line(2, 0, 1), UiEvent::Flush]);
        assert_eq!(pump.take_damage_folded().0.len(), 2);
        assert_eq!(pump.drained_batch(), behind);
        assert!(pump.take_damage_folded().0.is_empty());
        let invocation = rx
            .try_iter()
            .find(|msg| matches!(msg, Msg::FeatureInvoke { .. }))
            .expect("an invocation is queued");
        assert!(admitted_before(&pump, invocation).is_empty());
        assert_eq!(pump.take_damage_folded().0.len(), 2);
        assert_eq!(pump.drained_batch(), after);
    }

    /// A drain that ignores barriers keeps each paired with its own
    /// invocation, so the runtime's drain still stops for one it has not
    /// received.
    #[test]
    fn a_drain_past_a_barrier_keeps_it_paired_with_its_invocation() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);
        route_invoke(&shared);
        shared.fold_redraw(vec![line(1, 0, 1), UiEvent::Flush]);
        assert_eq!(pump.take_damage().len(), 4);
        route_invoke(&shared);
        shared.fold_redraw(vec![line(2, 0, 1), UiEvent::Flush]);
        let invocations: Vec<Msg> = rx
            .try_iter()
            .filter(|msg| matches!(msg, Msg::FeatureInvoke { .. }))
            .collect();
        assert_eq!(invocations.len(), 2);
        for (invocation, msg) in (1..=2).zip(invocations) {
            assert_eq!(
                pump.take_damage_folded().0,
                Vec::<UiEvent>::new(),
                "invocation {invocation} not delivered"
            );
            assert_eq!(admitted_before(&pump, msg), Vec::<UiEvent>::new());
        }
        assert_eq!(
            pump.take_damage_folded().0,
            vec![line(2, 0, 1), UiEvent::Flush]
        );
    }

    /// An invocation a full channel refused waits behind it with its
    /// barrier and lands on the loop's retry, so a `:View` command typed
    /// while the loop is behind still runs, after what nvim drew before it.
    #[test]
    fn a_refused_invocation_lands_on_a_retry_behind_its_barrier() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx.clone());
        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");
        shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);
        route_invoke(&shared);
        shared.fold_redraw(vec![line(1, 0, 1), UiEvent::Flush]);
        assert!(matches!(rx.try_recv(), Ok(Msg::Resized { .. })));
        assert_eq!(
            pump.take_damage_folded().0,
            vec![line(0, 0, 1), UiEvent::Flush]
        );
        pump.retry_deferred();
        let invocation = received_invocation(&rx);
        assert!(admitted_before(&pump, invocation).is_empty());
        assert_eq!(
            pump.take_damage_folded().0,
            vec![line(1, 0, 1), UiEvent::Flush]
        );
    }

    #[test]
    fn route_terminal_blocks_on_a_full_channel_then_still_delivers_engine_stopped() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (_pump, _cutover) = shared.attach_sink(tx.clone());
        tx.try_send(Msg::Resized {
            width: 1,
            height: 1,
        })
        .expect("channel has capacity for the dummy fill");

        let blocked = Arc::clone(&shared);
        let sender = std::thread::spawn(move || {
            blocked.route_engine_stopped(None);
        });

        // give the blocking send every chance to have wrongly returned
        // early on the full channel (a regression back to try_send)
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            !sender.is_finished(),
            "route_terminal must block while the channel has no room, not drop and return"
        );

        // drain the dummy, freeing the slot the blocked send is waiting for
        assert!(matches!(rx.recv(), Ok(Msg::Resized { .. })));
        sender.join().expect("blocked sender thread must not panic");

        assert!(
            matches!(rx.recv(), Ok(Msg::EngineStopped { reason: None, .. })),
            "EngineStopped must arrive once the channel has room, not be dropped"
        );
    }

    #[test]
    fn a_probe_reply_refused_by_a_full_sink_arrives_once_the_channel_drains() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (_pump, _cutover) = shared.attach_sink(tx);
        // fill the sink, the state the cutover replay genuinely reaches: a
        // sink is attached but nothing is draining it yet
        shared
            .route_msg(Msg::Resized {
                width: 9,
                height: 9,
            })
            .expect("the channel has room for the fill");

        shared.route_probe_reply(Msg::HlProbeReply {
            generation: 7,
            fg: Some(0x00ff_ffff),
            bg: Some(0x0000_0000),
        });

        assert!(
            matches!(rx.recv(), Ok(Msg::Resized { width: 9, .. })),
            "the fill message must come out first, in arrival order"
        );
        // any later routing attempt is what carries the held reply through
        shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);

        let mut seen = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            seen.push(msg);
        }
        assert!(
            seen.iter().any(|m| matches!(
                m,
                Msg::HlProbeReply {
                    generation: 7,
                    bg: Some(0),
                    ..
                }
            )),
            "the probe reply was dropped by the full sink and never retried, \
             so this generation stays unconfirmed and a real black background \
             paints as unset for the rest of the session; saw {seen:?}"
        );
    }

    /// Two surfaces' window handles a full channel refused both reach the
    /// loop. A handle written over by another surface's leaves the first
    /// surface's open pending for good, refusing every later open of it.
    #[test]
    fn window_handles_for_two_surfaces_refused_by_a_full_sink_both_arrive() {
        use view_core::native::geometry::NativeSurface;
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared
            .route_msg(Msg::Resized {
                width: 9,
                height: 9,
            })
            .expect("the channel has room for the fill");
        shared.route_native_window(Msg::NativeWindowOpened {
            generation: 1,
            surface: NativeSurface::Tree,
            win: view_core::events::WinHandle(1001),
        });
        shared.route_native_window(Msg::NativeWindowOpenFailed {
            generation: 2,
            surface: NativeSurface::Agent,
        });

        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.extend(rx.try_recv().ok());
            pump.retry_deferred();
        }
        let surfaces: Vec<NativeSurface> = seen
            .iter()
            .filter_map(|msg| match msg {
                Msg::NativeWindowOpened { surface, .. }
                | Msg::NativeWindowOpenFailed { surface, .. } => Some(*surface),
                _ => None,
            })
            .collect();
        assert_eq!(
            surfaces,
            [NativeSurface::Tree, NativeSurface::Agent],
            "saw {seen:?}"
        );
    }

    /// A window-open answer and a leave answer a full channel refused reach
    /// the loop in the order nvim sent them.
    #[test]
    fn a_refused_leave_answer_keeps_its_place_behind_a_window_open() {
        use view_core::native::geometry::NativeSurface;
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared
            .route_msg(Msg::FloatSweep)
            .expect("the channel has room for the fill");
        shared.route_native_window(Msg::NativeWindowOpened {
            generation: 1,
            surface: NativeSurface::Tree,
            win: view_core::events::WinHandle(1001),
        });
        shared.route_window_left(Msg::WindowLeft {
            win: Some(view_core::events::WinHandle(1000)),
            seq: 1,
            generation: None,
        });
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.extend(rx.try_recv().ok());
            pump.retry_deferred();
        }
        assert!(
            matches!(
                &seen[..],
                [
                    Msg::FloatSweep,
                    Msg::NativeWindowOpened { .. },
                    Msg::WindowLeft { .. }
                ]
            ),
            "{seen:?}"
        );
    }

    /// A grid refusal a full channel refused is kept and reaches the loop
    /// behind what filled it, since nvim answers it once.
    #[test]
    fn a_refused_grid_request_answer_is_kept_through_a_full_channel() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared
            .route_msg(Msg::FloatSweep)
            .expect("the channel has room for the fill");
        shared.route_grid_refused(Msg::GridRequestRefused {
            generation: shared.generation(),
            grid: view_core::grid::registry::GridId(2),
            width: 38,
            height: 18,
        });
        let mut seen = Vec::new();
        for _ in 0..2 {
            seen.extend(rx.try_recv().ok());
            pump.retry_deferred();
        }
        assert!(
            matches!(&seen[..], [Msg::FloatSweep, Msg::GridRequestRefused { .. }]),
            "{seen:?}"
        );
    }

    /// A reply a full channel refused reaches the loop with the next message
    /// the loop admits, whatever that message is, with no engine traffic to
    /// carry it.
    #[test]
    fn the_loop_admitting_any_message_carries_a_parked_reply() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared
            .route_msg(Msg::FloatSweep)
            .expect("the channel has room for the fill");
        shared.route_rename(Msg::TreeRenameReply {
            generation: 3,
            ok: true,
        });
        let taken = rx.try_recv().expect("the fill comes out first");
        assert!(rx.try_recv().is_err(), "nothing else had room yet");
        let _ = pump.admit(taken);
        assert!(
            matches!(
                rx.try_recv(),
                Ok(Msg::TreeRenameReply { generation: 3, .. })
            ),
            "the refused reply waited for the reader's next routing attempt"
        );
    }

    /// Two claim reports a full channel refused both reach the loop, in the
    /// order nvim answered them, once the loop asks for a retry with no
    /// engine traffic of its own to carry them. A session counts these
    /// replies to know its desktop chords are mapped, so one written over
    /// by the next would hold typed input for good.
    #[test]
    fn claim_reports_refused_by_a_full_sink_all_arrive_in_order_on_a_loop_retry() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared
            .route_msg(Msg::Resized {
                width: 9,
                height: 9,
            })
            .expect("the channel has room for the fill");
        let claims = |colon_mapped| Msg::MappingsClaimed {
            claimed: Vec::new(),
            colon_mapped,
            generation: 1,
        };
        shared.route_claims(claims(false));
        shared.route_claims(claims(true));

        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.extend(rx.try_recv().ok());
            pump.retry_deferred();
        }
        let order: Vec<Option<bool>> = seen
            .iter()
            .map(|msg| match msg {
                Msg::MappingsClaimed { colon_mapped, .. } => Some(*colon_mapped),
                _ => None,
            })
            .collect();
        assert_eq!(
            order,
            vec![None, Some(false), Some(true)],
            "every refused claim report must arrive, in order, from the \
             loop's own retry; saw {seen:?}"
        );
    }

    /// Every one-shot bridge message a full channel refused reaches the
    /// loop, in the order nvim sent them, once the loop asks for a retry. A
    /// dropped line report leaves the line kept, and every later report of
    /// its text is then read as the kept line's; a dropped option reading
    /// or taken window leaves view's state stale until the user acts. An
    /// open's answer and its window's closed notice keep their order, or
    /// the notice finds no claim and the answer claims a closed window.
    #[test]
    fn line_reports_refused_by_a_full_sink_arrive_in_order_on_a_loop_retry() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (pump, _cutover) = shared.attach_sink(tx);
        shared
            .route_msg(Msg::Resized {
                width: 9,
                height: 9,
            })
            .expect("the channel has room for the fill");
        shared.route_bridge(Msg::CommandLineRan {
            line: "View picker files".to_string(),
        });
        shared.route_bridge(Msg::LineReportRestored { armed: 3 });
        shared.route_bridge(Msg::ShowTablineChanged { value: 2 });
        shared.route_bridge(Msg::NativeWindowTaken {
            surface: view_core::native::geometry::NativeSurface::Tree,
            win: view_core::events::WinHandle(1001),
        });
        shared.route_native_window(Msg::NativeWindowOpened {
            generation: 1,
            surface: view_core::native::geometry::NativeSurface::Agent,
            win: view_core::events::WinHandle(1002),
        });
        shared.route_bridge(Msg::NativeWindowGone {
            win: view_core::events::WinHandle(1002),
            generation: None,
        });
        shared.route_bridge(Msg::EscapeTimeout(std::time::Duration::from_millis(5)));
        shared.route_bridge(Msg::ColorSchemeChanged {
            name: "x".to_string(),
        });
        shared.route_bridge(Msg::ColorSchemeMissing {
            name: "y".to_string(),
        });
        shared.route_bridge(Msg::OpenHandedOver {
            generation: None,
            path: std::path::PathBuf::from("/a.png"),
        });
        shared.route_bridge(Msg::OpenPatternSkipped {
            event: "BufWinEnter".to_string(),
            pattern: "[".to_string(),
            group: String::new(),
        });
        shared.route_bridge(Msg::EngineSettled {
            after: std::time::Duration::from_millis(10),
            capped: false,
            prompted: None,
        });
        shared.route_bridge(Msg::ChannelHeld {
            channel: "winhl".to_string(),
            holder: "x".to_string(),
        });
        shared.route_bridge(Msg::LayoutReported(
            view_core::native::placement::LayoutReport {
                tab: 1,
                generation: 1,
                zoom: 0,
                current: 1,
                focus: (20, 3),
                windows: Vec::new(),
            },
        ));

        let mut seen = Vec::new();
        for _ in 0..15 {
            seen.extend(rx.try_recv().ok());
            pump.retry_deferred();
        }
        let order: Vec<&str> = seen
            .iter()
            .map(|msg| match msg {
                Msg::CommandLineRan { .. } => "ran",
                Msg::LineReportRestored { armed: 3 } => "restored",
                Msg::ShowTablineChanged { value: 2 } => "showtabline",
                Msg::NativeWindowTaken { .. } => "taken",
                Msg::NativeWindowOpened { .. } => "opened",
                Msg::NativeWindowGone {
                    generation: Some(_),
                    ..
                } => "gone",
                Msg::EscapeTimeout(_) => "ttimeout",
                Msg::ColorSchemeChanged { .. } => "colorscheme",
                Msg::ColorSchemeMissing { .. } => "colorscheme_failed",
                Msg::OpenHandedOver { .. } => "open",
                Msg::OpenPatternSkipped { .. } => "open_pattern_skipped",
                Msg::EngineSettled { .. } => "settled",
                Msg::ChannelHeld { .. } => "channel_held",
                Msg::LayoutReported(_) => "layout",
                _ => "other",
            })
            .collect();
        assert_eq!(
            order,
            [
                "other",
                "ran",
                "restored",
                "showtabline",
                "taken",
                "opened",
                "gone",
                "ttimeout",
                "colorscheme",
                "colorscheme_failed",
                "open",
                "open_pattern_skipped",
                "settled",
                "channel_held",
                "layout"
            ],
            "{seen:?}"
        );
    }

    #[test]
    fn a_newer_probe_reply_supersedes_a_held_older_one() {
        let shared = PumpShared::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let (_pump, _cutover) = shared.attach_sink(tx);
        shared
            .route_msg(Msg::Resized {
                width: 9,
                height: 9,
            })
            .expect("the channel has room for the fill");

        // both are refused; only the newer generation can still be the
        // right answer, so the older one must not resurface later and
        // overwrite it
        shared.route_probe_reply(Msg::HlProbeReply {
            generation: 1,
            fg: None,
            bg: None,
        });
        shared.route_probe_reply(Msg::HlProbeReply {
            generation: 2,
            fg: None,
            bg: Some(0x0011_2233),
        });

        assert!(matches!(rx.recv(), Ok(Msg::Resized { width: 9, .. })));
        shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);

        let mut replies = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            if let Msg::HlProbeReply { generation, .. } = msg {
                replies.push(generation);
            }
        }
        assert_eq!(
            replies,
            vec![2],
            "expected only the newest generation to be retried"
        );
    }

    #[test]
    fn attach_sink_against_a_full_channel_never_blocks_and_returns_staged_state_instead_of_sending()
    {
        let shared = PumpShared::new();
        // stage a presink message and pending damage before any sink exists,
        // the exact setup-window state attach_sink must hand back rather
        // than write into a channel with no guaranteed consumer
        let _ = shared.route_msg(Msg::Resized {
            width: 1,
            height: 1,
        });
        shared.fold_redraw(vec![line(0, 0, 1), UiEvent::Flush]);

        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        tx.try_send(Msg::Resized {
            width: 9,
            height: 9,
        })
        .expect("channel has capacity for the dummy fill");
        // the channel is now full with no consumer draining it

        let (_pump, cutover) = shared.attach_sink(tx);
        assert!(
            matches!(
                cutover.presink.as_slice(),
                [Msg::Resized {
                    width: 1,
                    height: 1
                }]
            ),
            "expected the staged presink message returned to the caller, not sent"
        );
        assert!(
            cutover.redraw_pending,
            "expected the staged damage's pending flag returned as true"
        );
        // the dummy fill is still the only thing in the channel: attach_sink
        // never wrote into it despite there being staged state to deliver
        assert!(matches!(
            rx.try_recv(),
            Ok(Msg::Resized {
                width: 9,
                height: 9
            })
        ));
        assert!(rx.try_recv().is_err());
    }

    // -- compaction property: generative, scroll-interleaved, subsequence-preserving --
    // gen_sequence/line are the storm module above, shared with
    // benches/damage_fold.rs (see this file's storm module doc comment).

    fn is_grid_op_event(ev: &UiEvent) -> bool {
        matches!(
            ev,
            UiEvent::GridResize { .. }
                | UiEvent::GridLine { .. }
                | UiEvent::GridCursorGoto { .. }
                | UiEvent::GridScroll { .. }
                | UiEvent::GridClear { .. }
        )
    }

    /// Enough of `model`'s `Grid` to compare final states: every cell plus
    /// size plus the cursor, since `Grid` itself has no `PartialEq`.
    fn grid_state(model: &Model) -> (Vec<view_core::grid::Cell>, (u16, u16), (u16, u16)) {
        let (w, h) = model.engine.grid().size();
        let mut cells = Vec::with_capacity(usize::from(w) * usize::from(h));
        for r in 0..h {
            for c in 0..w {
                cells.push(model.engine.grid().cell(r, c).cloned().unwrap_or_default());
            }
        }
        (cells, (w, h), model.engine.grid().cursor())
    }

    /// Applies `events` through `update()` (the same `UiEvent` -> `GridOp`
    /// translation the runtime loop uses), from a fresh `Model`, and
    /// returns its final [`grid_state`].
    fn grid_snapshot(events: Vec<UiEvent>) -> (Vec<view_core::grid::Cell>, (u16, u16), (u16, u16)) {
        let mut model = Model::new();
        let _ = update(&mut model, Msg::Redraw(events));
        grid_state(&model)
    }

    #[test]
    fn compaction_preserves_final_grid_and_non_grid_subsequence() {
        for seed in 0..300u64 {
            let raw = gen_sequence(seed, 40);

            let mut buf = DamageBuffer::default();
            buf.fold_batch(raw.clone());
            let compacted = buf.take();

            let raw_snapshot = grid_snapshot(raw.clone());
            let compacted_snapshot = grid_snapshot(compacted.clone());
            assert_eq!(
                raw_snapshot, compacted_snapshot,
                "seed {seed}: compacted batch produced a different final grid; \
                 raw={raw:?} compacted={compacted:?}"
            );

            let raw_other: Vec<&UiEvent> = raw.iter().filter(|e| !is_grid_op_event(e)).collect();
            let compacted_other: Vec<&UiEvent> =
                compacted.iter().filter(|e| !is_grid_op_event(e)).collect();
            assert_eq!(
                raw_other, compacted_other,
                "seed {seed}: non-GridOp subsequence diverged in content or order"
            );
        }
    }

    /// A `DamageBuffer`-shaped shadow with zero compaction: stages every
    /// event as-is and drains through the same flush-boundary rule as
    /// `DamageBuffer::take`. Driven through the exact same fold/take call
    /// schedule as a real `DamageBuffer` in the test below, so its
    /// `flush_index` stays isomorphic to the real buffer's at every step
    /// (neither ever removes or reorders a `Flush`), which makes any
    /// divergence between what the two return from a given `take()` call
    /// attributable only to compaction, not to a difference in which span
    /// of the raw sequence each one thinks is flushed.
    struct RawShadow {
        staged: Vec<UiEvent>,
        flush_index: Option<usize>,
    }

    impl RawShadow {
        fn fold(&mut self, events: impl IntoIterator<Item = UiEvent>) {
            for ev in events {
                let is_flush = matches!(ev, UiEvent::Flush);
                self.staged.push(ev);
                if is_flush {
                    self.flush_index = Some(self.staged.len() - 1);
                }
            }
        }

        fn take(&mut self) -> Vec<UiEvent> {
            let Some(idx) = self.flush_index else {
                return Vec::new();
            };
            self.flush_index = None;
            self.staged.drain(..=idx).collect()
        }
    }

    #[test]
    fn compaction_multi_take_schedule_matches_raw_at_each_flush_boundary() {
        // fold some events, take, fold more, take again, generatively: take()
        // calls do not line up with fold_batch's own chunk boundaries, and
        // gen_event is free to emit Flush and GridResize mid-sequence (not
        // just the fixed leading resize / trailing flush gen_sequence itself
        // appends).
        for seed in 0..300u64 {
            let raw = gen_sequence(seed, 60);

            let mut buf = DamageBuffer::default();
            let mut shadow = RawShadow {
                staged: Vec::new(),
                flush_index: None,
            };
            let mut sched_rng = storm::Xorshift::new(seed.wrapping_mul(48_271) | 1);
            let mut compacted_model = Model::new();
            let mut raw_model = Model::new();
            let mut any_take_verified = false;

            let mut idx = 0usize;
            while idx < raw.len() {
                let chunk = (1 + sched_rng.below(4) as usize).min(raw.len() - idx);
                let end = idx + chunk;
                buf.fold_batch(raw[idx..end].iter().cloned());
                shadow.fold(raw[idx..end].iter().cloned());
                idx = end;

                // take on roughly half of steps, and unconditionally on the
                // last chunk so nothing generated is left unverified
                if sched_rng.below(2) != 0 && idx != raw.len() {
                    continue;
                }
                let compacted_batch = buf.take();
                let raw_batch = shadow.take();
                if compacted_batch.is_empty() && raw_batch.is_empty() {
                    continue;
                }
                any_take_verified = true;

                let _ = update(&mut compacted_model, Msg::Redraw(compacted_batch.clone()));
                let _ = update(&mut raw_model, Msg::Redraw(raw_batch.clone()));
                assert_eq!(
                    grid_state(&compacted_model),
                    grid_state(&raw_model),
                    "seed {seed}: grid state diverged after a mid-schedule \
                     take(); compacted batch={compacted_batch:?} raw \
                     batch={raw_batch:?}"
                );

                let compacted_other: Vec<&UiEvent> = compacted_batch
                    .iter()
                    .filter(|e| !is_grid_op_event(e))
                    .collect();
                let raw_other: Vec<&UiEvent> =
                    raw_batch.iter().filter(|e| !is_grid_op_event(e)).collect();
                assert_eq!(
                    compacted_other, raw_other,
                    "seed {seed}: non-GridOp subsequence diverged mid-schedule"
                );
            }
            assert!(
                any_take_verified,
                "seed {seed}: schedule never actually drained anything"
            );
        }
    }
}
