//! Scenario drivers: each module drives real editor processes through one
//! measurement scenario and returns raw per-sample data plus the
//! aggregated statistics the gate consumes. Drivers receive fully
//! resolved [`crate::session::SpawnSpec`]s; which fixture/environment
//! those represent is the caller's concern.

// The AI rows' preamble drives view's own agent panel through the pty and
// watches a stub agent stream into it; both rows it serves are taps rows,
// so it goes where the tap channel does.
#[cfg(unix)]
pub mod ai_session;
pub mod clock;
pub mod echo;
// The control arm reaches its headless server over a unix socket path; the
// named-pipe equivalent is untested here, so the row loud-skips off unix
// rather than recording a number nobody has validated.
#[cfg(unix)]
pub mod echo_control;
// Paired against bare nvim like `echo`, but attributed through the tap
// channel: the announcements that say which write a sample watched appear
// are a unix-only mechanism (see taps.rs), so the row and the scenario go
// where that channel does.
#[cfg(unix)]
pub mod echo_speculated;
// The RTT-injection variant of the row above: same tap channel, so it is
// gated the same way, plus the delay-relay/stub-ssh arming machinery
// `remote_memory` already gates unix-only.
#[cfg(unix)]
pub mod echo_speculated_rtt;
pub mod first_paint;
#[cfg(unix)]
pub mod fleet;
pub mod flood;
#[cfg(unix)]
pub mod live_tile;
pub mod memory;
pub mod picker;
// Detachable sessions run on unix alone; view refuses one on Windows.
#[cfg(unix)]
pub mod reattach;
// The stub-arming trick this row needs (a symlink so PATH resolves `ssh`
// to the committed stand-in client) is a unix mechanism, matching how
// `view_oracle::remote` itself gates its own stub coverage.
#[cfg(unix)]
pub mod remote_memory;
pub mod scroll;
pub mod startup;
pub mod supervision;
// The tap channel is FIFO + raw-CLOCK_MONOTONIC based (see taps.rs); neither
// exists on Windows, so the module and the rows built on it are unix-only and
// the driver loud-skips them off-unix, the same way the memory row skips where
// its metric is undefined.
#[cfg(unix)]
pub mod taps;

use std::time::Duration;

/// Sampling protocol knobs shared by the paired latency scenarios.
#[derive(Debug, Clone, Copy)]
pub struct Protocol {
    /// Measured samples per side per trial.
    pub samples: usize,
    /// Warmup samples per side per trial, excluded from every statistic.
    pub warmup: usize,
    /// Samples taken from one side before switching to the other.
    /// Per-sample alternation (block = 1) couples ambient noise bursts
    /// into both sides' tail percentiles equally, which is what keeps
    /// the gated ratio stable across host-load regimes; larger blocks
    /// let a burst shorter than one block inflate a single side.
    pub block: usize,
    /// Full interleaved trials per invocation; the gated statistic is the
    /// median across trials.
    pub trials: usize,
    /// Bound on one sample's wait before the run is declared desynced.
    pub sample_timeout: Duration,
    /// Gap between samples so one response's tail cannot bleed into the
    /// next sample's measurement.
    pub inter_sample: Duration,
}

impl Default for Protocol {
    fn default() -> Self {
        Self {
            samples: 1000,
            warmup: 100,
            block: 1,
            trials: 3,
            sample_timeout: Duration::from_secs(5),
            inter_sample: Duration::from_millis(10),
        }
    }
}
