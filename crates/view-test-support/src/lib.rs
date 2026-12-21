//! Fixtures shared across every crate whose tests need them: `ScratchDir`,
//! a panic-safe temp directory; `settle_mtime`, the sleep a second write
//! needs to land on an mtime the first one is distinguishable from;
//! `CountingAllocator`, for an allocation-count budget; [`HostBudget`],
//! the wall clock a test may give a live process without gating on what
//! else the host is doing; [`ScanGate`], the latch that holds a
//! background walker mid-walk so a cancellation test observes what the
//! walker does next instead of racing it; and [`WideTerm`], the
//! terminal model that draws a glyph class two columns wide so a painter's
//! output can be replayed on the terminal a user actually has. The
//! [`rust_source`] module reads a crate's own source text for the tests
//! that check the shape of the calls written in it.
//!
//! Before this crate existed, `view-native::config`, `view::native`, and
//! the `cli_live`/`supersede_live` integration tests each hand-rolled the
//! same `std::env::temp_dir().join(...)` + `create_dir_all` + trailing
//! `remove_dir_all` shape, with the cleanup call sitting *after* the
//! fallible assertions the fixture existed to drive -- so a failing
//! assertion, not just a failing fixture setup, left the directory behind
//! on disk. A single `Drop` impl runs on every exit path, panic included,
//! which a trailing statement never can.
//!
//! A dedicated leaf crate rather than a home in `view-core`: `view-core` is
//! pure by rule (no I/O, no filesystem -- see its own module doc), and
//! `view-native`'s tests and `view`'s tests are two different downstream
//! branches of `core ← surface ← {native, ai}` with no other common
//! dependency both can reach a shared helper through. This crate sits
//! outside that graph entirely -- nothing in it depends on `ScratchDir`,
//! and `ScratchDir` depends on nothing in it -- so pulling it in as a
//! `[dev-dependencies]` entry adds no edge to the direction
//! `scripts/audit-deps.sh` enforces.

#[cfg(unix)]
pub mod reap;
pub mod rust_source;
pub mod wide_term;

pub use wide_term::{widening_residue, WideTerm, Widening, WIDE_HALF};

/// Windows spellings that name a device, each written with backslashes. A
/// test refusing them also refuses each with every `\` replaced by `/`,
/// which names a device too. std matches the `UNC` of `\\?\UNC\`
/// case-sensitively, so `\\?\unc\` is a verbatim path that is no share.
pub const WINDOWS_DEVICE_PATHS: [&str; 16] = [
    r"\\.\pipe\x",
    r"\\.\PhysicalDrive0",
    r"\\?\GLOBALROOT\Device\HarddiskVolume1\f",
    r"\\.\C:\f",
    r"\\?\1:\x",
    r"\\?\C:x",
    r"\\?\UNC\.\pipe\x",
    r"\\?\UNC\?\GLOBALROOT\x",
    r"\\?\unc\host\share\f",
    r"C:\x\COM1",
    r"C:\x\LPT1.txt",
    "C:/x/aux",
    r"C:\x\CONIN$",
    r"C:\x\PRN",
    r"C:\x\NUL",
    r"C:\x\aux.d\f",
];

/// A workspace root on the Windows share `\\host\share`.
pub const WINDOWS_SHARE_ROOT: &str = r"\\host\share\proj";

/// Spellings of a file on the share [`WINDOWS_SHARE_ROOT`] is on: plain,
/// verbatim, forward-slash and in other ASCII case.
pub const WINDOWS_SHARE_PATHS: [&str; 4] = [
    r"\\host\share\f",
    r"\\?\UNC\host\share\f",
    "//host/share/f",
    r"\\HOST\Share\f",
];

/// Files on another share of the same server and on another server.
pub const WINDOWS_OTHER_SHARE_PATHS: [&str; 4] = [
    r"\\host\other\f",
    r"\\elsewhere\share\f",
    r"\\?\UNC\elsewhere\share\f",
    "//elsewhere/share/f",
];

/// Spellings of a file on a drive letter, accepted under any root, the last
/// three named like a reserved device name without being one.
pub const WINDOWS_DRIVE_PATHS: [&str; 6] = [
    r"C:\view\a.rs",
    "c:/view/a.rs",
    r"\\?\C:\view\a.rs",
    r"C:\x\console.rs",
    r"C:\x\COM10",
    r"C:\x\nul_check.rs",
];

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// A directory under the OS temp root, owned for the fixture's lifetime and
/// removed on every exit path via [`Drop`] -- including a panicking
/// assertion between construction and whatever cleanup a test used to do by
/// hand.
///
/// Derefs to [`Path`] so it drops into every call site that used to pass
/// `&PathBuf`/`&Path` (`&scratch` where a `&Path` parameter is expected)
/// without changing their signatures.
pub struct ScratchDir {
    path: PathBuf,
}

/// Counts [`ScratchDir::new`] calls in this process, so two fixtures
/// sharing a label never share a directory.
static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

