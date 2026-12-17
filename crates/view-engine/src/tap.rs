//! Monotonic-timestamp taps at this crate's internal measurement
//! boundaries (RPC bytes written, redraw batch parsed), compiled only on
//! unix under the `bench-taps` feature; a plain build contains none of
//! this module, so shipping binaries carry zero tap cost by
//! construction, and a Windows build carries none at all because the
//! channel below is a unix mechanism.
//!
//! Records are one ASCII line each, `<tag> <seq> <nanos>\n`, with a
//! fourth `<batch>` field on a parsed redraw, written to
//! the file descriptor named by `VIEW_BENCH_TAP_FD`. The descriptor is
//! reached by opening `/dev/fd/<N>` with `O_NONBLOCK` rather than
//! adopting the raw fd: adoption requires `unsafe`, which the workspace
//! denies, and the reopen reaches the same pipe object. A full pipe
//! drops the record instead of ever blocking the tapped thread (the
//! paint loop and the RPC threads must never stall on measurement); the
//! per-process sequence number lets the harness detect any drop as a gap
//! instead of silently mispairing records.
//!
//! `view-tui` carries a structurally identical module for its own paint
//! boundary: the only crate both could share is `view-core`, which stays
//! free of I/O, so each side of the RPC/terminal split keeps its own
//! copy rather than bending the dependency direction for a test-only
//! feature.

use std::cell::Cell;
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// RPC bytes written to the engine (post write+flush).
pub const TAG_RPC_WRITTEN: u8 = b'W';
/// A redraw notification batch fully parsed into `UiEvent`s.
pub const TAG_REDRAW_PARSED: u8 = b'R';
/// An outgoing notification encoded and handed to the writer thread's
/// channel; with [`TAG_RPC_WRITTEN`] this brackets the writer-thread
/// handoff (one scheduler hop plus the pipe write itself).
pub const TAG_RPC_HANDOFF: u8 = b'S';

static SEQ: AtomicU64 = AtomicU64::new(0);
static SINK: OnceLock<Option<File>> = OnceLock::new();
static BATCHES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static PARSED: Cell<u64> = const { Cell::new(0) };
}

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

/// Numbers the redraw batch this thread has just parsed, above every batch
/// numbered before it in the process, and writes a [`TAG_REDRAW_PARSED`]
/// record carrying that number as a fourth field.
pub fn tap_redraw_parsed() {
    let batch = BATCHES.fetch_add(1, Ordering::Relaxed).saturating_add(1);
    PARSED.with(|parsed| parsed.set(batch));
    write(TAG_REDRAW_PARSED, Some(batch));
}

/// The number [`tap_redraw_parsed`] last gave a batch on this thread, which
/// is the batch the reader is folding; zero before it numbered any.
pub fn parsed_batch() -> u64 {
    PARSED.with(Cell::get)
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
        let at = record(&mut buf, b'R', 8, 456, Some(31));
        assert_eq!(&buf[at..], b"R 8 456 31\n");
    }
}
