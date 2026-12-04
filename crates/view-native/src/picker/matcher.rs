//! The picker's nucleo-backed matcher worker (spec section 18): a single
//! long-lived thread that owns every `Nucleo` handle for the process,
//! receiving [`MatchRequest`]s off a channel and streaming ranked results
//! back as `Msg::PickerResults`. `view-core::native::picker::PickerState`
//! never holds a matcher handle itself (see that module's doc), so this is
//! the only place in the workspace that touches `nucleo`.
//!
//! # Session reuse
//!
//! One `Session` (a `Nucleo<PickerItem>` plus the `Source` it was built
//! for) stays alive across requests: a keystroke against an already-open
//! picker only reparses the query pattern, it never re-walks the
//! filesystem or re-lists buffers. A session is rebuilt from scratch only
//! when a request's `source` no longer matches the cached one -- a
//! different picker verb, or a different `Files` root.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvError};
use std::sync::Arc;
use std::thread::JoinHandle;

use nucleo::pattern::{CaseMatching, Normalization};
use nucleo::{Config, Nucleo};

use view_core::msg::Msg;
use view_core::native::picker::{PickerItem, Source};
use view_core::sink::MsgSink;

use crate::picker::sources;

/// How many ranked rows the worker streams per `Msg::PickerResults`: the
/// rows the picker lists and one more, which tells it the set was cut.
/// Small enough that copying the ranked slice off nucleo's snapshot on
/// every tick stays cheap even while a large `Files` scan is still running.
const STREAM_ROWS: u32 = view_core::native::picker::RESULT_ROWS + 1;

/// How long one `Nucleo::tick` may block waiting for matcher/scan progress
/// before the worker checks its request channel again for a newer,
/// superseding query. Nucleo's own docs recommend 10ms; short enough that a
/// keystroke arriving mid-scan preempts within one tick instead of waiting
/// out a whole pass over a large corpus.
const TICK_BUDGET_MS: u64 = 10;

/// Ceiling on the rayon pool nucleo scores a keystroke's corpus across,
/// in place of the host's whole core count a `None` resolves to (see
/// `nucleo::worker::Worker::new`). The first character typed into an open
/// picker rescores every resident item, and nucleo fans that pass out by
/// work-stealing: past a second thread the pass takes *longer* in wall
/// time on a large corpus while burning most of the machine's cores,
/// because every extra worker has to be woken from idle and then contends
/// on the pass's own shared unmatched counter. Bounding the pool here
/// gives the keystroke a narrower tail and hands the rest of the cores
/// back to nvim, the paint loop and whatever else the user is running.
const MAX_POOL_THREADS: usize = 2;

/// The pool width [`Session::new`] asks nucleo for: the host's
/// parallelism, capped at [`MAX_POOL_THREADS`]. A host whose parallelism
/// cannot be read falls back to a single thread, which is the width the
/// pass costs least per core on anyway.
fn pool_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |cores| cores.get().min(MAX_POOL_THREADS))
}

/// One picker query handed to the matcher worker off the runtime loop
/// thread; mirrors `Effect::PickerQuery`'s fields verbatim (see that
/// variant's doc for the contract each one carries).
pub struct MatchRequest {
    pub generation: u64,
    pub needle: String,
    pub source: Source,
    pub resolved: Option<Vec<PickerItem>>,
}

/// Everything the runtime loop can hand the matcher worker over its one
/// channel. A query and a close share a channel rather than each getting
/// its own, so the worker never has to pick between two receivers to learn
/// which arrived first -- `Close` racing ahead of a stale `Query` (a picker
/// closed the instant after its last keystroke queued) must be seen in
/// send order, which one channel guarantees and two separate ones would
/// not.
pub enum WorkerRequest {
    /// Mirrors `Effect::PickerQuery`; see [`MatchRequest`]'s own doc.
    Query(MatchRequest),
    /// Mirrors `Effect::PickerClose`: drops the worker's live `Session`,
    /// cancelling any `Files` scan still in flight against it (see
    /// `Session`'s `Drop`) -- see that effect's doc for why this cannot
    /// wait for the next differently-sourced query instead.
    Close,
}

/// Spawns the matcher worker: one thread for the process's lifetime, torn
/// down only when `rx` disconnects (the runtime's `Executor` drops its
/// sender at process exit, the same shutdown shape `view::clipboard::spawn`
/// uses). Long-lived rather than per-session so queries against an open
/// picker reuse one `Session`; a close still tears the session down and a
/// reopen re-walks the tree (see [`WorkerRequest::Close`]), so a stale
/// corpus can never outlive the overlay that gathered it.
///
/// # Errors
///
/// Returns the error the host refused the thread with.
pub fn spawn<S: MsgSink + Send + 'static>(
    rx: Receiver<WorkerRequest>,
    tx: S,
) -> std::io::Result<JoinHandle<()>> {
    crate::spawn_thread("view-picker", move || run(&rx, &tx))
}

/// One cached matcher instance plus the source it was built for.
struct Session {
    source: Source,
    nucleo: Nucleo<PickerItem>,
    /// Set once a `Files` scan thread for `source` has started, so a second
    /// query against the same root does not spawn a second walker.
    scan_started: AtomicBool,
    /// Flipped by this session's own `Drop` to stop a `Files` scan thread
    /// still walking when the session is replaced or torn down, so an
    /// abandoned scan does not keep consuming disk and CPU pushing into an
    /// injector nothing reads anymore. Shared with
    /// `sources::spawn_file_scan` via `Arc`, so the walker thread observes
    /// the same flag this session's drop sets.
    cancel: Arc<AtomicBool>,
    /// The still-running background scan/search thread for this session's
    /// corpus, if any (`None` for `Buffers`, whose corpus arrives
    /// pre-gathered -- see `seed_or_scan`). `stream_until_preempted` checks
    /// this thread's liveness rather than trusting nucleo's own
    /// `Status::running` alone: nucleo's tick can legitimately report no
    /// work pending the instant after a query restarts, before this thread
    /// has pushed even its first item into the injector, which would
    /// otherwise make the worker give up and block on the next request
    /// forever while a real match is still moments away on disk. Set back
    /// to `None` by [`reap_finished_scan`] once the thread has finished and
    /// been joined, so a `None` here means "no scan thread can still be
    /// pushing into this session's injector" whether or not one ever ran.
    scan_handle: Option<JoinHandle<()>>,
    /// The literal text a `LiveGrep` session's current scan searches for,
    /// empty for every other source. [`build_results`] highlights each
    /// occurrence of it in a row's text.
    grep_needle: String,
    /// When set, [`stream_until_preempted`] mirrors its tick-state
    /// transitions and exit reason into `sources::scan_probe` under this
    /// key, so a starved matcher test's panic carries the worker-side
    /// timeline next to the scan-side one -- the starvation class this
    /// diagnoses cannot be told apart from the receiving channel alone.
    /// Only `handle_query_bounded` ever sets it; the production `run`
    /// path leaves it `None`.
    #[cfg(test)]
    probe_key: Option<String>,
    /// When set, [`stream_until_preempted`] calls it once per pass, in the
    /// window between that pass's `tick` and its scan-liveness check --
    /// exactly where a scan thread's final `Injector::push` has to land for
    /// the stale-`running` race to bite. A cfg(test)-only seam so the
    /// regression for that race can place a push there deterministically
    /// instead of waiting for the interleaving to occur on its own; the
    /// field does not exist in a production build.
    #[cfg(test)]
    scan_race_window: Option<Box<dyn Fn() + Send>>,
    /// When set, every scan this session spawns consults it ahead of every
    /// entry it walks (see `sources::spawn_file_scan`'s `pace`). The seam a
    /// cancellation test holds a walker on, so the walk is provably still
    /// in flight when the close, the replacement or the follow-up query
    /// lands, rather than racing it. `Arc` rather than the `Box` above
    /// because a `LiveGrep` session spawns a fresh scan on every query and
    /// the hook has to outlive any one of them; the field does not exist
    /// in a production build.
    #[cfg(test)]
    scan_pace: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Session {
    fn new(source: Source) -> Self {
        Self {
            source,
            // A no-op notify callback: this worker drives its own tick loop
            // synchronously (see `stream_until_preempted`) instead of
            // waiting on nucleo's background-thread wakeup, so there is
            // nothing for the callback to signal.
            nucleo: Nucleo::new(Config::DEFAULT, Arc::new(|| {}), Some(pool_threads()), 1),
            scan_started: AtomicBool::new(false),
            cancel: Arc::new(AtomicBool::new(false)),
            scan_handle: None,
            grep_needle: String::new(),
            #[cfg(test)]
            probe_key: None,
            #[cfg(test)]
            scan_race_window: None,
            #[cfg(test)]
            scan_pace: None,
        }
    }

    /// Test-only twin of [`new`](Session::new) that caps nucleo's rayon
    /// pool at `threads` rather than at [`MAX_POOL_THREADS`], which is
    /// still a pool per session. A `--test-threads`-parallel run of this
    /// module opens close to a dozen sessions at once, each with a pool of
    /// its own to schedule; the resulting oversubscription starves
    /// nucleo's own tick loop and turns matches against a single-line
    /// fixture into multi-second waits, flaking any test with a fixed
    /// budget. A full duplicate of `new`'s body rather than a delegating
    /// wrapper, so `new` itself carries no path that only a test exercises.
    #[cfg(test)]
    fn new_bounded(source: Source, threads: usize) -> Self {
        Self {
            source,
            nucleo: Nucleo::new(Config::DEFAULT, Arc::new(|| {}), Some(threads), 1),
            scan_started: AtomicBool::new(false),
            cancel: Arc::new(AtomicBool::new(false)),
            scan_handle: None,
            grep_needle: String::new(),
            probe_key: None,
            scan_race_window: None,
            scan_pace: None,
        }
    }

    /// The pacing hook this session's scans consult ahead of every entry
    /// they walk (see `sources::spawn_file_scan`'s `pace`). Empty in a
    /// production build, where it monomorphises into the walk and costs
    /// nothing; a cancellation test installs a latch in `scan_pace` and
    /// gets it back through here, so neither the walk nor this call site
    /// carries a branch that only a test reaches.
    #[cfg(not(test))]
    fn pace(&self) -> impl Fn() + Send + 'static {
        || {}
    }

    #[cfg(test)]
    fn pace(&self) -> impl Fn() + Send + 'static {
        let hook = self.scan_pace.clone();
        move || {
            if let Some(hook) = hook.as_deref() {
                hook();
            }
        }
    }
}