impl ScratchDir {
    /// Creates a fresh, empty directory named `view-<label>-<pid>-<n>`
    /// under [`std::env::temp_dir`]. Anything already at that exact path is
    /// removed first, which after a normal run is nothing: only a killed
    /// process whose id the OS has since handed back can have left a
    /// directory there, and reaping it keeps an earlier crash's state from
    /// being read as this run's own.
    ///
    /// `label` says which fixture a directory on disk belongs to; the
    /// process id separates concurrent test binaries (`cargo test` runs
    /// multiple integration test binaries as separate processes) sharing
    /// the same temp root; `n` counts calls within this process, so two
    /// fixtures that happen to share a label are still two directories --
    /// without it, the second call's removal-first wipes the first's live
    /// contents, and `cargo test`'s thread pool makes that concurrent.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`std::io::Error`] if the directory cannot be
    /// created. This crate carries the workspace's panic-free lint set like
    /// every other lib crate -- there is no dev-only carve-out for it, test
    /// code included -- so the caller, not this constructor, decides how a
    /// setup failure surfaces (typically `.expect(...)` at the test's own
    /// `#[cfg(test)]` boundary, where that lint is already relaxed).
    pub fn new(label: &str) -> std::io::Result<Self> {
        Self::new_in(&std::env::temp_dir(), label)
    }

