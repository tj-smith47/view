//! Monotonic-timestamp tap at this crate's paint boundary (frame
//! content written to the terminal), compiled only on unix under the
//! `bench-taps` feature; a plain build contains none of this module, so
//! shipping binaries carry zero tap cost by construction, and a Windows
//! build carries none at all because the channel below is a unix
//! mechanism.
//!
//! Records are one ASCII line each, `<tag> <seq> <nanos>\n`, with a
//! fourth `<batch>` field on an applied redraw, written to
//! the file descriptor named by `VIEW_BENCH_TAP_FD`. The descriptor is
//! reached by opening `/dev/fd/<N>` with `O_NONBLOCK` rather than
//! adopting the raw fd: adoption requires `unsafe`, which the workspace
//! denies, and the reopen reaches the same pipe object. A full pipe
//! drops the record instead of ever blocking the tapped thread (the
//! paint loop and the RPC threads must never stall on measurement); the
//! per-process sequence number lets the harness detect any drop as a gap
//! instead of silently mispairing records.
//!
//! `view-engine` carries a structurally identical module for its RPC
//! boundaries: the only crate both could share is `view-core`, which
//! stays free of I/O, so each side of the RPC/terminal split keeps its
//! own copy rather than bending the dependency direction for a test-only
//! feature.

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// A frame's content bytes written and flushed to the terminal. A late
/// (conservative) reading of the "first byte of the output flush"
/// boundary: the tap fires after the frame's single coalesced
/// write+flush returns, so measured intervals overstate, never
/// understate, latency. A live picture's pixels, written after the cells,
/// close with one of their own behind a [`TAG_LIVE_PAINT`].
pub const TAG_TERM_WRITTEN: u8 = b'T';
/// A key event handed to view by the host terminal, before view has done
/// anything with it. The first instant view owns the keystroke:
/// everything earlier is the OS pty read and the terminal-byte parse,
/// neither of which any view code schedules, which is why this and not
/// the harness's pty write is the opening boundary of the input-path
/// budget.
///
/// It fires ahead of the encode rather than after it, and so also fires
/// for the key data view drops (releases, codes with no nvim
/// equivalent). Bracketing the encode separately was measured and
/// abandoned: with the encode between them a tap pair read 14.3
/// microseconds p50 against 16.1 with nothing between them, so the
/// encode is smaller than the instrumentation's own noise and a second
/// tap would have cost the gated interval more than the segment it
/// resolved.
pub const TAG_KEY_READ: u8 = b'K';
/// One non-empty read of the terminal fd returned, before any of its bytes
/// have been looked at. With [`TAG_KEY_READ`] it brackets view's own
/// decode of those bytes -- the segment that used to sit inside crossterm,
/// where no tap could reach it, and the one the input-path budget could
/// otherwise only bound by subtraction.
///
/// One record per read rather than per key: a burst delivered in one read
/// decodes to several keys, and a reader pairs this with the first
/// [`TAG_KEY_READ`] behind it.
pub const TAG_BYTES_READ: u8 = b'I';
/// The runtime loop dequeued one message (any kind); emitted by the bin
/// crate's loop through this module so the loop-wakeup boundary shares
/// the paint tag's sequence counter.
pub const TAG_LOOP_WAKE: u8 = b'U';
/// The runtime loop is applying a redraw batch it drained from the engine
/// to the model; emitted by the bin crate's loop through [`tap_batch`], as
/// [`TAG_LOOP_WAKE`] is through [`tap`], carrying the number of the last
/// parsed batch the drain reached. The first [`TAG_DRAW_START`] after it is
/// the frame that can carry every batch up to that number: one drawn
/// between a batch's parse and this tag drew a model that did not hold it
/// yet.
pub const TAG_REDRAW_APPLIED: u8 = b'Y';
/// A frame draw is starting (before compositing and the backend diff);
/// with [`TAG_TERM_WRITTEN`] this brackets the paint's own CPU cost.
pub const TAG_DRAW_START: u8 = b'B';
/// The frame's coalesced bytes are fully built and the single pty
/// `write_all`+`flush` is about to run; with [`TAG_DRAW_START`] this
/// brackets the composite+diff+encode CPU, and with [`TAG_TERM_WRITTEN`]
/// it isolates the pty write+flush cost on its own, directly rather than
/// by subtraction.
pub const TAG_FLUSH_START: u8 = b'F';
/// The frame's mode toggles are queued and its overlay rows resolved,
/// immediately before its paint area is resolved; with [`TAG_DRAW_START`]
/// this brackets the frame preamble on its own.
pub const TAG_FRAME_PREPARED: u8 = b'P';
/// The frame's paint area has been resolved from the model's terminal
/// size. With [`TAG_FRAME_PREPARED`] this isolates area resolution from
/// everything around it; it bracketed a live size syscall until the area
/// became a plain `Rect` construction, and still marks that boundary so a
/// syscall reappearing there shows up as a stage regression.
pub const TAG_AREA_RESOLVED: u8 = b'G';
/// The frame now being drawn carries at least one cell a live prediction
/// put there, so the [`TAG_TERM_WRITTEN`] that closes this frame is a write
/// speculation explains rather than one nothing does.
///
/// Emitted beside the write it qualifies rather than at the head of the
/// frame, because a frame that composes to no changed cell performs no
/// write at all: an announcement made before the frame's bytes are known
/// would pair with the *next* frame's terminal write and explain away a
/// paint it had nothing to do with. Still ahead of [`TAG_FLUSH_START`],
/// so it stays outside the bracket that isolates the pty write cost. A
/// reader pairs it with the next terminal write, which is this frame's.
pub const TAG_SPECULATED_PAINT: u8 = b'D';
/// The frame now being drawn changes cells inside the agent panel and
/// nowhere else, so the write closing it is that panel repainting -- a streamed
/// agent chunk, most of all -- rather than anything the keystroke did.
///
/// Paired with the next terminal write exactly as [`TAG_SPECULATED_PAINT`]
/// is, announced beside that write for the same reason, and deliberately
/// silent on any frame that reaches past the panel:
/// a frame carrying engine grid damage is at least partly the engine's
/// answer, and one changing a cell the panel does not cover (a toast
/// expiring, chrome ticking, the editor beside the panel on one of its
/// rows) was driven by something this tag cannot
/// name. Announcing either would explain away a paint that belongs in the
/// unexplained count.
pub const TAG_AGENT_PAINT: u8 = b'A';
/// The write that follows is a live picture's next frame (a video playing
/// in a tile), so it owes nothing to the keystroke.
///
/// Announced in two places, each paired with the next terminal write. A
/// frame whose cells carry the picture (half blocks, on a terminal that
/// shows no pictures) announces beside its cells' write when a stream's
/// seq advanced in it, the grid has no damage, and every cell it changes
/// lies inside a picture, columns as well as rows, for the reasons
/// [`TAG_AGENT_PAINT`] gives. The pixels sent after a frame's cells on a
/// terminal that shows pictures are a write of their own, announced and
/// closed by a [`TAG_TERM_WRITTEN`] of their own whatever the cells
/// before them answered.
pub const TAG_LIVE_PAINT: u8 = b'L';
/// This frame's damaged rows are composited into the shadow. With
/// [`TAG_AREA_RESOLVED`] this brackets damage resolution and compositing,
/// and with [`TAG_FLUSH_START`] the backend diff and escape encode, so
/// the two halves of the paint's CPU are separable rather than pooled.
pub const TAG_COMPOSED: u8 = b'C';