impl Drop for Session {
    /// Signals rather than joins: a slow-to-notice walker thread (blocked
    /// in a disk syscall) must never stall the matcher worker's own
    /// responsiveness while it waits for the signal to be noticed, so this
    /// only sets the flag and returns, leaving the walker thread to exit on
    /// its own time.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// Drops the worker's live session, cancelling any `Files` scan still in
/// flight against it (`Session`'s own `Drop` flips the cancel flag -- see
/// its doc). The one place a close the picker overlay itself initiated,
/// rather than a later query for a different source, tears the session
/// down -- shared by [`run`]'s own `WorkerRequest::Close` arm and this
/// module's close test, so the test exercises the exact code production
/// runs rather than a look-alike.
fn close_session(session: &mut Option<Session>) {
    *session = None;
}

fn run<S: MsgSink>(rx: &Receiver<WorkerRequest>, tx: &S) {
    let mut session: Option<Session> = None;
    let mut next = rx.recv();
    while let Ok(request) = next {
        next = match request {
            WorkerRequest::Close => {
                close_session(&mut session);
                rx.recv()
            }
            WorkerRequest::Query(request) => handle_query(&mut session, request, rx, tx),
        };
    }
}

/// Runs one `MatchRequest` to completion or preemption, returning the next
/// request to process: whatever preempted this one mid-stream (a newer
/// query, or a close -- either stops `stream_until_preempted`'s tick loop
/// the same way), or whatever `rx.recv()` yields once this one finishes
/// cleanly instead.
fn handle_query<S: MsgSink>(
    session: &mut Option<Session>,
    request: MatchRequest,
    rx: &Receiver<WorkerRequest>,
    tx: &S,
) -> Result<WorkerRequest, RecvError> {
    ensure_session(session, &request.source);
    query_session(session, request, rx, tx)
}

/// Runs `request` against the session [`handle_query`] has just ensured:
/// seeds or scans its source, reparses the pattern, streams until done or
/// preempted, and drops the session if its matcher failed.
fn query_session<S: MsgSink>(
    session: &mut Option<Session>,
    request: MatchRequest,
    rx: &Receiver<WorkerRequest>,
    tx: &S,
) -> Result<WorkerRequest, RecvError> {
    let Some(active) = session.as_mut() else {
        // the caller always leaves `session` populated; this arm exists
        // only so the match stays total for the borrow checker.
        return rx.recv();
    };
    seed_or_scan(active, request.resolved, &request.needle);
    let pattern = match request.source {
        Source::LiveGrep { .. } | Source::FarGrep { .. } => {
            escape_nucleo_atom_syntax(&request.needle)
        }
        _ => request.needle.clone(),
    };
    active.nucleo.pattern.reparse(
        0,
        &pattern,
        CaseMatching::Smart,
        Normalization::Smart,
        false,
    );
    let next = stream_until_preempted(active, request.generation, rx, tx);
    drop_failed(session);
    match next {
        Some(preempting) => Ok(preempting),
        None => rx.recv(),
    }
}

/// Drops `session` once its matcher has failed, so the next query builds
/// a fresh one.
fn drop_failed(session: &mut Option<Session>) {
    if session
        .as_ref()
        .is_some_and(|active| active.nucleo.failed())
    {
        close_session(session);
    }
}

/// Escapes `needle` so nucleo's own query syntax (`!` negation, `^` prefix
/// anchor, `$` postfix anchor, `'` substring marker -- see
/// `nucleo_matcher::pattern::Atom::parse`) never fires for a live-grep
/// query. `sources::escape_literal` already keeps the needle a literal
/// substring on the grep side, but nucleo re-parses the same raw needle
/// independently to rank and highlight the streamed results, so a query
/// like `!=` silently returned zero results despite real grep matches:
/// nucleo read the leading `!` as "must not contain `=`" rather than as the
/// two literal characters a user typed. `Files`/`Buffers` queries are left
/// unescaped -- their nucleo fuzzy-match syntax is an intentional feature
/// for those sources, only `LiveGrep`'s literal-text contract needs this.
///
/// Escaping is per *word* (nucleo splits a pattern on unescaped spaces the
/// same way, via its own `pattern_atoms`), since only a word-leading
/// `!`/`^`/`'` or word-trailing `$` carries special meaning: an interior
/// `!` in `a!b` is already literal to nucleo and needs no escaping. A
/// needle that already carries a backslash escape (the user typed `\!`
/// themselves) is copied through verbatim rather than double-escaped.
fn escape_nucleo_atom_syntax(needle: &str) -> String {
    let mut escaped = String::with_capacity(needle.len() + 4);
    let mut word_start = true;
    let mut chars = needle.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ' ' {
            escaped.push(c);
            word_start = true;
            continue;
        }
        if c == '\\' {
            escaped.push(c);
            if let Some(next) = chars.next() {
                escaped.push(next);
            }
            word_start = false;
            continue;
        }
        if word_start && (c == '!' || c == '^' || c == '\'') {
            escaped.push('\\');
        }
        if c == '$' && matches!(chars.peek(), None | Some(' ')) {
            escaped.push('\\');
        }
        escaped.push(c);
        word_start = false;
    }
    escaped
}

/// Rebuilds `session` from scratch when `source` no longer matches the
/// cached one, leaving an already-matching session untouched so the corpus
/// it already gathered survives.
fn ensure_session(session: &mut Option<Session>, source: &Source) {
    let stale = session.as_ref().map(|active| &active.source) != Some(source);
    if stale {
        *session = Some(Session::new(source.clone()));
    }
}

/// Applies this request's corpus update: a `Buffers` seed (pre-gathered by
/// `view-engine`, since only it can speak RPC -- see `Effect::PickerQuery`'s
/// `resolved` field doc) replaces the cached corpus outright; a `Files`
/// source starts its background walk at most once per session; a
/// `LiveGrep` source re-walks and re-searches on every call, cancelling
/// whatever scan it started for the previous query (see
/// [`restart_live_grep`] -- `Effect::PickerQuery`'s doc names this as the
/// one source that never reuses a cached corpus).
fn seed_or_scan(active: &mut Session, resolved: Option<Vec<PickerItem>>, needle: &str) {
    if matches!(active.source, Source::FarGrep { .. }) {
        add_far_matches(active, resolved, needle);
        return;
    }
    if let Some(items) = resolved {
        seed_resolved(active, items);
        return;
    }
    match &active.source {
        Source::Files { root } => {
            if !active.scan_started.swap(true, Ordering::AcqRel) {
                let handle = sources::spawn_file_scan(
                    root.clone(),
                    active.nucleo.injector(),
                    active.cancel.clone(),
                    active.pace(),
                );
                active.scan_handle = handle.ok();
            }
        }
        Source::LiveGrep { root } => restart_live_grep(active, root.clone(), needle),
        // `Buffers`, and any future `Source` variant `view-core` adds: this
        // module never gets ahead of that enum (it is `#[non_exhaustive]`
        // for exactly this reason) -- a genuinely new source's own scan is
        // added here explicitly, never inferred from a wildcard arm.
        _ => {}
    }
}

/// Cancels whatever `LiveGrep` scan is still populating `active`'s injector
/// for a prior query (this session's `cancel` flag is swapped for a fresh
/// one rather than reused, since a `LiveGrep` session's scan restarts on
/// every query -- unlike `Files`, whose single-scan-per-session shape lets
/// `Session::new`'s original flag live for the session's whole lifetime),
/// clears the matcher's snapshot, and starts a new scan for `needle`
/// against `root`. An empty `needle` starts no scan at all: searching every
/// line of every file for nothing is not a query, it is the entire
/// worktree's content, which is neither what a user typing a live-grep
/// query wants to see first nor a payload worth pushing through the
/// injector.
fn restart_live_grep(active: &mut Session, root: std::path::PathBuf, needle: &str) {
    active.cancel.store(true, Ordering::Release);
    active.cancel = Arc::new(AtomicBool::new(false));
    active.nucleo.restart(true);
    needle.clone_into(&mut active.grep_needle);
    if needle.is_empty() {
        active.scan_handle = None;
        return;
    }
    let handle = sources::spawn_live_grep_scan(
        root,
        needle.to_string(),
        active.nucleo.injector(),
        active.cancel.clone(),
        active.pace(),
    );
    active.scan_handle = handle.ok();
}

/// A far grep's corpus arrives in batches, each one a `resolved` added to
/// what the same query's earlier batches brought. A query carries no
/// `resolved` and empties the corpus first, since its matches come from a
/// new search, the same text asked again included.
fn add_far_matches(active: &mut Session, items: Option<Vec<PickerItem>>, needle: &str) {
    let Some(items) = items else {
        active.nucleo.restart(true);
        needle.clone_into(&mut active.grep_needle);
        return;
    };
    let injector = active.nucleo.injector();
    for item in items {
        let match_start = item.match_start;
        injector.push(item, |item, cols| {
            cols[0] = item.label.get(match_start..).unwrap_or_default().into();
        });
    }
}

/// Replaces the cached instance's corpus wholesale with `items`, clearing
/// whatever it held before: `Source::Buffers`'s listed set can shrink
/// between two queries (a buffer closed), and a stale entry must not linger
/// in the ranked results.
fn seed_resolved(active: &mut Session, items: Vec<PickerItem>) {
    active.nucleo.restart(true);
    let injector = active.nucleo.injector();
    for item in items {
        injector.push(item, |item, cols| {
            cols[0] = item.label.as_str().into();
        });
    }
}