    /// [`new`](Self::new) under `parent`, for a fixture that has to sit on
    /// a particular drive or filesystem.
    ///
    /// # Errors
    ///
    /// The [`new`](Self::new) errors.
    pub fn new_in(parent: &Path, label: &str) -> std::io::Result<Self> {
        Self::new_at(parent.join(format!(
            "view-{label}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        )))
    }

    /// [`new`](Self::new) at a path the caller has already named, which is
    /// how this crate's own tests drive the removal-first without having to
    /// guess the counter a concurrent test may have moved.
    fn new_at(path: PathBuf) -> std::io::Result<Self> {
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// [`new`](Self::new), with the path resolved through
    /// [`std::fs::canonicalize`] and written the way a user and nvim write
    /// it.
    ///
    /// For a fixture whose path is compared against one some other party
    /// reports back: macOS puts `TMPDIR` under `/var`, which is a symlink
    /// to `/private/var`, so a filesystem watcher, a shell, or a child
    /// process answering with the resolved path answers with a string the
    /// unresolved fixture path never equals. On Windows the resolved path
    /// loses the `\\?\` prefix [`std::fs::canonicalize`] puts on it: nvim's
    /// `:cd` reads the `?` as a wildcard, and no name nvim gives a file
    /// carries the prefix.
    ///
    /// # Errors
    ///
    /// The [`new`](Self::new) errors, plus the [`std::io::Error`] from
    /// resolving a path that was just created.
    pub fn resolved(label: &str) -> std::io::Result<Self> {
        let mut dir = Self::new(label)?;
        dir.path = without_verbatim_prefix(std::fs::canonicalize(&dir.path)?);
        Ok(dir)
    }

    /// [`new`](Self::new) under `/tmp` on Unix, for a fixture that binds a
    /// socket in it or hands it to a child as a runtime directory.
    ///
    /// A socket path holds at most 104 bytes on macOS, and `TMPDIR` there
    /// spends about 50 of them before the fixture's own name, so a socket a
    /// few directories down a [`new`](Self::new) scratch cannot be bound.
    /// Off Unix there are no socket paths, and this is [`new`](Self::new).
    ///
    /// # Errors
    ///
    /// The [`new`](Self::new) errors.
    pub fn for_sockets(label: &str) -> std::io::Result<Self> {
        let name = format!(
            "vs-{label}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        );
        if cfg!(unix) {
            Self::new_at(Path::new("/tmp").join(name))
        } else {
            Self::new_at(std::env::temp_dir().join(name))
        }
    }

    /// The directory's path, for a call site that wants it explicitly
    /// rather than through `Deref`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// `path` without the `\\?\` or `\\?\UNC\` prefix Windows puts on a
/// resolved path, where what follows is a drive or a share and so names the
/// same file without it. A volume named by its GUID keeps the prefix. On
/// unix the path is its own spelling.
///
/// The same rule as `view_core::path::without_verbatim_prefix`, which this
/// crate cannot depend on; view-core's tests hold the two to one answer.
#[must_use]
pub fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::path::{Component, Prefix};
        let mut parts = path.components();
        let plain = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(drive) => {
                    Some(OsString::from(format!("{}:", char::from(drive))))
                }
                Prefix::VerbatimUNC(server, share) => {
                    let mut spelled = OsString::from(r"\\");
                    spelled.push(server);
                    spelled.push(r"\");
                    spelled.push(share);
                    Some(spelled)
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(plain) = plain {
            let mut stripped = PathBuf::from(plain);
            stripped.extend(parts);
            return stripped;
        }
    }
    path
}

impl Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for ScratchDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Sleeps long enough for the next write to land on a filesystem mtime
/// distinguishable from the last one.
///
/// Coarse filesystem mtime resolution can otherwise leave a fixture's own
/// write and the "external" write that follows it inside the same clock
/// tick, which nvim's own file-changed check cannot tell apart -- the same
/// reason `docs/checktime-wire-capture.md`'s capture method sleeps between
/// the two writes of every case needing two distinct disk mtimes.
pub fn settle_mtime() {
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

/// A [`GlobalAlloc`] that forwards every call unchanged to [`System`] while
/// counting the `alloc` calls made **on the calling thread**, for a test
/// that asserts an allocation-count budget on a hot path (a fresh
/// `Vec`/`String` per call where amortized growth was meant to hold is the
/// regression this exists to catch).
///
/// Per thread rather than per process, because a global allocator sees the
/// whole process and a budget test only ever means its own work. The test
/// harness is the other allocator on the line: libtest runs each test on a
/// thread of its own while the main thread keeps registering join handles,
/// pushing timeout entries and sending events, and on a busy two-core
/// runner that bookkeeping lands inside a test's measurement window. A
/// process-wide counter reports it as the test's own allocations, which is
/// a budget failing for a reason not present in the code it measures.
///
/// Only the counting logic lives here, not a `static` declaration: a
/// process has exactly one `#[global_allocator]`, and setting it applies to
/// the whole binary, so a consuming integration-test crate declares its own
/// `static ALLOCATOR: CountingAllocator = CountingAllocator::new();` rather
/// than this crate declaring one on every consumer's behalf -- most crates
/// pull this crate in only for [`ScratchDir`], and swapping their allocator
/// out from under them because one unrelated test file wanted a counter
/// would be silent, process-wide collateral.
pub struct CountingAllocator;

// A `const`-initialised `Cell<usize>` has no destructor, so nothing is
// registered with the thread's teardown list on first access and the first
// touch of this cell allocates nothing -- an allocator whose counter
// allocates would call itself, from inside its own `alloc`.
thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

impl CountingAllocator {
    /// A fresh counter. `const fn` because `#[global_allocator]` statics
    /// must be const-initialized.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Allocations made on the calling thread since its first allocation or
    /// its last [`Self::reset`]. Allocations on any other thread -- the test
    /// harness's own, a helper the test spawned -- are not in this number.
    ///
    /// Reads zero once the calling thread's locals are gone, which is the
    /// only honest answer for a thread whose count no longer exists.
    #[must_use]
    pub fn count(&self) -> usize {
        COUNT.try_with(Cell::get).unwrap_or(0)
    }

    /// Zeroes the calling thread's counter, so a test can isolate the
    /// allocations one operation makes from whatever ran earlier on it.
    pub fn reset(&self) {
        let _ = COUNT.try_with(|count| count.set(0));
    }
}

impl Default for CountingAllocator {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: every call forwards unchanged to `System`, itself a valid
// `GlobalAlloc`; the only added behavior is a thread-local counter
// increment around the forwarded `alloc` call, which changes nothing about
// what memory is returned or how it must be freed.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // an `Err` is a thread past its own teardown: its locals are gone,
        // and so is anything that could still read the count
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

/// The most [`HostBudget`] will widen a host's share by.
///
/// A bound that scales without limit stops being a bound: past this much
/// contention the run is measuring the neighbours, and the honest outcome
/// is a failure that says so rather than a pass that could not have gone
/// any other way.
pub const MAX_LOAD_FACTOR: f64 = 3.0;

/// The wall clock a test gives a live process, split into the part the
/// code's own constants own and the part the host owns.
///
/// A gated test that spawns nvim, drives a pty or waits on an RPC round
/// trip is timing two different things at once. One is the property under
/// test -- a probe deadline, a handshake bound, a settle sleep -- and it
/// costs the same on every machine. The other is a process spawn, a
/// scheduler and a page cache, and it costs whatever the host has left
/// over. A single hand-picked wall clock covering both fails on a loaded
/// host without saying anything about the code, which is a defect in the
/// gate rather than a finding about the code; splitting them lets the
/// host's half scale with the contention the run actually started under
/// while the code's half stays exactly where it was.
///
/// An idle host and a host whose load cannot be read both keep the
/// unscaled bound, so this only ever widens, never narrows, what a bound
/// asserted before it was derived this way.
pub struct HostBudget {
    fixed: Duration,
    host_share: Duration,
    load: Option<f64>,
    factor: f64,
    reading: Duration,
}

impl HostBudget {
    /// A budget whose constants cost `fixed` and whose host work is allowed
    /// `host_share` before scaling. The time spent reading the host's load
    /// is added to the whole bound, so a deadline stamped before the budget
    /// was built keeps all of it.
    #[must_use]
    pub fn new(fixed: Duration, host_share: Duration) -> Self {
        Self::reading_load_with(fixed, host_share, view_proc::host_load)
    }

    /// [`new`](Self::new) with the load read by `read`.
    fn reading_load_with(
        fixed: Duration,
        host_share: Duration,
        read: impl FnOnce() -> Option<f64>,
    ) -> Self {
        let began = std::time::Instant::now();
        let load = read();
        Self {
            fixed,
            host_share,
            load,
            factor: load.map_or(1.0, load_factor),
            reading: began.elapsed(),
        }
    }

    /// A budget that is all host work: a bound on an operation whose whole
    /// cost is the host answering, such as one live RPC round trip.
    #[must_use]
    pub fn host_only(host_share: Duration) -> Self {
        Self::new(Duration::ZERO, host_share)
    }

    /// The whole bound: the fixed part, the host's scaled share and the
    /// time spent reading the load.
    #[must_use]
    pub fn total(&self) -> Duration {
        self.fixed + self.host_share.mul_f64(self.factor) + self.reading
    }

    /// What the sequence's own constants cost.
    #[must_use]
    pub fn fixed(&self) -> Duration {
        self.fixed
    }

    /// What the host is allowed, after scaling.
    #[must_use]
    pub fn allowance(&self) -> Duration {
        self.host_share.mul_f64(self.factor)
    }

    /// The load this budget was built under, as [`view_proc::host_load`]
    /// reads it, or `None` on a host it cannot be read on.
    #[must_use]
    pub fn load(&self) -> Option<f64> {
        self.load
    }
}

impl std::fmt::Display for HostBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} = {:?} of the code's own constants + {:?} for the host + {:?} \
             spent reading its load",
            self.total(),
            self.fixed,
            self.allowance(),
            self.reading
        )?;
        match self.load {
            Some(load) => write!(
                f,
                " ({:?} x{:.2} at load {load:.2} over {} cpu(s))",
                self.host_share,
                self.factor,
                cpus()
            ),
            None => write!(
                f,
                " (this host's load could not be read, so the host's share \
                 keeps its unscaled {:?})",
                self.host_share
            ),
        }
    }
}

/// `base` widened for the load this host started the call under: the
/// one-liner for a bound with no fixed part of its own.
#[must_use]
pub fn host_deadline(base: Duration) -> Duration {
    HostBudget::host_only(base).total()
}

/// How long a test may make no progress at all before its own process ends
/// it, before [`watchdog`] scales it for the host's load.
///
/// Generous on purpose: this bounds a wedge, not a runtime. A test that has
/// not reached its own end in this long is not a slow test, it is one
/// blocked on something that will never arrive -- a read on a descriptor
/// whose bytes another parser already took, a lock nobody releases.
const WEDGE_BOUND: Duration = Duration::from_secs(20);

/// Disarms the watchdog that produced it when dropped. Bind it (`let
/// _watchdog = ...`) for the length of the test rather than discarding it.
pub struct Watchdog(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Ends the process, non-zero, if the test that armed this has not finished
/// within `WEDGE_BOUND` scaled by the load this run started under.
///
/// For the tests whose own failure mode is a block rather than a wrong
/// answer: a drain that never returns reports nothing at all, and the suite
/// stalls until whatever outer timeout is watching it, which is minutes of
/// nothing instead of one named failure.
///
/// It aborts rather than panics because a panic on this thread is not the
/// test's panic: the blocked thread stays blocked and the harness still
/// never finishes. Aborting is the only exit a wedged process can be given
/// from the outside, and it is what makes the wedge a reported failure.
#[must_use]
pub fn watchdog() -> Watchdog {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let armed = std::sync::Arc::clone(&done);
    let bound = host_deadline(WEDGE_BOUND);
    std::thread::spawn(move || {
        std::thread::sleep(bound);
        if !armed.load(Ordering::Relaxed) {
            eprintln!(
                "no progress in {bound:?}: a test that blocks reports \
                 nothing, so this ends the process instead"
            );
            std::process::abort();
        }
    });
    Watchdog(done)
}

/// Holds a background walker between two entries, so a cancellation test
/// can perform the act that must cancel it -- dropping the session that
/// owns the walk, replacing it, issuing a follow-up query -- while the walk
/// is provably still in flight, and then observe what the walker does next
/// instead of inferring it.
///
/// The walked function consults the gate ahead of every entry, immediately
/// before its own `cancel` check (`view_native::picker::sources`'s `pace`
/// parameter, `view_native::tree::fs`'s). Once released, a walker that
/// honours the flag ends its walk with no further consult, and one that
/// ignores it records every entry it goes on to take -- which is
/// [`steps_after_release`](ScanGate::steps_after_release), an exact count
/// rather than an inference from how much of a tree got walked.
///
/// What this exists to replace: a fixture "large enough that a cancel lands
/// mid-walk". That is a race against the walker, and the walker wins it on
/// a small, loaded host whose metadata cache still holds the tree the test
/// just wrote -- a 20,000-entry tree walked out on a loaded macOS host
/// inside the time a descheduled test thread took to flip a flag, so a
/// correct cancellation read as a missing one.
pub struct ScanGate {
    park_at: usize,
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    consults: usize,
    parked: bool,
    released: bool,
    steps_after_release: usize,
}

impl ScanGate {
    /// The gate and the hook to hand the walker, paired rather than derived
    /// from one another so a gate cannot be held without the walker also
    /// holding it. `park_at` is which consult parks the walker, counted
    /// from one: pick it past the entries the fixture needs walked for the
    /// scan to be meaningfully in flight, and leave entries behind it so a
    /// walker that ignored its cancel flag has something left to consult
    /// the gate about.
    #[must_use]
    pub fn new(park_at: usize) -> (Arc<Self>, Arc<dyn Fn() + Send + Sync>) {
        let gate = Arc::new(Self {
            park_at,
            state: Mutex::new(GateState::default()),
            changed: Condvar::new(),
        });
        let walker = Arc::clone(&gate);
        (gate, Arc::new(move || walker.consult()))
    }

    fn consult(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.released {
            state.steps_after_release += 1;
            return;
        }
        state.consults += 1;
        if state.consults < self.park_at {
            return;
        }
        state.parked = true;
        self.changed.notify_all();
        while !state.released {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Blocks until the walker is parked on the gate. Panics rather than
    /// returning if it never arrives: a walk that ran out of entries before
    /// reaching `park_at` proves nothing about cancellation, and a test
    /// that quietly proceeded from there would assert on an already
    /// finished walker.
    pub fn wait_until_parked(&self) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (_state, wait) = self
            .changed
            .wait_timeout_while(state, host_deadline(Duration::from_secs(10)), |state| {
                !state.parked
            })
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !wait.timed_out(),
            "the walk never reached the gate: it must consult the hook ahead \
             of every entry, and the fixture must hold more than {} of them",
            self.park_at
        );
    }

    /// Lets the parked walker run on. Every consult after this is counted.
    pub fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.released = true;
        self.changed.notify_all();
    }

    /// Entries the walker went on to take after the release -- zero for a
    /// walker that honoured the cancel flag it was held on.
    #[must_use]
    pub fn steps_after_release(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .steps_after_release
    }
}

/// What a load of `load`, as [`view_proc::host_load`] reads it, multiplies
/// the host's share by.
///
/// Contention, not raw runnable count: a load of four is idle on a
/// twelve-core host and a threefold overcommit on one core, and a bound has
/// to mean the same thing on both. Split out from the reading so the rule
/// can be asserted without a load to produce it.
#[must_use]
pub fn load_factor(load: f64) -> f64 {
    (1.0 + load / f64::from(cpus())).clamp(1.0, MAX_LOAD_FACTOR)
}

/// This host's logical cpu count, or one where it cannot be determined --
/// the conservative reading, since it makes any load look like full
/// contention rather than none.
#[must_use]
pub fn cpus() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX))
}

/// Every pid the kernel lists as a direct child of `pid`, across all of its
/// threads.
///
/// The `children` files are per-thread, not per-process: a fork is
/// attributed to the thread that made it, so the main thread's file alone
/// misses a child forked from any other thread -- which is where every
/// engine this workspace spawns is forked from, the parent-death signal
/// naming a thread rather than a process. A thread that exits between the
/// listing and the read is skipped rather than failing the walk.
///
/// Linux only: nothing else publishes this without a full process-table
/// walk, and a test that needs it says so with its own `cfg`.
#[cfg(target_os = "linux")]
#[must_use]
pub fn child_pids(pid: u32) -> Vec<u32> {
    let mut pids = Vec::new();
    for thread in std::fs::read_dir(format!("/proc/{pid}/task"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let Ok(contents) = std::fs::read_to_string(thread.path().join("children")) else {
            continue;
        };
        pids.extend(
            contents
                .split_whitespace()
                .filter_map(|e| e.parse::<u32>().ok()),
        );
    }
    pids
}

/// Whether the operating system still holds a process-table entry for `pid`.
///
/// The distinction a reaping assertion needs: a killed-and-reaped child
/// leaves no entry at all, while a killed-but-never-waited one lingers as a
/// zombie until something reaps it, so an entry still being there says
/// `kill` ran without `wait`. That distinction is unix's: `tasklist` drops
/// a terminated process as it exits whatever handles are still open on it,
/// so on Windows an entry and a running process are the same answer.
///
/// Deliberately not `kill -0`: that is unix-only, and gating a reaping pin
/// on it takes the proof away from exactly the platform whose process
/// lifetime rules differ most. Here rather than in each test crate, because
/// the three reaping pins that ask this question were three copies of it,
/// two of them Linux-only -- which is what kept those two pins off the
/// platforms this tie was built for.
#[must_use]
pub fn pid_in_process_table(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(target_os = "macos")]
    {
        process_state(pid).is_some()
    }
    #[cfg(windows)]
    {
        match std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
        {
            // the no-match case is an INFO line on stdout rather than a
            // nonzero exit, so the pid's own presence is the only usable
            // signal
            Ok(listing) => String::from_utf8_lossy(&listing.stdout).contains(&format!("\"{pid}\"")),
            Err(_) => true,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        // reports no entry where there is neither `/proc`, a POSIX `ps`, nor
        // `tasklist`, leaving the assertion inert rather than failing on the
        // absence of a way to look
        let _ = pid;
        false
    }
}

/// A pid no process on this host can hold, for a test that stands a
/// dead editor's name on it.
///
/// A reaped child's pid is free only until the kernel hands it out again,
/// and on Linux `kill(pid, 0)` answers for thread ids as well, so a sweep
/// test that named a reaped child saw its directory kept once the id was
/// reused. The number is one past the host's pid ceiling: `pid_max` on
/// Linux and `PID_MAX` (99999) on macOS. Windows hands out pids in
/// multiples of four, so `u32::MAX`, which is odd, is none.
#[must_use]
pub fn unholdable_pid() -> u32 {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/pid_max")
            .ok()
            .and_then(|max| max.trim().parse::<u32>().ok())
            .map_or(4_194_305, |max| max.saturating_add(1))
    }
    #[cfg(target_os = "macos")]
    {
        100_000
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        u32::MAX
    }
}

/// Whether `pid` is still executing.
///
/// A process killed and not yet waited for is already dead, with only its
/// exit status left to collect. An orphan killed by its parent-death signal
/// is reparented first, so its entry stands until init or the nearest
/// subreaper collects it, and a reaper starved by a loaded host can take
/// longer than any deadline a case would set. A case asking whether a kill
/// happened asks this; a case asking whether someone waited asks
/// [`pid_in_process_table`].
#[must_use]
pub fn pid_running(pid: u32) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        match process_state(pid) {
            None => false,
            // `X` is the instant between the reap and the entry going
            Some(state) => !state.starts_with('Z') && !state.starts_with('X'),
        }
    }
    #[cfg(windows)]
    {
        // a terminated Windows process holds no entry of its own, only the
        // handles nothing closed yet
        pid_in_process_table(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = pid;
        false
    }
}

