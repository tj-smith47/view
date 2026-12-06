//! This host's load on Windows, which publishes no load average: the share
//! of their time its processors spent busy between two readings, times
//! their count.
//!
//! That is the scale a unix load average reads on while nothing waits for a
//! processor. It stops at the processor count, where a load average goes on
//! to count what is queued.

/// Processor time since the host started, summed over its processors, in
/// the units the host counts it in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuTimes {
    /// Time spent idle.
    pub(crate) idle: u64,
    /// All time, idle included.
    pub(crate) total: u64,
}

/// The load `cpus` processors carried between two readings, or `None` when
/// no processor time passed between them.
#[must_use]
pub(crate) fn busy_load(earlier: CpuTimes, later: CpuTimes, cpus: u32) -> Option<f64> {
    let total = later.total.checked_sub(earlier.total).filter(|t| *t > 0)?;
    let idle = later.idle.saturating_sub(earlier.idle).min(total);
    let busy = (total - idle) as f64 / total as f64;
    Some(busy * f64::from(cpus))
}

#[cfg(windows)]
pub(crate) use windows::host_load;

#[cfg(windows)]
pub(crate) mod windows {
    use super::{busy_load, CpuTimes};
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};

    /// The shortest span a reading is taken over. The host adds to its
    /// counters once per clock tick, so a shorter span holds too few ticks
    /// to tell a busy processor from an idle one.
    pub(crate) const WINDOW: Duration = Duration::from_millis(100);

    /// The last reading this process took.
    struct Reading {
        at: Instant,
        times: CpuTimes,
        load: f64,
    }

    static LAST: Mutex<Option<Reading>> = Mutex::new(None);

    /// The load since this process last read it. A reading asked for within
    /// [`WINDOW`] of the last one answers with that one, and the first
    /// reading of a process waits one [`WINDOW`] out to have a span to read
    /// over.
    pub(crate) fn host_load() -> Option<f64> {
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let earlier = match last.as_ref() {
            Some(reading) if reading.at.elapsed() < WINDOW => return Some(reading.load),
            Some(reading) => reading.times,
            None => {
                let first = system_times()?;
                // held across the wait: a second caller gets this reading
                // and no wait of its own
                std::thread::sleep(WINDOW);
                first
            }
        };
        let times = system_times()?;
        let cpus = std::thread::available_parallelism()
            .map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX));
        let load = busy_load(earlier, times, cpus)?;
        *last = Some(Reading {
            at: Instant::now(),
            times,
            load,
        });
        Some(load)
    }

    /// The host's processor time counters, or `None` where it refuses them.
    fn system_times() -> Option<CpuTimes> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetSystemTimes;

        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut idle, mut kernel, mut user) = (zero, zero, zero);
        // SAFETY: each pointer names a local that outlives the call
        #[allow(unsafe_code)]
        let read = unsafe { GetSystemTimes(&raw mut idle, &raw mut kernel, &raw mut user) };
        if read == 0 {
            return None;
        }
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        // the kernel counter includes the idle one
        Some(CpuTimes {
            idle: ticks(idle),
            total: ticks(kernel) + ticks(user),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{busy_load, CpuTimes};

    const START: CpuTimes = CpuTimes {
        idle: 1_000,
        total: 5_000,
    };

    fn after(idle: u64, total: u64) -> CpuTimes {
        CpuTimes {
            idle: START.idle + idle,
            total: START.total + total,
        }
    }

    /// The reading runs from nothing on idle processors to their count on
    /// busy ones, the range a load average covers before anything queues.
    #[test]
    fn the_busy_share_reads_on_the_scale_of_a_load_average() {
        assert_eq!(busy_load(START, after(800, 800), 4), Some(0.0));
        assert_eq!(busy_load(START, after(0, 800), 4), Some(4.0));
        assert_eq!(busy_load(START, after(400, 800), 4), Some(2.0));
        assert_eq!(busy_load(START, after(600, 800), 1), Some(0.25));
    }

    /// Two readings with no processor time between them say nothing, and an
    /// idle counter that ran ahead of the total reads as idle.
    #[test]
    fn a_span_with_no_time_in_it_gives_no_reading() {
        assert_eq!(busy_load(START, START, 4), None);
        assert_eq!(busy_load(after(0, 10), START, 4), None);
        assert_eq!(busy_load(START, after(900, 800), 4), Some(0.0));
    }
}