static SEQ: AtomicU64 = AtomicU64::new(0);
static SINK: OnceLock<Option<File>> = OnceLock::new();

fn open_sink() -> Option<File> {
    let fd: u32 = std::env::var("VIEW_BENCH_TAP_FD").ok()?.parse().ok()?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    options.custom_flags(i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or_default());
    options.open(format!("/dev/fd/{fd}")).ok()
}

/// Writes one tap record; a no-op when `VIEW_BENCH_TAP_FD` is unset or
/// unopenable, and lossy-not-blocking when the pipe is full.
pub fn tap(tag: u8) {
    write(tag, None);
}

/// Writes one tap record carrying `batch` as a fourth field, as [`tap`]
/// writes one.
pub fn tap_batch(tag: u8, batch: u64) {
    write(tag, Some(batch));
}

/// Writes one record, with `batch` as its fourth field when there is one.
fn write(tag: u8, batch: Option<u64>) {
    let Some(sink) = SINK.get_or_init(open_sink).as_ref() else {
        return;
    };
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let nanos = now
        .tv_sec
        .saturating_mul(1_000_000_000)
        .saturating_add(now.tv_nsec);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut buf = [0_u8; 64];
    let at = record(&mut buf, tag, seq, u64::try_from(nanos).unwrap_or(0), batch);
    // one write syscall per record: pipe writes below PIPE_BUF are
    // atomic, so records from different threads never interleave
    let _ = (&mut &*sink).write(&buf[at..]);
}

/// Builds one record at the end of `buf` and returns where it starts.
fn record(buf: &mut [u8; 64], tag: u8, seq: u64, nanos: u64, batch: Option<u64>) -> usize {
    let mut at = buf.len();
    push_byte(buf, &mut at, b'\n');
    if let Some(batch) = batch {
        push_decimal(buf, &mut at, batch);
        push_byte(buf, &mut at, b' ');
    }
    push_decimal(buf, &mut at, nanos);
    push_byte(buf, &mut at, b' ');
    push_decimal(buf, &mut at, seq);
    push_byte(buf, &mut at, b' ');
    push_byte(buf, &mut at, tag);
    at
}

/// Prepends one byte to the record being built backwards in `buf`.
fn push_byte(buf: &mut [u8; 64], at: &mut usize, byte: u8) {
    *at = at.saturating_sub(1);
    buf[*at] = byte;
}

/// Prepends `n`'s decimal digits to the record being built backwards in
/// `buf`. The record is formatted into a stack buffer rather than through
/// `format!` because the tap runs on the paint and RPC threads, where a
/// heap allocation is both a cost the measurement would charge to the
/// code under test and a lock the allocator can contend on.
fn push_decimal(buf: &mut [u8; 64], at: &mut usize, n: u64) {
    let mut n = n;
    loop {
        push_byte(buf, at, b'0' + u8::try_from(n % 10).unwrap_or(0));
        n /= 10;
        if n == 0 {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::record;

    /// A record is `<tag> <seq> <nanos>`, with the batch as a fourth field
    /// when it carries one.
    #[test]
    fn a_record_carries_its_batch_as_a_fourth_field() {
        let mut buf = [0_u8; 64];
        let at = record(&mut buf, b'T', 7, 123, None);
        assert_eq!(&buf[at..], b"T 7 123\n");
        let at = record(&mut buf, b'Y', 8, 456, Some(31));
        assert_eq!(&buf[at..], b"Y 8 456 31\n");
    }
}
