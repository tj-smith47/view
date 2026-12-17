//! The internal-boundary rows: key at pty to RPC bytes written
//! (`input_path`) and redraw parsed to terminal write (`output_path`).
//! `input_path` drives the bench-taps build of view and `output_path` the
//! bench-taps + bench-no-speculate build, since a frame closing on the
//! engine's redraw writes nothing once a prediction has painted the glyph.
//! Both builds emit `<tag> <seq> <nanos>\n` records over a FIFO the
//! harness owns; timestamps on both
//! sides come from the same `CLOCK_MONOTONIC`, so harness-to-child
//! deltas are valid on one machine.
//!
//! Dropped records are detectable, never silent: each crate's tap
//! sequence is contiguous, so a hole in the reassembled sequence fails
//! the run instead of mispairing timestamps.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::pairing::{paired_summary, NvimSamples, PairedSummary, ViewSamples};
use crate::sampling::{interleave_schedule, median_of_trials, Distribution, Side};
use crate::scenarios::ai_session;
use crate::scenarios::clock::monotonic_nanos;
use crate::scenarios::echo::{label, SideState, DEFAULT_STARTUP_QUIET};
use crate::scenarios::Protocol;
use crate::session::{
    BenchSession, NvimSpec, SettleBound, SpawnSpec, ViewSpec, GRID_COLS, GRID_ROWS,
};
use crate::BenchError;

mod ai;
mod frame;
mod live;
pub use ai::{
    heavy_composer_seed, run_ai_composer, run_ai_fleet_active, run_ai_session_active,
    run_ai_streaming,
};
pub use frame::{answered_by_prediction, classify_paints_before_redraw, PaintSplit};
use frame::{closes_the_frame_after, measured_frame, paired_write_announced, redraw_wake};
pub use live::{run_live_tile_input, run_live_tile_output};

/// One parsed tap record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapRecord {
    pub tag: u8,
    pub seq: u64,
    pub nanos: i64,
    /// The redraw batch a parsed-redraw or applied-redraw record names:
    /// the number the engine gave the batch when it parsed it, or the
    /// highest one the loop's drain carried. `None` on every other tag.
    pub batch: Option<u64>,
}