/// The state letter the OS reports for `pid` (`R`, `S`, `Z` and so on), or
/// `None` where the process has no entry.
///
/// A `ps` that could not run answers `Some("?")`: an absent answer reads as
/// a process that is gone, which turns a broken probe into a silent pass.
#[must_use]
pub fn process_state(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        // the state is the field after the last `)`, since a process name
        // can hold both spaces and parentheses
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next().map(String::from))
    }
    #[cfg(target_os = "macos")]
    {
        // a `ps` that could not run reports an entry, since a missing one
        // reads as a reaped child. Only an empty listing from a `ps` that
        // did run is the real negative (`ps` also exits nonzero for an
        // unknown pid, so its status is not the signal)
        match std::process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
        {
            // `stat` carries flags after the letter (`ZN` for a zombie run
            // under `nice`, `S+` in the foreground group), which Linux's
            // `/proc` state field never does
            Ok(listing) => String::from_utf8_lossy(&listing.stdout)
                .trim()
                .chars()
                .next()
                .map(String::from),
            Err(_) => Some(String::from("?")),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        pid_in_process_table(pid).then(|| String::from("?"))
    }
}

/// Says on stdout, and on a workflow run's checks page, that a case did not
/// run and why.
///
/// `cargo test` swallows a passing test's output, so a case that returns
/// early on a platform it cannot cover reads exactly like a verified pass.
/// The `::warning::` line is the workflow command that puts the same
/// sentence on the run's checks page.
pub fn announce_skip(case: &str, reason: &str) {
    println!("skipping {case}: {reason}");
    if std::env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true") {
        println!("::warning::{case} skipped: {reason}");
    }
}