/// Ticks `active`'s matcher until nucleo reports no more in-flight work
/// (`Status::running` false) or a newer request preempts it, streaming one
/// `Msg::PickerResults` per tick that actually changed the ranked set. This
/// is what makes a keystroke against a still-running `Files` scan visible
/// before the scan thread exits: nucleo's `tick` matches whatever the
/// injector has produced so far, and its snapshot reflects that partial
/// corpus, not the finished one.
fn stream_until_preempted<S: MsgSink>(
    active: &mut Session,
    generation: u64,
    rx: &Receiver<WorkerRequest>,
    tx: &S,
) -> Option<WorkerRequest> {
    #[cfg(test)]
    let mut probe_last = String::new();
    // Whether a *previous* pass already established that no scan thread can
    // still be feeding this session's injector, which is what makes the
    // tick below safe to believe (see that exit arm for the race this
    // guards). A session holding no scan thread at all on entry -- a
    // `Buffers` seed, an empty live-grep needle, a `Files` walk an earlier
    // request already reaped -- starts out satisfying it: every item in its
    // injector was pushed by this same worker thread ahead of the loop.
    let mut scan_reaped_before_tick = active.scan_handle.is_none();
    loop {
        let status = active.nucleo.tick(TICK_BUDGET_MS);
        // the tick took the matcher's lock after any job that failed had let
        // go of it, so a failure is seen here before a loop exit could be
        if active.nucleo.failed() {
            let _ = tx.send(Msg::PickerFailed { generation });
            return None;
        }
        if status.changed {
            send_results(active, generation, tx);
        }
        #[cfg(test)]
        if let Some(hook) = &active.scan_race_window {
            hook();
        }
        // nucleo's own `running` can go false the instant after a restart,
        // before a freshly spawned scan thread has pushed even its first
        // item -- there is no more matcher work queued *yet*, but there is
        // about to be. Trusting `!status.running` alone here would let the
        // worker fall back to `rx.recv()` with a real on-disk match still
        // moments away and nothing left to wake this loop up to find it.
        let scan_finished = reap_finished_scan(active);
        // transitions only: this loop spins hot, and an unconditional note
        // per pass would swamp the event log without adding information
        #[cfg(test)]
        if let Some(key) = &active.probe_key {
            let state = format!(
                "worker tick: changed={} running={} scan_done={scan_finished} items={} matched={}",
                status.changed,
                status.running,
                active.nucleo.snapshot().item_count(),
                active.nucleo.snapshot().matched_item_count()
            );
            if state != probe_last {
                sources::scan_probe::note(key, state.clone());
                probe_last = state;
            }
        }
        // `status.running` answers "is there matcher work left" from an item
        // count nucleo loaded *before* `tick` returned (`Nucleo::tick`
        // compares the injector's `items.count()` against the count its
        // worker has already processed), while the scan's own liveness is
        // read after it. A scan thread's final `Injector::push` landing
        // between those two reads satisfies both -- no work pending as of
        // the count load, thread gone as of the liveness load -- while a
        // real match sits in the injector that no tick has ever seen. The
        // arm below would then return, the worker would block on
        // `rx.recv()`, and the query would stream empty batches until the
        // next keystroke: a live-grep whose only match was that last push
        // shows "no results" for text that is plainly on disk.
        //
        // Demanding that the reap happened before the tick, rather than
        // after it, closes the window for good and needs no timeout or
        // retry budget: reaping *joins* the finished scan thread, so every
        // push that thread made happens-before the join returns, hence
        // before this pass's tick began, hence before that tick's own count
        // load. A tick under that condition reporting `!running` therefore
        // proves the injector holds nothing unmatched, and one further tick
        // is provably enough.
        if !status.running && scan_reaped_before_tick {
            #[cfg(test)]
            if let Some(key) = &active.probe_key {
                sources::scan_probe::note(
                    key,
                    "worker: stream loop exit (no matcher work, scan finished)".to_string(),
                );
            }
            return None;
        }
        scan_reaped_before_tick = scan_finished;
        // a newer query or a close has already arrived: stop ticking the
        // superseded request and let the caller pick it up, rather than
        // spending the rest of this pass's budget on results
        // `PickerState::apply_results` will drop as stale anyway (or a
        // session about to be dropped regardless)
        if let Ok(next) = rx.try_recv() {
            #[cfg(test)]
            if let Some(key) = &active.probe_key {
                sources::scan_probe::note(key, "worker: stream loop preempted".to_string());
            }
            return Some(next);
        }
    }
}

/// Reports whether any scan/search thread can still be pushing into
/// `active`'s injector, joining that thread the moment it reports finished
/// so a later `None` in `scan_handle` means it for the rest of the session.
///
/// Joining, rather than only asking `is_finished`, is what earns
/// [`stream_until_preempted`]'s no-work exit its ordering guarantee: a
/// successful join synchronizes with the joined thread's completion, so
/// every item that thread pushed is visible to anything the worker thread
/// does afterwards -- an `is_finished` poll alone establishes no such edge.
/// It cannot stall the worker: only a thread already reporting finished is
/// joined (the non-blocking-join shape `JoinHandle::is_finished` documents),
/// so `Session::drop`'s signal-never-join teardown rule still holds for a
/// walker that is genuinely still walking. A panicked scan thread's `Err` is
/// dropped: the scan's own failure handling already degraded to "no further
/// items", and the picker keeps whatever it streamed before that.
fn reap_finished_scan(active: &mut Session) -> bool {
    let Some(handle) = &active.scan_handle else {
        return true;
    };
    if !handle.is_finished() {
        return false;
    }
    if let Some(handle) = active.scan_handle.take() {
        let _ = handle.join();
    }
    true
}

/// Copies the top-ranked entries off `active`'s current snapshot and sends
/// them as one `Msg::PickerResults`, tagged `generation`. A dropped
/// receiver (the runtime loop exiting) is not an error here: the worker
/// notices on its next `rx.recv()`, the same as every other unwired-channel
/// degrade in this workspace.
fn send_results<S: MsgSink>(active: &mut Session, generation: u64, tx: &S) {
    let items = build_results(active);
    let _ = tx.send(Msg::PickerResults { generation, items });
}

/// The pure half of [`send_results`]: ranks, converts nucleo's char-based
/// match indices into the byte offsets `PickerItem::indices` documents
/// (`nucleo_matcher::pattern::Pattern::indices` returns Unicode codepoint
/// offsets, but `view-core`'s span builder slices `label` by byte range),
/// and returns the ranked `Vec<PickerItem>` without touching `tx` -- kept
/// separate so this module's streaming test can drive it directly against a
/// synthetic corpus.
///
/// Nucleo's own indices are relative to the matcher column that was pushed
/// (`matched.matcher_columns[0]`), not necessarily `item.label` verbatim: a
/// `LiveGrep` item's column is only `label[item.match_start..]` (see
/// `sources::spawn_live_grep_scan`), so those offsets are shifted back by
/// `item.match_start` before landing in `indices` -- without the shift, a
/// match inside a grep row's matched text would be reported (and later
/// painted) as if it fell inside the `path:line: ` prefix ahead of it.
///
/// A `LiveGrep` row is highlighted at every occurrence of the literal
/// needle its scan searched for. Nucleo's indices name one fuzzy
/// alignment, which on a line holding the needle twice can be the later
/// one, past the width a results column shows.
fn build_results(active: &mut Session) -> Vec<PickerItem> {
    let snapshot = active.nucleo.snapshot();
    let take = snapshot.matched_item_count().min(STREAM_ROWS);
    let column_pattern = snapshot.pattern().column_pattern(0);
    let mut matcher = nucleo::Matcher::default();
    let mut char_indices = Vec::new();
    let mut items = Vec::with_capacity(take as usize);
    let needle = active.grep_needle.as_str();
    for matched in snapshot.matched_items(0..take) {
        if !needle.is_empty() {
            let mut item = matched.data.clone();
            item.indices = literal_offsets(&item.label, item.match_start, needle);
            items.push(item);
            continue;
        }
        char_indices.clear();
        let _ = column_pattern.indices(
            matched.matcher_columns[0].slice(..),
            &mut matcher,
            &mut char_indices,
        );
        let mut item = matched.data.clone();
        let matched_text = &item.label[item.match_start..];
        let shift = item.match_start as u32;
        item.indices = char_to_byte_offsets(matched_text, &char_indices)
            .into_iter()
            .map(|offset| offset + shift)
            .collect();
        items.push(item);
    }
    items
}

/// The byte offsets into `label` of every occurrence of `needle` at or
/// past byte `from`.
fn literal_offsets(label: &str, from: usize, needle: &str) -> Vec<u32> {
    label
        .get(from..)
        .unwrap_or_default()
        .match_indices(needle)
        .flat_map(|(at, _)| from + at..from + at + needle.len())
        .filter_map(|byte| u32::try_from(byte).ok())
        .collect()
}

/// Converts nucleo's char (Unicode codepoint) match indices into byte
/// offsets into `label`. `char_indices` need not arrive sorted; the
/// returned `Vec` is ascending by construction since it is built by a
/// single forward walk over `label`'s own `char_indices()`.
fn char_to_byte_offsets(label: &str, char_indices: &[u32]) -> Vec<u32> {
    if char_indices.is_empty() {
        return Vec::new();
    }
    let mut wanted: Vec<u32> = char_indices.to_vec();
    wanted.sort_unstable();
    let mut wanted = wanted.into_iter().peekable();
    let mut byte_offsets = Vec::with_capacity(char_indices.len());
    for (char_idx, (byte_idx, _)) in label.char_indices().enumerate() {
        while wanted.peek() == Some(&(char_idx as u32)) {
            byte_offsets.push(byte_idx as u32);
            wanted.next();
        }
        if wanted.peek().is_none() {
            break;
        }
    }
    byte_offsets
}

/// Test-only twin of [`ensure_session`] that rebuilds through
/// [`Session::new_bounded`] instead of [`Session::new`] -- see that
/// constructor's doc for why a bounded pool matters only under test
/// parallelism.
#[cfg(test)]
fn ensure_session_bounded(session: &mut Option<Session>, source: &Source, threads: usize) {
    let stale = session.as_ref().map(|active| &active.source) != Some(source);
    if stale {
        *session = Some(Session::new_bounded(source.clone(), threads));
    }
}

/// Test-only twin of [`handle_query`] that threads `threads` through to
/// [`ensure_session_bounded`] in place of [`ensure_session`]; every other
/// step runs through the same [`query_session`].
#[cfg(test)]
fn handle_query_bounded<S: MsgSink>(
    session: &mut Option<Session>,
    request: MatchRequest,
    rx: &Receiver<WorkerRequest>,
    tx: &S,
    threads: usize,
) -> Result<WorkerRequest, RecvError> {
    ensure_session_bounded(session, &request.source, threads);
    if let Some(active) = session.as_mut() {
        active.probe_key = Some(request.needle.clone());
    }
    query_session(session, request, rx, tx)
}

/// Test-only twin of [`run`] that carries a bounded thread count into every
/// session it opens; see [`spawn_bounded`].
#[cfg(test)]
fn run_bounded<S: MsgSink>(rx: &Receiver<WorkerRequest>, tx: &S, threads: usize) {
    let mut session: Option<Session> = None;
    let mut next = rx.recv();
    while let Ok(request) = next {
        next = match request {
            WorkerRequest::Close => {
                close_session(&mut session);
                rx.recv()
            }
            WorkerRequest::Query(request) => {
                handle_query_bounded(&mut session, request, rx, tx, threads)
            }
        };
    }
}