/// Parses one `<tag> <seq> <nanos>` line, or `<tag> <seq> <nanos> <batch>`.
#[must_use]
pub fn parse_record(line: &str) -> Option<TapRecord> {
    let mut parts = line.split_ascii_whitespace();
    let tag = *parts.next()?.as_bytes().first()?;
    let seq = parts.next()?.parse().ok()?;
    let nanos = parts.next()?.parse().ok()?;
    let batch = match parts.next() {
        Some(batch) => Some(batch.parse().ok()?),
        None => None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(TapRecord {
        tag,
        seq,
        nanos,
        batch,
    })
}

/// Every tap tag, grouped by the crate whose sequence counter numbers it.
/// A tag missing from this table is a tag whose loss no drop check can
/// see, so the chain walkers below assert their own tags against it.
const TAG_ORIGINS: [(&str, &[u8]); 2] = [("view-engine", b"WRS"), ("view-tui", b"TKUBFPGCDALIY")];

/// Verifies each crate's tap sequence stream is contiguous. The engine's
/// two tags share one counter and the tui's tags share their own, so the
/// streams are checked per origin.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] naming the missing span when records
/// were dropped (a full pipe under a non-blocking tap write).
pub fn verify_no_drops(records: &[TapRecord]) -> Result<(), BenchError> {
    for (name, tags) in TAG_ORIGINS {
        let mut seqs: Vec<u64> = records
            .iter()
            .filter(|r| tags.contains(&r.tag))
            .map(|r| r.seq)
            .collect();
        seqs.sort_unstable();
        for pair in seqs.windows(2) {
            if pair[1] != pair[0] + 1 {
                return Err(BenchError::Desync {
                    context: format!(
                        "{name} tap records dropped between seq {} and {} \
                         (pipe overflow); timings cannot be paired trustworthily",
                        pair[0], pair[1]
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Creates a FIFO at `path`, readable and writable by its owner.
///
/// Two implementations because no one crate here reaches `mkfifo(2)` on
/// both platforms: `rustix` excludes `mknodat` and `mkfifoat` on Apple
/// targets, and the standard library has no FIFO constructor at all. Both
/// arms produce the same file, so every caller above is platform-blind.
#[cfg(not(target_vendor = "apple"))]
fn create_fifo(path: &std::path::Path) -> std::io::Result<()> {
    rustix::fs::mknodat(
        rustix::fs::CWD,
        path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .map_err(std::io::Error::from)
}

#[cfg(target_vendor = "apple")]
fn create_fifo(path: &std::path::Path) -> std::io::Result<()> {
    nix::unistd::mkfifo(
        path,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .map_err(std::io::Error::from)
}

/// Wraps a view spawn in a `sh` shim that opens the tap FIFO at a fixed
/// descriptor before exec'ing the real binary. The pty spawn path closes
/// every inherited fd above stdio in the child, so the descriptor
/// `VIEW_BENCH_TAP_FD` names must be (re)opened after that point; the
/// shell's own `exec 9>` runs post-exec, exactly late enough.
///
/// Public rather than kept beside the one caller that used to hold it: the
/// tap-FD-opening contract (`VIEW_BENCH_TAP_PATH`, `VIEW_BENCH_TAP_FD`) is
/// this module's own, so a second caller building a tap-instrumented spawn
/// spec composes it here instead of re-deriving the same shell shim.
#[must_use]
pub fn shim_taps_spec(
    inner: crate::session::SpawnSpec,
    tap_path: &Path,
) -> crate::session::SpawnSpec {
    use std::ffi::OsString;
    use std::path::PathBuf;

    // what the spawn measures is recorded rather than left to be read off
    // the shell this puts in its place, and an inner spec that was itself a
    // wrapper keeps its own answer: being wrapped again does not change
    // which binary is under measurement
    let measured_program = inner
        .measured_program
        .unwrap_or_else(|| inner.program.clone());
    let mut args = vec![
        OsString::from("-c"),
        OsString::from("exec 9>\"$VIEW_BENCH_TAP_PATH\"; exec \"$0\" \"$@\""),
        // the inner spawn's own program, so wrapping a wrapper execs the
        // inner shell with its own script rather than handing that script
        // to the editor as an argument
        inner.program.into_os_string(),
    ];
    args.extend(inner.args);
    let mut env = inner.env;
    env.push((
        OsString::from("VIEW_BENCH_TAP_PATH"),
        tap_path.as_os_str().to_os_string(),
    ));
    env.push((OsString::from("VIEW_BENCH_TAP_FD"), OsString::from("9")));
    crate::session::SpawnSpec {
        program: PathBuf::from("sh"),
        args,
        env,
        cwd: inner.cwd,
        measured_program: Some(measured_program),
    }
}

/// The records the reader thread has parsed, and the signal it raises
/// each time it adds some.
#[derive(Default)]
struct Sink {
    records: Mutex<Vec<TapRecord>>,
    arrived: Condvar,
}

/// The harness end of the tap channel: a FIFO plus a reader thread
/// accumulating parsed records.
pub struct TapPipe {
    sink: Arc<Sink>,
    stop: Arc<AtomicBool>,
    path: std::path::PathBuf,
}

impl TapPipe {
    /// Creates the FIFO at `path` and opens the reading end (non-blocking,
    /// before any writer exists) with a background accumulator thread.
    ///
    /// # Errors
    ///
    /// Returns [`BenchError::Desync`] if the FIFO cannot be created or
    /// opened.
    pub fn create(path: &std::path::Path) -> Result<Self, BenchError> {
        create_fifo(path).map_err(|e| BenchError::Desync {
            context: format!("creating tap fifo {}: {e}", path.display()),
        })?;
        let file = rustix::fs::openat(
            rustix::fs::CWD,
            path,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .map_err(|e| BenchError::Desync {
            context: format!("opening tap fifo {}: {e}", path.display()),
        })?;
        let sink = Arc::new(Sink::default());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_sink = Arc::clone(&sink);
        let thread_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut file = std::fs::File::from(file);
            let mut pending = String::new();
            let mut buf = [0_u8; 8192];
            while !thread_stop.load(Ordering::Relaxed) {
                match file.read(&mut buf) {
                    Ok(0) => std::thread::sleep(Duration::from_micros(500)),
                    Ok(n) => {
                        pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                        while let Some(newline) = pending.find('\n') {
                            let line: String = pending.drain(..=newline).collect();
                            if let Some(record) = parse_record(line.trim_end()) {
                                if let Ok(mut records) = thread_sink.records.lock() {
                                    records.push(record);
                                }
                            }
                        }
                        thread_sink.arrived.notify_all();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_micros(500));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            sink,
            stop,
            path: path.to_path_buf(),
        })
    }

    /// The FIFO this pipe reads, so a caller holding the pipe can open a
    /// second writing end without threading the path alongside it.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Copies (without draining) every record whose timestamp falls in
    /// `[from, to]`, so a sample's sub-boundary taps can be read while the
    /// caller's ordinary drain cadence is left untouched.
    #[must_use]
    pub fn records_between(&self, from: i64, to: i64) -> Vec<TapRecord> {
        self.sink
            .records
            .lock()
            .map(|records| {
                records
                    .iter()
                    .filter(|r| r.nanos >= from && r.nanos <= to)
                    .copied()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Takes every record accumulated so far.
    #[must_use]
    pub fn drain(&self) -> Vec<TapRecord> {
        self.sink
            .records
            .lock()
            .map(|mut records| std::mem::take(&mut *records))
            .unwrap_or_default()
    }

    /// Blocks until a record matching `pred` arrives (draining nothing; the
    /// caller drains between samples), or `timeout` passes.
    #[must_use]
    pub fn wait_for(
        &self,
        timeout: Duration,
        mut pred: impl FnMut(&TapRecord) -> bool,
    ) -> Option<TapRecord> {
        let deadline = Instant::now() + timeout;
        let mut seen = 0;
        let mut records = self.sink.records.lock().ok()?;
        loop {
            if let Some(record) = records.iter().skip(seen).find(|r| pred(r)) {
                return Some(*record);
            }
            seen = records.len();
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            records = self.sink.arrived.wait_timeout(records, remaining).ok()?.0;
        }
    }
}

impl Drop for TapPipe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Prepares one taps-build session for key driving: settle, insert mode,
/// settle again (plugin churn), then discard every startup tap record.
fn prepare(
    spec: &SpawnSpec,
    pipe: &TapPipe,
    settle_deadline: Duration,
) -> Result<BenchSession, BenchError> {
    let mut session = BenchSession::spawn(spec)?;
    if !session.settle(SettleBound {
        quiet: Duration::from_secs(2),
        deadline: settle_deadline,
    }) {
        return Err(BenchError::Desync {
            context: format!(
                "startup never went quiet; screen:\n{}",
                session.screen_text()
            ),
        });
    }
    crate::notices::take_down(
        &mut session,
        spec,
        crate::notices::REPAINT_QUIET,
        settle_deadline,
    )?;
    session.send(b"i")?;
    if !session.settle(SettleBound {
        quiet: crate::notices::CLEAR_QUIET,
        deadline: settle_deadline,
    }) {
        return Err(BenchError::Desync {
            context: format!(
                "insert-mode entry never went quiet; screen:\n{}",
                session.screen_text()
            ),
        });
    }
    let _ = pipe.drain();
    Ok(session)
}

/// A taps-row outcome: per-trial p99s and their median, plus every
/// record for the caller's drop verification already applied.
#[derive(Debug)]
pub struct TapsOutcome {
    pub trial_distributions: Vec<Distribution>,
    /// Median across trials of the per-trial p99, in the row's unit
    /// (microseconds for `input_path`, milliseconds for `output_path`).
    pub gated_p99: f64,
    /// Observed sub-boundary decomposition of the row's interval, pooled
    /// across every measured (non-warmup) sample of every trial.
    /// Attribution evidence only, never gated: the gate stays on the
    /// row's end-to-end boundary.
    pub segments: Vec<Segment>,
    /// The tap operation's own cost, characterized against the live
    /// session rather than against an idle host, so the number the bar
    /// compares is the one this row's taps actually paid.
    pub overhead: Distribution,
    /// The write spacing the characterization above needed to reach full
    /// delivery on this host. Reported because a host that needs an
    /// unusual pace is a host whose pipe behaves differently from the one
    /// the base pace was tuned on, and that is worth seeing in the row.
    pub overhead_pace: Duration,
    /// Terminal writes that landed after a keypress and before the redraw
    /// answering it, summed over every sample of every trial and split by
    /// what explains them. Both counts are zero for a row whose boundary
    /// cannot produce them.
    ///
    /// Report-only, both halves. The row measures redraw-parsed to
    /// terminal-write, and a paint before that redraw is outside the
    /// interval by construction; the counts are here so a change in how
    /// often view paints on its own shows up in the row instead of being
    /// absorbed silently by the pairing.
    ///
    /// Split because the two halves mean opposite things. Speculation puts
    /// a predicted glyph on screen between the keypress and its
    /// authoritative redraw deliberately, on every accelerated keystroke;
    /// counting those as unexplained would fire the row's refusal on the
    /// feature working, and would leave the count that catches view
    /// answering keystrokes from its own chrome unable to see anything.
    pub paints: PaintSplit,
    /// Samples the output rows took no reading from, because the write their
    /// redraw was paired with had been announced as the agent panel's or a
    /// live picture's: the redraw's own frame changed no cell outside them.
    /// Zero for a row whose boundary cannot produce them. Counted so a row
    /// that skips too many refuses itself.
    pub skipped: usize,
}

/// One observed sub-interval of a taps row.
#[derive(Debug)]
pub struct Segment {
    pub label: &'static str,
    pub p50_us: f64,
    pub p99_us: f64,
    /// Samples whose full tag chain resolved inside the row's window; a
    /// count materially below the row's sample count means the chain was
    /// often broken and the percentiles should not be trusted.
    pub samples: usize,
}

/// Walks `tags` through `records` in order: each tag must appear at or
/// after the previous match's timestamp (starting from `from`). Returns
/// the matched records, or `None` when any tag never appears.
fn tag_chain(records: &[TapRecord], tags: &[u8], from: i64) -> Option<Vec<TapRecord>> {
    let mut bound = from;
    let mut matched = Vec::with_capacity(tags.len());
    for &tag in tags {
        let hit = records
            .iter()
            .filter(|r| r.tag == tag && r.nanos >= bound)
            .min_by_key(|r| r.nanos)?;
        bound = hit.nanos;
        matched.push(*hit);
    }
    Some(matched)
}

/// Reduces pooled per-segment samples to [`Segment`] summaries; a label
/// with no resolved samples is reported with zeroed percentiles rather
/// than dropped, so a broken chain is visible instead of silent.
fn summarize_segments(labels: &[&'static str], pools: &[Vec<f64>]) -> Vec<Segment> {
    labels
        .iter()
        .zip(pools)
        .map(|(label, pool)| {
            let dist = Distribution::from_samples(pool, 0).ok();
            Segment {
                label,
                p50_us: dist.as_ref().map_or(0.0, Distribution::p50),
                p99_us: dist.as_ref().map_or(0.0, Distribution::p99),
                samples: pool.len(),
            }
        })
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn delta_us(from: i64, to: i64) -> f64 {
    (to - from) as f64 / 1000.0
}

/// The first `closing` tap at or after `t0` that has a resolvable `tags`
/// chain behind it, with that chain.
///
/// Not the first `closing` tap, which is what a sample's boundary looks
/// like it should close on. `W` is written from two places (the inline
/// path in view-engine's outbox and its writer thread), so a previous
/// keystroke's handed-off write can land after this keystroke's `t0`; `R`
/// answers anything the engine redraws for, which under a streaming agent
/// turn is continuous. Closing on such a record measures an interval this
/// keystroke never produced -- loudly when nothing chains back to it (the
/// row aborts), silently when the stray lands after the chain instead of
/// before it. Walking forward to the first closing tap the chain reaches
/// keeps the boundary this keystroke's own in both cases.
fn wait_for_chained(
    pipe: &TapPipe,
    timeout: Duration,
    t0: i64,
    tags: &[u8],
    closing: u8,
) -> Option<(Vec<TapRecord>, TapRecord)> {
    let deadline = Instant::now() + timeout;
    let mut after = t0;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let record = pipe.wait_for(remaining, |r| r.tag == closing && r.nanos >= after)?;
        let window = pipe.records_between(t0, record.nanos);
        if let Some(chain) = tag_chain(&window, tags, t0) {
            return Some((chain, record));
        }
        after = record.nanos + 1;
        if Instant::now() >= deadline {
            return None;
        }
    }
}

/// The input-path row's tap chain, opening at the key's arrival in view
/// (the gated boundary's start) and closing one tag before the `W` the
/// caller already holds.
const INPUT_CHAIN: &[u8] = b"KUS";

/// The taps a keystroke walks up to the point its RPC is handed to the
/// writer, which is the earliest instant the engine's answer to it can
/// exist. The output row anchors on the handoff rather than on the write
/// tap that follows it: that tap is stamped after the write syscall
/// returns and after its lock is dropped, so a redraw parsed while the
/// writing thread was descheduled is stamped *before* the write it
/// answers, which a live agent turn on dev-linux produced: an R stamped
/// ahead of the W of the keystroke it belongs to.
const HANDOFF_CHAIN: &[u8] = b"KU";

/// One label per interval the chain resolves, including the leading
/// harness-timestamp-to-first-tag one, so there is one more label than
/// chain tag. Only the first is outside the gated boundary.
const INPUT_LABELS: [&str; 4] = [
    "pty->key-read",
    "key-read->loop-wake",
    "loop-wake->rpc-handoff",
    "rpc-handoff->rpc-written",
];

/// Measures the key-to-RPC-written path: per sample, the instrumented
/// view's `K` tap (the key event arriving from the host terminal)
/// matched against the next `W` tap (its RPC bytes written).
///
/// The harness-side timestamp taken before the key byte is written to
/// the pty master opens the *search* window, not the measured interval.
/// It is deliberately not the boundary: the pty transport between that
/// write and view's read is the OS's, is the single largest segment of
/// the round trip, and no view code schedules it, so including it would
/// gate view on a number view cannot move. The `pty->key-read` segment
/// below still reports it, as evidence rather than as a bar.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] on tap loss, missing responses, an
/// unresolvable tap chain, or session failures.
pub fn run_input_path(
    spec: &SpawnSpec,
    pipe: &TapPipe,
    protocol: &Protocol,
    settle_deadline: Duration,
) -> Result<TapsOutcome, BenchError> {
    let mut session = prepare(spec, pipe, settle_deadline)?;
    let outcome = sample_input_path(&mut session, pipe, protocol);
    session.shutdown();
    outcome
}

/// The input row's own sampling, over a session someone else prepared.
///
/// Split from [`run_input_path`] so a row that needs the same interval
/// measured under a different session state -- the AI rows, whose session
/// has a live agent turn in it -- runs this exact loop rather than a copy
/// of it. Anything that changes here changes both rows, which is the point:
/// the AI row's whole claim is that it is the same boundary.
fn sample_input_path(
    session: &mut BenchSession,
    pipe: &TapPipe,
    protocol: &Protocol,
) -> Result<TapsOutcome, BenchError> {
    let (overhead, overhead_pace) =
        characterize_overhead_adaptive(pipe, OVERHEAD_ITERATIONS, OVERHEAD_PACE)?;
    let mut trial_distributions = Vec::with_capacity(protocol.trials);
    let mut all_records = Vec::new();
    let mut pools: Vec<Vec<f64>> = vec![Vec::new(); INPUT_LABELS.len()];
    for _ in 0..protocol.trials {
        let mut deltas_us = Vec::with_capacity(protocol.warmup + protocol.samples);
        for index in 0..(protocol.warmup + protocol.samples) {
            // an untimed fresh line every 100 keys keeps redraw batches
            // representative of steady typing rather than one giant
            // wrapped line; its own taps are drained before the sample
            if index % 100 == 99 {
                session.send(b"\x1bo")?;
                std::thread::sleep(Duration::from_millis(50));
            }
            all_records.extend(pipe.drain());
            let t0 = monotonic_nanos();
            session.send(b"x")?;
            let Some((chain, record)) =
                wait_for_chained(pipe, protocol.sample_timeout, t0, INPUT_CHAIN, b'W')
            else {
                return Err(BenchError::Desync {
                    context: format!(
                        "no RPC write with a resolvable K/U/S chain behind it within {:?} of a \
                         keypress, so the gated boundary has no opening timestamp; screen:\n{}",
                        protocol.sample_timeout,
                        session.screen_text()
                    ),
                });
            };
            let Some(read) = chain.first() else {
                return Err(BenchError::Desync {
                    context: "empty tap chain for a keypress".to_string(),
                });
            };
            deltas_us.push(delta_us(read.nanos, record.nanos));
            if index >= protocol.warmup {
                let mut prev = t0;
                for (pool, hit) in pools.iter_mut().zip(&chain) {
                    pool.push(delta_us(prev, hit.nanos));
                    prev = hit.nanos;
                }
                if let Some(pool) = pools.get_mut(chain.len()) {
                    pool.push(delta_us(prev, record.nanos));
                }
            }
            std::thread::sleep(protocol.inter_sample);
        }
        trial_distributions.push(Distribution::from_samples(&deltas_us, protocol.warmup)?);
    }
    all_records.extend(pipe.drain());
    verify_no_drops(&all_records)?;

    let p99s: Vec<f64> = trial_distributions.iter().map(Distribution::p99).collect();
    Ok(TapsOutcome {
        gated_p99: crate::sampling::median_of_trials(&p99s)?,
        trial_distributions,
        segments: summarize_segments(&INPUT_LABELS, &pools),
        overhead,
        overhead_pace,
        // the input row closes at the RPC write, before any paint
        paints: PaintSplit::default(),
        skipped: 0,
    })
}

/// Measures the redraw-parsed-to-terminal-write path: per keypress, the
/// earliest `R` tap after the key is paired with the `T` tap of the first
/// frame to start at or after it (the paint that made the redraw visible).
///
/// # Errors
///
/// Returns [`BenchError::Desync`] on tap loss, a keypress that produced no
/// parsed redraw, a parsed redraw that produced no terminal write, or
/// session failures.
pub fn run_output_path(
    spec: &SpawnSpec,
    pipe: &TapPipe,
    protocol: &Protocol,
    settle_deadline: Duration,
) -> Result<TapsOutcome, BenchError> {
    let mut session = prepare(spec, pipe, settle_deadline)?;
    let outcome = sample_output_path(&mut session, pipe, protocol);
    session.shutdown();
    outcome
}

/// The output row's own sampling, over a session someone else prepared --
/// the same split, for the same reason, as [`sample_input_path`].
fn sample_output_path(
    session: &mut BenchSession,
    pipe: &TapPipe,
    protocol: &Protocol,
) -> Result<TapsOutcome, BenchError> {
    let (overhead, overhead_pace) =
        characterize_overhead_adaptive(pipe, OVERHEAD_ITERATIONS, OVERHEAD_PACE)?;
    let mut trial_distributions = Vec::with_capacity(protocol.trials);
    let mut all_records = Vec::new();
    let labels = [
        "redraw-parsed->loop-wake",
        "loop-wake->draw-start",
        "draw-start->flush-start",
        "flush-start->term-written",
    ];
    let mut pools: Vec<Vec<f64>> = vec![Vec::new(); labels.len()];
    let mut paints = PaintSplit::default();
    let mut skipped = 0;
    for _ in 0..protocol.trials {
        let mut deltas_ms = Vec::with_capacity(protocol.warmup + protocol.samples);
        for index in 0..(protocol.warmup + protocol.samples) {
            if index % 100 == 99 {
                session.send(b"\x1bo")?;
                std::thread::sleep(Duration::from_millis(50));
            }
            all_records.extend(pipe.drain());
            let t0 = monotonic_nanos();
            session.send(b"x")?;
            // Wait out this keystroke's own RPC handoff first, then the
            // redraw at or after it, then the paint that carries it. Each
            // wait has its own sample timeout because each fails for a
            // different reason: no chain-bearing handoff is the key never
            // reaching the engine, no redraw after it is the engine never
            // answering, and a redraw with no paint behind it is the paint
            // loop stalling. Anchoring the redraw on the handoff rather
            // than on the keystroke is what makes the interval this
            // keystroke's echo: the engine also redraws for everything
            // else it is doing, and view repaints for everything its own
            // surfaces do -- which under a streaming agent turn is
            // continuous.
            let Some((_, handoff)) =
                wait_for_chained(pipe, protocol.sample_timeout, t0, HANDOFF_CHAIN, b'S')
            else {
                return Err(BenchError::Desync {
                    context: format!(
                        "no RPC handoff with a resolvable K/U chain behind it within {:?} of a \
                         keypress, so no redraw can be attributed to it; screen:\n{}",
                        protocol.sample_timeout,
                        session.screen_text()
                    ),
                });
            };
            let Some(seen_parsed) = pipe.wait_for(protocol.sample_timeout, |r| {
                r.tag == b'R' && r.nanos >= handoff.nanos
            }) else {
                return Err(BenchError::Desync {
                    context: format!(
                        "no parsed-redraw tap within {:?} of a keypress; screen:\n{}",
                        protocol.sample_timeout,
                        session.screen_text()
                    ),
                });
            };
            if pipe
                .wait_for(protocol.sample_timeout, closes_the_frame_after(seen_parsed))
                .is_none()
            {
                return Err(BenchError::Desync {
                    context: format!(
                        "a redraw was parsed but within {:?} view either did not take it in or \
                         drew no frame that wrote to the terminal after taking it in; screen:\n{}",
                        protocol.sample_timeout,
                        session.screen_text()
                    ),
                });
            }
            // drained only now, so both halves are chosen over one record
            // set: an `R` stamped earlier than `seen_parsed` may still have
            // been crossing the pipe while the wait above returned
            all_records.extend(pipe.drain());
            let Some((parsed, paint)) = measured_frame(&all_records, handoff.nanos)? else {
                return Err(BenchError::Desync {
                    context: "the redraw and paint that ended the sample waits were not in \
                              the drained record set"
                        .to_string(),
                });
            };
            let split = classify_paints_before_redraw(&all_records, t0, parsed.nanos);
            paints.speculated += split.speculated;
            paints.agent += split.agent;
            paints.live += split.live;
            paints.unexplained += split.unexplained;
            let announced = paired_write_announced(&all_records, parsed, paint.nanos);
            if announced {
                skipped += 1;
            } else {
                #[allow(clippy::cast_precision_loss)]
                deltas_ms.push((paint.nanos - parsed.nanos) as f64 / 1_000_000.0);
            }
            if index >= protocol.warmup && !announced {
                let start = parsed.nanos;
                let in_window: Vec<TapRecord> = all_records
                    .iter()
                    .filter(|r| r.nanos >= start && r.nanos <= paint.nanos)
                    .copied()
                    .collect();
                // walked from the wake that applied the redraw, since a
                // wake for another message can come between the parse and it
                let chain = redraw_wake(&in_window, parsed)
                    .and_then(|wake| tag_chain(&in_window, b"UBF", wake));
                if let Some(chain) = chain {
                    let mut prev = start;
                    for (pool, hit) in pools.iter_mut().zip(&chain) {
                        pool.push(delta_us(prev, hit.nanos));
                        prev = hit.nanos;
                    }
                    if let Some(pool) = pools.get_mut(chain.len()) {
                        pool.push(delta_us(prev, paint.nanos));
                    }
                }
            }
            std::thread::sleep(protocol.inter_sample);
        }
        trial_distributions.push(Distribution::from_samples(&deltas_ms, protocol.warmup)?);
    }
    all_records.extend(pipe.drain());
    verify_no_drops(&all_records)?;

    let p99s: Vec<f64> = trial_distributions.iter().map(Distribution::p99).collect();
    Ok(TapsOutcome {
        gated_p99: crate::sampling::median_of_trials(&p99s)?,
        trial_distributions,
        segments: summarize_segments(&labels, &pools),
        overhead,
        overhead_pace,
        paints,
        skipped,
    })
}

/// The tags one keystroke walks, in order, across view's whole echo round
/// trip: key decoded off the host terminal, runtime loop woken, RPC
/// encoded and handed off, RPC bytes written to the engine, then the
/// engine's redraw parsed, the loop woken again, the frame's draw
/// started, its frame prepared, its paint area resolved, its damaged rows
/// composited, its bytes flushed, and the terminal write completed.
const ECHO_CHAIN: &[u8] = b"KUSWRUBPGCFT";

/// One label per interval of [`ECHO_CHAIN`], anchored at the harness's
/// pre-keystroke timestamp and closed by the harness observing the echoed
/// glyph, so the labelled stages tile the whole measured round trip with
/// no gap left implicit.
const ECHO_LABELS: &[&str] = &[
    "pty->key-decoded",
    "key-decoded->loop-wake",
    "loop-wake->rpc-handoff",
    "rpc-handoff->rpc-written",
    "rpc-written->redraw-parsed",
    "redraw-parsed->loop-wake",
    "loop-wake->draw-start",
    "draw-start->frame-prepared",
    "frame-prepared->area-resolved",
    "area-resolved->composed",
    "composed->flush-start",
    "flush-start->term-written",
    "term-written->glyph-seen",
];

/// The chain tags one keystroke's own round trip emits exactly once. `U`
/// is absent because it appears twice by design, once per side, and is
/// guarded per bracket instead.
///
/// The walker takes the earliest match at or after the previous one, so a
/// second occurrence of any of these inside one sample's window lets the
/// keystroke pair with a redraw round that is not its own: the stages
/// spanning the two rounds collapse and their time reappears in the
/// closing stage, understating exactly the part of the round trip an
/// attribution is trying to weigh. Uniqueness over the window forecloses
/// that, so it is counted per sample rather than assumed.
const SINGLE_ROUND_TAGS: [u8; 10] = *b"KSWRBPGCFT";

/// Index into a resolved [`ECHO_CHAIN`] of the `S` (RPC handoff) match:
/// with the `K` match it brackets the input-side loop wake.
const INPUT_WAKE_BRACKET_END: usize = 2;
/// Index of the `R` (redraw parsed) match; with the `B` match below it
/// brackets the output-side loop wake.
const OUTPUT_WAKE_BRACKET_START: usize = 4;
/// Index of the `B` (draw start) match.
const OUTPUT_WAKE_BRACKET_END: usize = 6;

/// A paired echo round trip decomposed into `ECHO_LABELS` stages.
#[derive(Debug)]
pub struct EchoPathOutcome {
    pub trials: Vec<PairedSummary>,
    /// Median across trials of the per-trial p50 ratio, the same statistic
    /// the gated echo row reports, measured here on the instrumented
    /// build so the two can be differenced into an instrumentation cost.
    pub gated_ratio_p50: f64,
    /// The stage decomposition, pooled across every measured sample of
    /// every trial.
    pub segments: Vec<Segment>,
    /// The view side's whole measured round trip, pooled the same way, so
    /// the stage sum can be differenced against it rather than against a
    /// percentile computed by another route.
    pub view_total: Segment,
    /// Bare nvim's whole measured round trip, pooled the same way.
    pub nvim_total: Segment,
    /// The tap operation's own cost, characterized against the live
    /// session, so the stage percentiles below can be read against what
    /// the instrumentation between them charged.
    pub overhead: Distribution,
    /// The write spacing the characterization above needed to reach full
    /// delivery on this host. Reported because a host that needs an
    /// unusual pace is a host whose pipe behaves differently from the one
    /// the base pace was tuned on, and that is worth seeing in the row.
    pub overhead_pace: Duration,
    /// Measured view samples whose tag chain never resolved. These
    /// contribute to [`Self::view_total`] but to no stage, so a count
    /// above zero is exactly how far the stage percentiles and the total
    /// stopped describing the same population.
    pub unresolved: usize,
    /// Resolved samples carrying more than one loop wake between `K` and
    /// `S`. The chain's ordering rule takes the earliest wake, so a second
    /// one shifts time between `key-decoded->loop-wake` and
    /// `loop-wake->rpc-handoff` without changing their sum.
    pub ambiguous_input_wakes: usize,
    /// Resolved samples carrying more than one loop wake between `R` and
    /// `B`; the output-side counterpart of
    /// [`Self::ambiguous_input_wakes`].
    pub ambiguous_output_wakes: usize,
    /// Per-tag count of resolved samples whose window held that
    /// `SINGLE_ROUND_TAGS` entry more than once, in that table's order.
    /// Any non-zero entry means some published stages describe a redraw
    /// round the chain cannot prove the keystroke caused.
    pub repeated_round_tags: Vec<(u8, usize)>,
    /// Resolved samples carrying a repeat of any `SINGLE_ROUND_TAGS`
    /// entry. The per-sample rollup of [`Self::repeated_round_tags`]: one
    /// spurious round repeats several tags at once, so the per-tag counts
    /// do not add.
    pub multiplicity_flagged: usize,
}

impl EchoPathOutcome {
    /// Sum of the stage p50s. Percentiles do not add, so this is not the
    /// total's p50; the difference between the two is the residual the
    /// attribution has to report rather than distribute.
    #[must_use]
    pub fn stage_p50_sum_us(&self) -> f64 {
        self.segments.iter().map(|s| s.p50_us).sum()
    }

    /// Measured total p50 minus [`Self::stage_p50_sum_us`].
    #[must_use]
    pub fn residual_p50_us(&self) -> f64 {
        self.view_total.p50_us - self.stage_p50_sum_us()
    }
}

/// Number of `tag` records in `[from, to]`.
fn count_tag_between(records: &[TapRecord], tag: u8, from: i64, to: i64) -> usize {
    records
        .iter()
        .filter(|r| r.tag == tag && r.nanos >= from && r.nanos <= to)
        .count()
}

/// Accumulates one measured sample's stage deltas into `pools`, reporting
/// whether the chain resolved and how many loop wakes each bracket held.
struct ChainOutcome {
    resolved: bool,
    ambiguous_input_wakes: bool,
    ambiguous_output_wakes: bool,
    /// Which [`SINGLE_ROUND_TAGS`] entries occurred more than once in the
    /// sample's window, positionally aligned with that table.
    repeated_round_tags: [bool; SINGLE_ROUND_TAGS.len()],
}

fn accumulate_chain(
    window: &[TapRecord],
    from: i64,
    to: i64,
    pools: &mut [Vec<f64>],
) -> ChainOutcome {
    let mut repeated_round_tags = [false; SINGLE_ROUND_TAGS.len()];
    for (slot, tag) in repeated_round_tags.iter_mut().zip(SINGLE_ROUND_TAGS) {
        *slot = count_tag_between(window, tag, from, to) > 1;
    }
    let Some(chain) = tag_chain(window, ECHO_CHAIN, from) else {
        return ChainOutcome {
            resolved: false,
            ambiguous_input_wakes: false,
            ambiguous_output_wakes: false,
            repeated_round_tags,
        };
    };
    let mut prev = from;
    for (pool, hit) in pools.iter_mut().zip(&chain) {
        pool.push(delta_us(prev, hit.nanos));
        prev = hit.nanos;
    }
    if let Some(pool) = pools.get_mut(chain.len()) {
        pool.push(delta_us(prev, to));
    }
    let wakes = |start: usize, end: usize| {
        chain
            .get(start)
            .zip(chain.get(end))
            .is_some_and(|(a, b)| count_tag_between(window, b'U', a.nanos, b.nanos) > 1)
    };
    ChainOutcome {
        resolved: true,
        ambiguous_input_wakes: wakes(0, INPUT_WAKE_BRACKET_END),
        ambiguous_output_wakes: wakes(OUTPUT_WAKE_BRACKET_START, OUTPUT_WAKE_BRACKET_END),
        repeated_round_tags,
    }
}

/// Drives the echo scenario against the instrumented build with bare nvim
/// paired in the same run, decomposing every measured view sample into the
/// `ECHO_LABELS` stages.
///
/// The view side is driven by the echo scenario's own typing state, so the
/// measured boundary here is the echo row's boundary and not a second,
/// separately-defined one; `W -> R` (the engine's own keystroke
/// processing plus both pipe crossings of the `--embed` protocol) is
/// reported as a stage in its own right rather than derived by subtracting
/// one row's total from another's.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] on tap loss, an editor that stops
/// responding within the sample timeout, or any underlying session error.
pub fn run_echo_path(
    view_spec: ViewSpec<'_>,
    nvim_spec: NvimSpec<'_>,
    pipe: &TapPipe,
    protocol: &Protocol,
    settle_deadline: Duration,
) -> Result<EchoPathOutcome, BenchError> {
    let ViewSpec(view) = view_spec;
    let NvimSpec(nvim) = nvim_spec;
    let mut view_state = SideState::prepare(
        view,
        settle_deadline,
        protocol.sample_timeout,
        DEFAULT_STARTUP_QUIET,
    )
    .map_err(|e| label("view", e))?;
    let (overhead, overhead_pace) =
        characterize_overhead_adaptive(pipe, OVERHEAD_ITERATIONS, OVERHEAD_PACE)?;
    let mut nvim_state = SideState::prepare(
        nvim,
        settle_deadline,
        protocol.sample_timeout,
        DEFAULT_STARTUP_QUIET,
    )
    .map_err(|e| label("nvim", e))?;
    let _ = pipe.drain();

    let mut trials = Vec::with_capacity(protocol.trials);
    let mut all_records = Vec::new();
    let mut pools: Vec<Vec<f64>> = vec![Vec::new(); ECHO_LABELS.len()];
    let mut view_totals: Vec<f64> = Vec::new();
    let mut nvim_totals: Vec<f64> = Vec::new();
    let mut unresolved = 0;
    let mut ambiguous_input_wakes = 0;
    let mut ambiguous_output_wakes = 0;
    let mut repeats = [0_usize; SINGLE_ROUND_TAGS.len()];
    let mut multiplicity_flagged = 0;

    for trial in 0..protocol.trials {
        if trial > 0 {
            view_state
                .reset_buffer(protocol.sample_timeout)
                .map_err(|e| label("view", e))?;
            nvim_state
                .reset_buffer(protocol.sample_timeout)
                .map_err(|e| label("nvim", e))?;
        }
        view_state.clear_samples();
        nvim_state.clear_samples();
        let start = if trial % 2 == 0 {
            Side::View
        } else {
            Side::Nvim
        };
        let per_side = protocol.warmup + protocol.samples;
        let (mut view_taken, mut nvim_taken) = (0_usize, 0_usize);
        for block in interleave_schedule(per_side, protocol.block, start) {
            for _ in 0..block.count {
                match block.side {
                    Side::View => {
                        // the drain is what makes the copy below this
                        // sample's records and no other's: everything
                        // older leaves the accumulator here, and
                        // `sample_one`'s trailing inter-sample gap is the
                        // grace that lets the final tap of the sample
                        // cross the fifo before it is read
                        all_records.extend(pipe.drain());
                        let (t0, seen) = view_state
                            .sample_one(protocol)
                            .map_err(|e| label("view", e))?;
                        if view_taken >= protocol.warmup {
                            view_totals.push(delta_us(t0, seen));
                            let window = pipe.records_between(t0, seen);
                            let outcome = accumulate_chain(&window, t0, seen, &mut pools);
                            if outcome.resolved {
                                ambiguous_input_wakes += usize::from(outcome.ambiguous_input_wakes);
                                ambiguous_output_wakes +=
                                    usize::from(outcome.ambiguous_output_wakes);
                                for (total, flagged) in
                                    repeats.iter_mut().zip(outcome.repeated_round_tags)
                                {
                                    *total += usize::from(flagged);
                                }
                                multiplicity_flagged +=
                                    usize::from(outcome.repeated_round_tags.contains(&true));
                            } else {
                                unresolved += 1;
                            }
                        }
                        view_taken += 1;
                    }
                    Side::Nvim => {
                        let (t0, seen) = nvim_state
                            .sample_one(protocol)
                            .map_err(|e| label("nvim", e))?;
                        if nvim_taken >= protocol.warmup {
                            nvim_totals.push(delta_us(t0, seen));
                        }
                        nvim_taken += 1;
                    }
                }
            }
        }
        trials.push(paired_summary(
            ViewSamples(&view_state.raw_ms()),
            NvimSamples(&nvim_state.raw_ms()),
            protocol.warmup,
        )?);
    }

    all_records.extend(pipe.drain());
    view_state.shutdown();
    nvim_state.shutdown();
    verify_no_drops(&all_records)?;

    let totals = summarize_segments(
        &["TOTAL view t0->glyph-seen", "TOTAL nvim t0->glyph-seen"],
        &[view_totals, nvim_totals],
    );
    let mut totals = totals.into_iter();
    let (Some(view_total), Some(nvim_total)) = (totals.next(), totals.next()) else {
        return Err(BenchError::Desync {
            context: "the paired totals did not summarize into two segments".to_string(),
        });
    };
    let ratios: Vec<f64> = trials.iter().map(|t| t.ratio_p50).collect();
    Ok(EchoPathOutcome {
        gated_ratio_p50: median_of_trials(&ratios)?,
        trials,
        segments: summarize_segments(ECHO_LABELS, &pools),
        view_total,
        nvim_total,
        overhead,
        overhead_pace,
        unresolved,
        ambiguous_input_wakes,
        ambiguous_output_wakes,
        repeated_round_tags: SINGLE_ROUND_TAGS.into_iter().zip(repeats).collect(),
        multiplicity_flagged,
    })
}

/// Characters echoed per screen row by the pty floor control; one below
/// the grid width so a wrap can never move the observed cell.
const FLOOR_COLS: u16 = GRID_COLS - 1;

/// Measures this host's bare pty round trip: the harness's write to the
/// pty master, a raw-mode `cat` reading and writing the byte straight
/// back, and the harness's own parse of the echoed cell.
///
/// Both editors pay this floor on every keystroke, so it is what separates
/// "the work view does on its input path" from "what it costs to hand a
/// keystroke to any process at all on this host" -- the comparison the
/// `pty->key-decoded` stage has no in-process equivalent for.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] if the control never settles or an
/// echoed byte never appears within `timeout`.
pub fn run_pty_floor(
    cwd: &Path,
    samples: usize,
    warmup: usize,
    timeout: Duration,
) -> Result<Distribution, BenchError> {
    let spec = SpawnSpec {
        program: std::path::PathBuf::from("sh"),
        // raw mode with the terminal's own echo off: the byte that comes
        // back is `cat`'s write, so the sample contains a real process
        // wakeup rather than the line discipline echoing in the kernel
        args: vec![
            std::ffi::OsString::from("-c"),
            std::ffi::OsString::from("stty raw -echo; exec cat"),
        ],
        env: vec![(
            std::ffi::OsString::from("TERM"),
            std::ffi::OsString::from("xterm-256color"),
        )],
        cwd: Some(cwd.to_path_buf()),
        measured_program: None,
    };
    let mut session = BenchSession::spawn(&spec)?;
    if !session.settle(SettleBound {
        quiet: Duration::from_millis(200),
        deadline: Duration::from_secs(10),
    }) {
        return Err(BenchError::Desync {
            context: format!(
                "pty floor control never went quiet; screen:\n{}",
                session.screen_text()
            ),
        });
    }
    let mut samples_us = Vec::with_capacity(samples + warmup);
    let mut at = crate::boundaries::CellPos { row: 0, col: 0 };
    for _ in 0..(samples + warmup) {
        if at.col >= FLOOR_COLS {
            session.send(b"\r\n")?;
            at.col = 0;
            at.row += 1;
        }
        if at.row >= GRID_ROWS - 1 {
            session.send(b"\x1b[2J\x1b[H")?;
            let home = crate::boundaries::CellPos { row: 0, col: 0 };
            if !session.wait_cell(home, " ", timeout) {
                return Err(BenchError::Desync {
                    context: "pty floor control never cleared its screen".to_string(),
                });
            }
            at = home;
        }
        let t0 = monotonic_nanos();
        session.send(b"x")?;
        if !session.wait_cell(at, "x", timeout) {
            return Err(BenchError::Desync {
                context: format!(
                    "pty floor control never echoed at ({}, {}); screen:\n{}",
                    at.row,
                    at.col,
                    session.screen_text()
                ),
            });
        }
        samples_us.push(delta_us(t0, monotonic_nanos()));
        at.col += 1;
    }
    session.shutdown();
    Distribution::from_samples(&samples_us, warmup)
}

/// Interval left between characterization writes.
///
/// Unpaced, the loop fills the FIFO far faster than the reader drains it,
/// and once it is full every remaining write fails immediately with
/// `EAGAIN` -- which is cheap, and nothing like what a tap on the
/// measured path pays. Observed on dev-linux, an unpaced loop dropped more
/// than half its writes and the survivors' p50 came in several times
/// cheaper than the paced loop's, which delivered every one. A bar
/// compared against the unpaced number is a bar against a mostly-failed
/// operation, so the
/// characterization pays for the pace.
pub const OVERHEAD_PACE: Duration = Duration::from_micros(20);

/// Writes the characterization issues. Paced, so this is also a duration:
/// 20000 at the pace above is about half a second per row, inside the live
/// session rather than against an idle host.
const OVERHEAD_ITERATIONS: usize = 20_000;

/// Spins on the monotonic clock for `pace` instead of sleeping.
///
/// A sleeping pace measures every write on a thread that just woke, cold
/// and possibly on another CPU, which is the one thing the real tap sites
/// never are: they fire on a thread already running. Observed on
/// dev-linux, that artifact lands entirely in the tail -- the same p50
/// either way, and a p99 several times higher when sleeping.
fn spin_for(pace: Duration) {
    let until =
        monotonic_nanos().saturating_add(i64::try_from(pace.as_nanos()).unwrap_or(i64::MAX));
    while monotonic_nanos() < until {
        std::hint::spin_loop();
    }
}

/// Measures the tap operation's own cost with the identical code shape
/// the in-process tap sites run (one monotonic clock read, one record
/// format, one non-blocking FIFO write), left `pace` apart so every write
/// is one the reader actually receives. Callers pass [`OVERHEAD_PACE`].
///
/// # Errors
///
/// Returns [`BenchError::Desync`] if the FIFO cannot be opened for
/// writing, or if the reader received fewer records than were written.
pub fn characterize_overhead(
    pipe: &TapPipe,
    iterations: usize,
    pace: Duration,
) -> Result<Distribution, BenchError> {
    let (dist, delivered) = characterize_once(pipe, iterations, pace)?;
    require_full_delivery(dist, delivered, iterations)
}

/// Hands back `dist` only when the reader received every record written.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] when `delivered` is short of
/// `iterations`: a dropped write is a write whose cost the samples
/// understate, so a lossy characterization is reported and never averaged
/// in.
fn require_full_delivery(
    dist: Distribution,
    delivered: usize,
    iterations: usize,
) -> Result<Distribution, BenchError> {
    if delivered < iterations {
        return Err(BenchError::Desync {
            context: format!(
                "tap overhead characterization wrote {iterations} records but the reader received \
                 {delivered}; the dropped writes cost nothing and would understate the \
                 instrumentation the rows are about to measure through"
            ),
        });
    }
    Ok(dist)
}

/// The widest spacing [`characterize_overhead_adaptive`] will back off to
/// before refusing the host.
///
/// The pace is the gap between writes, never the quantity being measured,
/// so a wide one characterizes the tap's own cost exactly as faithfully as
/// a narrow one -- the ceiling exists only so a doubling ladder terminates.
/// 1ms is 200x the 5us bar the rows hold the tap to, and the delivery it
/// buys is what sets it: the smallest pipe buffer on the classes this
/// project runs was measured at a few hundred of these records (8 KiB on
/// macOS 26 against 64 KiB on Linux). At this cap that buys the reader
/// thread a third of a second of scheduling stall per buffer-full. A host
/// that
/// still drops writes with that much slack is not one a slower pace fixes.
///
/// Doubling from a 1us floor reaches it in 11 passes, bounding the
/// characterization's wall time at roughly four seconds per row.
const OVERHEAD_PACE_CAP: Duration = Duration::from_millis(1);

/// Characterizes the tap's cost at the slowest pace the host needs, and
/// reports which pace that was.
///
/// [`OVERHEAD_PACE`] was tuned on dev-linux, where a 64 KiB pipe buffer and
/// the reader's drain cadence leave it comfortable. It is not portable: on
/// macOS the same pace loses roughly one write in a thousand (observed
/// 19965 and 19985 of 20000 across two runs at different host loads), which
/// the delivery guard correctly refuses -- leaving the row unrunnable on
/// that class rather than merely slow. Doubling until every write lands
/// self-tunes on any host, including ones this project has not seen, and
/// keeps the guard absolute rather than trading it for a per-OS constant
/// that would silently drift as pipe sizes and schedulers change.
///
/// The returned pace is reported by the row, so a host that needs an
/// unusual one is visible in the output instead of hidden inside a retry.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] if full delivery is not achieved by
/// `OVERHEAD_PACE_CAP`, naming the best delivery seen and the pace it was
/// seen at -- a host that cannot deliver every write at that spacing has
/// something wrong with it that a slower pace will not fix, and the row
/// must not report a number measured through a lossy pipe.
pub fn characterize_overhead_adaptive(
    pipe: &TapPipe,
    iterations: usize,
    base_pace: Duration,
) -> Result<(Distribution, Duration), BenchError> {
    escalate_to_full_delivery(iterations, base_pace, |pace| {
        characterize_once(pipe, iterations, pace)
    })
}

/// The pace ladder itself, over whatever performs one pass: doubles from
/// `base_pace` until a pass delivers every record, and refuses at
/// [`OVERHEAD_PACE_CAP`]. Separated from the FIFO so the ceiling is pinned
/// by a test against a reader whose loss threshold is chosen, rather than
/// against whatever spacing the host running the suite happens to need.
fn escalate_to_full_delivery(
    iterations: usize,
    base_pace: Duration,
    mut pass: impl FnMut(Duration) -> Result<(Distribution, usize), BenchError>,
) -> Result<(Distribution, Duration), BenchError> {
    // a zero base would never escape by doubling
    let mut pace = base_pace
        .max(Duration::from_micros(1))
        .min(OVERHEAD_PACE_CAP);
    let mut best = 0_usize;
    loop {
        let (dist, delivered) = pass(pace)?;
        if delivered >= iterations {
            return Ok((dist, pace));
        }
        best = best.max(delivered);
        if pace >= OVERHEAD_PACE_CAP {
            break;
        }
        pace = pace.saturating_mul(2).min(OVERHEAD_PACE_CAP);
    }
    Err(BenchError::Desync {
        context: format!(
            "tap overhead characterization never achieved full delivery: best {best} of \
             {iterations} records, escalating to {pace:?} apart against a \
             {OVERHEAD_PACE_CAP:?} cap; a pipe this lossy would understate the \
             instrumentation the rows measure through"
        ),
    })
}

/// One characterization pass: writes `iterations` records `pace` apart and
/// reports the sample distribution alongside how many the reader actually
/// received. Makes no judgment about delivery -- the callers above differ
/// only in what they do about a shortfall.
fn characterize_once(
    pipe: &TapPipe,
    iterations: usize,
    pace: Duration,
) -> Result<(Distribution, usize), BenchError> {
    use std::io::Write;
    let path = pipe.path();
    let fd = rustix::fs::openat(
        rustix::fs::CWD,
        path,
        rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| BenchError::Desync {
        context: format!(
            "opening tap fifo {} for overhead bench: {e}",
            path.display()
        ),
    })?;
    let file = std::fs::File::from(fd);
    let _ = pipe.drain();
    let mut samples_us = Vec::with_capacity(iterations);
    for seq in 0..iterations {
        let start = Instant::now();
        let nanos = monotonic_nanos();
        let line = format!("O {seq} {nanos}\n");
        let _ = (&file).write(line.as_bytes());
        samples_us.push(start.elapsed().as_secs_f64() * 1_000_000.0);
        spin_for(pace);
    }
    // the reader polls on a sleep cadence rather than blocking, so the
    // last writes need a moment to land before the count means anything
    std::thread::sleep(Duration::from_millis(50));
    let delivered = pipe.drain().iter().filter(|r| r.tag == b'O').count();
    Ok((
        Distribution::from_samples(&samples_us, iterations / 10)?,
        delivered,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use std::io::Write;

    use super::*;

    /// One function's own body text, from its signature to its own close,
    /// so a structural claim about a caller cannot be satisfied by the
    /// definition of the very function it is supposed to reach.
    fn body_of(name: &str) -> &'static str {
        let marker = format!("fn {name}(");
        // both halves of the module: the AI rows live in the child file,
        // and a structural claim about them must not go quiet because the
        // function moved between the two
        let found = [
            include_str!("mod.rs"),
            include_str!("ai.rs"),
            include_str!("frame.rs"),
            include_str!("live.rs"),
        ]
        .into_iter()
        .find_map(|source| source.split(&marker).nth(1));
        assert!(found.is_some(), "{name} is gone from this module");
        found
            .unwrap_or_default()
            .split("\n}\n")
            .next()
            .unwrap_or_default()
    }

    /// The AI rows' entire claim is that they measure the session-absent
    /// rows' boundary with a turn running underneath it, and that the turn
    /// is proven live while the session is still up. Both live in shared
    /// functions: one sampler per boundary, one row body for the liveness
    /// check. A copy-paste that gave either its own would keep compiling
    /// and keep producing numbers, comparable to nothing -- so the sharing
    /// is asserted over this file's own text rather than left to review.
    #[test]
    fn the_ai_rows_sample_through_the_same_functions_the_session_absent_rows_do() {
        for (row, called) in [
            ("run_input_path", "sample_input_path"),
            ("run_output_path", "sample_output_path"),
            ("run_ai_session_active", "sample_input_path"),
            ("run_ai_streaming", "sample_output_path"),
            ("run_ai_session_active", "ai_row"),
            ("run_ai_streaming", "ai_row"),
            ("ai_row", "still_streaming"),
            ("run_ai_fleet_active", "sample_input_path"),
            ("run_ai_fleet_active", "ai_row"),
            ("run_ai_fleet_active", "start_streaming_pair"),
            ("run_ai_fleet_active", "both_still_running"),
            ("ai_row", "(turn.still_live)(&mut session)"),
            ("run_live_tile_input", "sample_input_path"),
            ("run_live_tile_output", "sample_output_path"),
            ("run_live_tile_input", "live_row"),
            ("run_live_tile_output", "live_row"),
            ("live_row", "tile.still_streaming(&mut session)"),
        ] {
            assert!(
                body_of(row).contains(called),
                "{row} no longer reaches {called}, so it no longer measures (or proves) what \
                 the row it is compared against does"
            );
        }
    }

    /// The output row's interval is the keystroke's own echo: both halves
    /// anchor on the handoff that keystroke's chain produced. Anchoring
    /// either back on the keypress timestamp readmits any redraw the
    /// engine happened to be doing, and anchoring on the write tap instead
    /// skips the keystroke's own redraw whenever the writing thread was
    /// descheduled between the syscall and its tap.
    #[test]
    fn the_output_row_anchors_its_redraw_on_the_keystrokes_own_handoff() {
        let body = body_of("sample_output_path");
        assert!(
            body.contains("r.tag == b'R' && r.nanos >= handoff.nanos"),
            "the redraw wait no longer anchors on this keystroke's own RPC write"
        );
        assert!(
            body.contains("measured_frame(&all_records, handoff.nanos)"),
            "the measured frame no longer anchors on this keystroke's own RPC write"
        );
    }

    #[test]
    fn a_stray_closing_tap_is_walked_past_rather_than_closing_the_sample() {
        let dir = view_test_support::ScratchDir::new("taps-chained").unwrap();
        let pipe = TapPipe::create(&dir.path().join("tap.fifo")).unwrap();
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .open(pipe.path())
            .unwrap();
        // the shape the outbox's writer thread produces: a previous
        // keystroke's handed-off write landing after this keystroke's t0,
        // ahead of anything this keystroke did
        for line in ["W 1 1001", "K 2 1002", "U 3 1003", "S 4 1004", "W 5 1005"] {
            writeln!(writer, "{line}").unwrap();
        }
        writer.flush().unwrap();
        let (chain, closing) =
            wait_for_chained(&pipe, Duration::from_secs(5), 1000, INPUT_CHAIN, b'W')
                .expect("the chain-bearing write is there to be found");
        assert_eq!(closing.nanos, 1005, "closed on the stray write");
        assert_eq!(
            chain.first().map(|r| r.nanos),
            Some(1002),
            "the interval must open at this keystroke's own key-read tap"
        );
    }

    #[test]
    fn a_closing_tap_that_never_gets_a_chain_times_out_rather_than_standing() {
        let dir = view_test_support::ScratchDir::new("taps-chainless").unwrap();
        let pipe = TapPipe::create(&dir.path().join("tap.fifo")).unwrap();
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .open(pipe.path())
            .unwrap();
        writeln!(writer, "W 1 1001").unwrap();
        writer.flush().unwrap();
        assert!(
            wait_for_chained(&pipe, Duration::from_millis(200), 1000, INPUT_CHAIN, b'W').is_none(),
            "a write with nothing chaining back to the keypress is not this sample's close"
        );
    }

    #[test]
    fn an_announced_agent_repaint_is_explained_rather_than_counted_against_the_bar() {
        // t=110 the agent's own frame, t=130 a paint nothing announced
        let records = [
            tap(b'A', 1, 105),
            tap(b'T', 2, 110),
            tap(b'T', 3, 130),
            tap(b'D', 4, 140),
            tap(b'T', 5, 150),
        ];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 200),
            PaintSplit {
                speculated: 1,
                agent: 1,
                live: 0,
                unexplained: 1,
            }
        );
    }

    /// A video playing in a tile repaints on its own cadence, and a frame
    /// the painter announced as the picture's alone is explained by it.
    #[test]
    fn an_announced_live_picture_repaint_is_explained_rather_than_counted_against_the_bar() {
        let records = [
            tap(b'L', 1, 105),
            tap(b'T', 2, 110),
            tap(b'A', 3, 115),
            tap(b'T', 4, 120),
            tap(b'T', 5, 130),
        ];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 200),
            PaintSplit {
                speculated: 0,
                agent: 1,
                live: 1,
                unexplained: 1,
            }
        );
        // a frame announcing a prediction is the prediction first
        let both = [tap(b'L', 1, 105), tap(b'D', 2, 106), tap(b'T', 3, 110)];
        assert_eq!(classify_paints_before_redraw(&both, 100, 200).speculated, 1);
    }

    /// The shape the AI rows produce constantly: the panel's frame starts
    /// before the keypress and its write lands just after it.
    #[test]
    fn an_announcement_from_the_frame_in_flight_still_explains_its_write() {
        let records = [
            tap(b'T', 1, 50),
            tap(b'A', 2, 90),
            tap(b'T', 3, 110),
            tap(b'R', 4, 200),
        ];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 200),
            PaintSplit {
                speculated: 0,
                agent: 1,
                live: 0,
                unexplained: 0,
            }
        );
        // an announcement the previous write already consumed explains
        // nothing: it is older than the frame in flight
        let consumed = [
            tap(b'A', 1, 40),
            tap(b'T', 2, 50),
            tap(b'T', 3, 110),
            tap(b'R', 4, 200),
        ];
        assert_eq!(
            classify_paints_before_redraw(&consumed, 100, 200).unexplained,
            1
        );
    }

    #[test]
    fn a_frame_that_is_both_a_prediction_and_an_agent_repaint_counts_as_the_prediction() {
        let records = [tap(b'A', 1, 105), tap(b'D', 2, 106), tap(b'T', 3, 110)];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 200).speculated,
            1
        );
        let other_order = [tap(b'D', 1, 105), tap(b'A', 2, 106), tap(b'T', 3, 110)];
        assert_eq!(
            classify_paints_before_redraw(&other_order, 100, 200).speculated,
            1
        );
    }

    #[test]
    fn parse_record_round_trips_the_tap_line_shape() {
        assert_eq!(
            parse_record("W 42 123456789"),
            Some(TapRecord {
                tag: b'W',
                seq: 42,
                nanos: 123_456_789,
                batch: None
            })
        );
        assert_eq!(
            parse_record("R 7 123456789 31"),
            Some(batched(b'R', 7, 123_456_789, 31))
        );
        assert_eq!(parse_record("W 42"), None);
        assert_eq!(parse_record("W 42 9 extra"), None);
        assert_eq!(parse_record("R 42 9 31 extra"), None);
        assert_eq!(parse_record(""), None);
    }

    fn tap(tag: u8, seq: u64, nanos: i64) -> TapRecord {
        TapRecord {
            tag,
            seq,
            nanos,
            batch: None,
        }
    }

    fn batched(tag: u8, seq: u64, nanos: i64, batch: u64) -> TapRecord {
        TapRecord {
            tag,
            seq,
            nanos,
            batch: Some(batch),
        }
    }

    #[test]
    fn measured_frame_takes_the_earliest_redraw_and_the_paint_that_carries_it() {
        let records = [
            tap(b'R', 1, 110),
            tap(b'R', 2, 130),
            tap(b'Y', 1, 135),
            tap(b'B', 1, 140),
            tap(b'T', 1, 150),
        ];
        assert_eq!(
            measured_frame(&records, 100).unwrap(),
            Some((tap(b'R', 1, 110), tap(b'T', 1, 150)))
        );
    }

    /// A sample whose redraw's own frame wrote nothing but a write the
    /// painter announced as a live picture's or the agent panel's is skipped:
    /// the redraw is paired with that write. One whose redraw waited behind
    /// such a frame drawn before the loop applied it is kept, and so is one
    /// whose own frame wrote its cells before a picture's pixels, and one
    /// behind a frame that started before the parse and announced after it.
    #[test]
    fn a_sample_whose_own_frame_wrote_only_an_announced_write_is_skipped() {
        let paired = |records: &[TapRecord]| {
            let (parsed, paint) = measured_frame(records, 100).unwrap().unwrap();
            (paint, paired_write_announced(records, parsed, paint.nanos))
        };
        let picture_first = [
            tap(b'R', 1, 110),
            tap(b'B', 1, 112),
            tap(b'L', 2, 113),
            tap(b'T', 3, 114),
            tap(b'Y', 4, 115),
            tap(b'B', 5, 116),
            tap(b'F', 6, 117),
            tap(b'T', 7, 118),
        ];
        assert_eq!(paired(&picture_first), (tap(b'T', 7, 118), false));
        let panel_first = [
            tap(b'R', 1, 110),
            tap(b'B', 1, 112),
            tap(b'A', 2, 113),
            tap(b'F', 3, 114),
            tap(b'T', 4, 115),
            tap(b'Y', 5, 116),
            tap(b'B', 6, 117),
            tap(b'T', 7, 118),
        ];
        assert_eq!(paired(&panel_first), (tap(b'T', 7, 118), false));
        let own_pixels_only = [
            tap(b'R', 1, 110),
            tap(b'Y', 1, 111),
            tap(b'B', 1, 112),
            tap(b'L', 2, 113),
            tap(b'T', 3, 114),
        ];
        assert_eq!(paired(&own_pixels_only), (tap(b'T', 3, 114), true));
        let own_panel_only = [
            tap(b'R', 1, 110),
            tap(b'Y', 1, 111),
            tap(b'B', 1, 112),
            tap(b'A', 2, 113),
            tap(b'F', 3, 114),
            tap(b'T', 4, 115),
        ];
        assert_eq!(paired(&own_panel_only), (tap(b'T', 4, 115), true));
        let own_then_picture = [
            tap(b'R', 1, 110),
            tap(b'Y', 1, 111),
            tap(b'B', 1, 112),
            tap(b'F', 2, 113),
            tap(b'T', 3, 114),
            tap(b'L', 4, 115),
            tap(b'T', 5, 116),
        ];
        assert_eq!(paired(&own_then_picture), (tap(b'T', 3, 114), false));
        let earlier_frame = [
            tap(b'B', 1, 105),
            tap(b'R', 1, 110),
            tap(b'L', 2, 111),
            tap(b'T', 3, 112),
            tap(b'Y', 4, 119),
            tap(b'B', 4, 120),
            tap(b'F', 5, 121),
            tap(b'T', 6, 122),
        ];
        assert_eq!(paired(&earlier_frame), (tap(b'T', 6, 122), false));
    }

    /// The shape a predicting build produces: the glyph is already on
    /// screen, so the redraw's own frame writes nothing and the next write
    /// is a later frame's.
    #[test]
    fn measured_frame_refuses_a_write_from_a_later_frame() {
        let records = [
            tap(b'R', 1, 110),
            tap(b'U', 1, 111),
            tap(b'Y', 1, 111),
            tap(b'B', 1, 112),
            tap(b'P', 1, 113),
            tap(b'G', 1, 114),
            tap(b'C', 1, 115),
            tap(b'U', 2, 130),
            tap(b'B', 2, 131),
            tap(b'F', 1, 132),
            tap(b'T', 1, 133),
        ];
        let err = measured_frame(&records, 100).expect_err("two frames between R and T");
        assert!(
            matches!(&err, BenchError::Desync { context }
                if context.contains("2 frames started") && context.contains("later frame")),
            "{err}"
        );

        let one_frame = [
            tap(b'R', 1, 110),
            tap(b'U', 1, 111),
            tap(b'Y', 1, 111),
            tap(b'B', 1, 112),
            tap(b'F', 1, 113),
            tap(b'T', 1, 114),
        ];
        assert_eq!(
            measured_frame(&one_frame, 100).unwrap(),
            Some((tap(b'R', 1, 110), tap(b'T', 1, 114)))
        );
    }

    /// A frame already drawing when the redraw is parsed writes after it
    /// without carrying it; the sample closes on the next frame's write.
    #[test]
    fn measured_frame_skips_the_write_of_a_frame_already_in_flight() {
        let records = [
            tap(b'B', 1, 105),
            tap(b'R', 1, 110),
            tap(b'T', 1, 115),
            tap(b'Y', 2, 118),
            tap(b'B', 2, 120),
            tap(b'T', 2, 130),
        ];
        assert_eq!(
            measured_frame(&records, 100).unwrap(),
            Some((tap(b'R', 1, 110), tap(b'T', 2, 130)))
        );
    }

    #[test]
    fn measured_frame_ignores_a_paint_that_lands_before_the_keypress_redraw() {
        // the live shape on dev-linux: view's own chrome answers the
        // keystroke at 120, before the engine's redraw at 180 is even
        // parsed. The measured frame is the 180/200 pair; a boundary that
        // anchored on the first paint after the keypress would have to
        // explain 120 backwards and has nothing to explain it with
        let records = [
            tap(b'B', 1, 115),
            tap(b'T', 1, 120),
            tap(b'R', 2, 180),
            tap(b'Y', 2, 185),
            tap(b'B', 2, 190),
            tap(b'T', 2, 200),
        ];
        assert_eq!(
            measured_frame(&records, 100).unwrap(),
            Some((tap(b'R', 2, 180), tap(b'T', 2, 200)))
        );
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 180),
            PaintSplit {
                speculated: 0,
                agent: 0,
                live: 0,
                unexplained: 1
            }
        );
    }

    #[test]
    fn measured_frame_ignores_records_from_before_the_keypress() {
        // the settle burst's redraw at 40 belongs to session setup, and
        // the paint at 120 that carries it is not this sample's frame
        let records = [
            tap(b'R', 1, 40),
            tap(b'B', 1, 50),
            tap(b'T', 1, 120),
            tap(b'R', 2, 180),
            tap(b'Y', 2, 185),
            tap(b'B', 2, 190),
            tap(b'T', 2, 200),
        ];
        assert_eq!(
            measured_frame(&records, 100).unwrap(),
            Some((tap(b'R', 2, 180), tap(b'T', 2, 200)))
        );
    }

    #[test]
    fn measured_frame_is_none_until_both_halves_have_arrived() {
        assert_eq!(measured_frame(&[tap(b'T', 1, 120)], 100).unwrap(), None);
        assert_eq!(measured_frame(&[tap(b'R', 1, 110)], 100).unwrap(), None);
        // a frame the loop drew before applying the redraw carries nothing
        assert_eq!(
            measured_frame(
                &[tap(b'R', 1, 110), tap(b'B', 1, 115), tap(b'T', 1, 120)],
                100
            )
            .unwrap(),
            None
        );
        // a frame that has started but not yet written closes nothing
        assert_eq!(
            measured_frame(
                &[tap(b'R', 1, 110), tap(b'Y', 1, 112), tap(b'B', 1, 115)],
                100
            )
            .unwrap(),
            None
        );
        // a paint that predates the redraw does not close the frame
        assert_eq!(
            measured_frame(&[tap(b'T', 1, 105), tap(b'R', 1, 110)], 100).unwrap(),
            None
        );
    }

    /// The `T` the output row's waits close a sample on, given the records
    /// in the order they crossed the pipe: the first redraw to arrive at or
    /// after `t0`, then the closing write of the frame after it.
    fn wait_closes_on(arrived: &[TapRecord], t0: i64) -> Option<TapRecord> {
        let seen = arrived.iter().find(|r| r.tag == b'R' && r.nanos >= t0)?;
        let mut closes = closes_the_frame_after(*seen);
        arrived.iter().find(|r| closes(r)).copied()
    }

    #[test]
    fn the_wait_skips_the_write_of_a_frame_already_in_flight() {
        let arrived = [
            tap(b'B', 1, 105),
            tap(b'R', 1, 110),
            tap(b'T', 1, 115),
            tap(b'Y', 2, 118),
            tap(b'B', 2, 120),
            tap(b'F', 1, 125),
            tap(b'T', 2, 130),
        ];
        assert_eq!(wait_closes_on(&arrived, 100), Some(tap(b'T', 2, 130)));
        assert_eq!(
            measured_frame(&arrived, 100).unwrap(),
            Some((tap(b'R', 1, 110), tap(b'T', 2, 130)))
        );
    }

    /// The redraw's own frame started and wrote nothing: the wait still
    /// closes on the next write, and the pairing refuses it.
    #[test]
    fn the_wait_closes_where_measured_frame_refuses_a_frame_that_wrote_nothing() {
        let arrived = [
            tap(b'R', 1, 110),
            tap(b'Y', 1, 112),
            tap(b'B', 1, 115),
            tap(b'B', 2, 120),
            tap(b'F', 1, 125),
            tap(b'T', 1, 130),
        ];
        assert_eq!(wait_closes_on(&arrived, 100), Some(tap(b'T', 1, 130)));
        let err = measured_frame(&arrived, 100).expect_err("two frames between R and T");
        assert!(
            matches!(&err, BenchError::Desync { context } if context.contains("2 frames started")),
            "{err}"
        );
    }

    /// An earlier-stamped redraw that crossed the pipe after a later one:
    /// the wait arms on the later redraw and closes on its frame, and the
    /// pairing takes the earlier redraw's own frame, which wrote first.
    #[test]
    fn the_wait_closes_on_a_later_frame_when_an_earlier_redraw_arrives_late() {
        let arrived = [
            tap(b'Y', 1, 112),
            tap(b'B', 1, 115),
            tap(b'T', 1, 120),
            tap(b'R', 2, 130),
            tap(b'Y', 2, 132),
            tap(b'B', 2, 135),
            tap(b'T', 2, 140),
            tap(b'R', 1, 110),
        ];
        assert_eq!(wait_closes_on(&arrived, 100), Some(tap(b'T', 2, 140)));
        assert_eq!(
            measured_frame(&arrived, 100).unwrap(),
            Some((tap(b'R', 1, 110), tap(b'T', 1, 120)))
        );
    }

    /// A frame starting at the redraw's own stamp is "at or after" it, so
    /// it carries the redraw.
    #[test]
    fn a_frame_starting_at_the_redraws_stamp_carries_it() {
        let records = [
            tap(b'R', 1, 110),
            tap(b'Y', 1, 110),
            tap(b'B', 1, 110),
            tap(b'T', 1, 120),
        ];
        assert_eq!(wait_closes_on(&records, 100), Some(tap(b'T', 1, 120)));
        assert_eq!(
            measured_frame(&records, 100).unwrap(),
            Some((tap(b'R', 1, 110), tap(b'T', 1, 120)))
        );
    }

    /// A playing tile's frame reached the loop just as the redraw was
    /// parsed: the pass it drew composed nothing and wrote nothing, and the
    /// loop applied the redraw on its next wake. The sample is the redraw's
    /// own frame, which waited behind that pass.
    #[test]
    fn a_frame_drawn_before_the_loop_applied_the_redraw_carries_none_of_it() {
        let arrived = [
            tap(b'R', 1, 444),
            tap(b'U', 1, 446),
            tap(b'B', 2, 454),
            tap(b'P', 3, 455),
            tap(b'G', 4, 455),
            tap(b'C', 5, 602),
            tap(b'U', 6, 737),
            tap(b'Y', 7, 738),
            tap(b'B', 8, 746),
            tap(b'P', 9, 746),
            tap(b'G', 10, 746),
            tap(b'C', 11, 842),
            tap(b'F', 12, 904),
            tap(b'T', 13, 910),
        ];
        assert_eq!(wait_closes_on(&arrived, 0), Some(tap(b'T', 13, 910)));
        assert_eq!(
            measured_frame(&arrived, 0).unwrap(),
            Some((tap(b'R', 1, 444), tap(b'T', 13, 910)))
        );
        assert_eq!(redraw_wake(&arrived, tap(b'R', 1, 444)), Some(737));
        // the loop applied a redraw drained behind another message's
        // dispatch, so no wake of its own came between the parse and it
        let drained = [
            tap(b'U', 1, 100),
            tap(b'R', 1, 105),
            tap(b'Y', 2, 108),
            tap(b'B', 3, 110),
            tap(b'T', 4, 120),
        ];
        assert_eq!(redraw_wake(&drained, tap(b'R', 1, 105)), None);
    }

    /// A frame the loop drew before applying the redraw and that wrote
    /// something nobody announced is not the redraw's frame either: the
    /// sample closes on the write of the frame after the application.
    #[test]
    fn the_write_of_a_frame_drawn_before_the_redraw_was_applied_closes_nothing() {
        let arrived = [
            tap(b'R', 1, 110),
            tap(b'B', 1, 112),
            tap(b'F', 2, 113),
            tap(b'T', 3, 114),
            tap(b'Y', 4, 116),
            tap(b'B', 5, 118),
            tap(b'F', 6, 119),
            tap(b'T', 7, 120),
        ];
        assert_eq!(wait_closes_on(&arrived, 100), Some(tap(b'T', 7, 120)));
        assert_eq!(
            measured_frame(&arrived, 100).unwrap(),
            Some((tap(b'R', 1, 110), tap(b'T', 7, 120)))
        );
    }

    /// The engine numbers a batch when it parses it and folds it after: a
    /// loop pass that drains older staged damage in between applies a batch
    /// without it, and the frame behind that pass carries none of it. The
    /// sample pairs the redraw with the first application whose drain
    /// reached its number.
    #[test]
    fn an_application_of_older_damage_carries_none_of_the_redraw() {
        let arrived = [
            batched(b'R', 1, 110, 5),
            tap(b'U', 1, 111),
            batched(b'Y', 2, 112, 4),
            tap(b'B', 3, 113),
            tap(b'F', 4, 114),
            tap(b'T', 5, 115),
            tap(b'U', 6, 118),
            batched(b'Y', 7, 119, 5),
            tap(b'B', 8, 120),
            tap(b'F', 9, 121),
            tap(b'T', 10, 122),
        ];
        let parsed = batched(b'R', 1, 110, 5);
        assert_eq!(wait_closes_on(&arrived, 100), Some(tap(b'T', 10, 122)));
        assert_eq!(
            measured_frame(&arrived, 100).unwrap(),
            Some((parsed, tap(b'T', 10, 122)))
        );
        assert_eq!(redraw_wake(&arrived, parsed), Some(118));
        // a drain that reached past the batch carries it as well
        let later = [
            batched(b'R', 1, 110, 5),
            batched(b'Y', 2, 112, 6),
            tap(b'B', 3, 113),
            tap(b'T', 4, 115),
        ];
        assert_eq!(
            measured_frame(&later, 100).unwrap(),
            Some((parsed, tap(b'T', 4, 115)))
        );
    }

    /// The count of frames between the redraw and the write includes the
    /// write's own stamp, so a second frame starting at that instant is a
    /// second frame.
    #[test]
    fn a_frame_starting_at_the_writes_stamp_counts_as_a_second_frame() {
        let records = [
            tap(b'R', 1, 110),
            tap(b'Y', 1, 112),
            tap(b'B', 1, 115),
            tap(b'B', 2, 120),
            tap(b'T', 1, 120),
        ];
        let err = measured_frame(&records, 100).expect_err("a second B at the T's stamp");
        assert!(
            matches!(&err, BenchError::Desync { context } if context.contains("2 frames started")),
            "{err}"
        );
    }

    #[test]
    fn paints_before_redraw_counts_only_the_gap_between_keypress_and_redraw() {
        let records = [
            tap(b'T', 1, 50),
            tap(b'T', 2, 120),
            tap(b'T', 3, 130),
            tap(b'R', 1, 180),
            tap(b'T', 4, 200),
        ];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 180),
            PaintSplit {
                speculated: 0,
                agent: 0,
                live: 0,
                unexplained: 2
            }
        );
    }

    /// The shape every accelerated keystroke produces: the painter
    /// announces a frame carrying a predicted cell, writes it, and the
    /// engine's redraw arrives afterwards. Nothing here is unexplained, or
    /// the output-path row would refuse itself on the feature working.
    #[test]
    fn a_predicted_paint_is_explained_and_a_chrome_paint_beside_it_is_not() {
        let records = [
            tap(b'D', 1, 110),
            tap(b'T', 2, 120),
            tap(b'T', 3, 140),
            tap(b'R', 1, 180),
            tap(b'T', 4, 200),
        ];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 180),
            PaintSplit {
                speculated: 1,
                agent: 0,
                live: 0,
                unexplained: 1
            },
            "one announcement explains one write; the second write has nothing behind it"
        );
    }

    /// An announcement is consumed by the write it precedes, never by one
    /// that already happened: a `D` arriving after a paint cannot reach
    /// back and explain it, which is what stops a mis-timed or duplicated
    /// announcement from laundering the paints this row exists to catch.
    #[test]
    fn an_announcement_never_explains_a_write_that_preceded_it() {
        let records = [tap(b'T', 1, 110), tap(b'D', 2, 120), tap(b'R', 1, 180)];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 180),
            PaintSplit {
                speculated: 0,
                agent: 0,
                live: 0,
                unexplained: 1
            }
        );

        // and a repeated announcement still explains only one write
        let doubled = [
            tap(b'D', 1, 105),
            tap(b'D', 2, 106),
            tap(b'T', 3, 120),
            tap(b'T', 4, 130),
            tap(b'R', 1, 180),
        ];
        assert_eq!(
            classify_paints_before_redraw(&doubled, 100, 180),
            PaintSplit {
                speculated: 1,
                agent: 0,
                live: 0,
                unexplained: 1
            }
        );
    }

    /// The window is the same one the unexplained count always used: an
    /// announcement or a write outside `[t0, parsed)` belongs to another
    /// sample, and neither half may pick it up.
    #[test]
    fn the_split_ignores_records_outside_the_keypress_to_redraw_window() {
        let records = [
            tap(b'D', 1, 50),
            tap(b'T', 2, 60),
            tap(b'D', 3, 190),
            tap(b'T', 4, 200),
            tap(b'R', 1, 180),
        ];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 180),
            PaintSplit::default()
        );
    }

    /// The two shapes a speculated-echo sample can have, told apart by the
    /// only evidence that distinguishes them: an announced write ahead of
    /// the redraw is the prediction answering, and a screen change that
    /// only follows the redraw is the engine answering.
    #[test]
    fn a_samples_glyph_is_attributed_to_the_prediction_only_when_one_wrote_it() {
        let predicted = [
            tap(b'D', 1, 110),
            tap(b'T', 2, 120),
            tap(b'R', 1, 600),
            tap(b'T', 3, 620),
        ];
        assert!(answered_by_prediction(&predicted, 100, 150));

        let authoritative = [tap(b'R', 1, 600), tap(b'T', 2, 620)];
        assert!(
            !answered_by_prediction(&authoritative, 100, 650),
            "a keystroke the engine answered must not be counted as a speculated one"
        );

        let chrome_only = [tap(b'T', 1, 120), tap(b'R', 1, 600), tap(b'T', 2, 620)];
        assert!(
            !answered_by_prediction(&chrome_only, 100, 650),
            "an unannounced early write is the chrome-paint case, not a prediction"
        );
    }

    /// A sample whose window closed before any redraw arrived is bounded by
    /// its own observation, so a prediction inside it still counts and a
    /// later frame outside it cannot.
    #[test]
    fn attribution_without_a_redraw_in_the_window_is_bounded_by_the_observation() {
        let inside = [tap(b'D', 1, 110), tap(b'T', 2, 120)];
        assert!(answered_by_prediction(&inside, 100, 150));

        let after = [tap(b'D', 1, 200), tap(b'T', 2, 210)];
        assert!(
            !answered_by_prediction(&after, 100, 150),
            "a write later than the glyph the sample saw cannot be the write that made it"
        );
    }

    /// Records reach the harness through one pipe several threads write to,
    /// so arrival order is not stamp order; the pairing has to read the
    /// stamps or an out-of-order delivery turns a predicted paint into an
    /// unexplained one.
    #[test]
    fn the_split_pairs_by_stamp_rather_than_by_arrival() {
        let records = [tap(b'T', 9, 120), tap(b'D', 1, 110), tap(b'R', 1, 180)];
        assert_eq!(
            classify_paints_before_redraw(&records, 100, 180),
            PaintSplit {
                speculated: 1,
                agent: 0,
                live: 0,
                unexplained: 0
            }
        );
    }

    #[test]
    fn verify_no_drops_accepts_contiguous_and_interleaved_tag_streams() {
        // W and R share the engine counter; T counts independently
        let records = [
            TapRecord {
                tag: b'W',
                seq: 0,
                nanos: 1,
                batch: None,
            },
            TapRecord {
                tag: b'R',
                seq: 1,
                nanos: 2,
                batch: None,
            },
            TapRecord {
                tag: b'T',
                seq: 0,
                nanos: 3,
                batch: None,
            },
            TapRecord {
                tag: b'W',
                seq: 2,
                nanos: 4,
                batch: None,
            },
            TapRecord {
                tag: b'T',
                seq: 1,
                nanos: 5,
                batch: None,
            },
        ];
        assert!(verify_no_drops(&records).is_ok());
    }

    #[test]
    fn verify_no_drops_names_a_hole_in_a_stream() {
        let records = [
            TapRecord {
                tag: b'W',
                seq: 0,
                nanos: 1,
                batch: None,
            },
            TapRecord {
                tag: b'W',
                seq: 2,
                nanos: 2,
                batch: None,
            },
        ];
        let err = verify_no_drops(&records).unwrap_err();
        assert!(err.to_string().contains("between seq 0 and 2"), "{err}");
    }

    #[test]
    fn tag_chain_matches_tags_in_timestamp_order() {
        let records = [
            TapRecord {
                tag: b'U',
                seq: 0,
                nanos: 50,
                batch: None,
            },
            TapRecord {
                tag: b'K',
                seq: 1,
                nanos: 20,
                batch: None,
            },
            TapRecord {
                tag: b'S',
                seq: 2,
                nanos: 70,
                batch: None,
            },
        ];
        let chain = tag_chain(&records, b"KUS", 10).unwrap();
        assert_eq!(
            chain.iter().map(|r| r.nanos).collect::<Vec<_>>(),
            vec![20, 50, 70]
        );
    }

    #[test]
    fn tag_chain_rejects_a_window_missing_a_tag() {
        let records = [TapRecord {
            tag: b'K',
            seq: 0,
            nanos: 20,
            batch: None,
        }];
        assert!(tag_chain(&records, b"KU", 10).is_none());
    }

    #[test]
    fn tag_chain_ignores_records_before_the_window_start() {
        let records = [
            TapRecord {
                tag: b'K',
                seq: 0,
                nanos: 5,
                batch: None,
            },
            TapRecord {
                tag: b'K',
                seq: 1,
                nanos: 30,
                batch: None,
            },
        ];
        let chain = tag_chain(&records, b"K", 10).unwrap();
        assert_eq!(chain[0].nanos, 30);
    }

    /// Builds tap records from `(tag, nanos)` pairs; sequence numbers are
    /// irrelevant to chain walking and are left contiguous.
    fn records(pairs: &[(u8, i64)]) -> Vec<TapRecord> {
        pairs
            .iter()
            .enumerate()
            .map(|(seq, (tag, nanos))| TapRecord {
                tag: *tag,
                seq: seq as u64,
                nanos: *nanos,
                batch: None,
            })
            .collect()
    }

    /// One clean echo round trip: both loop wakes present, in order.
    fn clean_round_trip() -> Vec<TapRecord> {
        records(&[
            (b'K', 10),
            (b'U', 20),
            (b'S', 30),
            (b'W', 40),
            (b'R', 50),
            (b'U', 60),
            (b'B', 70),
            (b'P', 71),
            (b'G', 72),
            (b'C', 74),
            (b'F', 80),
            (b'T', 90),
        ])
    }

    #[test]
    fn the_echo_chain_binds_each_loop_wake_to_its_own_side() {
        let chain = tag_chain(&clean_round_trip(), ECHO_CHAIN, 0).unwrap();
        assert_eq!(
            chain.iter().map(|r| r.nanos).collect::<Vec<_>>(),
            vec![10, 20, 30, 40, 50, 60, 70, 71, 72, 74, 80, 90]
        );
        assert_eq!(chain[1].nanos, 20, "input-side wake");
        assert_eq!(chain[5].nanos, 60, "output-side wake");
    }

    #[test]
    fn a_lost_input_wake_breaks_the_chain_instead_of_stealing_the_output_wake() {
        // without this, the output-side wake at 60 would fill the
        // input-side slot and the sample's stages would be silently
        // mispaired rather than dropped
        let mut window = clean_round_trip();
        window.retain(|r| !(r.tag == b'U' && r.nanos == 20));
        assert!(tag_chain(&window, ECHO_CHAIN, 0).is_none());
    }

    #[test]
    fn the_output_wake_is_bounded_below_by_the_redraw_it_follows() {
        // a previous sample's paint landing inside this sample's window
        // must not pull B/F/T ahead of the redraw that caused them
        let mut window = clean_round_trip();
        window.extend(records(&[
            (b'B', 40),
            (b'P', 41),
            (b'G', 42),
            (b'C', 43),
            (b'F', 44),
            (b'T', 46),
        ]));
        let chain = tag_chain(&window, ECHO_CHAIN, 0).unwrap();
        assert_eq!(chain[4].nanos, 50, "redraw parsed");
        assert_eq!(
            chain[6].nanos, 70,
            "draw start after the redraw, not before"
        );
    }

    #[test]
    fn a_second_redraw_round_does_not_extend_the_first_ones_stages() {
        let mut window = clean_round_trip();
        window.extend(records(&[
            (b'R', 100),
            (b'U', 110),
            (b'B', 120),
            (b'P', 121),
            (b'G', 122),
            (b'C', 124),
            (b'F', 130),
            (b'T', 140),
        ]));
        let chain = tag_chain(&window, ECHO_CHAIN, 0).unwrap();
        assert_eq!(
            chain[ECHO_CHAIN.len() - 1].nanos,
            90,
            "the first paint closes the chain"
        );
    }

    /// The tags a chain outcome saw more than once, in table order.
    fn repeated(outcome: &ChainOutcome) -> Vec<char> {
        SINGLE_ROUND_TAGS
            .iter()
            .zip(outcome.repeated_round_tags)
            .filter(|(_, flagged)| *flagged)
            .map(|(tag, _)| *tag as char)
            .collect()
    }

    #[test]
    fn a_spurious_redraw_round_ahead_of_the_real_one_is_flagged_not_reported_clean() {
        // the whole reason the multiplicity counters exist: this window
        // resolves, both wake brackets read clean, and every stage between
        // the RPC write and the terminal write silently describes a round
        // the keystroke did not cause
        let mut window = clean_round_trip();
        window.extend(records(&[
            (b'R', 42),
            (b'U', 43),
            (b'B', 44),
            (b'P', 45),
            (b'G', 46),
            (b'C', 47),
            (b'F', 48),
            (b'T', 49),
        ]));
        let mut pools: Vec<Vec<f64>> = vec![Vec::new(); ECHO_LABELS.len()];
        let outcome = accumulate_chain(&window, 0, 100, &mut pools);
        assert!(outcome.resolved, "the chain still resolves");
        assert!(
            !outcome.ambiguous_input_wakes,
            "both wake counters read clean"
        );
        assert!(!outcome.ambiguous_output_wakes);
        assert_eq!(
            repeated(&outcome),
            vec!['R', 'B', 'P', 'G', 'C', 'F', 'T'],
            "every tag the spurious round duplicated is named"
        );
        // and the damage it does, pinned so the counter stays tied to the
        // failure it exists to catch rather than to its own shape
        assert!(
            (pools[4][0] - 0.002).abs() < 1e-9,
            "rpc-written->redraw-parsed collapsed onto the spurious round"
        );
        assert!(
            (pools[ECHO_LABELS.len() - 1][0] - 0.051).abs() < 1e-9,
            "and the collapsed time parked in the closing stage"
        );
    }

    #[test]
    fn a_trailing_redraw_round_is_flagged_even_though_the_stages_are_intact() {
        // a second round after the chain closes leaves every stage correct
        // but still means the window held two paints, so the counter fires
        // here too: it reports multiplicity, it does not judge harm
        let mut window = clean_round_trip();
        window.extend(records(&[
            (b'R', 100),
            (b'U', 110),
            (b'B', 120),
            (b'P', 121),
            (b'G', 122),
            (b'C', 124),
            (b'F', 130),
            (b'T', 140),
        ]));
        let mut pools: Vec<Vec<f64>> = vec![Vec::new(); ECHO_LABELS.len()];
        let outcome = accumulate_chain(&window, 0, 150, &mut pools);
        assert!(outcome.resolved);
        assert_eq!(repeated(&outcome), vec!['R', 'B', 'P', 'G', 'C', 'F', 'T']);
        assert!((pools[4][0] - 0.010).abs() < 1e-9, "stages unharmed");
    }

    #[test]
    fn every_single_round_tag_is_a_chain_tag_and_no_wake_is_one() {
        for tag in SINGLE_ROUND_TAGS {
            assert!(
                ECHO_CHAIN.contains(&tag),
                "{} is counted for multiplicity but the chain never walks it",
                tag as char
            );
        }
        assert!(
            !SINGLE_ROUND_TAGS.contains(&b'U'),
            "the loop wake appears twice by design and is bracket-guarded instead"
        );
        for tag in ECHO_CHAIN {
            assert!(
                *tag == b'U' || SINGLE_ROUND_TAGS.contains(tag),
                "chain tag {} has no multiplicity guard of either kind",
                *tag as char
            );
        }
    }

    #[test]
    fn a_resolved_chain_fills_every_stage_and_closes_on_the_observation() {
        let mut pools: Vec<Vec<f64>> = vec![Vec::new(); ECHO_LABELS.len()];
        let outcome = accumulate_chain(&clean_round_trip(), 0, 100, &mut pools);
        assert!(outcome.resolved);
        assert!(!outcome.ambiguous_input_wakes);
        assert!(!outcome.ambiguous_output_wakes);
        assert!(
            !outcome.repeated_round_tags.contains(&true),
            "a single clean round trip repeats no tag"
        );
        let p50s: Vec<f64> = pools.iter().map(|p| p[0]).collect();
        assert_eq!(p50s.len(), ECHO_LABELS.len());
        // every stage is 10ns wide except the closing one, which runs from
        // the last tap to the harness's observation at 100
        assert_eq!(p50s[0], 0.010);
        assert_eq!(p50s[ECHO_LABELS.len() - 1], 0.010);
        let total: f64 = p50s.iter().sum();
        assert!((total - 0.100).abs() < 1e-9, "stages must tile the window");
    }

    #[test]
    fn an_unresolved_chain_contributes_to_no_stage() {
        let mut window = clean_round_trip();
        window.retain(|r| r.tag != b'F');
        let mut pools: Vec<Vec<f64>> = vec![Vec::new(); ECHO_LABELS.len()];
        let outcome = accumulate_chain(&window, 0, 100, &mut pools);
        assert!(!outcome.resolved);
        assert!(
            pools.iter().all(Vec::is_empty),
            "a broken chain must leave every pool untouched, not partially filled"
        );
    }

    #[test]
    fn an_extra_wake_inside_a_bracket_is_counted_not_hidden() {
        let mut window = clean_round_trip();
        window.extend(records(&[(b'U', 25), (b'U', 65)]));
        let mut pools: Vec<Vec<f64>> = vec![Vec::new(); ECHO_LABELS.len()];
        let outcome = accumulate_chain(&window, 0, 100, &mut pools);
        assert!(outcome.resolved);
        assert!(outcome.ambiguous_input_wakes);
        assert!(outcome.ambiguous_output_wakes);
        // the split moved but the bracket totals did not: the stages still
        // tile the window
        let total: f64 = pools.iter().map(|p| p[0]).sum();
        assert!((total - 0.100).abs() < 1e-9);
    }

    #[test]
    fn every_chain_tag_has_its_own_stage_label() {
        assert_eq!(ECHO_LABELS.len(), ECHO_CHAIN.len() + 1);
        assert_eq!(ECHO_CHAIN[INPUT_WAKE_BRACKET_END], b'S');
        assert_eq!(ECHO_CHAIN[OUTPUT_WAKE_BRACKET_START], b'R');
        assert_eq!(ECHO_CHAIN[OUTPUT_WAKE_BRACKET_END], b'B');
    }

    #[test]
    fn every_chain_tag_is_one_a_drop_check_covers() {
        // a tag no origin stream claims is worse than undetectable: it
        // still consumes its crate's sequence numbers, so the drop check
        // reads the numbers it skipped as a pipe overflow and fails every
        // run. Observed when the key-read tag was added to the chain
        // before this table -- "view-tui tap records dropped between seq
        // 48 and 50" on a run that dropped nothing
        for tag in ECHO_CHAIN.iter().chain(INPUT_CHAIN) {
            assert!(
                TAG_ORIGINS.iter().any(|(_, tags)| tags.contains(tag)),
                "chain tag {} belongs to no checked origin stream",
                *tag as char
            );
        }
    }

    #[test]
    fn the_input_chain_has_one_label_per_interval_it_resolves() {
        assert_eq!(INPUT_LABELS.len(), INPUT_CHAIN.len() + 1);
    }

    /// A directory inside the workspace's own build tree for tests that
    /// need a real filesystem object. Never `std::env::temp_dir()`: these
    /// names are predictable, and a checkout's build tree is the one
    /// directory the test already owns.
    fn scratch_root() -> std::path::PathBuf {
        let root = crates_dir()
            .parent()
            .expect("crates/ sits under the workspace root")
            .join("target")
            .join("view-bench-scratch");
        std::fs::create_dir_all(&root).expect("failed to create the scratch root");
        root
    }

    #[test]
    fn an_undelivered_characterization_is_refused_rather_than_reported() {
        // a write the FIFO refuses fails immediately with EAGAIN and costs
        // nothing, so its sample describes an operation the tap sites never
        // perform. The shortfall is handed in: whether an unpaced writer
        // outruns the reader is the host's scheduling, and a test that
        // waits for it to happen fails on a host where it does not
        let dist = Distribution::from_samples(&[0.5, 0.5, 0.5], 0).expect("three samples");
        let err = require_full_delivery(dist, 99_999, 100_000)
            .expect_err("a lossy characterization must not report a percentile");
        assert!(
            matches!(err, BenchError::Desync { .. }),
            "a lossy characterization is a harness fault, not a latency reading: {err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains("the reader received"),
            "the refusal must name the delivery shortfall, got: {message}"
        );
    }

    #[test]
    fn a_pace_too_fast_for_the_host_is_escalated_until_every_write_lands() {
        // a zero pace is the one most likely to lose writes: the adaptive
        // caller must reach full delivery rather than refuse, and must
        // report the pace it settled on, so a host needing an unusual pace
        // shows up in the row's output
        let path = scratch_root().join(format!("adaptive-{}.fifo", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pipe = TapPipe::create(&path).expect("tap pipe");
        let (dist, pace) = characterize_overhead_adaptive(&pipe, 2_000, Duration::ZERO)
            .expect("doubling the pace must reach full delivery");
        assert_eq!(dist.len(), 2_000 - 2_000 / 10);
        assert!(
            pace > Duration::ZERO,
            "the escalated pace must be reported, got {pace:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// One characterization pass against a reader that drops records below
    /// a chosen spacing, so the ladder's ceiling is what the assertion
    /// reads rather than the spacing the host running this suite needs.
    fn lossy_below(
        threshold: Duration,
        iterations: usize,
    ) -> impl FnMut(Duration) -> Result<(Distribution, usize), BenchError> {
        move |pace| {
            // the shape a shared macOS runner produced: 1990 of 2000
            // records at 16us apart, full delivery only once wider
            let delivered = if pace >= threshold { iterations } else { 1_990 };
            Ok((
                Distribution::from_samples(&vec![1.0; iterations], iterations / 10)?,
                delivered,
            ))
        }
    }

    #[test]
    fn the_pace_ladder_escalates_to_whatever_spacing_the_reader_needs() {
        let threshold = Duration::from_micros(120);
        let (dist, pace) =
            escalate_to_full_delivery(2_000, Duration::ZERO, lossy_below(threshold, 2_000))
                .expect("the ladder must reach the spacing the reader needs");
        assert_eq!(dist.len(), 2_000 - 2_000 / 10);
        assert!(
            pace >= threshold,
            "the ladder stopped short of the spacing full delivery needed: {pace:?}"
        );
    }

    #[test]
    fn a_reader_still_lossy_at_the_cap_is_refused_naming_the_pace_and_the_cap() {
        let err = escalate_to_full_delivery(
            2_000,
            Duration::ZERO,
            lossy_below(OVERHEAD_PACE_CAP * 2, 2_000),
        )
        .expect_err("a reader lossy at the cap must not report a percentile");
        let message = err.to_string();
        for needle in [
            "best 1990 of 2000".to_string(),
            format!("escalating to {OVERHEAD_PACE_CAP:?}"),
            format!("{OVERHEAD_PACE_CAP:?} cap"),
        ] {
            assert!(
                message.contains(&needle),
                "the refusal must name {needle}, got: {message}"
            );
        }
    }

    #[test]
    fn the_default_pace_either_delivers_in_full_or_refuses_by_name() {
        // The unescalated constant, whose whole point is that it is only a
        // starting guess: `characterize_overhead_adaptive` documents it as a
        // dev-linux calibration that macOS misses by roughly one write in a
        // thousand, and every production caller reaches the pace through
        // that escalation rather than trusting this value. So "the default
        // pace always delivers" is a claim about the host, not about the
        // harness, and asserting it fails whenever the reader thread loses a
        // scheduling slice to the rest of a parallel suite.
        //
        // What holds on every host is the guard itself: a run at this pace
        // either delivered every write, in which case the distribution has
        // its full shape, or it is refused by name. What it must never do is
        // hand back a percentile measured through a lossy pipe, since a
        // dropped write costs nothing and would understate the very
        // instrumentation the rows measure through. Full delivery at a pace
        // the host can actually sustain is
        // `a_pace_too_fast_for_the_host_is_escalated_until_every_write_lands`.
        let path = scratch_root().join(format!("paced-{}.fifo", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pipe = TapPipe::create(&path).expect("tap pipe");
        match characterize_overhead(&pipe, 2_000, OVERHEAD_PACE) {
            Ok(dist) => assert_eq!(dist.len(), 2_000 - 2_000 / 10),
            Err(err) => {
                assert!(
                    matches!(err, BenchError::Desync { .. }),
                    "a lossy characterization is a harness fault, not a latency reading: {err:?}"
                );
                assert!(
                    err.to_string().contains("the reader received"),
                    "the refusal must name the delivery shortfall, got: {err}"
                );
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    /// The workspace's `crates/` directory, reached from this crate's own
    /// manifest so the walk below does not depend on the cwd a test runner
    /// happens to choose.
    fn crates_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("view-bench sits under crates/")
            .to_path_buf()
    }

    /// Every `.rs` file under `crates/*/src`, excluding this crate: the
    /// harness is the tap's consumer and names the tags freely, while the
    /// measured crates are the ones a stray call site would cost.
    fn measured_sources() -> Vec<std::path::PathBuf> {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        let Ok(crates) = std::fs::read_dir(crates_dir()) else {
            return out;
        };
        for entry in crates.flatten() {
            if entry.file_name() == "view-bench" {
                continue;
            }
            walk(&entry.path().join("src"), &mut out);
        }
        out
    }

    /// The attribute that keeps a line out of a default build. The `unix`
    /// half is not decoration: the tap channel is a `/dev/fd` reopen of a
    /// harness pipe, so a tap site reachable on Windows is a site that
    /// cannot compile there.
    const TAPS_CFG: &str = "#[cfg(all(unix, feature = \"bench-taps\"))]";

    /// Indentation of `line` in spaces.
    fn indent_of(line: &str) -> usize {
        line.len() - line.trim_start().len()
    }

    /// Index of the nearest code line above `index`, skipping blanks and
    /// comment-only lines so a doc comment between an attribute and the
    /// item it guards does not read as an unguarded item.
    fn code_line_above(lines: &[&str], index: usize) -> Option<usize> {
        lines[..index].iter().enumerate().rev().find_map(|(i, l)| {
            let t = l.trim();
            (!t.is_empty() && !t.starts_with("//")).then_some(i)
        })
    }

    /// Whether the item at `index` carries the taps attribute directly.
    fn attributed(lines: &[&str], index: usize) -> bool {
        code_line_above(lines, index).is_some_and(|i| lines[i].trim() == TAPS_CFG)
    }

    /// Whether line `index` is compiled out of a default build: either it
    /// carries the attribute itself, or some block enclosing it does.
    fn cfg_gated(lines: &[&str], index: usize) -> bool {
        let mut at = index;
        loop {
            if attributed(lines, at) {
                return true;
            }
            let depth = indent_of(lines[at]);
            let Some(outer) = lines[..at]
                .iter()
                .enumerate()
                .rev()
                .find(|(_, l)| !l.trim().is_empty() && indent_of(l) < depth)
                .map(|(i, _)| i)
            else {
                return false;
            };
            at = outer;
        }
    }

    #[test]
    fn no_tap_reaches_a_default_build() {
        // Each tap module is itself attributed with TAPS_CFG, so an
        // unguarded call site fails to compile rather than quietly adding
        // cost to the measured path. That moat is the strongest one
        // available, but nothing in the tree re-checks the two facts it
        // rests on: that the modules stay gated, and that the feature stays
        // out of every default set. Both are checked here, together with
        // the call sites themselves, so the measured build's freedom from
        // tap work survives whoever edits next.
        let mut unguarded = Vec::new();
        let mut ungated_modules = Vec::new();
        let mut call_sites = 0;
        let mut modules = 0;
        for path in measured_sources() {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            for index in 0..lines.len() {
                let trimmed = lines[index].trim();
                if trimmed.ends_with("mod tap;") {
                    modules += 1;
                    if !attributed(&lines, index) {
                        ungated_modules.push(format!("{}: {trimmed}", path.display()));
                    }
                }
                if !trimmed.contains("tap::tap(") {
                    continue;
                }
                call_sites += 1;
                if !cfg_gated(&lines, index) {
                    unguarded.push(format!("{}: {trimmed}", path.display()));
                }
            }
        }
        assert!(
            call_sites > 0 && modules > 0,
            "found {call_sites} call sites and {modules} tap modules; the walk is looking in the \
             wrong place"
        );
        assert!(
            unguarded.is_empty(),
            "tap call sites reachable from a default build:\n{}",
            unguarded.join("\n")
        );
        assert!(
            ungated_modules.is_empty(),
            "tap modules that a default build would compile (the compiler stops being the moat \
             the moment one of these is ungated):\n{}",
            ungated_modules.join("\n")
        );

        let mut enabled_by_default = Vec::new();
        let crates = std::fs::read_dir(crates_dir()).expect("crates/ is readable");
        for entry in crates.flatten() {
            let manifest = entry.path().join("Cargo.toml");
            let Ok(text) = std::fs::read_to_string(&manifest) else {
                continue;
            };
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("default") && trimmed.contains("bench-taps") {
                    enabled_by_default.push(format!("{}: {trimmed}", manifest.display()));
                }
            }
        }
        assert!(
            enabled_by_default.is_empty(),
            "bench-taps is reachable from a default feature set:\n{}",
            enabled_by_default.join("\n")
        );
    }

    #[test]
    fn every_tag_the_measured_crates_declare_is_registered_to_its_origin() {
        // a tag absent from TAG_ORIGINS still burns its crate's sequence
        // numbers, so verify_no_drops reads the skipped numbers as a pipe
        // overflow and every run fails -- even runs whose chain never
        // walks the new tag. Registration is not bookkeeping, it is what
        // keeps the drop check honest, so the declarations are the source
        // of truth and this test reads them rather than trusting the table
        let mut unregistered = Vec::new();
        let mut found = 0;
        for path in measured_sources() {
            let Some(origin) = TAG_ORIGINS
                .iter()
                .find(|(name, _)| path.components().any(|c| c.as_os_str() == *name))
            else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines() {
                let trimmed = line.trim();
                if !trimmed.starts_with("pub const TAG_") {
                    continue;
                }
                let Some(tag) = trimmed
                    .split_once("= b'")
                    .and_then(|(_, rest)| rest.as_bytes().first().copied())
                else {
                    continue;
                };
                found += 1;
                if !origin.1.contains(&tag) {
                    unregistered.push(format!("{}: {trimmed}", path.display()));
                }
            }
        }
        assert!(
            found
                >= TAG_ORIGINS
                    .iter()
                    .map(|(_, tags)| tags.len())
                    .sum::<usize>(),
            "found {found} tag declarations for a table naming more; the walk is looking in the \
             wrong place"
        );
        assert!(
            unregistered.is_empty(),
            "tap tags declared but missing from TAG_ORIGINS (every run through them will report a \
             phantom pipe overflow):\n{}",
            unregistered.join("\n")
        );
    }
}
