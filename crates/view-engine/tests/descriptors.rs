//! What a dropped engine leaves open in this process: descriptors on unix,
//! handles on Windows. A test binary of its own, since every other test
//! spawning beside it would move the count.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};
use view_engine::process::{Engine, EngineConfig};
use view_engine::HEARTBEAT_PROBE_INTERVAL;

#[cfg(unix)]
const OPEN: &str = "descriptors";
#[cfg(windows)]
const OPEN: &str = "handles";

#[cfg(unix)]
fn open_descriptors() -> usize {
    std::fs::read_dir("/dev/fd").unwrap().count()
}

#[cfg(windows)]
fn open_descriptors() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0_u32;
    // SAFETY: the pseudo-handle of this process needs no closing, and
    // `count` outlives the call that writes it.
    #[allow(unsafe_code)]
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
    count as usize
}

/// The heartbeat prober keeps an engine's connection until its next tick,
/// so the count is read again until two probe intervals have passed. The
/// first spawn opens what the process keeps for every later one (on macOS,
/// the pipe the watcher tying children to this process reads), so the count
/// is taken once that spawn has ended.
#[test]
fn a_dropped_engine_leaves_no_descriptor_open() {
    drop(Engine::spawn(EngineConfig::isolated()).unwrap());
    std::thread::sleep(view_test_support::host_deadline(
        HEARTBEAT_PROBE_INTERVAL + Duration::from_millis(500),
    ));
    let before = open_descriptors();
    for _ in 0..10 {
        drop(Engine::spawn(EngineConfig::isolated()).unwrap());
    }
    let deadline = Instant::now() + view_test_support::host_deadline(HEARTBEAT_PROBE_INTERVAL * 2);
    while open_descriptors() > before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        open_descriptors(),
        before,
        "ten dropped engines left {OPEN} open"
    );
}