/// Serializes every test that opens a bounded [`Session`]: capping each
/// pool at one thread is not enough on a two-core host, where two live
/// nucleo pools contending for the cores starve one of them past any fixed
/// budget (a 60 s wait for a one-line fixture's results, reproduced 3/3 on
/// the Windows CI mirror at 2% background load). A hand-rolled binary
/// semaphore rather than a `Mutex` because the permit must be `Send`:
/// [`spawn_bounded`] moves it into its worker thread so the slot frees
/// only after the worker's session is torn down, never when some
/// test-side binding happens to drop first. Every test-side opener
/// threads through here -- [`spawn_bounded`], [`new_bounded_serial`] and
/// [`ensure_session_bounded_serial`] -- so no `--test-threads` width can
/// run two test-opened sessions at once.
#[cfg(test)]
mod session_serial {
    use std::sync::{Condvar, Mutex, PoisonError};

    static BUSY: Mutex<bool> = Mutex::new(false);
    static FREED: Condvar = Condvar::new();

    /// The slot itself; dropping it frees the next opener. Poisoning is
    /// deliberately ignored: a panicked test's session is gone, so the
    /// next test can safely proceed.
    pub(super) struct Permit;

    pub(super) fn acquire() -> Permit {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        while *busy {
            busy = FREED.wait(busy).unwrap_or_else(PoisonError::into_inner);
        }
        *busy = true;
        Permit
    }

    impl Drop for Permit {
        fn drop(&mut self) {
            *BUSY.lock().unwrap_or_else(PoisonError::into_inner) = false;
            FREED.notify_one();
        }
    }
}

/// Test-only twin of [`spawn`]: same shutdown shape (runs until `rx`
/// disconnects), but every [`Session`] it opens caps nucleo's rayon pool at
/// `threads` rather than at the [`MAX_POOL_THREADS`] `Session::new` asks
/// for. A matcher/live-grep test that opens its worker through this instead
/// of `spawn` no longer contends with the near-dozen other sessions
/// `--test-threads`-parallel test binaries open at once for the same
/// handful of host cores -- see [`Session::new_bounded`] for the full
/// oversubscription mechanism this avoids. The [`session_serial`] permit
/// is acquired before the thread spawns and released by the worker only
/// after [`run_bounded`] returns -- its session already dropped -- so
/// there is no caller-side binding to get wrong and no window where the
/// next test's pool overlaps this one's.
#[cfg(test)]
fn spawn_bounded<S: MsgSink + Send + 'static>(
    rx: Receiver<WorkerRequest>,
    tx: S,
    threads: usize,
) -> JoinHandle<()> {
    let permit = session_serial::acquire();
    std::thread::spawn(move || {
        let _permit = permit;
        run_bounded(&rx, &tx, threads);
    })
}

/// Opener for the tests that drive a bounded [`Session`] directly (feeding
/// its injector by hand) rather than through a worker loop. The permit
/// comes first in the pair on purpose: pattern bindings drop in reverse
/// declaration order, so `let (_serial, mut session)` tears the session
/// down before the slot frees.
#[cfg(test)]
fn new_bounded_serial(source: Source, threads: usize) -> (session_serial::Permit, Session) {
    let permit = session_serial::acquire();
    (permit, Session::new_bounded(source, threads))
}