/// The `bash` a test runs this repository's `scripts/*.sh` with.
///
/// Spawning it by bare name reaches the wrong program on Windows.
/// `std::process::Command` resolves a name the way `CreateProcessW` does
/// and searches `%SystemRoot%\System32` ahead of `PATH`, where the runner
/// images keep WSL's launcher `bash.exe`. With no distribution installed
/// that launcher writes its complaint to stdout and exits non-zero, so a
/// test that reports the script's stderr reports an empty string. Go's
/// `exec.LookPath` reads `PATH` alone, which is why the same `bash` line in
/// a Taskfile target runs Git Bash and the test beside it does not.
#[must_use]
pub fn bash_program() -> PathBuf {
    if !cfg!(windows) {
        return PathBuf::from("bash");
    }
    let windows_dir = std::env::var_os("SystemRoot")
        .unwrap_or_else(|| "C:\\Windows".into())
        .to_string_lossy()
        .to_lowercase();
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        // every spelling under the Windows directory, so `SysWOW64`'s copy
        // of the launcher is skipped along with `System32`'s
        .filter(|dir| {
            !dir.to_string_lossy()
                .to_lowercase()
                .starts_with(&windows_dir)
        })
        .map(|dir| dir.join("bash.exe"))
        .find(|candidate| candidate.is_file())
        // a host with no POSIX bash on PATH fails at the spawn, naming the
        // program, rather than here with a path nobody asked for
        .unwrap_or_else(|| PathBuf::from("bash"))
}