/// The [`ensure_session_bounded`] entry for tests that call it directly
/// rather than through a bounded worker: takes the permit by reference so
/// the borrow checker proves the caller holds the slot across every call,
/// including the second one a replacement test makes (an owned permit
/// here would deadlock it). The worker loop keeps calling the raw form --
/// it already runs under the permit its spawner moved into the thread.
#[cfg(test)]
fn ensure_session_bounded_serial(
    _serial: &session_serial::Permit,
    session: &mut Option<Session>,
    source: &Source,
    threads: usize,
) {
    ensure_session_bounded(session, source, threads);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    /// A panic while matching is caught on nucleo's pool: the process keeps
    /// running, the picker is told the query failed, the failed session is
    /// dropped, and the next query matches on a fresh one.
    #[test]
    fn a_panic_while_matching_reports_a_failure_and_the_next_query_matches() {
        let _watchdog = view_test_support::watchdog();
        let query = |generation, needle: &str| MatchRequest {
            generation,
            needle: needle.to_string(),
            source: Source::Buffers,
            resolved: Some(vec![
                PickerItem::new("src/buffer.rs"),
                PickerItem::new("README.md"),
            ]),
        };
        // no request ever arrives, so each query returns once it has streamed
        let (req_tx, req_rx) = mpsc::channel();
        drop(req_tx);
        let (msg_tx, msg_rx) = mpsc::sync_channel(64);
        let (_serial, mut failing) = new_bounded_serial(Source::Buffers, 1);
        failing.nucleo.fail_next_match();
        let mut session = Some(failing);

        let _ = handle_query_bounded(&mut session, query(1, "buf"), &req_rx, &msg_tx, 1);
        let answers: Vec<Msg> = msg_rx.try_iter().collect();
        assert!(
            matches!(answers.last(), Some(Msg::PickerFailed { generation: 1 })),
            "{answers:?}"
        );
        assert!(session.is_none(), "the failed session was kept");

        let _ = handle_query_bounded(&mut session, query(2, "buf"), &req_rx, &msg_tx, 1);
        let answers: Vec<Msg> = msg_rx.try_iter().collect();
        assert!(
            answers.iter().any(|msg| matches!(
                msg,
                Msg::PickerResults { generation: 2, items }
                    if items.iter().any(|item| item.label == "src/buffer.rs")
            )),
            "{answers:?}"
        );
        assert!(
            !answers
                .iter()
                .any(|msg| matches!(msg, Msg::PickerFailed { .. })),
            "{answers:?}"
        );
    }

    /// A rescore that panics leaves the matcher where its last complete
    /// match left it: the failure is reported, no further job runs on the
    /// instance, and its snapshot lists the same items in the same order,
    /// with nothing the cut-short rescore half wrote.
    #[test]
    fn a_failed_rescore_keeps_the_last_complete_match() {
        let _watchdog = view_test_support::watchdog();
        let _serial = session_serial::acquire();
        let mut nucleo = Nucleo::<&str>::new(Config::DEFAULT, Arc::new(|| {}), Some(1), 1);
        for word in ["alpha", "alpine", "beta", "gamma", "altar"] {
            nucleo
                .injector()
                .push(word, |w, cols| cols[0] = (*w).into());
        }
        let settle = |nucleo: &mut Nucleo<&str>| while nucleo.tick(TICK_BUDGET_MS).running {};
        let listed = |nucleo: &Nucleo<&str>| {
            let snapshot = nucleo.snapshot();
            (0..snapshot.matched_item_count())
                .map(|n| snapshot.get_matched_item(n).map(|item| *item.data))
                .collect::<Vec<_>>()
        };
        nucleo
            .pattern
            .reparse(0, "a", CaseMatching::Smart, Normalization::Smart, false);
        settle(&mut nucleo);
        let complete = listed(&nucleo);
        assert_eq!(complete.len(), 5, "{complete:?}");

        nucleo.fail_next_match();
        // an appended character rescores the current matches, and none of
        // them matches it, so the item rescored before the panic is left a
        // placeholder that only the reset keeps out of the snapshot
        nucleo
            .pattern
            .reparse(0, "az", CaseMatching::Smart, Normalization::Smart, true);
        settle(&mut nucleo);
        assert!(nucleo.failed(), "the injected panic was never seen");

        assert!(!nucleo.tick(TICK_BUDGET_MS).running);
        assert_eq!(listed(&nucleo), complete);
        // a new pattern starts no job on the failed instance either
        nucleo
            .pattern
            .reparse(0, "al", CaseMatching::Smart, Normalization::Smart, false);
        assert!(
            !nucleo.tick(TICK_BUDGET_MS).running,
            "a failed matcher started another job"
        );
        assert_eq!(listed(&nucleo), complete);
    }

    /// `Nucleo::new` hands its thread count straight to
    /// `rayon::ThreadPoolBuilder::num_threads`, where a zero means "size
    /// the pool to the host" -- the width [`MAX_POOL_THREADS`] exists to
    /// refuse -- so the floor is pinned here beside the ceiling.
    #[test]
    fn the_matchers_pool_is_bounded_and_never_zero() {
        // both assertions below are stated in terms of the constant, so a
        // raised ceiling passes them while undoing the change: two is the
        // only width whose tail stayed inside a millisecond of itself on the
        // host the bar is set on, and the width the CPU claim is about
        assert_eq!(
            MAX_POOL_THREADS, 2,
            "the pool ceiling the keystroke tail was taken against is no longer 2"
        );
        let width = pool_threads();
        assert!(
            (1..=MAX_POOL_THREADS).contains(&width),
            "the pool Session::new asks nucleo for is outside its own bound: {width}"
        );
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let wanted = cores.min(MAX_POOL_THREADS);
        assert_eq!(
            width, wanted,
            "a {cores}-core host must get a {wanted}-thread matcher pool, not {width}"
        );
        // the width is only bounded where the production constructor asks for
        // it: a `None` back in that one argument resolves to the host's core
        // count again and leaves everything above this line still passing
        let new_body = include_str!("matcher.rs")
            .split_once("fn new(source: Source) -> Self {")
            .expect("Session::new is no longer where this test reads it")
            .1;
        let new_body = new_body
            .split_once("\n    }")
            .expect("Session::new's body no longer ends where this test reads it")
            .0;
        assert!(
            new_body.contains("Some(pool_threads())"),
            "Session::new no longer asks nucleo for a bounded pool: {new_body}"
        );
    }

    /// What one resident item may cost the keystroke that rescores it,
    /// before [`view_test_support::host_deadline`] widens it for the load
    /// the run started under. Wide enough to hold in an unoptimised test
    /// build on a shared runner, where the same pass costs several times
    /// what a release build costs a user: this catches the corpus being
    /// scored more than once per keystroke or the pass losing its one-column
    /// shape, not a drift of tens of percent.
    const PER_ITEM_BOUND: Duration = Duration::from_nanos(900);

    /// The first character typed into an open picker is the picker's most
    /// expensive keystroke: nucleo moves the pattern to `Rescore` and scores
    /// every resident item, so the cost a person waits through is the corpus
    /// size times whatever one item costs. The bound is stated per item
    /// rather than per pass because the corpus is what the pass is linear
    /// in, so the same number holds whatever size corpus a later fixture
    /// hands it.
    #[test]
    fn a_keystroke_rescores_the_corpus_within_its_per_item_bound() {
        const CORPUS: usize = 100_000;
        let bound = view_test_support::host_deadline(PER_ITEM_BOUND * (CORPUS as u32 + 1));
        // the permit is taken first so the session drops before the slot
        // frees (bindings drop in reverse declaration order), and the
        // session itself comes from the production constructor: the pool
        // this pass runs on has to be the pool a keystroke runs on
        let _serial = session_serial::acquire();
        let mut session = Session::new(Source::Buffers);
        let injector = session.nucleo.injector();
        for i in 0..CORPUS {
            injector.push(
                PickerItem::new(format!("d{}/zf{i}.txt", i / 1000)),
                |item, cols| {
                    cols[0] = item.label.as_str().into();
                },
            );
        }
        // the one label carrying an `a`: every other label is digits and
        // `dzftx`, so the needle below matches exactly this row and the pass
        // still has to look at all of the others to know that
        injector.push(PickerItem::new("qa.txt"), |item, cols| {
            cols[0] = item.label.as_str().into();
        });
        while session.nucleo.tick(TICK_BUDGET_MS).running {}
        assert_eq!(
            session.nucleo.snapshot().item_count(),
            CORPUS as u32 + 1,
            "the corpus did not finish ingesting, so the pass below would \
             score fewer items than it is bounded for"
        );

        let started = Instant::now();
        session
            .nucleo
            .pattern
            .reparse(0, "a", CaseMatching::Smart, Normalization::Smart, false);
        while session.nucleo.tick(TICK_BUDGET_MS).running {}
        let pass = started.elapsed();

        assert_eq!(
            session.nucleo.snapshot().matched_item_count(),
            1,
            "the pass answered with the wrong set, so its timing is not the \
             timing of a full rescore"
        );
        // cargo captures this on a pass, so it is what a `-- --nocapture`
        // run reads when a host wants its own headroom; the assert below
        // carries the same two numbers on the way down
        eprintln!(
            "one keystroke's rescore of {CORPUS} items: {pass:?}, {}ns per item, bound {bound:?}",
            pass.as_nanos() / (CORPUS as u128 + 1),
        );
        assert!(
            pass <= bound,
            "one keystroke's rescore of {CORPUS} items took {pass:?} against \
             a bound of {bound:?} ({}ns per item, bound {}ns): the pool this \
             pass runs on or the per-item cost inside it has regressed",
            pass.as_nanos() / (CORPUS as u128 + 1),
            PER_ITEM_BOUND.as_nanos(),
        );
    }

    #[test]
    fn char_to_byte_offsets_shifts_past_multibyte_characters() {
        // "cafe" with a trailing accented e (2 bytes): a char index of 3
        // (the accented character) must map to byte 3, and any wanted index
        // past it would be off by one if this walked bytes instead of chars
        let offsets = char_to_byte_offsets("caf\u{e9}", &[0, 3]);
        assert_eq!(offsets, vec![0, 3]);
    }

    #[test]
    fn a_full_query_round_trip_streams_a_ranked_result() {
        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(16);
        // bounded (see `spawn_bounded`'s doc): a two-item fixture needs no
        // real matching throughput, so this keeps its session out of the
        // near-dozen-pool contention --test-threads-parallel runs of this
        // module otherwise create
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        req_tx
            .send(WorkerRequest::Query(MatchRequest {
                generation: 1,
                needle: "buf".to_string(),
                source: Source::Buffers,
                resolved: Some(vec![
                    PickerItem::new("src/buffer.rs"),
                    PickerItem::new("README.md"),
                ]),
            }))
            .expect("worker channel closed");
        let msg = msg_rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("no PickerResults within 5s");
        match msg {
            Msg::PickerResults { generation, items } => {
                assert_eq!(generation, 1);
                assert!(items.iter().any(|item| item.label == "src/buffer.rs"));
            }
            other => panic!("expected Msg::PickerResults, got {other:?}"),
        }
    }

    /// The picker-scan budget's falsifiable streaming check (spec: results
    /// while scanning, never scan-then-show): a non-empty, ranked result
    /// set observed before a 1,000,000-entry scan thread has exited. Drives
    /// this module's own tick/stream loop (`stream_until_preempted`,
    /// `build_results`) directly against a synthetic, staggered producer
    /// instead of a literal on-disk fixture of a million files -- creating
    /// that many real files is not itself the property under test; nucleo's
    /// own tick/snapshot streaming contract is, layered under this module's
    /// generation tagging and byte-offset conversion. `sources::spawn_file_scan`
    /// (exercised by the `Source::Files` production path) feeds the same
    /// `Injector` this producer feeds directly.
    #[test]
    fn a_result_set_streams_before_a_million_entry_scan_finishes() {
        // bounded (see `spawn_bounded`'s doc): the property under test is
        // tick/snapshot streaming cadence against a throttled producer, not
        // raw match throughput, so a single matcher thread proves it just as
        // well while keeping this session out of the near-dozen-pool
        // contention --test-threads-parallel runs of this module otherwise
        // create
        let (_serial, mut session) = new_bounded_serial(
            Source::Files {
                root: std::path::PathBuf::from("/synthetic"),
            },
            1,
        );
        let injector = session.nucleo.injector();
        let producer = std::thread::spawn(move || {
            for i in 0..1_000_000u32 {
                injector.push(PickerItem::new(format!("file-{i}.rs")), |item, cols| {
                    cols[0] = item.label.as_str().into();
                });
                if i % 2_000 == 0 {
                    std::thread::sleep(Duration::from_micros(300));
                }
            }
        });
        session
            .nucleo
            .pattern
            .reparse(0, "file", CaseMatching::Smart, Normalization::Smart, false);

        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(30));
        let mut saw_results_while_running = false;
        loop {
            let status = session.nucleo.tick(TICK_BUDGET_MS);
            if status.changed {
                let items = build_results(&mut session);
                if !items.is_empty() && !producer.is_finished() {
                    saw_results_while_running = true;
                    break;
                }
            }
            if !status.running && producer.is_finished() {
                break;
            }
            if Instant::now() > deadline {
                break;
            }
        }
        assert!(
            saw_results_while_running,
            "expected a non-empty ranked result set before the 1,000,000-entry \
             scan thread exited"
        );
        producer.join().expect("producer thread panicked");
    }

    /// A real, on-disk tree under the workspace's own `target/tmp` (reached
    /// via `CARGO_MANIFEST_DIR` rather than the shared system temp
    /// directory, since `CARGO_TARGET_TMPDIR` is only set for
    /// integration-test/bench binaries, never for a `#[cfg(test)]` unit
    /// test inside a lib target -- see `build()` below). Flat, and filled
    /// with content matching the needle the live-grep cancellation test
    /// searches for, so one fixture serves both the `Files` walks (which
    /// only enumerate paths) and the `LiveGrep` walk (which has to read and
    /// match content for a cancellation mid-scan to mean anything). Its
    /// size carries no part of the property under test -- the
    /// [`view_test_support::ScanGate`] the tests hold its walker on does
    /// -- so it need only leave entries unvisited behind the gate. Removed
    /// on drop.
    struct CancelTestTree {
        root: std::path::PathBuf,
    }

    /// Files in a [`CancelTestTree`]: comfortably more than
    /// [`GATE_PARKS_AT`] consults, so a walker that ignored its cancel flag
    /// has several entries left to consult the gate about, and small enough
    /// that building the tree costs nothing worth measuring.
    const CANCEL_TREE_FILES: u32 = 8;

    /// Which consult parks the walker on its [`view_test_support::ScanGate`].
    /// `ignore`'s walk yields the root itself before the files under it, so
    /// parking on the fourth leaves at least two files behind the gate;
    /// every test that parks then asserts the injected count is non-zero,
    /// so a walk order that stopped holding that would fail by name rather
    /// than quietly test nothing.
    const GATE_PARKS_AT: usize = 4;

    impl CancelTestTree {
        fn build() -> Self {
            let nonce = format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default()
            );
            // `CARGO_TARGET_TMPDIR` is integration-test-only (cargo never
            // populates it for a `#[cfg(test)]` unit test inside a lib
            // target), so this reaches the workspace's own `target/`
            // through `CARGO_MANIFEST_DIR` instead -- always set at compile
            // time, for every target, including under `cargo clippy`
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .join(format!("picker-cancel-{nonce}"));
            std::fs::create_dir_all(&root).expect("create synthetic cancel-test dir");
            for f in 0..CANCEL_TREE_FILES {
                let body = "one target line\nanother target line\nno match here\n";
                std::fs::write(root.join(format!("f{f}.rs")), body)
                    .expect("create synthetic cancel-test file");
            }
            Self { root }
        }
    }

    impl Drop for CancelTestTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A falsifiable cancellation check: starts a real `Files` scan, holds
    /// its walker mid-walk on a [`view_test_support::ScanGate`], replaces the session the way
    /// `run()` does on every request whose source no longer matches the
    /// cached one, then releases the walker and joins it -- proving the old
    /// session's walker actually stopped rather than running on in the
    /// background pushing into an injector nothing reads anymore. The gate
    /// is what makes that a fact rather than a race: the walker consults it
    /// ahead of every entry, so a walker that honoured the cancel flag
    /// records no consult after the release and one that ignored it records
    /// at least one. Disabling the `cancel` check in
    /// `sources::spawn_file_scan` makes this fail by name.
    #[test]
    fn replacing_a_session_cancels_its_files_scan_in_flight() {
        let tree = CancelTestTree::build();
        let (gate, pace) = view_test_support::ScanGate::new(GATE_PARKS_AT);
        let serial = session_serial::acquire();
        let mut session: Option<Session> = None;
        // bounded (see `spawn_bounded`'s doc): this test never reparses a
        // pattern, so nucleo's own matcher pool does no work at all here --
        // an unbounded session still paid for spinning up a near-dozen-thread
        // rayon pool it never used, pure contention this module's
        // --test-threads-parallel runs otherwise pay for nothing
        ensure_session_bounded_serial(
            &serial,
            &mut session,
            &Source::Files {
                root: tree.root.clone(),
            },
            1,
        );
        let active = session
            .as_mut()
            .expect("ensure_session_bounded always populates session");
        active.scan_pace = Some(pace);
        let injector = active.nucleo.injector();
        seed_or_scan(active, None, "");
        let scan = active
            .scan_handle
            .take()
            .expect("seed_or_scan must have spawned the Files scan");

        gate.wait_until_parked();
        assert!(
            injector.injected_items() > 0,
            "the gate must park the walker with items already pushed, or no \
             scan in flight is under test"
        );

        // the shape `run()` takes on every request whose source no longer
        // matches the cached one: replaces the session outright, which must
        // drop -- and so cancel -- the old one's still-running Files scan
        ensure_session_bounded_serial(&serial, &mut session, &Source::Buffers, 1);

        gate.release();
        scan.join().expect("files scan thread panicked");
        assert_eq!(
            gate.steps_after_release(),
            0,
            "expected the old session's walker to end its walk at the cancel \
             check it was held on once the session was replaced, but it went \
             on to take further entries"
        );
    }

    /// The same falsifiable check as `replacing_a_session_cancels_its_
    /// files_scan_in_flight`, but for the close path (`Effect::PickerClose`
    /// -> `WorkerRequest::Close`) instead of a session replaced by a later,
    /// differently-sourced query: closing the picker overlay is the
    /// dominant real way a user abandons a huge scan, and unlike a
    /// replacement it may never be followed by another query at all, so it
    /// cannot rely on that path to eventually cancel the walker. Calls
    /// `close_session` directly rather than driving the real `spawn`/`run`
    /// channel loop, the same directness `replacing_a_session_cancels_its_
    /// files_scan_in_flight` uses -- and `run`'s own `WorkerRequest::Close`
    /// arm calls this exact function, so the test exercises production
    /// code rather than a look-alike. Disabling the `cancel` check in
    /// `sources::spawn_file_scan` makes this fail by name the same way.
    #[test]
    fn closing_the_picker_cancels_its_files_scan_in_flight() {
        let tree = CancelTestTree::build();
        let (gate, pace) = view_test_support::ScanGate::new(GATE_PARKS_AT);
        let serial = session_serial::acquire();
        let mut session: Option<Session> = None;
        // bounded (see `spawn_bounded`'s doc): this test never reparses a
        // pattern, so nucleo's own matcher pool does no work at all here --
        // an unbounded session still paid for spinning up a near-dozen-thread
        // rayon pool it never used, pure contention this module's
        // --test-threads-parallel runs otherwise pay for nothing
        ensure_session_bounded_serial(
            &serial,
            &mut session,
            &Source::Files {
                root: tree.root.clone(),
            },
            1,
        );
        let active = session
            .as_mut()
            .expect("ensure_session_bounded always populates session");
        active.scan_pace = Some(pace);
        let injector = active.nucleo.injector();
        seed_or_scan(active, None, "");
        let scan = active
            .scan_handle
            .take()
            .expect("seed_or_scan must have spawned the Files scan");

        gate.wait_until_parked();
        assert!(
            injector.injected_items() > 0,
            "the gate must park the walker with items already pushed, or no \
             scan in flight is under test"
        );

        // the shape `run()` takes on a `WorkerRequest::Close`: drops the
        // session outright, which must cancel the old one's still-running
        // Files scan the same way a replacement does
        close_session(&mut session);
        assert!(
            session.is_none(),
            "close_session must leave no session behind"
        );

        gate.release();
        scan.join().expect("files scan thread panicked");
        assert_eq!(
            gate.steps_after_release(),
            0,
            "expected the walker to end its walk at the cancel check it was \
             held on once the picker was closed, but it went on to take \
             further entries"
        );
    }

    /// The same falsifiable cancellation shape
    /// `replacing_a_session_cancels_its_files_scan_in_flight` proves for
    /// `Files`, for `LiveGrep`'s own per-query restart instead of a
    /// session-replacement teardown: a second query against the *same*
    /// `LiveGrep` session must stop the first query's still-running scan,
    /// not let it keep pushing matches for a needle the picker no longer
    /// shows. Disabling the `cancel` check in `sources::spawn_live_grep_scan`
    /// makes this fail by name, the same way disabling it in
    /// `spawn_file_scan` makes the `Files` cancellation tests fail.
    #[test]
    fn a_new_live_grep_query_cancels_the_previous_scan_in_flight() {
        let tree = CancelTestTree::build();
        let (gate, pace) = view_test_support::ScanGate::new(GATE_PARKS_AT);
        let serial = session_serial::acquire();
        let mut session: Option<Session> = None;
        // bounded (see `Session::new_bounded`'s doc): this test asserts on
        // injected-item counts, not match throughput, so it needs no real
        // matching width and stays out of the near-dozen-pool contention
        // --test-threads-parallel runs of this module otherwise create
        ensure_session_bounded_serial(
            &serial,
            &mut session,
            &Source::LiveGrep {
                root: tree.root.clone(),
            },
            1,
        );
        let active = session
            .as_mut()
            .expect("ensure_session always populates session");
        active.scan_pace = Some(pace);
        seed_or_scan(active, None, "target");
        // obtained AFTER the scan starts, not before: `Nucleo::restart`
        // (which `seed_or_scan`'s `LiveGrep` arm calls on every query, see
        // `restart_live_grep`) disconnects any injector handle acquired
        // ahead of it from the instance the new scan actually pushes into
        // -- `seed_resolved`'s own restart-then-`injector()` order is the
        // same precedent.
        let injector = active.nucleo.injector();
        let scan = active
            .scan_handle
            .take()
            .expect("seed_or_scan must have spawned the LiveGrep scan");

        gate.wait_until_parked();
        assert!(
            injector.injected_items() > 0,
            "the gate must park the walker with matches already pushed, or no \
             scan in flight is under test"
        );

        // only the scan being cancelled is under test: the follow-up query
        // spawns a walker of its own, and its consults would read as the
        // held one having resumed
        active.scan_pace = None;
        // the shape `run()` takes on every subsequent query against a
        // session whose source is unchanged: `seed_or_scan` itself must
        // cancel the previous query's scan before starting the new one
        seed_or_scan(active, None, "no-such-needle-anywhere");

        gate.release();
        scan.join().expect("live-grep scan thread panicked");
        assert_eq!(
            gate.steps_after_release(),
            0,
            "expected the first query's walker to end its walk at the cancel \
             check it was held on once a new query preempted it, but it went \
             on to take further entries"
        );
    }

    /// Drains `msg_rx` until a `Msg::PickerResults` with at least one item
    /// arrives within `budget`, returning the labels found -- shared by the
    /// two `escape_nucleo_atom_syntax` regression tests below, since both
    /// need the same "wait for real streamed results, not the first
    /// (possibly empty) batch" shape `a_full_query_round_trip_streams_a_ranked_result`
    /// gets away without because its fixture is small enough to settle in
    /// one tick.
    ///
    /// Returns `Err` with a timeout report rather than an empty `Vec` once
    /// `budget` runs out: a silent empty return read identically to "the
    /// query genuinely matched nothing", which is exactly the ambiguity a
    /// flaky run of either caller left no way to tell apart. The report
    /// names the elapsed wait and the last (possibly empty) batch actually
    /// seen, so results that just never grew non-empty read differently
    /// from nothing arriving on the channel at all -- and each caller
    /// panics with `sources::scan_probe::report` for its own needle
    /// attached, because which leg starved (the scan thread, the walk, or
    /// the matcher) is only recorded on the scan's side of the injector.
    fn wait_for_non_empty_results(
        msg_rx: &mpsc::Receiver<Msg>,
        budget: Duration,
    ) -> Result<Vec<String>, String> {
        let start = Instant::now();
        let deadline = start + budget;
        let mut last_batch: Option<Vec<String>> = None;
        while Instant::now() < deadline {
            let Ok(msg) =
                msg_rx.recv_timeout(view_test_support::host_deadline(Duration::from_millis(200)))
            else {
                continue;
            };
            if let Msg::PickerResults { items, .. } = msg {
                let labels: Vec<String> = items.into_iter().map(|item| item.label).collect();
                if !labels.is_empty() {
                    return Ok(labels);
                }
                last_batch = Some(labels);
            }
        }
        Err(format!(
            "wait_for_non_empty_results timed out after {:?} waiting for a non-empty \
             Msg::PickerResults; last batch seen: {last_batch:?}",
            start.elapsed()
        ))
    }

    /// Before `handle_query` escaped a `LiveGrep` needle for nucleo,
    /// `nucleo_matcher::pattern::Atom::parse` read this query's leading `!`
    /// as its own negation syntax ("must not contain `=`"), so a needle
    /// that legitimately matched real lines on disk streamed back zero
    /// results. Reverting `handle_query`'s `Source::LiveGrep` branch to feed
    /// nucleo the raw needle (instead of `escape_nucleo_atom_syntax`'s
    /// output) makes this fail by name.
    #[test]
    fn a_live_grep_bang_equals_query_still_matches() {
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("picker-grep-nucleo-bang-{nonce}"));
        std::fs::create_dir_all(&root).expect("create test root");
        std::fs::write(root.join("fixture.txt"), "let ok = a != b;\n").expect("write test fixture");

        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(16);
        // bounded (see `spawn_bounded`'s doc): the fixture is one line, so
        // a single matcher thread settles it instantly, and this keeps the
        // near-dozen sessions --test-threads runs concurrently from
        // oversubscribing the host
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        req_tx
            .send(WorkerRequest::Query(MatchRequest {
                generation: 1,
                needle: "!=".to_string(),
                source: Source::LiveGrep { root: root.clone() },
                resolved: None,
            }))
            .expect("worker channel closed");

        // 60s rather than this file's usual 30s: this budget covers both a
        // real on-disk grep walk and nucleo's own match/tick loop, so it
        // needs more headroom against host CPU contention than a
        // synthetic, disk-free producer does (see
        // `a_result_set_streams_before_a_million_entry_scan_finishes`,
        // which keeps 30s). Reproduced failing at both 30s and 45s under
        // this host's own baseline load (observed load average ~14 on 12
        // cores with swap already near capacity, independent of any
        // concurrent build this test loop itself added) even with the
        // bounded matcher session already in place, since a shared host
        // already past its CPU budget can starve the walker thread
        // regardless of how few matcher threads this session opens.
        let labels =
            wait_for_non_empty_results(&msg_rx, Duration::from_secs(60)).unwrap_or_else(|report| {
                panic!(
                    "{report}\nscan-side events for this needle: {}",
                    sources::scan_probe::report("!=")
                )
            });
        assert!(
            labels.iter().any(|label| label.contains("!=")),
            "expected a result matching the literal `!=` query, got {labels:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The postfix-anchor sibling of the bang-equals regression above:
    /// nucleo's `Atom::parse` reads a word-trailing `$` as "must end with"
    /// rather than a literal dollar sign, so a needle ending in `$` matched
    /// real lines on disk but streamed back zero results before this
    /// needle was escaped for nucleo. Reverting `handle_query`'s
    /// `Source::LiveGrep` branch to feed nucleo the raw needle makes this
    /// fail by name.
    #[test]
    fn a_live_grep_trailing_dollar_query_still_matches() {
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("picker-grep-nucleo-dollar-{nonce}"));
        std::fs::create_dir_all(&root).expect("create test root");
        std::fs::write(root.join("fixture.txt"), "let price = cost$;\n")
            .expect("write test fixture");

        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(16);
        // bounded (see `spawn_bounded`'s doc): the fixture is one line, so
        // a single matcher thread settles it instantly, and this keeps the
        // near-dozen sessions --test-threads runs concurrently from
        // oversubscribing the host
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        req_tx
            .send(WorkerRequest::Query(MatchRequest {
                generation: 1,
                needle: "cost$".to_string(),
                source: Source::LiveGrep { root: root.clone() },
                resolved: None,
            }))
            .expect("worker channel closed");

        // 60s rather than this file's usual 30s -- see the bang-equals
        // test above for why a real on-disk grep test needs more headroom
        // than a synthetic producer under host CPU contention.
        let labels =
            wait_for_non_empty_results(&msg_rx, Duration::from_secs(60)).unwrap_or_else(|report| {
                panic!(
                    "{report}\nscan-side events for this needle: {}",
                    sources::scan_probe::report("cost$")
                )
            });
        assert!(
            labels.iter().any(|label| label.contains("cost$")),
            "expected a result matching the literal trailing-`$` query, got {labels:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Diagnostic timeline for the starvation class the two live-grep
    /// regression tests above intermittently hit on a cold two-core Windows
    /// host: a one-line fixture streams zero results for a full 60s budget,
    /// then the identical rerun passes. Their shared timeout panic cannot
    /// separate the three mechanisms that all read as "empty forever" from
    /// the receiving end, so this drives the same session pipeline
    /// (`restart_live_grep`, the escaped reparse, a tick loop as hot as
    /// `stream_until_preempted`'s) with the internals in view, recording a
    /// transition whenever the item count, match count or scan liveness
    /// changes:
    ///
    /// - `scan_done` never turning true: the scan thread is stalled in the
    ///   walk or a read.
    /// - `scan_done=true` with `items` still zero: the walker filtered the
    ///   fixture out or the searcher missed it, and the walker re-run in
    ///   the panic message shows what the walk sees after the fact.
    /// - `items` nonzero with `matched` stuck at zero: nucleo's own tick
    ///   pipeline stalled after the injector was fed.
    ///
    /// Ignored by default because a green run proves nothing about an
    /// intermittent class -- run it explicitly, repeatedly, on the host
    /// under suspicion (`--include-ignored` inside the full suite
    /// reproduces the contention the regression tests fail under).
    #[test]
    #[ignore = "diagnostic for the live-grep starvation class; run explicitly on the host under suspicion"]
    fn live_grep_starvation_timeline() {
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("picker-grep-starvation-{nonce}"));
        std::fs::create_dir_all(&root).expect("create test root");
        // `diag$` rather than the regression tests' own `cost$`: the scan
        // probe's event log is keyed by needle, and sharing a key would
        // interleave this scan's events into a failing regression test's
        // report
        std::fs::write(root.join("fixture.txt"), "let price = diag$;\n")
            .expect("write test fixture");

        let start = Instant::now();
        // 75s: past the regression tests' own 60s budget, so any starvation
        // that would fail them is fully inside this window
        let deadline = start + Duration::from_secs(75);
        let (_serial, mut session) = new_bounded_serial(Source::LiveGrep { root: root.clone() }, 1);
        restart_live_grep(&mut session, root.clone(), "diag$");
        session.nucleo.pattern.reparse(
            0,
            &escape_nucleo_atom_syntax("diag$"),
            CaseMatching::Smart,
            Normalization::Smart,
            false,
        );

        let mut timeline: Vec<String> = Vec::new();
        let mut last_state = String::new();
        let mut last_entry = start;
        let mut matched = 0u32;
        while Instant::now() < deadline {
            let status = session.nucleo.tick(TICK_BUDGET_MS);
            let items = session.nucleo.snapshot().item_count();
            matched = session.nucleo.snapshot().matched_item_count();
            let scan_done = session
                .scan_handle
                .as_ref()
                .is_none_or(std::thread::JoinHandle::is_finished);
            let state = format!(
                "items={items} matched={matched} changed={} running={} scan_done={scan_done}",
                status.changed, status.running
            );
            let now = Instant::now();
            // transitions plus a 5s heartbeat: the loop spins as hot as
            // `stream_until_preempted` (no sleep -- a sleep here would
            // hide a starvation caused by the spin itself), so recording
            // every pass would swamp the output
            if state != last_state || now.duration_since(last_entry) >= Duration::from_secs(5) {
                timeline.push(format!("t={:>6}ms {state}", start.elapsed().as_millis()));
                last_state = state;
                last_entry = now;
            }
            if matched > 0 {
                break;
            }
        }

        if matched == 0 {
            let walked: Vec<String> = ignore::WalkBuilder::new(&root)
                .build()
                .filter_map(Result::ok)
                .map(|entry| entry.path().display().to_string())
                .collect();
            let fixture = std::fs::read_to_string(root.join("fixture.txt"));
            panic!(
                "live-grep starved after {:?};\nscan-side events: {}\nwalker re-run sees: \
                 {walked:?}\nfixture read: {fixture:?}\ntimeline:\n{}",
                start.elapsed(),
                sources::scan_probe::report("diag$"),
                timeline.join("\n")
            );
        }
        eprintln!("live-grep timeline settled:\n{}", timeline.join("\n"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The starvation class above, forced rather than waited for: an
    /// injector push that lands after a tick has already computed
    /// `Status::running` from a stale item count, with the scan thread
    /// gone by the time the loop reads its liveness. Both halves of
    /// `stream_until_preempted`'s no-work exit then read true while a real
    /// match sits unmatched in the injector, which is how a one-line
    /// fixture streamed empty batches for a whole 60s budget on the two-core
    /// Windows mirror.
    ///
    /// Deterministic where the on-disk regressions are roughly 1-in-4 on a
    /// cold rebuild, because both sides of the window are pinned instead of
    /// raced: the scan handle is a thread that has already run to
    /// completion, so the liveness read cannot come out any other way, and
    /// the push is placed in the `scan_race_window` seam, which runs
    /// between the tick and that read. Pushing from the loop's own thread
    /// makes the reproduction stronger, not weaker: even with the push
    /// perfectly visible in program order, the exit arm still fires on the
    /// pre-push count `tick` captured, which is the whole defect. Letting
    /// the exit arm consult the liveness read from its own pass (instead of
    /// a reap that preceded the tick) makes this fail by name, with no
    /// results ever streamed.
    #[test]
    fn a_scan_push_landing_after_the_tick_still_reaches_the_picker() {
        // bounded (see `spawn_bounded`'s doc): one synthetic item needs no
        // matching throughput, and the session stays out of the pool
        // contention a --test-threads-parallel run of this module creates
        let (_serial, mut session) = new_bounded_serial(
            Source::LiveGrep {
                root: std::path::PathBuf::from("/synthetic"),
            },
            1,
        );
        session.nucleo.pattern.reparse(
            0,
            "needle",
            CaseMatching::Smart,
            Normalization::Smart,
            false,
        );
        // settle the pattern against the still-empty corpus first, so the
        // pass that fires the seam below is one whose tick has already
        // reported no work left. That is the exact state the exit arm
        // mishandles, and pinning it keeps the reproduction independent of
        // how quickly the host schedules nucleo's first pattern pass.
        let settle_deadline =
            Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        loop {
            let status = session.nucleo.tick(TICK_BUDGET_MS);
            if !status.running {
                break;
            }
            assert!(
                Instant::now() < settle_deadline,
                "nucleo never settled against the empty corpus"
            );
        }

        let scan = std::thread::spawn(|| {});
        let finish_deadline =
            Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        while !scan.is_finished() {
            assert!(
                Instant::now() < finish_deadline,
                "the empty stand-in scan thread never finished"
            );
            std::thread::yield_now();
        }
        session.scan_handle = Some(scan);

        let injector = session.nucleo.injector();
        let pushed = AtomicBool::new(false);
        session.scan_race_window = Some(Box::new(move || {
            if pushed.swap(true, Ordering::AcqRel) {
                return;
            }
            injector.push(
                PickerItem::new("src/lib.rs:1: let needle = 1;"),
                |item, cols| {
                    cols[0] = item.label.as_str().into();
                },
            );
        }));

        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(64);
        // a stuck loop must fail this test, never hang the suite: the only
        // other way out of `stream_until_preempted` is a request arriving,
        // so the guard sends one rather than sleeping in the test body
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let guard = std::thread::spawn(move || {
            if let Err(mpsc::RecvTimeoutError::Timeout) =
                done_rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(30)))
            {
                let _ = req_tx.send(WorkerRequest::Close);
            }
        });

        let outcome = stream_until_preempted(&mut session, 9, &req_rx, &msg_tx);
        drop(done_tx);
        guard.join().expect("stream loop guard thread panicked");

        let labels: Vec<String> = msg_rx
            .try_iter()
            .filter_map(|msg| match msg {
                Msg::PickerResults { items, .. } => Some(items),
                _ => None,
            })
            .flatten()
            .map(|item| item.label)
            .collect();
        assert!(
            outcome.is_none(),
            "the stream loop never settled on its own, got {}",
            labels.len()
        );
        assert!(
            labels.iter().any(|label| label.contains("needle")),
            "expected the item pushed between the tick and the scan-liveness \
             read to be matched and streamed, got {labels:?}"
        );
    }

    /// The highlight-attribution half of the colon-path fix: the fixture's
    /// directory name itself contains the query text, so before
    /// `spawn_live_grep_scan` restricted the matcher column to
    /// `label[match_start..]` and `build_results` shifted the returned
    /// offsets back by `match_start`, nucleo could attribute a match to
    /// characters inside the `path:line: ` prefix (here, "needle" inside
    /// "needle-dir") as readily as inside the matched text itself. Every
    /// index a real streamed result carries must land at or past its own
    /// `match_start` -- i.e. inside the matched text, never the prefix.
    #[test]
    fn a_live_grep_match_highlight_never_lands_inside_the_path_prefix() {
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("picker-grep-prefix-highlight-{nonce}"));
        std::fs::create_dir_all(root.join("needle-dir")).expect("create test root");
        std::fs::write(
            root.join("needle-dir").join("f.txt"),
            "this line has needle in it\n",
        )
        .expect("write test fixture");

        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(16);
        // bounded (see `spawn_bounded`'s doc): the fixture is one line, so
        // a single matcher thread settles it instantly, and this keeps the
        // near-dozen sessions --test-threads runs concurrently from
        // oversubscribing the host
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        req_tx
            .send(WorkerRequest::Query(MatchRequest {
                generation: 1,
                needle: "needle".to_string(),
                source: Source::LiveGrep { root: root.clone() },
                resolved: None,
            }))
            .expect("worker channel closed");

        // 60s rather than this file's usual 30s -- see the bang-equals
        // test above for why a real on-disk grep test needs more headroom
        // than a synthetic producer under host CPU contention.
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(60));
        let mut items = Vec::new();
        while Instant::now() < deadline {
            let Ok(msg) =
                msg_rx.recv_timeout(view_test_support::host_deadline(Duration::from_millis(200)))
            else {
                continue;
            };
            if let Msg::PickerResults { items: batch, .. } = msg {
                if !batch.is_empty() {
                    items = batch;
                    break;
                }
            }
        }
        assert!(
            !items.is_empty(),
            "expected at least one streamed result within 60s"
        );
        for item in &items {
            assert!(
                !item.indices.is_empty(),
                "a streamed grep row carries the bytes the needle matched: {item:?}"
            );
            for &idx in &item.indices {
                assert!(
                    idx as usize >= item.match_start,
                    "match index {idx} landed inside the {:?} prefix \
                     (match_start={}) of label {:?}",
                    &item.label[..item.match_start],
                    item.match_start,
                    item.label
                );
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A grep row highlights every place its text holds the needle. A
    /// fuzzy pick of one occurrence chose the later of two here, past the
    /// width a results column shows, and the row painted with no match.
    #[test]
    fn a_live_grep_row_highlights_every_occurrence_of_the_needle() {
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("picker-grep-typed-highlight-{nonce}"));
        std::fs::create_dir_all(&root).expect("create test root");
        std::fs::write(
            root.join("f.rs"),
            "    (\"BUFFER_LIST_CHUNK\", BUFFER_LIST_CHUNK),\n",
        )
        .expect("write test fixture");

        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(64);
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        let needle = "BUFFER_LIST_CHUNK";
        let last = 1;
        req_tx
            .send(WorkerRequest::Query(MatchRequest {
                generation: last,
                needle: needle.to_string(),
                source: Source::LiveGrep { root: root.clone() },
                resolved: None,
            }))
            .expect("worker channel closed");

        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(60));
        let mut items = Vec::new();
        while Instant::now() < deadline {
            let Ok(msg) =
                msg_rx.recv_timeout(view_test_support::host_deadline(Duration::from_millis(200)))
            else {
                continue;
            };
            if let Msg::PickerResults {
                generation,
                items: batch,
            } = msg
            {
                if generation == last && !batch.is_empty() {
                    items = batch;
                    break;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        let item = items.first().expect("a streamed row within 60s");
        let expected: Vec<u32> = item
            .label
            .match_indices(needle)
            .flat_map(|(at, _)| at..at + needle.len())
            .map(|b| b as u32)
            .collect();
        assert_eq!(expected.len(), 2 * needle.len(), "{item:?}");
        assert_eq!(item.indices, expected, "{item:?}");
    }

    #[test]
    fn escape_nucleo_atom_syntax_escapes_word_leading_and_trailing_specials() {
        assert_eq!(escape_nucleo_atom_syntax("!="), "\\!=");
        assert_eq!(escape_nucleo_atom_syntax("cost$"), "cost\\$");
        assert_eq!(escape_nucleo_atom_syntax("^anchor"), "\\^anchor");
        assert_eq!(escape_nucleo_atom_syntax("'substr"), "\\'substr");
        assert_eq!(
            escape_nucleo_atom_syntax("a!b end$ !start"),
            "a!b end\\$ \\!start",
            "an interior `!` needs no escaping, only a word-leading one; a \
             `$` only needs escaping when it trails its word, not when it \
             leads one"
        );
        assert_eq!(
            escape_nucleo_atom_syntax("plain query"),
            "plain query",
            "a needle with no special characters is returned unchanged"
        );
    }

    /// Spec 3.1's picker-match row (keystroke -> first results painted,
    /// 100k resident entries, at the spec's own bound) measured once here
    /// and recorded in
    /// the commit description; a paired, class-gated bench-suite scenario
    /// enforces this budget going forward. "Resident" means the corpus is
    /// fully matched before the timer starts: the cost under measurement is
    /// one incremental re-match against an already-settled 100k-item
    /// snapshot, not the one-time cost of loading it.
    #[test]
    fn keystroke_to_first_results_at_100k_resident_entries() {
        // bounded (see `spawn_bounded`'s doc): the assertions below are a
        // generous, deadline-based sanity ceiling, not the gated perf number
        // (that lives in the paired, class-gated bench suite instead), so a
        // single matcher thread stays well inside budget while keeping this
        // session out of the near-dozen-pool contention --test-threads-
        // parallel runs of this module otherwise create
        let (_serial, mut session) = new_bounded_serial(Source::Buffers, 1);
        let injector = session.nucleo.injector();
        for i in 0..100_000u32 {
            injector.push(
                PickerItem::new(format!("crates/view-core/src/native/picker_{i}.rs")),
                |item, cols| cols[0] = item.label.as_str().into(),
            );
        }
        session
            .nucleo
            .pattern
            .reparse(0, "", CaseMatching::Smart, Normalization::Smart, false);
        let settle_deadline =
            Instant::now() + view_test_support::host_deadline(Duration::from_secs(30));
        loop {
            session.nucleo.tick(TICK_BUDGET_MS);
            if session.nucleo.snapshot().matched_item_count() == 100_000 {
                break;
            }
            assert!(
                Instant::now() < settle_deadline,
                "100k-entry corpus never fully settled"
            );
        }

        let start = Instant::now();
        session.nucleo.pattern.reparse(
            0,
            "picker_42",
            CaseMatching::Smart,
            Normalization::Smart,
            false,
        );
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
        let items = loop {
            let status = session.nucleo.tick(TICK_BUDGET_MS);
            if status.changed {
                let items = build_results(&mut session);
                if !items.is_empty() {
                    break items;
                }
            }
            assert!(
                Instant::now() < deadline,
                "no results for the keystroke query within 5s"
            );
        };
        let elapsed = start.elapsed();
        assert!(items.iter().any(|item| item.label.contains("picker_42")));
        // a generous, debug-build-safe sanity ceiling, not the spec's real
        // 16 ms bar -- that number was measured once in release mode for
        // this commit's description (4.550806 ms) and is gated going
        // forward by a paired, class-gated bench-suite scenario, not this
        // unit test; a debug build's unoptimized fuzzy match alone measured
        // 24.924149 ms here, which is why this ceiling is generous rather
        // than the product bar
        assert!(
            elapsed < view_test_support::host_deadline(Duration::from_secs(1)),
            "keystroke -> first results at 100k resident took {elapsed:?}"
        );
    }

    /// The labels of the next result set for `generation` that `done`
    /// accepts, read off the worker's answers within the host deadline.
    fn labels_until(
        rx: &mpsc::Receiver<Msg>,
        generation: u64,
        done: impl Fn(&[String]) -> bool,
    ) -> Vec<String> {
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::PickerResults {
                    generation: g,
                    items,
                }) if g == generation => {
                    let labels: Vec<String> = items.into_iter().map(|i| i.label).collect();
                    if done(&labels) {
                        return labels;
                    }
                }
                Ok(_) => {}
                Err(e) => panic!("no accepted results for {generation}: {e}"),
            }
        }
    }

    fn far_grep(generation: u64, needle: &str, items: Option<Vec<PickerItem>>) -> WorkerRequest {
        WorkerRequest::Query(MatchRequest {
            generation,
            needle: needle.to_string(),
            source: Source::FarGrep {
                root: "/far".to_string(),
            },
            resolved: items,
        })
    }

    /// A far grep's batches add to what its query already holds, and the
    /// next query starts from none of them.
    #[test]
    fn far_grep_batches_add_up_and_a_new_query_starts_empty() {
        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(64);
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        req_tx.send(far_grep(1, "ab", None)).unwrap();
        let first = PickerItem::grep_match("x.rs", 1, "ab one");
        let second = PickerItem::grep_match("y.rs", 2, "two ab");
        req_tx.send(far_grep(1, "ab", Some(vec![first]))).unwrap();
        req_tx.send(far_grep(1, "ab", Some(vec![second]))).unwrap();
        let both = labels_until(&msg_rx, 1, |labels| labels.len() == 2);
        assert!(both.iter().any(|l| l == "x.rs:1: ab one"), "{both:?}");

        let third = PickerItem::grep_match("z.rs", 3, "abc");
        req_tx.send(far_grep(2, "abc", None)).unwrap();
        req_tx.send(far_grep(2, "abc", Some(vec![third]))).unwrap();
        let only = labels_until(&msg_rx, 2, |labels| !labels.is_empty());
        assert_eq!(only, ["z.rs:3: abc"]);
    }

    /// The same text asked again, as a paste of only spaces asks it, is a
    /// new search whose matches replace the first one's.
    #[test]
    fn far_grep_asked_again_with_the_same_text_starts_empty() {
        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(64);
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        let hit = || vec![PickerItem::grep_match("x.rs", 1, "ab one")];
        req_tx.send(far_grep(1, "ab", None)).unwrap();
        req_tx.send(far_grep(1, "ab", Some(hit()))).unwrap();
        assert_eq!(labels_until(&msg_rx, 1, |l| !l.is_empty()).len(), 1);
        req_tx.send(far_grep(2, "ab", None)).unwrap();
        req_tx.send(far_grep(2, "ab", Some(hit()))).unwrap();
        let marker = vec![PickerItem::grep_match("z.rs", 2, "ab two")];
        req_tx.send(far_grep(2, "ab", Some(marker))).unwrap();
        let mut again = labels_until(&msg_rx, 2, |l| l.iter().any(|l| l.starts_with("z.rs")));
        again.sort();
        assert_eq!(again, ["x.rs:1: ab one", "z.rs:2: ab two"]);
    }

    /// A far Files session holds the listing it was handed and walks no
    /// folder of this machine, though its root names one that exists here.
    #[test]
    fn far_files_hold_the_far_listing_and_walk_nothing_here() {
        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::sync_channel(64);
        let _worker = spawn_bounded(req_rx, msg_tx, 1);
        let source = Source::FarFiles {
            root: env!("CARGO_MANIFEST_DIR").to_string(),
        };
        let query = |generation, resolved| {
            WorkerRequest::Query(MatchRequest {
                generation,
                needle: String::new(),
                source: source.clone(),
                resolved,
            })
        };
        req_tx.send(query(1, None)).unwrap();
        req_tx
            .send(query(2, Some(vec![PickerItem::new("far/only.rs")])))
            .unwrap();
        assert_eq!(labels_until(&msg_rx, 2, |l| !l.is_empty()), ["far/only.rs"]);
        req_tx.send(query(3, None)).unwrap();
        assert_eq!(labels_until(&msg_rx, 3, |l| !l.is_empty()), ["far/only.rs"]);
    }
}