/// A path as an argument to a script [`bash_program`] runs.
///
/// Git Bash rebuilds its own `argv` from the command line with `\` as an
/// escape character, so a Windows path handed straight to a script arrives
/// with its separators eaten: `\\?\C:\...\view-under-test` reaches `cp` as
/// `\?C:...view-under-test`, which it reports as a missing file. The
/// extended-length prefix `Path::canonicalize` returns on Windows is no
/// path to a MSYS program either. Forward slashes behind a drive letter are
/// what both understand. On unix the path is its own argument.
#[must_use]
pub fn bash_arg(path: &Path) -> String {
    let text = without_verbatim_prefix(path.to_path_buf())
        .to_string_lossy()
        .into_owned();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// The population, not the two sites a red Windows leg happened to
    /// name: a bare `bash` reaches WSL's launcher out of `System32` on
    /// every Windows host, and the failure it hands back is an empty
    /// stderr. A new site joins by calling [`bash`].
    #[test]
    fn no_source_spawns_bash_by_bare_name() {
        let mut offenders = Vec::new();
        let mut stack = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("..")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|name| name == "target") {
                        continue;
                    }
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && !path.ends_with("view-test-support/src/lib.rs")
                    && std::fs::read_to_string(&path)
                        .unwrap_or_default()
                        .contains(r#"new("bash")"#)
                {
                    offenders.push(path.display().to_string());
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "these spawn bash by bare name instead of through view_test_support::bash(), \
             which on Windows reaches WSL's launcher rather than Git Bash: {offenders:?}"
        );
    }

    /// An exited child nobody has waited for reads as the bare letter `Z`
    /// on every unix, run under `nice` or not.
    ///
    /// `nice` execs its command in place, so the pid the child reports is
    /// the niced process itself.
    #[cfg(unix)]
    #[test]
    fn an_unreaped_niced_child_reads_as_the_letter_z() {
        let mut child = std::process::Command::new("nice")
            .args(["-n", "1", "/bin/sh", "-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let deadline = std::time::Instant::now() + host_deadline(Duration::from_secs(10));
        let mut state = process_state(pid);
        while !state.as_deref().is_some_and(|s| s.starts_with('Z'))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
            state = process_state(pid);
        }
        child.wait().unwrap();
        assert_eq!(state.as_deref(), Some("Z"));
    }

    #[test]
    fn new_creates_an_existing_empty_directory() {
        let dir = ScratchDir::new("new-creates").unwrap();
        assert!(dir.path().is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn drop_removes_the_directory() {
        let path = {
            let dir = ScratchDir::new("drop-removes").unwrap();
            dir.path().to_owned()
        };
        assert!(!path.exists(), "the directory must not survive the guard");
    }

    #[test]
    fn drop_removes_the_directory_even_after_a_write() {
        let path = {
            let dir = ScratchDir::new("drop-removes-with-content").unwrap();
            std::fs::write(dir.join("file.txt"), b"x").unwrap();
            dir.path().to_owned()
        };
        assert!(!path.exists());
    }

    #[test]
    fn deref_reaches_path_methods_directly() {
        let dir = ScratchDir::new("deref").unwrap();
        // exercises Deref<Target = Path>: join() is a Path method, not one
        // ScratchDir redeclares
        let file = dir.join("nested.txt");
        assert!(file.starts_with(dir.path()));
    }

    #[test]
    fn a_stale_directory_from_a_prior_run_is_replaced() {
        let leaked =
            std::env::temp_dir().join(format!("view-stale-replace-{}", std::process::id()));
        std::fs::create_dir_all(&leaked).unwrap();
        std::fs::write(leaked.join("leftover.txt"), b"stale").unwrap();

        let dir = ScratchDir::new_at(leaked).unwrap();
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "a leaked directory from an earlier run must not leak its contents into this run"
        );

        let path = dir.path().to_owned();
        drop(dir);
        assert!(
            !path.exists(),
            "this crate is the one place the walk in scratch_dirs.rs exempts, \
             so its own hand-built paths are pinned here or nowhere"
        );
    }

    /// The resolved constructor reaches the same root through
    /// [`std::fs::canonicalize`], and the path it removes on drop is the
    /// resolved one -- on macOS a different string from the one `new`
    /// created, which is exactly where a guard stops removing what it made.
    #[test]
    fn drop_removes_the_resolved_directory() {
        let path = {
            let dir = ScratchDir::resolved("drop-removes-resolved").unwrap();
            std::fs::write(dir.join("file.txt"), b"x").unwrap();
            dir.path().to_owned()
        };
        assert!(
            !path.exists(),
            "the resolved directory must not survive the guard"
        );
    }

    #[test]
    fn two_fixtures_sharing_a_label_are_two_directories() {
        let first = ScratchDir::new("shared-label").unwrap();
        std::fs::write(first.join("live.txt"), b"first").unwrap();

        let second = ScratchDir::new("shared-label").unwrap();

        assert_ne!(first.path(), second.path());
        assert!(
            first.join("live.txt").exists(),
            "the second fixture's removal-first wiped the first's live contents"
        );
    }

    #[test]
    fn new_reports_the_underlying_error_rather_than_panicking() {
        // the exact path new() would create already exists as a regular
        // file: remove_dir_all can't clear a non-directory (its error is
        // swallowed by design, same as a genuinely-absent prior run), so
        // the following create_dir_all is the one that must fail -- this
        // proves the failure comes back as Err rather than a panic, the
        // behavior the Result-returning signature exists to prove
        let path =
            std::env::temp_dir().join(format!("view-new-reports-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::write(&path, b"not a directory").unwrap();

        let result = ScratchDir::new_at(path.clone());

        assert!(
            result.is_err(),
            "a file occupying the target path must surface as an error, not a panic"
        );
        std::fs::remove_file(&path).unwrap();
        assert!(
            !path.exists(),
            "a constructor that failed still leaves this test's own hand-built \
             name behind unless the test removes it"
        );
    }
}

#[cfg(test)]
mod budget_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// A budget built on a unix or a Windows host carries that host's load,
    /// so its bound is the base widened by what the load asks for. The line
    /// printed is the one a failing wait shows.
    #[cfg(any(unix, windows))]
    #[test]
    fn a_budget_built_here_scales_by_this_hosts_load() {
        let base = Duration::from_secs(10);
        let budget = HostBudget::host_only(base);
        println!("{budget}");
        let load = budget.load().expect("this host's load is read");
        assert_eq!(
            budget.total() - budget.reading,
            base.mul_f64(load_factor(load))
        );
        assert!(budget.total() >= base);
    }

    /// A caller that stamped the clock before building a budget loses none
    /// of it to the time the load took to read: the first reading of a
    /// Windows process waits for a span to read over.
    #[test]
    fn the_time_spent_reading_the_load_is_added_to_the_bound() {
        let base = Duration::from_secs(10);
        let mut waited = Duration::ZERO;
        let budget = HostBudget::reading_load_with(Duration::ZERO, base, || {
            let began = std::time::Instant::now();
            while began.elapsed() == Duration::ZERO {
                std::hint::spin_loop();
            }
            waited = began.elapsed();
            Some(0.0)
        });
        assert!(
            budget.total() >= base + waited,
            "{budget} after {waited:?} spent reading the load"
        );
    }

    #[test]
    fn an_idle_host_keeps_the_unscaled_bound() {
        assert!((load_factor(0.0) - 1.0).abs() < f64::EPSILON);
        let budget = HostBudget {
            fixed: Duration::from_millis(550),
            host_share: Duration::from_millis(2450),
            load: Some(0.0),
            factor: 1.0,
            reading: Duration::ZERO,
        };
        assert_eq!(budget.total(), Duration::from_secs(3));
    }

    #[test]
    fn a_host_that_publishes_no_load_keeps_the_unscaled_bound() {
        let budget = HostBudget {
            fixed: Duration::ZERO,
            host_share: Duration::from_secs(5),
            load: None,
            factor: 1.0,
            reading: Duration::ZERO,
        };
        assert_eq!(budget.total(), Duration::from_secs(5));
        assert!(
            format!("{budget}").contains("load could not be read"),
            "the rendering must say why the bound did not scale: {budget}"
        );
    }

    #[test]
    fn contention_scales_the_host_share_and_nothing_else() {
        let full = load_factor(f64::from(cpus()));
        assert!(
            (full - 2.0).abs() < 1e-9,
            "one runnable thread per cpu is one extra host's worth of time, got {full}"
        );
        let budget = HostBudget {
            fixed: Duration::from_millis(550),
            host_share: Duration::from_millis(2450),
            load: Some(1.0),
            factor: 2.0,
            reading: Duration::ZERO,
        };
        assert_eq!(budget.fixed(), Duration::from_millis(550));
        assert_eq!(budget.allowance(), Duration::from_millis(4900));
    }

    #[test]
    fn a_budget_built_from_a_live_reading_never_narrows_what_it_was_given() {
        let base = Duration::from_secs(5);
        assert!(
            host_deadline(base) >= base,
            "a load-scaled deadline may widen the base, never narrow it"
        );
        let budget = HostBudget::new(Duration::from_millis(550), Duration::from_millis(2450));
        assert_eq!(budget.fixed(), Duration::from_millis(550));
        assert!(
            budget.total() >= Duration::from_secs(3),
            "the whole bound is at least the unscaled sum, got {}",
            budget
        );
        assert!(
            budget.total()
                <= Duration::from_millis(550)
                    + Duration::from_millis(2450).mul_f64(MAX_LOAD_FACTOR),
            "the whole bound stays under the capped sum, got {budget}"
        );
    }

    #[test]
    fn the_factor_cannot_grow_without_limit() {
        assert!((load_factor(f64::from(cpus()) * 100.0) - MAX_LOAD_FACTOR).abs() < f64::EPSILON);
        assert!((load_factor(-5.0) - 1.0).abs() < f64::EPSILON);
    }
}
