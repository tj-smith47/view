//! Replaces the editor with one brought to a recorded frame.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use view_core::model::Model;
use view_core::msg::{Effect, Msg, RpcCall};
use view_core::native::dvr::{BranchPlan, DvrIoReply};
use view_engine::{Engine, EngineConfig, EngineError, EngineHandle};

use crate::native::NativeSession;
use crate::recovery::{forget_engine, install, Bound, LoopChannels, Restarted};
use crate::startup::AttachFailure;
use crate::wake::LoopSender;

/// A branch being carried out off the loop thread. The editor it replaces
/// keeps its unsaved text's swaps and is stopped on one thread, and the
/// replacement is spawned on another. Each says it is done by waking the
/// loop with [`DvrIoReply::Branching`], and the loop takes the next step in
/// [`advance`]. The loop meanwhile paints the frame the branch was
/// confirmed from and folds every key, so the hold on the screen and
/// `<C-c>` keep working.
pub(crate) struct InFlight {
    plan: Option<BranchPlan>,
    stage: Receiver<Stage>,
    wake: LoopSender,
    /// The swaps kept, once the stop has answered.
    kept: Option<KeptSwaps>,
    /// Whether the replacement was attached on its spawn thread.
    attached: bool,
    /// The grid size the replacement was spawned at.
    size: (u16, u16),
}

/// What a branch's thread answered.
enum Stage {
    /// The editor was stopped, or outlived the stop's bound.
    Stopped { kept: KeptSwaps, copies: SwapCopies },
    /// The replacement was spawned, or could not be. Boxed, since an
    /// engine is several times the size of the stop's answer.
    Started(Box<Result<Engine, AttachFailure>>),
}

/// Starts carrying out `plan` against `engine`: on a thread, keeps the
/// swap of every buffer with unsaved changes in `copies` and stops the
/// editor, waiting for it to exit. Returns at once. The engine's heartbeat
/// is paused, since the stop is asked for.
///
/// # Latency
///
/// Nothing here blocks the loop. The swap writes (`preserve`) and the list
/// of changed buffers' swaps are two requests bounded at 5 s each, and the
/// stop waits up to [`JOB_KILL_GRACE`](view_engine::process::JOB_KILL_GRACE)
/// for the editor to exit and kills it then, all on the thread. A host that
/// refuses the thread has that work run on the loop thread, which then
/// blocks for up to those bounds. [`BRANCH_BOUNDS`] lists each bound on the
/// branch's path.
pub(crate) fn begin(
    engine: &Engine,
    plan: BranchPlan,
    copies: &mut SwapCopies,
    wake: &LoopSender,
) -> InFlight {
    engine.heartbeat.pause();
    let (tx, stage) = mpsc::channel();
    let handle = engine.handle.clone();
    let remote = engine.is_remote();
    let bound = view_engine::process::JOB_KILL_GRACE;
    let reaper = engine.reaper();
    let mut copies = std::mem::replace(copies, SwapCopies::in_dir(None));
    run_off_loop("dvr-branch-stop", wake, tx, move || {
        // the abandoned timeline's swap files go with it: `qa!` deletes
        // them, and the replacement would otherwise stop at the prompt
        // each one raises. A copy waits for the replacement, so the
        // restart after a failed one offers the unsaved text back
        let kept = keep_swaps(&handle, remote, &mut copies);
        let deadline = std::time::Instant::now() + bound;
        let _ = handle.notify("nvim_command", vec!["qa!".into()]);
        let _ = handle.wait_until_settled(bound);
        // nvim closes its connection before it ends its jobs and deletes
        // its swaps, so the stop ends at the exit, bounded past nvim's own
        // kill of its jobs. A child killed at the bound leaves its swaps
        // behind, which the copies stand in for
        if reaper.reap_by(deadline).unwrap_or(true) {
            for (swap, _) in &kept.copied {
                let _ = std::fs::remove_file(swap);
            }
        }
        Stage::Stopped { kept, copies }
    });
    InFlight {
        plan: Some(plan),
        stage,
        wake: wake.clone(),
        kept: None,
        attached: false,
        size: (0, 0),
    }
}

/// The branch in flight, held for as long as the loop may start one.
/// Dropping it ends the replacement that branch spawned and never
/// installed ([`end_unused`]), whether the loop quit or a panic is
/// unwinding through its owner.
#[derive(Default)]
pub(crate) struct FlightSlot(pub(crate) Option<InFlight>);

impl Drop for FlightSlot {
    fn drop(&mut self) {
        if let Some(flight) = self.0.take() {
            end_unused(flight);
        }
    }
}

/// Ends the replacement `flight` spawned and never installed, once the loop
/// has quit and the terminal is restored. A replacement still starting is
/// waited for, within the bounds its spawn meets ([`BRANCH_BOUNDS`]), and
/// its `Drop` gives it the grace a quit gives the editor to end its jobs.
/// Ending it on the spawn thread instead would leave it to the parent-death
/// tie once view exits, which kills it before its jobs have ended.
pub(crate) fn end_unused(flight: InFlight) {
    // no stop has answered, so no replacement was spawned
    if flight.kept.is_none() {
        return;
    }
    if let Ok(Stage::Started(started)) = flight.stage.recv() {
        if let Ok(replacement) = *started {
            drop(replacement);
        }
    }
}

/// Runs `work` on a thread named `name`, sending its answer on `tx` and
/// waking the loop, also when `work` panics. A host that refuses the
/// thread has it run here.
fn run_off_loop<W>(name: &'static str, wake: &LoopSender, tx: mpsc::Sender<Stage>, work: W)
where
    W: FnOnce() -> Stage + Send + 'static,
{
    let slot = Arc::new(Mutex::new(Some((work, tx, wake.clone()))));
    let shared = Arc::clone(&slot);
    if !crate::runtime::spawn_or_log(name, move || run_slot(&shared)) {
        run_slot(&slot);
    }
}

/// Runs the work `slot` holds, once, whichever thread gets to it.
fn run_slot<W: FnOnce() -> Stage>(slot: &Mutex<Option<(W, mpsc::Sender<Stage>, LoopSender)>>) {
    let taken = slot.lock().ok().and_then(|mut slot| slot.take());
    if let Some((work, tx, wake)) = taken {
        let end = WakeOnEnd { tx: Some(tx), wake };
        let stage = work();
        if let Some(tx) = &end.tx {
            let _ = tx.send(stage);
        }
    }
}

/// Wakes the loop when a branch's thread ends, however it ends, once its
/// sender is gone, so the loop reads the answer or the panic that took it.
struct WakeOnEnd {
    tx: Option<mpsc::Sender<Stage>>,
    wake: LoopSender,
}

impl Drop for WakeOnEnd {
    fn drop(&mut self) {
        drop(self.tx.take());
        let _ = self.wake.send(Msg::DvrIo(DvrIoReply::Branching));
    }
}

/// Takes the branch's next step once its thread has answered, and returns
/// the replacement, or why it could not be started, once the branch is
/// over. On the stop's answer, reaps the stopped editor and spawns the
/// replacement on a thread, attaching it there when nvim will not run it
/// headless. On the spawn's answer, installs the replacement and stages
/// the replay, or puts the swaps back for the restart that follows.
///
/// # Latency
///
/// The reap is a `try_wait` of a child the stop's thread has reaped, and a
/// kill only where that reap failed. The rest is the work a
/// restart's install does ([`install`]). The replay folds once per
/// recorded input, once the replacement's takeover has claimed view's
/// keys ([`due_replay`]). [`BRANCH_BOUNDS`] lists each bound on the
/// branch's path.
pub(crate) fn advance(
    flight: &mut InFlight,
    engine: &mut Engine,
    respawn: &dyn Fn(&[String]) -> EngineConfig,
    model: &mut Model,
    channels: &LoopChannels,
    (route, ai_context_route, executor): Bound<'_>,
    copies: &mut SwapCopies,
) -> Option<Result<Restarted, AttachFailure>> {
    let started = match flight.stage.try_recv() {
        Err(TryRecvError::Empty) => return None,
        Ok(Stage::Stopped {
            kept,
            copies: returned,
        }) => {
            *copies = returned;
            flight.kept = Some(kept);
            // the stop's thread reaped the child, unless the reap failed
            let _ = engine.kill_exit();
            spawn(flight, model, respawn);
            return None;
        }
        Ok(Stage::Started(started)) => *started,
        // the thread ended without answering, which only a panic does
        Err(TryRecvError::Disconnected) => Err(AttachFailure::Spawn(EngineError::Closed)),
    };
    for effect in view_core::update::prepare_branch(model) {
        // a close owes only local work, which answers no flow of its own
        let _ = executor.run(effect);
    }
    let kept = flight.kept.take().unwrap_or_default();
    let fresh = started.map(|fresh| {
        forget_engine(model, executor);
        if flight.attached {
            // the spawn thread sent it
            let _ = model.takes_attach();
        }
        let plan = flight.plan.take();
        let restarted = install(fresh, model, channels, (route, ai_context_route), |model| {
            if let Some(plan) = plan {
                model.dvr.branched(plan.at_frame, plan.replay);
            }
        });
        // a replay closes on the terminal's size; with none, a resize made
        // after the spawn attached reached only the stopped editor
        let (width, height) = model.grid_target();
        if flight.attached && !model.dvr.has_replay() && (width, height) != flight.size {
            let resize = Effect::Rpc(RpcCall::TryResize { width, height });
            // a failed write finds the replacement gone, which its own stop
            // reports
            let _ = restarted.executor.run(resize);
        }
        restarted
    });
    if fresh.is_ok() {
        for (_, copy) in &kept.copied {
            let _ = std::fs::remove_file(copy);
        }
    } else {
        model.dvr.branch_failed();
        // the held input waits for the restart that follows
        model.rearm_attach();
        for (swap, copy) in &kept.copied {
            let _ = std::fs::rename(copy, swap);
        }
        model.dirty = true;
        for text in lost_text(&kept) {
            for effect in model.engine.record_native_notice(text, false) {
                let _ = executor.run(effect);
            }
        }
    }
    copies.clear();
    Some(fresh)
}

/// Spawns the replacement on a thread from the launch's config, at the
/// grid's size, attaching it there when nvim will not run it headless.
fn spawn(flight: &mut InFlight, model: &mut Model, respawn: &dyn Fn(&[String]) -> EngineConfig) {
    let (width, height) = model.grid_target();
    flight.size = (width, height);
    let cfg = respawn(&[]).with_late_attach(width, height);
    let attach: Option<RpcCall> = if cfg.attaches_late() {
        None
    } else {
        // read without leaving the attach owed: the editor stopped was
        // attached, and the replacement's is sent on its spawn thread
        model.rearm_attach();
        model.takes_attach()
    };
    flight.attached = attach.is_some();
    let (tx, stage) = mpsc::channel();
    flight.stage = stage;
    run_off_loop("dvr-branch-spawn", &flight.wake, tx, move || {
        Stage::Started(Box::new(crate::startup::spawn_replacement(
            cfg,
            move || attach,
        )))
    });
}

/// The bounds a branch meets from `y` to the end of its replay, in the
/// order its path meets them: keeping the unsaved text, the stop, starting
/// and connecting to the fresh editor, its start, and the replay's drain.
/// The start counts each spawn macOS kills while an installer writes the
/// binary, bounded by the window that tells such a death apart and the
/// grace it is read in, with the growing wait between them, then the
/// handshake, the follow-up `--noswapfile` sends, and the attach. An
/// attach sent at its deadline waits out the deadline before its own
/// bound, the longer of the two ways a fresh editor is attached.
// a figure the page states, which nothing reads at run time
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const BRANCH_BOUNDS: [std::time::Duration; 5] = {
    use view_core::native::dvr::{BUSY_BOUND_CEILING, DRAIN_BOUND, START_BOUND_MAX};
    use view_engine::nvim_api::{EVAL_TIMEOUT, UI_ATTACH_TIMEOUT};
    use view_engine::process::{
        BUSY_TEXT_ATTEMPTS, BUSY_TEXT_BACKOFF, DEFAULT_HANDSHAKE_TIMEOUT, JOB_KILL_GRACE,
        KILLED_AT_SPAWN_REAP_GRACE, KILLED_AT_SPAWN_WINDOW,
    };
    let keep = EVAL_TIMEOUT.saturating_mul(2);
    let retries = BUSY_TEXT_ATTEMPTS - 1;
    let killed = KILLED_AT_SPAWN_WINDOW
        .saturating_add(KILLED_AT_SPAWN_REAP_GRACE)
        .saturating_mul(retries)
        .saturating_add(BUSY_TEXT_BACKOFF.saturating_mul(retries * (retries + 1) / 2));
    let late = crate::runtime::ATTACH_DEADLINE.saturating_add(UI_ATTACH_TIMEOUT);
    let attach = if late.as_nanos() > UI_ATTACH_TIMEOUT.as_nanos() {
        late
    } else {
        UI_ATTACH_TIMEOUT
    };
    let start = killed
        .saturating_add(DEFAULT_HANDSHAKE_TIMEOUT)
        .saturating_add(DEFAULT_HANDSHAKE_TIMEOUT)
        .saturating_add(attach);
    let ready = START_BOUND_MAX.saturating_mul(BUSY_BOUND_CEILING);
    [keep, JOB_KILL_GRACE, start, ready, DRAIN_BOUND]
};

/// The swap file of every loaded buffer with unsaved changes, as an
/// absolute path per line.
const CHANGED_SWAPS: &str = "join(map(filter(getbufinfo({'bufloaded': 1}), \
    'v:val.changed && swapname(v:val.bufnr) != \"\"'), 'fnamemodify(swapname(v:val.bufnr), \":p\")'), \"\\n\")";

/// What a branch kept of the unsaved text: each swap with its copy, each
/// swap that could not be copied, and why the swaps could not be listed
/// at all.
#[derive(Default)]
struct KeptSwaps {
    copied: Vec<(PathBuf, PathBuf)>,
    failed: Vec<PathBuf>,
    unlisted: Option<String>,
}

/// A notice for each unsaved text a failed branch could not give back.
fn lost_text(kept: &KeptSwaps) -> Vec<String> {
    let unlisted = kept.unlisted.iter().map(|why| {
        format!("view: DVR could not list the swap files: {why}, so unsaved text may be lost")
    });
    let failed = kept.failed.iter().map(|swap| {
        format!(
            "view: DVR could not copy the swap file {}, so its unsaved text is lost",
            swap.display()
        )
    });
    unlisted.chain(failed).collect()
}

/// The record of the swap copies this view has made and not yet put away,
/// one file per running view under view's state directory, named by its
/// pid. The file stays locked while the view runs, so a view starting
/// beside it leaves its copies alone, and one left unlocked names the
/// copies of a view that stopped mid-branch.
pub(crate) struct SwapCopies {
    dir: Option<PathBuf>,
    file: Option<std::fs::File>,
}

impl SwapCopies {
    /// The record kept in `dir`, which `None` turns off.
    pub(crate) fn in_dir(dir: Option<PathBuf>) -> Self {
        Self { dir, file: None }
    }

    /// The record kept under view's state directory.
    pub(crate) fn for_this_view() -> Self {
        Self::in_dir(copies_dir())
    }

    /// Writes down `copies` ahead of their being made, so a view that stops
    /// before it has put them away leaves them named.
    fn note(&mut self, copies: &[PathBuf]) {
        use std::io::{Seek, Write};
        let Some(file) = self.open() else {
            return;
        };
        let mut text = String::new();
        for copy in copies.iter().filter_map(|copy| copy.to_str()) {
            text.push_str(copy);
            text.push('\n');
        }
        let _ = file.set_len(0);
        let _ = file.rewind();
        let _ = file.write_all(text.as_bytes());
    }

    /// Forgets every copy, once each is removed or renamed back.
    fn clear(&mut self) {
        if let Some(file) = &self.file {
            let _ = file.set_len(0);
        }
    }

    /// Opens the record, locked before a sweep can see it: it is created
    /// under a name the sweep passes over, then renamed to the pid.
    fn open(&mut self) -> Option<&mut std::fs::File> {
        if self.file.is_none() {
            let dir = self.dir.as_ref()?;
            std::fs::create_dir_all(dir).ok()?;
            let pid = std::process::id().to_string();
            let fresh = dir.join(format!("{pid}{FRESH_SUFFIX}"));
            // only a stopped view with this pid can have left one
            let _ = std::fs::remove_file(&fresh);
            let file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&fresh)
                .ok()?;
            file.try_lock().ok()?;
            std::fs::rename(&fresh, dir.join(pid)).ok()?;
            self.file = Some(file);
        }
        self.file.as_mut()
    }
}

/// Where [`SwapCopies`] keeps its records.
fn copies_dir() -> Option<PathBuf> {
    let state = view_native::paths::state_dir()?;
    Some(view_native::paths::cache_dir(&state).join("swap-copies"))
}

/// The name of the copy a branch keeps of `swap`.
fn copy_of(swap: &std::path::Path) -> PathBuf {
    let mut copy = swap.as_os_str().to_owned();
    copy.push(COPY_SUFFIX);
    PathBuf::from(copy)
}

/// The suffix a swap copy carries, which nvim lists as no swap of its own.
const COPY_SUFFIX: &str = ".view-branch";

/// The suffix a record carries until it is locked.
const FRESH_SUFFIX: &str = ".new";

/// Writes the swap file of every buffer with unsaved changes and copies
/// each beside itself, noting each copy in `copies` first. A `remote`
/// engine's swaps are on its own host, out of reach, so none is kept.
fn keep_swaps(handle: &EngineHandle, remote: bool, copies: &mut SwapCopies) -> KeptSwaps {
    if remote {
        return KeptSwaps::default();
    }
    let listed = handle
        .preserve_changed()
        .and_then(|()| handle.eval_str(CHANGED_SWAPS));
    keep_listed(listed.map_err(|err| err.to_string()), copies)
}

/// [`keep_swaps`] for the swaps `listed` names, one per line.
fn keep_listed(listed: Result<String, String>, copies: &mut SwapCopies) -> KeptSwaps {
    let listed = match listed {
        Ok(listed) => listed,
        Err(why) => {
            return KeptSwaps {
                unlisted: Some(why),
                ..KeptSwaps::default()
            };
        }
    };
    let swaps: Vec<PathBuf> = listed
        .lines()
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    let named: Vec<PathBuf> = swaps.iter().map(|swap| copy_of(swap)).collect();
    copies.note(&named);
    let mut kept = KeptSwaps::default();
    for (swap, copy) in swaps.into_iter().zip(named) {
        match std::fs::copy(&swap, &copy) {
            Ok(_) => kept.copied.push((swap, copy)),
            Err(_) => kept.failed.push(swap),
        }
    }
    kept
}

/// Puts back every swap copy a view left named in its record when it
/// stopped between the copy and its removal. A copy whose swap is gone is
/// renamed back to it, so the engine offers the unsaved text again; one
/// whose swap still stands is removed. Run before the engine opens any
/// file.
pub(crate) fn restore_swap_copies() {
    if let Some(dir) = copies_dir() {
        restore_in(&dir);
    }
}

/// [`restore_swap_copies`] for the records in `dir`, passing over each
/// one a running view holds locked or has not locked yet.
fn restore_in(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for record in entries.flatten().map(|entry| entry.path()) {
        if record.to_string_lossy().ends_with(FRESH_SUFFIX) {
            remove_abandoned(&record);
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&record)
        else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let listed = std::io::read_to_string(&file).unwrap_or_default();
        for copy in listed.lines().map(std::path::Path::new) {
            put_back(copy);
        }
        // a handle still open keeps Windows from removing the file
        drop(file);
        let _ = std::fs::remove_file(&record);
    }
}

/// How long a record may stand unlocked under its fresh name before a
/// sweep reads it as left by a view that stopped ahead of its lock. Its
/// view locks it microseconds after making it.
const FRESH_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Removes `fresh`, a record no view has locked, once it is older than
/// [`FRESH_GRACE`] and the view its name gives the pid of has stopped. It
/// names no copy, since a view notes copies only after its record is
/// locked and renamed.
fn remove_abandoned(fresh: &std::path::Path) {
    let running = fresh
        .file_name()
        .and_then(|name| name.to_str()?.strip_suffix(FRESH_SUFFIX)?.parse().ok())
        .is_some_and(view_proc::pid_running);
    if running {
        return;
    }
    let old = std::fs::metadata(fresh)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age >= FRESH_GRACE);
    if !old {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(fresh) else {
        return;
    };
    if file.try_lock().is_err() {
        return;
    }
    // a handle still open keeps Windows from removing the file
    drop(file);
    let _ = std::fs::remove_file(fresh);
}

/// Renames `copy` back to its swap, or removes it where the swap stands.
fn put_back(copy: &std::path::Path) {
    let Some(swap) = copy
        .to_str()
        .and_then(|path| path.strip_suffix(COPY_SUFFIX))
        .map(PathBuf::from)
    else {
        return;
    };
    if !copy.exists() {
        return;
    }
    if swap.exists() {
        let _ = std::fs::remove_file(copy);
    } else {
        let _ = std::fs::rename(copy, &swap);
    }
}

/// The messages a branch's replay folds now: none while the replacement's
/// takeover holds input, then [`view_core::update::due_replay`]'s. A key
/// folded before view has claimed its mappings is read as nvim's own, so
/// a picker query replayed behind view's key would reach the buffer.
pub(crate) fn due_replay(model: &mut Model, native: &NativeSession) -> Vec<Msg> {
    if !model.dvr.owes_input() || native.holds_input() {
        return Vec::new();
    }
    view_core::update::due_replay(model)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::mpsc;

    use view_core::model::{Focus, OverlayKind};
    use view_core::msg::{Key, Msg};
    use view_core::native::dvr::{BranchPhase, DvrRequest};
    use view_engine::DamagePump;

    use super::*;
    use crate::native::NativeSession;
    use crate::runtime::{dispatch, Executor, FollowUps};

    /// What the loop holds around one session: the channel every engine
    /// answers on, the routes a replacement is rebound to, and the native
    /// session whose takeover registers view's keys.
    struct Rig {
        rx: mpsc::Receiver<Msg>,
        channels: LoopChannels,
        native: NativeSession,
        theme: crate::bridge::ThemeBridge,
        model: Model,
        frames: u64,
        copies: SwapCopies,
    }

    impl Rig {
        fn new() -> Self {
            let (tx, rx) = mpsc::sync_channel(4096);
            let msg = crate::wake::LoopSender::new(tx);
            let channels = LoopChannels {
                clipboard: mpsc::channel().0,
                osc52: mpsc::channel().0,
                tmux_copies: false,
                picker: mpsc::channel().0,
                // a program that does not exist, so nothing a test types
                // can start an agent
                ai: crate::ai_worker::AiWorker::new(
                    view_ai::AgentSpec::Command(vec!["view-dvr-test-no-agent".to_string()]),
                    std::path::PathBuf::from("."),
                    msg.clone(),
                ),
                ai_context: mpsc::channel().0,
                loans: mpsc::channel().0,
                msg,
            };
            let mut model = Model::with_term_size(80, 24);
            model.attach_surfaces(view_core::native::ext::shipped_multigrid());
            model.dvr.enable_at(1 << 20, (80, 24));
            Self {
                rx,
                channels,
                native: NativeSession::all_enabled(0, None),
                theme: crate::bridge::ThemeBridge::new(None, None),
                model,
                frames: 0,
                copies: SwapCopies::in_dir(None),
            }
        }

        fn dispatch(&mut self, executor: &Executor<view_engine::EngineHandle>, msg: Msg) {
            let mut follow_ups = FollowUps {
                native: &mut self.native,
                theme: &mut self.theme,
                speculate: crate::speculate::SpeculationClock::default(),
            };
            let _ = dispatch(&mut self.model, executor, &mut follow_ups, msg);
        }

        /// Folds what the engine sends, and a staged replay once the
        /// engine has started, as the loop does, until `done` holds.
        fn settle(
            &mut self,
            engine: &Engine,
            pump: &DamagePump,
            executor: &Executor<view_engine::EngineHandle>,
            what: &str,
            mut done: impl FnMut(&mut Self, &Engine) -> bool,
        ) {
            let deadline = std::time::Instant::now()
                + view_test_support::host_deadline(std::time::Duration::from_secs(20));
            loop {
                while let Ok(msg) = self.rx.try_recv() {
                    let msg = match msg {
                        Msg::RedrawReady => Msg::Redraw(pump.take_damage()),
                        msg => msg,
                    };
                    self.dispatch(executor, msg);
                }
                for msg in due_replay(&mut self.model, &self.native) {
                    self.dispatch(executor, msg);
                }
                if done(self, engine) {
                    return;
                }
                assert!(std::time::Instant::now() < deadline, "timed out: {what}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        /// Starts the first engine the way a launch does and waits until
        /// it takes keys. One nvim runs only once attached is attached
        /// ahead of its startup, as `main` does.
        fn launch(
            &mut self,
            cfg: EngineConfig,
        ) -> (
            Engine,
            DamagePump,
            crate::clipboard::ReplyRoute<view_engine::EngineHandle>,
            crate::ai_context_worker::OpsRoute<view_engine::EngineHandle>,
            Executor<view_engine::EngineHandle>,
        ) {
            let cfg = cfg.with_late_attach(80, 24);
            let early = !cfg.attaches_late();
            let mut engine = Engine::spawn(cfg).unwrap();
            self.native.rebind(engine.api_info.channel_id);
            let (pump, cutover) = engine.start_pump(self.channels.msg.clone());
            let route = crate::clipboard::ReplyRoute::new(engine.handle.clone());
            let ai_context_route = crate::ai_context_worker::OpsRoute::new(engine.handle.clone());
            let executor = self.channels.executor(engine.handle.clone(), route.epoch());
            if early {
                let (attach, settle) = crate::startup::attached_early(&mut self.model);
                let (width, height, surfaces) = match attach {
                    Some(view_core::msg::RpcCall::UiAttach {
                        width,
                        height,
                        surfaces,
                        ..
                    }) => Some((width, height, surfaces)),
                    _ => None,
                }
                .expect("the launch owes an attach");
                let names: Vec<&str> = surfaces.iter().copied().map(|s| s.as_str()).collect();
                engine.handle.ui_attach(width, height, &names).unwrap();
                for effect in settle {
                    let _ = executor.run(effect);
                }
            }
            for msg in cutover.presink {
                self.dispatch(&executor, msg);
            }
            self.settle(
                &engine,
                &pump,
                &executor,
                "the launch takes keys",
                |rig, e| !rig.model.awaits_attach() && !rig.native.holds_input() && answers(e),
            );
            (engine, pump, route, ai_context_route, executor)
        }

        /// Folds `keys` the way the terminal delivers them, one frame
        /// painted after each.
        fn type_keys(&mut self, executor: &Executor<view_engine::EngineHandle>, keys: &[&str]) {
            for key in keys {
                self.dispatch(
                    executor,
                    Msg::Key(Key {
                        notation: (*key).to_owned(),
                    }),
                );
                self.frames += 1;
                self.model.dvr.note_frame(self.frames, 1);
            }
        }

        /// Confirms a branch from frame `at` and carries it out as the
        /// loop does, returning the replacement once its replay has
        /// drained and `done` holds.
        fn branch(
            &mut self,
            engine: &mut Engine,
            respawn: &dyn Fn(&[String]) -> EngineConfig,
            bound: Bound<'_>,
            at: u64,
            mut done: impl FnMut(&mut Self, &Engine) -> bool,
        ) -> Restarted {
            let fresh = self
                .start_branch(engine, respawn, bound, at)
                .expect("the replacement starts");
            self.settle(
                &fresh.engine,
                &fresh.pump,
                &fresh.executor,
                "the branch replays",
                |r, e| !r.model.dvr.has_replay() && !r.model.dvr.draining() && done(r, e),
            );
            self.answered_in_time();
            fresh
        }

        /// Fails when a bound told the person the replay did not wait for
        /// the engine it ran into.
        fn answered_in_time(&self) {
            let entries = format!("{:?}", self.model.engine.messages.entries);
            assert!(
                !entries.contains("has not finished")
                    && !entries.contains("slow to start")
                    && !entries.contains("could not be replayed"),
                "the replacement never answered its settle: {entries}"
            );
        }

        /// Confirms a branch from frame `at` and replaces the engine as
        /// the loop does, returning before the replacement's `VimEnter`.
        fn start_branch(
            &mut self,
            engine: &mut Engine,
            respawn: &dyn Fn(&[String]) -> EngineConfig,
            bound: Bound<'_>,
            at: u64,
        ) -> Result<Restarted, AttachFailure> {
            let plan = self.confirm_branch(at);
            let fresh = replace(
                engine,
                respawn,
                &mut self.model,
                &self.channels,
                bound,
                plan,
                &mut self.copies,
                &self.rx,
            )?;
            Ok(self.cut_over(fresh))
        }

        /// Confirms a branch from frame `at` as a person does, returning
        /// the plan the confirmation queued.
        fn confirm_branch(&mut self, at: u64) -> BranchPlan {
            let scrub = Msg::FeatureInvoke {
                generation: None,
                feature: "dvr".to_owned(),
                verb: "scrub".to_owned(),
            };
            let key = |notation: &str| {
                Msg::Key(Key {
                    notation: notation.to_owned(),
                })
            };
            let checked = Msg::DvrIo(view_core::native::dvr::DvrIoReply::DiskChecked {
                changed: Vec::new(),
                unverifiable: false,
            });
            // a held `y` reaches the confirm only once the loop releases it
            assert!(
                !self.model.submit_hold.is_holding(),
                "no hold stands over the confirm"
            );
            let _ = view_core::update::update(&mut self.model, scrub);
            assert!(self.model.dvr.scrub_frame().is_some(), "the scrub opens");
            self.model.dvr.show(at);
            let _ = view_core::update::update(&mut self.model, key("b"));
            let _ = view_core::update::update(&mut self.model, checked);
            self.model.note_frame_painted();
            let _ = view_core::update::update(&mut self.model, key("y"));
            std::iter::from_fn(|| self.model.dvr.take_request())
                .find_map(|r| match r {
                    DvrRequest::Branch(plan) => Some(plan),
                    _ => None,
                })
                .expect("a confirmed branch is queued")
        }

        /// Hands a replacement what its startup staged, as the loop does
        /// once an engine has been replaced.
        fn cut_over(&mut self, fresh: Restarted) -> Restarted {
            self.native.rebind(fresh.engine.api_info.channel_id);
            let mut follow_ups = FollowUps {
                native: &mut self.native,
                theme: &mut self.theme,
                speculate: crate::speculate::SpeculationClock::default(),
            };
            let outcome = crate::startup::run_cutover(
                &mut self.model,
                &fresh.executor,
                &mut follow_ups,
                fresh.staged,
                || view_core::msg::ExitInfo {
                    code: None,
                    by_signal: false,
                },
            );
            assert!(matches!(outcome, crate::startup::CutoverOutcome::Continue));
            Restarted {
                staged: crate::startup::CutoverInput {
                    presink: Vec::new(),
                    pending_redraw: Vec::new(),
                    resize: None,
                    keys: Vec::new(),
                },
                ..fresh
            }
        }
    }

    /// Carries out `plan` against `engine` as the loop does, taking each
    /// step the moment the thread before it wakes the loop. What else
    /// reaches the loop meanwhile goes back on its channel, in order.
    // the loop's own pieces, each passed as the loop passes it
    #[allow(clippy::too_many_arguments)]
    fn replace(
        engine: &mut Engine,
        respawn: &dyn Fn(&[String]) -> EngineConfig,
        model: &mut Model,
        channels: &LoopChannels,
        bound: Bound<'_>,
        plan: BranchPlan,
        copies: &mut SwapCopies,
        rx: &mpsc::Receiver<Msg>,
    ) -> Result<Restarted, AttachFailure> {
        let mut flight = begin(engine, plan, copies, &channels.msg);
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(30));
        let mut other = Vec::new();
        let done = loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(left).expect("the branch never landed") {
                Msg::DvrIo(DvrIoReply::Branching) => {}
                msg => {
                    other.push(msg);
                    continue;
                }
            }
            if let Some(done) =
                advance(&mut flight, engine, respawn, model, channels, bound, copies)
            {
                break done;
            }
        };
        other.extend(rx.try_iter());
        for msg in other {
            channels.msg.send(msg).unwrap();
        }
        done
    }

    fn answers(engine: &Engine) -> bool {
        engine
            .handle
            .request_timeout(
                "nvim_get_mode",
                vec![],
                std::time::Duration::from_millis(200),
            )
            .is_ok()
    }

    fn line(engine: &Engine, n: u32) -> String {
        engine
            .handle
            .eval_str(&format!("getline({n})"))
            .unwrap_or_default()
    }

    fn eval(engine: &Engine, expr: &str) -> String {
        engine.handle.eval_str(expr).unwrap_or_default()
    }

    fn chars(text: &str) -> Vec<String> {
        text.chars().map(String::from).collect()
    }

    fn keys(spec: &[&str]) -> Vec<String> {
        spec.iter().map(|k| (*k).to_owned()).collect()
    }

    fn typed(rig: &mut Rig, executor: &Executor<view_engine::EngineHandle>, keys: &[String]) {
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        rig.type_keys(executor, &keys);
    }

    #[test]
    fn branch_replays_the_inputs_before_the_frame_into_a_fresh_engine() {
        let mut rig = Rig::new();
        let asked = std::cell::RefCell::new(Vec::new());
        let respawn = |open: &[String]| {
            asked.borrow_mut().push(open.to_vec());
            EngineConfig::isolated()
        };
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        let mut hello = keys(&["i"]);
        hello.extend(chars("hello"));
        hello.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &hello);
        let at = rig.frames;
        let mut world = keys(&["o"]);
        world.extend(chars("world"));
        world.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &world);
        rig.settle(&engine, &pump, &executor, "the session types", |_, e| {
            line(e, 2) == "world"
        });

        let fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |_, e| line(e, 1) == "hello" && eval(e, "mode()") == "n",
        );
        assert_eq!(
            eval(&fresh.engine, "line('$')"),
            "1",
            "the later line is gone"
        );
        assert_eq!(
            *asked.borrow(),
            [Vec::<String>::new()],
            "the launch's files"
        );
        assert_eq!(
            rig.model.dvr.inputs().count(),
            hello.len() + 2,
            "the launch size, the keys once and the closing size"
        );
        assert_eq!(
            rig.model.dvr.dead(),
            std::slice::from_ref(&(at + 1..=rig.frames))
        );
    }

    /// A staged replay on an attached replacement waits while the
    /// takeover holds input, and folds once view's keys are claimed.
    #[test]
    fn a_replay_waits_for_the_takeover_to_claim_view_keys() {
        let mut rig = Rig::new();
        rig.model.engine.mode.current = "normal".to_owned();
        let x = Msg::Key(Key {
            notation: "x".to_owned(),
        });
        let _ = view_core::update::update(&mut rig.model, x);
        rig.model.dvr.note_frame(1, 1);
        let plan = rig.confirm_branch(1);
        rig.model.dvr.branched(plan.at_frame, plan.replay);
        rig.model.rearm_attach();
        for effect in view_core::update::take_attach(&mut rig.model) {
            if let view_core::msg::Effect::Rpc(view_core::msg::RpcCall::FlushReplay {
                generation,
                settle: Some(_),
            }) = effect
            {
                let _ =
                    view_core::update::update(&mut rig.model, Msg::ReplayFlushed { generation });
            }
        }
        let mut taking_over = NativeSession::all_enabled(0, None);
        let _ = taking_over.follow_up(&mut rig.model, crate::native::Stage::VimEnter);
        assert!(taking_over.holds_input());
        assert!(due_replay(&mut rig.model, &taking_over).is_empty());
        assert!(rig.model.dvr.has_replay());
        let claimed = NativeSession::all_enabled(0, None);
        let replay = due_replay(&mut rig.model, &claimed);
        assert!(format!("{replay:?}").contains("\"x\""), "{replay:?}");
    }

    /// The keys held behind a replay `<C-c>` dropped go to the editor as
    /// it started, once view's keys are claimed.
    #[test]
    fn keys_held_behind_a_dropped_replay_reach_the_editor() {
        let mut rig = Rig::new();
        rig.model.engine.mode.current = "normal".to_owned();
        let key = |notation: &str| {
            Msg::Key(Key {
                notation: notation.to_owned(),
            })
        };
        let _ = view_core::update::update(&mut rig.model, key("x"));
        rig.model.dvr.note_frame(1, 1);
        let plan = rig.confirm_branch(1);
        let _ = view_core::update::prepare_branch(&mut rig.model);
        rig.model.dvr.branched(plan.at_frame, plan.replay);
        rig.model.rearm_attach();
        let _ = view_core::update::take_attach(&mut rig.model);
        let _ = view_core::update::update(&mut rig.model, key("a"));
        let _ = view_core::update::update(&mut rig.model, key("<C-c>"));
        assert!(!rig.model.dvr.has_replay(), "<C-c> left the replay staged");
        let claimed = NativeSession::all_enabled(0, None);
        let held = due_replay(&mut rig.model, &claimed);
        assert!(format!("{held:?}").contains("\"a\""), "{held:?}");
        assert!(!rig.model.dvr.owes_input());
    }

    /// A language server that starts on the current buffer and answers
    /// nothing.
    const MUTE_SERVER: &str = "lua vim.lsp.start({ name = 'mute', \
        cmd = function() return { \
        request = function() return true, 1 end, \
        notify = function() return true end, \
        is_closing = function() return false end, \
        terminate = function() end } end })";

    /// A replacement that dies before it settles is replaced in turn, and
    /// the replay and the keys typed meanwhile run in the engine that
    /// comes back.
    #[test]
    fn a_replay_outlives_a_replacement_that_dies_before_it_settles() {
        let mut rig = Rig::new();
        let tries = std::cell::Cell::new(0);
        // the replacement's language server never answers `initialize`,
        // so its settle cannot answer before it is killed
        let respawn = |_: &[String]| {
            tries.set(tries.get() + 1);
            match tries.get() {
                1 => EngineConfig::isolated()
                    .with_arg("-c")
                    .with_arg(MUTE_SERVER),
                _ => EngineConfig::isolated(),
            }
        };
        let (mut engine, _pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        let mut hello = keys(&["i"]);
        hello.extend(chars("hello"));
        hello.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &hello);
        let at = rig.frames;
        typed(&mut rig, &executor, &keys(&["o", "x", "<Esc>"]));

        let mut fresh = rig
            .start_branch(&mut engine, &respawn, (&route, &ai_route, &executor), at)
            .expect("the replacement starts");
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the replacement is asked to settle",
            |r, _| r.model.dvr.start_bound().is_some(),
        );
        typed(&mut rig, &fresh.executor, &keys(&["A", "!", "<Esc>"]));
        assert!(rig.model.dvr.owes_input(), "the keys typed are held");
        let back = crate::recovery::restart_engine(
            &mut fresh.engine,
            &respawn,
            &mut rig.model,
            &rig.channels,
            (&route, &ai_route, &fresh.executor),
        )
        .expect("an engine comes back");
        let back = rig.cut_over(back);
        rig.settle(
            &back.engine,
            &back.pump,
            &back.executor,
            "the replay and the held keys run in the engine that came back",
            |r, e| {
                !r.model.dvr.owes_input()
                    && !r.model.dvr.draining()
                    && line(e, 1) == "hello!"
                    && eval(e, "mode()") == "n"
            },
        );
        assert_eq!(
            eval(&back.engine, "line('$')"),
            "1",
            "the later line is gone"
        );
        rig.answered_in_time();
    }

    /// A session started with `-r` attaches each engine ahead of its
    /// startup, and a branch there still replays once the replacement has
    /// settled.
    #[test]
    fn a_branch_replays_in_a_session_started_with_r() {
        branch_in_a_recovered_session(&[]);
    }

    /// A replacement attached ahead of a startup longer than the start
    /// bound is bounded from its settle starting, so its replay waits for
    /// it with no notice and reaches the frame's text.
    #[test]
    fn a_branch_waits_out_a_startup_longer_than_its_bound_in_a_session_started_with_r() {
        let sleep = format!(
            "lua vim.uv.sleep({})",
            view_core::native::dvr::REPLAY_ANSWER_BOUND.as_millis() + 500
        );
        branch_in_a_recovered_session(&["--cmd", sleep.as_str()]);
    }

    /// A replacement whose startup waits on events past the start bound,
    /// where the launch's did not, runs the settle only once that startup
    /// has finished, so it raises no notice and the replay reaches the
    /// frame's text.
    #[test]
    fn a_branch_waits_out_a_startup_that_waits_on_events_in_a_session_started_with_r() {
        let marks = view_test_support::ScratchDir::new("dvr-wait").expect("scratch dir");
        let marker = marks.path().join("wait");
        let wait = format!(
            "lua if vim.uv.fs_stat([[{}]]) then vim.wait({}) end",
            marker.display(),
            view_core::native::dvr::REPLAY_ANSWER_BOUND.as_millis() + 1500
        );
        in_a_recovered_session(
            &["--cmd", wait.as_str()],
            |rig, engine, respawn, bound, at| {
                std::fs::write(&marker, "").expect("write the marker");
                replays_the_frame(rig, engine, respawn, bound, at);
            },
        );
    }

    /// A replacement whose startup asks a question the launch's never
    /// asked has its replay dropped with a notice naming the prompt, and
    /// the question is left for the person to answer: no replayed key
    /// reaches it, and the keys typed after the notice do.
    #[test]
    fn a_startup_prompt_only_the_replacement_shows_drops_its_replay() {
        let marks = view_test_support::ScratchDir::new("dvr-prompt").expect("scratch dir");
        let marker = marks.path().join("ask");
        let ask = format!(
            "lua if vim.uv.fs_stat([[{}]]) then vim.g.answer = vim.fn.input('startup? ') end",
            marker.display()
        );
        in_a_recovered_session(
            &["--cmd", ask.as_str()],
            |rig, engine, respawn, bound, at| {
                std::fs::write(&marker, "").expect("write the marker");
                let fresh = rig
                    .start_branch(engine, respawn, bound, at)
                    .expect("the replacement starts");
                rig.settle(
                    &fresh.engine,
                    &fresh.pump,
                    &fresh.executor,
                    "the replay is dropped",
                    |r, _| !r.model.dvr.has_replay(),
                );
                let entries = format!("{:?}", rig.model.engine.messages.entries);
                assert!(
                    entries.contains("stopped at an input prompt"),
                    "no notice names the prompt: {entries}"
                );
                assert!(!rig.model.dvr.holds_paint(), "the prompt is never shown");
                let mut answer = chars("yes");
                answer.push("<CR>".to_owned());
                typed(rig, &fresh.executor, &answer);
                rig.settle(
                    &fresh.engine,
                    &fresh.pump,
                    &fresh.executor,
                    "the person answers the prompt",
                    |_, e| eval(e, "get(g:, 'answer', '')") == "yes",
                );
                assert_eq!(line(&fresh.engine, 1), "one", "the recovered line moved");
                assert_eq!(
                    eval(&fresh.engine, "line('$')"),
                    "1",
                    "a replayed key reached the editor"
                );
            },
        );
    }

    /// Branches in a session whose editors start with `-r` and `extra`,
    /// and checks the replacement's text and that it answered in time.
    fn branch_in_a_recovered_session(extra: &[&str]) {
        in_a_recovered_session(extra, replays_the_frame);
    }

    /// Branches from frame `at` of a recovered session and checks the
    /// replacement's text and that it answered in time.
    fn replays_the_frame(
        rig: &mut Rig,
        engine: &mut Engine,
        respawn: &dyn Fn(&[String]) -> EngineConfig,
        bound: Bound<'_>,
        at: u64,
    ) {
        let fresh = rig.branch(engine, respawn, bound, at, |_, e| {
            line(e, 2) == "hello" && eval(e, "mode()") == "n"
        });
        assert_eq!(line(&fresh.engine, 1), "one", "the recovered line moved");
        assert_eq!(
            eval(&fresh.engine, "line('$')"),
            "2",
            "the later line is gone"
        );
    }

    /// A file holding `one` that a crashed editor left a swap for, so `-r`
    /// has a buffer to recover: the directory holding both, the option
    /// that puts swaps there, and the file's path.
    fn crashed_swap() -> (view_test_support::ScratchDir, String, String) {
        // A shell command hangs a headless nvim on Windows; its own
        // runtime kills the process on every platform.
        const KILL_SELF: &str = "lua vim.uv.kill(vim.uv.os_getpid(), 9)";
        let dir = view_test_support::ScratchDir::new("dvr-recover").expect("scratch dir");
        let swaps = format!("set directory={}//", dir.path().display());
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "").expect("write the file");
        let file = file.display().to_string();
        // the editor kills itself, so its socket goes where it is removed
        let socket = view_engine::SocketDir::isolated();
        let listen: Vec<std::ffi::OsString> = socket
            .iter()
            .flat_map(|socket| ["--listen".into(), socket.socket().into_os_string()])
            .collect();
        let crashed = std::process::Command::new("nvim")
            .args(&listen)
            .args([
                "--clean",
                "--headless",
                "--cmd",
                swaps.as_str(),
                file.as_str(),
            ])
            .args(["-c", "normal! ione", "-c", "preserve"])
            .args(["-c", KILL_SELF])
            .status()
            .expect("run nvim");
        assert!(
            !crashed.success(),
            "the editor that wrote the swap was killed"
        );
        (dir, swaps, file)
    }

    /// Starts a session whose editors start with `-r` and `extra`, types
    /// a line before frame `at` and one after it, then hands `run` the
    /// launch, how to start a replacement and `at`.
    fn in_a_recovered_session(
        extra: &[&str],
        run: impl FnOnce(&mut Rig, &mut Engine, &dyn Fn(&[String]) -> EngineConfig, Bound<'_>, u64),
    ) {
        let (_dir, swaps, file) = crashed_swap();
        let mut rig = Rig::new();
        let respawn = |_: &[String]| {
            extra
                .iter()
                .fold(EngineConfig::isolated(), |cfg, arg| cfg.with_arg(*arg))
                .with_arg("--cmd")
                .with_arg(swaps.as_str())
                .with_arg("-r")
                .with_arg(file.as_str())
        };
        assert!(
            !respawn(&[]).with_late_attach(80, 24).attaches_late(),
            "the replacement attaches at its VimEnter"
        );
        let (mut engine, pump, route, ai_route, executor) = rig.launch(respawn(&[]));
        // the recovery's report waits for a key, at the launch and again in
        // the replacement
        let mut hello = keys(&["<CR>", "o"]);
        hello.extend(chars("hello"));
        hello.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &hello);
        let at = rig.frames;
        typed(&mut rig, &executor, &keys(&["o", "x", "<Esc>"]));
        rig.settle(&engine, &pump, &executor, "the session types", |_, e| {
            line(e, 1) == "one" && line(e, 3) == "x"
        });
        run(
            &mut rig,
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
        );
    }

    #[test]
    fn branch_through_a_picker_query_reproduces_it() {
        let mut rig = Rig::new();
        let respawn = |_: &[String]| EngineConfig::isolated();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        let mut query = keys(&["\\", "f", "f"]);
        query.extend(chars("abc"));
        typed(&mut rig, &executor, &query);
        let picked = |rig: &mut Rig| rig.model.picker_mut().map(|p| p.query().to_owned());
        // the query keys are held until the picker opens and are logged as
        // they fold, so the frame showing the query is painted after that
        rig.settle(
            &engine,
            &pump,
            &executor,
            "the picker opens on the query",
            |r, _| picked(r).as_deref() == Some("abc"),
        );
        rig.frames += 1;
        rig.model.dvr.note_frame(rig.frames, 1);
        let at = rig.frames;
        typed(&mut rig, &executor, &keys(&["d"]));
        rig.settle(
            &engine,
            &pump,
            &executor,
            "the picker takes the query",
            |r, _| picked(r).as_deref() == Some("abcd"),
        );

        let logged: Vec<Vec<u8>> = rig
            .model
            .dvr
            .inputs()
            .take_while(|input| input.after_frame < at)
            .map(|input| input.body.to_vec())
            .collect();

        let mut fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |r, _| picked(r).as_deref() == Some("abc"),
        );
        assert_eq!(
            line(&fresh.engine, 1),
            "",
            "no query key reached the buffer"
        );
        assert_eq!(eval(&fresh.engine, "mode()"), "n");
        // the query keys wait behind the picker's open, so the engine gets
        // the closing size ahead of them
        let mut expected = logged;
        let held = expected.len() - 3;
        expected.insert(held, vec![80, 0, 24, 0]);
        let after: Vec<Vec<u8>> = rig.model.dvr.inputs().map(|i| i.body.to_vec()).collect();
        assert_eq!(
            after, expected,
            "the recording in the order the engine got it"
        );

        typed(&mut rig, &fresh.executor, &keys(&["d"]));
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the branch takes the query",
            |r, _| picked(r).is_some_and(|q| q.len() >= 4),
        );
        let at = rig.frames;
        let resent: Vec<Vec<u8>> = rig
            .model
            .dvr
            .inputs()
            .take_while(|input| input.after_frame < at)
            .map(|input| input.body.to_vec())
            .collect();
        expected.push(b"d".to_vec());
        assert_eq!(resent, expected, "a second branch sends what the first did");
        let _again = rig.branch(
            &mut fresh.engine,
            &respawn,
            (&route, &ai_route, &fresh.executor),
            at,
            |r, _| picked(r).is_some_and(|q| q.len() >= 4),
        );
        assert_eq!(picked(&mut rig).as_deref(), Some("abcd"));
    }

    #[test]
    fn branch_discards_swaps_of_the_abandoned_timeline() {
        discards_the_abandoned_swaps(&Leaving::Plain);
    }

    /// A stopped editor whose job takes a moment to end after nvim has
    /// closed its connection deletes its swaps once the job has ended, and
    /// the branch waits for that.
    #[cfg(unix)]
    #[test]
    fn a_stopped_editor_slow_to_exit_deletes_its_swaps_before_the_replacement_starts() {
        discards_the_abandoned_swaps(&Leaving::Job("trap 'sleep 0.2; exit 0' TERM\n"));
    }

    /// A job that takes a second to end after the SIGTERM nvim sends its
    /// jobs on the way out has ended before the replacement starts, so
    /// the stop never kills the editor out from under it.
    #[cfg(unix)]
    #[test]
    fn a_job_slow_to_end_ends_before_the_replacement_starts() {
        discards_the_abandoned_swaps(&Leaving::Job("trap 'sleep 1; exit 0' TERM\n"));
    }

    /// A stopped editor held past the stop's bound is killed with its swap
    /// still on disk, and the branch removes the swap all the same.
    #[test]
    fn a_stopped_editor_held_past_its_bound_leaves_no_swap_behind() {
        discards_the_abandoned_swaps(&Leaving::Held);
    }

    /// What the stopped editor is doing as a branch stops it.
    // the job tests run a shell script, so only unix builds a `Job`
    #[cfg_attr(not(unix), allow(dead_code))]
    enum Leaving {
        /// Nothing.
        Plain,
        /// Running a shell script as a job, whose `TERM` trap is the text
        /// given.
        Job(&'static str),
        /// Sleeping in a `VimLeave` past the stop's bound.
        Held,
    }

    /// Branches from before an unsaved edit and checks that only the
    /// replacement's own swap is left. A job the stopped editor runs is
    /// waited on until it has started, has ended by the time the
    /// replacement starts, and leaves no process of its group behind.
    fn discards_the_abandoned_swaps(leaving: &Leaving) {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-swap").unwrap();
        let file = scratch.path().join("doc.txt");
        std::fs::write(&file, "on disk\n").unwrap();
        let swaps = scratch.path().join("swap");
        std::fs::create_dir_all(&swaps).unwrap();
        let session = || {
            EngineConfig::default()
                .with_isolated_sockets(true)
                .with_arg("--clean")
                .with_arg("--cmd")
                .with_arg(format!("lua vim.o.directory = [[{}//]]", swaps.display()))
                .with_env("XDG_STATE_HOME", scratch.path().join("state"))
                .with_arg(&file)
        };
        let respawn = |_: &[String]| session();
        let launched = match leaving {
            Leaving::Held => session()
                .with_arg("--cmd")
                .with_arg("autocmd VimLeave * lua vim.uv.sleep(10000)"),
            Leaving::Plain | Leaving::Job(_) => session(),
        };
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(launched);
        let at = rig.frames + 1;
        typed(&mut rig, &executor, &keys(&["x"]));
        let mut edit = keys(&["c", "c"]);
        edit.extend(chars("unsaved"));
        edit.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &edit);
        rig.settle(&engine, &pump, &executor, "the session edits", |_, e| {
            line(e, 1) == "unsaved"
        });
        engine.handle.eval_str("execute('preserve')").unwrap();
        assert_eq!(crate::dvr::io::listed(&swaps).len(), 1);
        let job = match leaving {
            Leaving::Job(trap) => Some(start_job(&engine, scratch.path(), trap)),
            Leaving::Plain | Leaving::Held => None,
        };

        let fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |_, e| line(e, 1) == "n disk" && eval(e, "mode()") == "n",
        );
        if let Some(job) = &job {
            assert!(
                job.done.exists(),
                "the job ended before the replacement started"
            );
            job.wait_gone();
        }
        assert_eq!(
            eval(&fresh.engine, "&modified"),
            "1",
            "the replay edited what is on disk"
        );
        let own = eval(&fresh.engine, "fnamemodify(swapname('%'), ':t')");
        let left = crate::dvr::io::listed(&swaps);
        assert_eq!(left, [own], "only the replacement's own swap is left");
    }

    /// A job started in a shell script: the files it writes once it has
    /// started its work and once it has ended, and its processes.
    struct Job {
        done: std::path::PathBuf,
        pids: [u32; 2],
    }

    impl Job {
        /// Waits until no process of the job is running.
        fn wait_gone(&self) {
            let deadline = std::time::Instant::now()
                + view_test_support::host_deadline(std::time::Duration::from_secs(10));
            while self
                .pids
                .iter()
                .any(|pid| view_test_support::pid_running(*pid))
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "a process of the job's group is left: {:?}",
                    self.pids
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    /// Starts a job in `engine` that outlives every bound a test waits on.
    /// Windows has no signal for a job to trap, so `trap` is unused.
    #[cfg(windows)]
    fn start_job(engine: &Engine, dir: &std::path::Path, _trap: &str) -> Job {
        let start = "jobstart(['ping', '-n', '60', '127.0.0.1'])";
        let id: i64 = engine.handle.eval_str(start).unwrap().parse().unwrap();
        assert!(id > 0);
        let pid: u32 = engine
            .handle
            .eval_str(&format!("jobpid({id})"))
            .unwrap()
            .parse()
            .unwrap();
        Job {
            done: dir.join("done"),
            pids: [pid, pid],
        }
    }

    /// Starts a job in `engine` that runs `trap`, then work of its own in
    /// the background, and waits until it has started.
    #[cfg(unix)]
    fn start_job(engine: &Engine, dir: &std::path::Path, trap: &str) -> Job {
        let ready = dir.join("ready");
        let done = dir.join("done");
        let worker = dir.join("worker");
        let script = dir.join("job.sh");
        std::fs::write(
            &script,
            format!(
                "trap \": > '{}'\" EXIT\n{trap}sleep 5 &\necho $! > '{}'\n: > '{}'\nwait\n",
                done.display(),
                worker.display(),
                ready.display()
            ),
        )
        .unwrap();
        let start = format!("jobstart(['sh', '{}'])", script.display());
        let id: i64 = engine.handle.eval_str(&start).unwrap().parse().unwrap();
        assert!(id > 0);
        let shell: u32 = engine
            .handle
            .eval_str(&format!("jobpid({id})"))
            .unwrap()
            .parse()
            .unwrap();
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(10));
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline, "the job starts");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let worker: u32 = std::fs::read_to_string(&worker)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        Job {
            done,
            pids: [shell, worker],
        }
    }

    #[test]
    fn a_branch_that_cannot_start_leaves_unsaved_text_to_recover() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-keep").unwrap();
        let file = scratch.path().join("doc.txt");
        std::fs::write(&file, "on disk\n").unwrap();
        let swaps = scratch.path().join("swap");
        std::fs::create_dir_all(&swaps).unwrap();
        let bare = || {
            EngineConfig::default()
                .with_isolated_sockets(true)
                .with_arg("--clean")
                .with_arg("--cmd")
                .with_arg(format!("lua vim.o.directory = [[{}//]]", swaps.display()))
                .with_env("XDG_STATE_HOME", scratch.path().join("state"))
        };
        let tries = std::cell::Cell::new(0);
        let respawn = |_: &[String]| {
            tries.set(tries.get() + 1);
            match tries.get() {
                1 => bare().with_nvim_bin("/nonexistent/nvim"),
                _ => bare(),
            }
        };
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(bare().with_arg(&file));
        let at = rig.frames;
        let mut edit = keys(&["c", "c"]);
        edit.extend(chars("unsaved"));
        edit.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &edit);
        rig.settle(&engine, &pump, &executor, "the session edits", |_, e| {
            line(e, 1) == "unsaved"
        });

        let failed = rig.start_branch(&mut engine, &respawn, (&route, &ai_route, &executor), at);
        assert!(matches!(failed, Err(AttachFailure::Spawn(_))));
        let left = crate::dvr::io::listed(&swaps);
        assert_eq!(
            left.len(),
            1,
            "the swap is back under its own name: {left:?}"
        );
        assert!(!left[0].ends_with(".view-branch"), "{left:?}");

        // the restart the loop runs after a failed branch
        let back = crate::recovery::restart_engine(
            &mut engine,
            &respawn,
            &mut rig.model,
            &rig.channels,
            (&route, &ai_route, &executor),
        )
        .expect("an engine comes back");
        let back = rig.cut_over(back);
        rig.settle(
            &back.engine,
            &back.pump,
            &back.executor,
            "the restarted engine answers",
            |_, e| answers(e),
        );
        back.engine
            .handle
            .command(&format!("silent recover {}", file.display()))
            .unwrap();
        assert_eq!(line(&back.engine, 1), "unsaved", "the text comes back");
    }

    #[test]
    fn a_failed_branch_names_a_swap_it_could_not_copy() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-nocopy").unwrap();
        let file = scratch.path().join("doc.txt");
        std::fs::write(&file, "on disk\n").unwrap();
        let swaps = scratch.path().join("swap");
        std::fs::create_dir_all(&swaps).unwrap();
        let bare = || {
            EngineConfig::default()
                .with_isolated_sockets(true)
                .with_arg("--clean")
                .with_arg("--cmd")
                .with_arg(format!("lua vim.o.directory = [[{}//]]", swaps.display()))
                .with_env("XDG_STATE_HOME", scratch.path().join("state"))
        };
        let respawn = |_: &[String]| bare().with_nvim_bin("/nonexistent/nvim");
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(bare().with_arg(&file));
        let at = rig.frames;
        let mut edit = keys(&["c", "c"]);
        edit.extend(chars("unsaved"));
        edit.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &edit);
        rig.settle(&engine, &pump, &executor, "the session edits", |_, e| {
            line(e, 1) == "unsaved"
        });
        let swap = eval(&engine, "fnamemodify(swapname('%'), ':p')");
        // a directory standing where the copy goes refuses it, whoever runs
        std::fs::create_dir(copy_of(std::path::Path::new(&swap))).unwrap();

        let failed = rig.start_branch(&mut engine, &respawn, (&route, &ai_route, &executor), at);
        assert!(matches!(failed, Err(AttachFailure::Spawn(_))));
        // the entries' own text: Debug doubles a Windows path's backslashes
        let told: String = rig
            .model
            .engine
            .messages
            .entries
            .iter()
            .flat_map(|entry| entry.content().iter().map(|(_, text)| text.as_str()))
            .collect();
        assert!(
            told.contains(&format!("could not copy the swap file {swap}")),
            "{told}"
        );
    }

    #[test]
    fn a_swap_copy_named_by_a_stopped_view_is_put_back_at_start() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-litter").unwrap();
        let swaps = scratch.path().join("swap");
        let records = scratch.path().join("records");
        std::fs::create_dir_all(&swaps).unwrap();
        std::fs::create_dir_all(&records).unwrap();
        let gone = swaps.join("%w%gone.txt.swp");
        let kept = swaps.join("%w%kept.txt.swp");
        let held = swaps.join("%w%held.txt.swp");
        std::fs::write(copy_of(&gone), "copy of gone").unwrap();
        std::fs::write(&kept, "kept swap").unwrap();
        std::fs::write(copy_of(&kept), "stale copy").unwrap();
        std::fs::write(copy_of(&held), "in flight").unwrap();
        let stopped = format!(
            "{}\n{}\n",
            copy_of(&gone).display(),
            copy_of(&kept).display()
        );
        std::fs::write(records.join("1"), stopped).unwrap();
        let mut running = SwapCopies::in_dir(Some(records.clone()));
        running.note(&[copy_of(&held)]);

        restore_in(&records);
        assert_eq!(std::fs::read_to_string(&gone).unwrap(), "copy of gone");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "kept swap");
        assert!(!copy_of(&kept).exists(), "the stale copy is removed");
        assert_eq!(
            std::fs::read_to_string(copy_of(&held)).unwrap(),
            "in flight",
            "a running view's copy is left to it"
        );
        let left = crate::dvr::io::listed(&records);
        assert_eq!(left, [std::process::id().to_string()]);
    }

    #[test]
    fn a_branch_names_its_copies_wherever_the_config_puts_the_swaps() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-record").unwrap();
        let file = scratch.path().join("doc.txt");
        std::fs::write(&file, "on disk\n").unwrap();
        let swaps = scratch.path().join("swap");
        let records = scratch.path().join("records");
        std::fs::create_dir_all(&swaps).unwrap();
        let mut rig = Rig::new();
        let (mut engine, pump, _route, _ai_route, executor) = rig.launch(
            EngineConfig::default()
                .with_isolated_sockets(true)
                .with_arg("--clean")
                .with_arg("--cmd")
                .with_arg(format!("lua vim.o.directory = [[{}//]]", swaps.display()))
                .with_env("XDG_STATE_HOME", scratch.path().join("state"))
                .with_arg(&file),
        );
        let mut edit = keys(&["c", "c"]);
        edit.extend(chars("unsaved"));
        edit.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &edit);
        rig.settle(&engine, &pump, &executor, "the session edits", |_, e| {
            line(e, 1) == "unsaved"
        });
        let swap = eval(&engine, "fnamemodify(swapname('%'), ':t')");

        let mut copies = SwapCopies::in_dir(Some(records.clone()));
        let kept = keep_swaps(&engine.handle, engine.is_remote(), &mut copies);
        assert_eq!(kept.copied.len(), 1);
        let _ = engine.handle.command("qa!");
        let _ = engine.finish_exit();
        assert_eq!(
            crate::dvr::io::listed(&swaps),
            [format!("{swap}{COPY_SUFFIX}")]
        );
        // a view that stops here leaves its record unlocked. The lock
        // belongs to the open file, which a child another test forks
        // shares until it runs its program, so the record is written
        // afresh as the stopped view leaves it
        drop(copies);
        let record = records.join(std::process::id().to_string());
        let named = std::fs::read_to_string(&record).unwrap();
        std::fs::remove_file(&record).unwrap();
        std::fs::write(&record, named).unwrap();

        restore_in(&records);
        assert_eq!(crate::dvr::io::listed(&swaps), [swap]);
        assert!(crate::dvr::io::listed(&records).is_empty());
    }

    #[test]
    fn a_failed_branch_names_a_swap_listing_it_could_not_take() {
        let mut copies = SwapCopies::in_dir(None);
        let kept = keep_listed(Err("request timed out".to_owned()), &mut copies);
        let told = lost_text(&kept);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains("could not list the swap files: request timed out"),
            "{told:?}"
        );
    }

    #[test]
    fn a_failed_branch_names_the_swap_listing_a_dead_engine_refused() {
        let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
        let _ = engine.kill_exit();
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(5));
        while !engine.handle.is_closed() {
            assert!(std::time::Instant::now() < deadline, "the link closes");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let kept = keep_swaps(
            &engine.handle,
            engine.is_remote(),
            &mut SwapCopies::in_dir(None),
        );
        let told = lost_text(&kept);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains("could not list the swap files"),
            "{told:?}"
        );
    }

    #[test]
    fn a_branch_writes_the_swap_of_every_modified_buffer() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-all").unwrap();
        let one = scratch.path().join("one.txt");
        let two = scratch.path().join("two.txt");
        std::fs::write(&one, "on disk\n").unwrap();
        std::fs::write(&two, "on disk\n").unwrap();
        let swaps = scratch.path().join("swap");
        std::fs::create_dir_all(&swaps).unwrap();
        // no swap is written on its own while the test runs
        let options = format!(
            "lua vim.o.directory = [[{}//]]; vim.o.updatecount = 10000; \
             vim.o.updatetime = 3600000",
            swaps.display()
        );
        let mut rig = Rig::new();
        let (mut engine, _pump, _route, _ai_route, _executor) = rig.launch(
            EngineConfig::default()
                .with_isolated_sockets(true)
                .with_arg("--clean")
                .with_arg("--cmd")
                .with_arg(options)
                .with_env("XDG_STATE_HOME", scratch.path().join("state"))
                .with_arg(&one)
                .with_arg(&two),
        );
        engine
            .handle
            .command(
                "call bufload(2) | call setbufline(1, 1, 'first unsaved') \
                 | call setbufline(2, 1, 'second unsaved')",
            )
            .unwrap();

        let kept = keep_swaps(
            &engine.handle,
            engine.is_remote(),
            &mut SwapCopies::in_dir(None),
        );
        let _ = engine.handle.command("qa!");
        let _ = engine.wait_exit();
        assert_eq!(kept.copied.len(), 2, "{:?}", kept.copied);
        for ((_, copy), text) in kept.copied.iter().zip(["first", "second"]) {
            let bytes = std::fs::read(copy).unwrap();
            let unsaved = format!("{text} unsaved");
            assert!(
                bytes
                    .windows(unsaved.len())
                    .any(|w| w == unsaved.as_bytes()),
                "{} holds no {unsaved:?}",
                copy.display()
            );
        }
    }

    #[test]
    fn a_record_is_locked_before_a_sweep_can_see_it() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-open").unwrap();
        let records = scratch.path().join("records");
        std::fs::create_dir_all(&records).unwrap();
        let pid = std::process::id().to_string();
        // a view starting beside this one, ahead of its lock
        let starting = format!("1{FRESH_SUFFIX}");
        std::fs::write(records.join(&starting), "").unwrap();
        // a view with this pid that stopped before its rename
        std::fs::write(records.join(format!("{pid}{FRESH_SUFFIX}")), "").unwrap();

        let mut copies = SwapCopies::in_dir(Some(records.clone()));
        copies.note(&[PathBuf::from("/w/a.swp.view-branch")]);
        let probe = std::fs::File::open(records.join(&pid)).unwrap();
        assert!(probe.try_lock().is_err(), "the record is locked");
        drop(probe);
        restore_in(&records);
        let mut left = crate::dvr::io::listed(&records);
        left.sort();
        assert_eq!(left, [starting, pid], "a record not locked yet is left");
    }

    #[test]
    fn a_record_left_unlocked_under_its_fresh_name_is_swept_once_old() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-fresh").unwrap();
        let records = scratch.path().join("records");
        std::fs::create_dir_all(&records).unwrap();
        let plant = |name: &str, age: u64| {
            let file = std::fs::File::create(records.join(name)).unwrap();
            let at = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            file.set_modified(at).unwrap();
            file
        };
        // pids past every platform's ceiling, so no process holds them
        let abandoned = format!("2000000007{FRESH_SUFFIX}");
        drop(plant(&abandoned, 60));
        let starting = format!("2000000008{FRESH_SUFFIX}");
        drop(plant(&starting, 0));
        let held = format!("2000000009{FRESH_SUFFIX}");
        let lock = plant(&held, 60);
        lock.try_lock().unwrap();

        restore_in(&records);
        let mut left = crate::dvr::io::listed(&records);
        left.sort();
        assert_eq!(left, [starting, held], "only the old unlocked one goes");
        drop(lock);
    }

    /// A view stalled between making its record and locking it keeps the
    /// record, however old, while its pid runs.
    #[test]
    fn a_fresh_record_whose_view_still_runs_is_left_at_any_age() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-stalled").unwrap();
        let records = scratch.path().join("records");
        std::fs::create_dir_all(&records).unwrap();
        // this test's own process stands in for the stalled view
        let stalled = format!("{}{FRESH_SUFFIX}", std::process::id());
        let file = std::fs::File::create(records.join(&stalled)).unwrap();
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        file.set_modified(at).unwrap();
        drop(file);

        restore_in(&records);
        assert_eq!(
            crate::dvr::io::listed(&records),
            [stalled],
            "a running view's record is left"
        );
    }

    #[test]
    fn branch_closes_the_surfaces_opened_after_the_frame() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-tree").unwrap();
        let mut rig = Rig::new();
        rig.model.cwd = scratch.path().to_path_buf();
        let respawn = |_: &[String]| EngineConfig::isolated();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        typed(&mut rig, &executor, &keys(&["i", "a", "<Esc>"]));
        let at = rig.frames;
        let _ = rig.model.close_tree();
        let tree = Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_owned(),
            verb: "toggle".to_owned(),
        };
        rig.dispatch(&executor, tree);
        rig.frames += 1;
        rig.model.dvr.note_frame(rig.frames, 1);
        rig.settle(&engine, &pump, &executor, "the tree opens", |r, _| {
            r.model.focus() != Focus::Engine
        });

        let _fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |r, e| line(e, 1) == "a" && !r.native.holds_input(),
        );
        let tree_open = rig
            .model
            .overlays()
            .iter()
            .any(|ov| matches!(ov.kind, OverlayKind::Tree(_)));
        assert!(!tree_open, "the tree opened after the frame stays closed");
        assert_eq!(rig.model.focus(), Focus::Engine);
        assert!(rig.model.surfaces.take_reopen().is_empty());
    }

    #[test]
    fn a_key_typed_while_the_branch_starts_lands_after_the_replay() {
        let mut rig = Rig::new();
        let respawn = |_: &[String]| EngineConfig::isolated();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        let mut hello = keys(&["i"]);
        hello.extend(chars("hello"));
        hello.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &hello);
        rig.settle(&engine, &pump, &executor, "the session types", |_, e| {
            line(e, 1) == "hello" && eval(e, "mode()") == "n"
        });

        let mut fresh = rig
            .start_branch(
                &mut engine,
                &respawn,
                (&route, &ai_route, &executor),
                rig.frames,
            )
            .expect("the replacement starts");
        assert!(
            rig.model.dvr.has_replay(),
            "the key below is typed while the replay is owed"
        );
        typed(&mut rig, &fresh.executor, &keys(&["i"]));
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the replay runs, then the key",
            |_, e| line(e, 1) == "hello" && eval(e, "mode()") == "i",
        );
        let mut more = chars("X");
        more.push("<Esc>".to_owned());
        typed(&mut rig, &fresh.executor, &more);
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the branch types",
            |r, e| !r.model.dvr.draining() && line(e, 1) == "hellXo" && eval(e, "mode()") == "n",
        );

        let at = rig.frames;
        let _again = rig.branch(
            &mut fresh.engine,
            &respawn,
            (&route, &ai_route, &fresh.executor),
            at,
            |_, e| line(e, 1) == "hellXo" && eval(e, "mode()") == "n",
        );
    }

    /// A pending review of two hunks against `path`, bound to buffer 1 and
    /// ready to accept, so a decided hunk leaves the review open. The file
    /// holds the text the hunks were computed against, so the review binds
    /// to it again in an engine a branch starts.
    fn pending_review(rig: &mut Rig, path: &std::path::Path) {
        use view_core::native::ai_panel::{DiffReviewState, ReviewSync};
        let old = "a\nb\nc\n";
        std::fs::write(path, old).unwrap();
        let hunks = view_core::native::diff::hunk::diff(Some(old), "A\nb\nC\n");
        let generation = rig.model.next_hidden_generation();
        let mut review = DiffReviewState::new(4, path.to_path_buf(), generation, hunks);
        review.buffer = Some(view_core::msg::BufferHandle(1));
        review.sync = ReviewSync::Live;
        rig.model.ai_panel_mut().pending_diff = Some(review);
    }

    /// Whether the review is bound again, to the file's own buffer in the
    /// engine the branch started and no longer to the one it was opened on.
    fn review_live(rig: &Rig) -> bool {
        rig.model
            .ai_panel()
            .pending_diff
            .as_ref()
            .is_some_and(|review| {
                review.sync == view_core::native::ai_panel::ReviewSync::Live
                    && review.buffer != Some(view_core::msg::BufferHandle(1))
            })
    }

    fn statuses(rig: &Rig) -> Vec<view_core::native::diff::HunkStatus> {
        let review = rig.model.ai_panel().pending_diff.as_ref();
        review.map_or_else(Vec::new, |r| r.hunks.iter().map(|h| h.status).collect())
    }

    #[test]
    fn a_review_key_replayed_by_a_branch_decides_nothing() {
        use view_core::native::diff::HunkStatus;
        let mapped = || {
            EngineConfig::isolated()
                .with_arg("--cmd")
                .with_arg("nnoremap ga <Cmd>View review accept<CR>")
        };
        let respawn = |_: &[String]| mapped();
        let scratch = view_test_support::ScratchDir::new("dvr-branch-review").unwrap();
        let path = scratch.path().join("a.rs");
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(mapped());
        pending_review(&mut rig, &path);
        typed(&mut rig, &executor, &keys(&["g", "a"]));
        rig.settle(&engine, &pump, &executor, "the mapping accepts", |r, _| {
            statuses(r).first() != Some(&HunkStatus::Fresh)
        });
        typed(&mut rig, &executor, &keys(&["x"]));
        let at = rig.frames;
        rig.model.ai_panel_mut().pending_diff = None;
        pending_review(&mut rig, &path);

        let fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |_, e| answers(e),
        );
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the review binds again in the engine the branch started",
            |r, _| review_live(r),
        );
        assert_eq!(
            statuses(&rig),
            [HunkStatus::Fresh, HunkStatus::Fresh],
            "the replayed key accepts nothing in the pending review"
        );
        let entries = format!("{:?}", rig.model.engine.messages.entries);
        assert!(
            !entries.contains("can no longer be written"),
            "the replayed key reached no review: {entries}"
        );

        let mut line = keys(&[":"]);
        line.extend(chars("View review reject"));
        line.push("<CR>".to_owned());
        typed(&mut rig, &fresh.executor, &line);
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "a verb typed after the drain decides the hunk",
            |r, _| statuses(r).first() == Some(&HunkStatus::Rejected),
        );
    }

    #[test]
    fn a_review_verb_a_replayed_key_schedules_decides_nothing() {
        use view_core::native::diff::HunkStatus;
        let mapped = || {
            EngineConfig::isolated().with_arg("--cmd").with_arg(
                "nnoremap ga <Cmd>lua vim.schedule(function() \
                 vim.cmd('View review accept') end)<CR>",
            )
        };
        let respawn = |_: &[String]| mapped();
        let scratch = view_test_support::ScratchDir::new("dvr-branch-review").unwrap();
        let path = scratch.path().join("a.rs");
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(mapped());
        pending_review(&mut rig, &path);
        typed(&mut rig, &executor, &keys(&["g", "a"]));
        rig.settle(&engine, &pump, &executor, "the mapping accepts", |r, _| {
            statuses(r).first() != Some(&HunkStatus::Fresh)
        });
        typed(&mut rig, &executor, &keys(&["x"]));
        let at = rig.frames;
        rig.model.ai_panel_mut().pending_diff = None;
        pending_review(&mut rig, &path);

        let fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |_, e| answers(e),
        );
        let told = format!("{:?}", rig.model.engine.messages.entries);
        assert!(
            told.contains("do nothing until the branch's replay finishes; press it again after"),
            "{told}"
        );
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the review binds again in the engine the branch started",
            |r, _| review_live(r),
        );

        // nvim sends the scheduled verb ahead of this line's, so a verb
        // the drain let through decides the first hunk before it
        let mut line = keys(&[":"]);
        line.extend(chars("View review reject"));
        line.push("<CR>".to_owned());
        typed(&mut rig, &fresh.executor, &line);
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the typed verb decides a hunk",
            |r, _| statuses(r).iter().any(|s| *s != HunkStatus::Fresh),
        );
        assert_eq!(
            statuses(&rig),
            [HunkStatus::Rejected, HunkStatus::Fresh],
            "the scheduled accept decided nothing"
        );
    }

    #[test]
    fn a_replayed_export_line_writes_nothing() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-export").unwrap();
        let clip = scratch.path().join("a.vdvr");
        let respawn = |_: &[String]| EngineConfig::isolated();
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        let mut line = keys(&[":"]);
        line.extend(chars(&format!("View dvr export {}", clip.display())));
        line.push("<CR>".to_owned());
        typed(&mut rig, &executor, &line);
        let exports = |rig: &mut Rig| {
            std::iter::from_fn(|| rig.model.dvr.take_request())
                .filter(|r| matches!(r, DvrRequest::Export(_)))
                .count()
        };
        let mut live = 0;
        // the line's hold can outlast its export, and keys typed under it
        // stay held
        rig.settle(&engine, &pump, &executor, "the line exports", |r, _| {
            live += exports(r);
            live == 1 && !r.model.submit_hold.is_holding()
        });
        typed(&mut rig, &executor, &keys(&["x"]));
        let at = rig.frames;

        let _fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |_, e| answers(e),
        );
        assert_eq!(exports(&mut rig), 0, "the replayed line queues no export");
    }

    #[test]
    fn a_branch_that_cannot_start_leaves_the_recording_as_it_was() {
        use view_core::native::dvr::Marker;
        let tries = std::cell::Cell::new(0);
        let respawn = |_: &[String]| {
            tries.set(tries.get() + 1);
            if tries.get() == 1 {
                EngineConfig::isolated().with_nvim_bin("/nonexistent/nvim")
            } else {
                EngineConfig::isolated()
            }
        };
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        typed(&mut rig, &executor, &keys(&["i", "a", "<Esc>"]));
        let at = rig.frames;
        typed(&mut rig, &executor, &keys(&["x"]));
        rig.settle(&engine, &pump, &executor, "the session types", |_, e| {
            line(e, 1).is_empty()
        });
        let logged = rig.model.dvr.inputs().count();

        let failed = rig.start_branch(&mut engine, &respawn, (&route, &ai_route, &executor), at);
        assert!(matches!(failed, Err(AttachFailure::Spawn(_))));
        let dvr = &rig.model.dvr;
        assert_eq!(dvr.inputs().count(), logged, "the log is not cut");
        assert!(
            dvr.dead().is_empty(),
            "every frame can still be branched from"
        );
        assert!(dvr.markers().iter().all(|(_, m)| *m != Marker::Branch));
        assert!(!dvr.is_branching() && !dvr.has_replay());

        // the restart the loop runs after a failed branch
        let back = crate::recovery::restart_engine(
            &mut engine,
            &respawn,
            &mut rig.model,
            &rig.channels,
            (&route, &ai_route, &executor),
        )
        .expect("an engine comes back");
        let back = rig.cut_over(back);
        rig.settle(
            &back.engine,
            &back.pump,
            &back.executor,
            "the restarted engine answers",
            |_, e| answers(e),
        );
        assert!(rig
            .model
            .dvr
            .markers()
            .iter()
            .any(|(_, m)| *m == Marker::EngineRestart));
    }

    /// A startup that asks a question and then sets a mapping from a
    /// scheduled `VimEnter` callback, in both editors: the replay answers
    /// the question, and the keys typed after the launch had started wait
    /// for the replacement's startup, so they reach the mapping as the
    /// recorded ones did.
    #[test]
    fn a_startup_prompt_both_editors_show_gets_its_answer_and_the_rest_waits_for_the_startup() {
        let (_dir, swaps, file) = crashed_swap();
        let respawn = |_: &[String]| {
            EngineConfig::isolated()
                .with_arg("--cmd")
                .with_arg("lua vim.g.answer = vim.fn.input('startup? ')")
                .with_arg("--cmd")
                .with_arg(
                    "autocmd VimEnter * lua vim.schedule(function() \
                     vim.keymap.set('n', 'O', 'O>> ') end)",
                )
                .with_arg("--cmd")
                .with_arg(swaps.as_str())
                .with_arg("-r")
                .with_arg(file.as_str())
        };
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(respawn(&[]));
        // the answer, then the key the recovery's report waits for
        let mut answer = chars("yes");
        answer.extend(keys(&["<CR>", "<CR>"]));
        typed(&mut rig, &executor, &answer);
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(20));
        let mut settled = false;
        // an eval waits behind the prompt, so the mapping is read only once
        // the launch has settled
        while !(settled && !eval(&engine, "maparg('O', 'n')").is_empty()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the launch settles and maps O"
            );
            let Ok(msg) = rig.rx.try_recv() else {
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            };
            settled |= matches!(msg, Msg::EngineSettled { .. });
            let msg = match msg {
                Msg::RedrawReady => Msg::Redraw(pump.take_damage()),
                msg => msg,
            };
            rig.dispatch(&executor, msg);
        }
        let mut second = keys(&["O"]);
        second.extend(chars("Second line."));
        second.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &second);
        rig.settle(&engine, &pump, &executor, "the mapping runs", |_, e| {
            line(e, 1) == ">> Second line." && eval(e, "mode()") == "n"
        });
        let at = rig.frames;

        let fresh = rig.branch(
            &mut engine,
            &respawn,
            (&route, &ai_route, &executor),
            at,
            |_, e| line(e, 2) == "one" && eval(e, "mode()") == "n",
        );
        assert_eq!(
            line(&fresh.engine, 1),
            ">> Second line.",
            "the frame's text"
        );
        assert_eq!(eval(&fresh.engine, "get(g:, 'answer', '')"), "yes");
        let entries = format!("{:?}", rig.model.engine.messages.entries);
        assert!(!entries.contains("stopped at"), "{entries}");
    }

    /// A replacement that misses its handshake fails the branch. The stop
    /// of the editor the branch replaced is the branch's own, so the
    /// restart that follows brings an editor back and view keeps running.
    /// The keys typed while the branch waited reach the restarted editor in
    /// order. A pass that goes on after the failure sends them nowhere
    /// else, and a write it makes to the stopped editor quits nothing.
    #[test]
    fn a_branch_whose_replacement_misses_its_handshake_restarts_the_editor() {
        let tries = std::cell::Cell::new(0);
        let respawn = |_: &[String]| {
            tries.set(tries.get() + 1);
            if tries.get() == 1 {
                EngineConfig::isolated()
                    .with_arg("--cmd")
                    .with_arg("lua vim.uv.sleep(3000)")
                    .with_handshake_timeout(std::time::Duration::from_millis(300))
            } else {
                EngineConfig::isolated()
            }
        };
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        typed(&mut rig, &executor, &keys(&["i", "a", "<Esc>"]));
        let at = rig.frames;
        rig.settle(&engine, &pump, &executor, "the session types", |_, e| {
            line(e, 1) == "a"
        });
        let stopped = engine.generation();

        let plan = rig.confirm_branch(at);
        let mut flight = begin(&engine, plan, &mut rig.copies, &rig.channels.msg);
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(30));
        let mut waited = keys(&["o", "b", "c", "<Esc>"]).into_iter();
        let failed = loop {
            if let Some(landed) = advance(
                &mut flight,
                &mut engine,
                &respawn,
                &mut rig.model,
                &rig.channels,
                (&route, &ai_route, &executor),
                &mut rig.copies,
            ) {
                break landed;
            }
            if let Some(key) = waited.next() {
                typed(&mut rig, &executor, &[key]);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the branch never landed"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(matches!(failed, Err(AttachFailure::Spawn(_))));
        assert_eq!(waited.next(), None, "the branch failed before every key");
        assert_eq!(
            rig.model.dvr.branch_wait(),
            None,
            "the failed branch still waits"
        );
        let received = loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let msg = rig
                .rx
                .recv_timeout(left)
                .expect("the stopped editor's stop arrives");
            if matches!(msg, Msg::EngineStopped { .. }) {
                break Ok(msg);
            }
        };
        let mut state = crate::recovery::LoopState {
            branch_stopped: Some(stopped),
            restart_requested: true,
            ..crate::recovery::LoopState::default()
        };
        assert!(
            !crate::runtime::stopped_by_branch(&received, &crate::recovery::LoopState::default()),
            "a stop no branch caused is read as one"
        );
        assert!(
            crate::runtime::stopped_by_branch(&received, &state),
            "the branch's stop reads as the person quitting"
        );

        // the rest of a pass that went on past the failure
        let mut due = due_replay(&mut rig.model, &rig.native);
        assert!(
            due.is_empty(),
            "the keys went to the stopped editor: {due:?}"
        );
        due.push(Msg::Resized {
            width: 90,
            height: 30,
        });
        due.push(Msg::Key(Key {
            notation: "<C-l>".to_owned(),
        }));
        let mut follow_ups = FollowUps {
            native: &mut rig.native,
            theme: &mut rig.theme,
            speculate: crate::speculate::SpeculationClock::default(),
        };
        for msg in due {
            let quit = crate::recovery::step(
                &mut rig.model,
                &executor,
                &mut follow_ups,
                &mut state,
                || crate::runtime::engine_stop(&mut engine),
                msg,
            );
            assert_eq!(quit, None, "a write to the stopped editor quit view");
        }
        assert!(!state.connection_lost, "the stopped editor read as lost");

        // the restart the loop runs after a failed branch
        let back = crate::recovery::restart_engine(
            &mut engine,
            &respawn,
            &mut rig.model,
            &rig.channels,
            (&route, &ai_route, &executor),
        )
        .expect("an engine comes back");
        let back = rig.cut_over(back);
        rig.settle(
            &back.engine,
            &back.pump,
            &back.executor,
            "the keys typed while the branch waited reach the restarted editor",
            |r, e| !r.model.dvr.owes_input() && line(e, 2) == "bc" && eval(e, "mode()") == "n",
        );
        assert_eq!(
            eval(&back.engine, "line('$')"),
            "2",
            "the held keys were sent more than once"
        );
    }

    /// A terminal resized while a replacement started, after it was
    /// attached at the old size and with no replay to close on the new one,
    /// leaves the fresh editor at the size the terminal has.
    #[test]
    fn a_resize_while_the_replacement_starts_reaches_it_with_no_replay() {
        resized_while_the_replacement_starts(false);
    }

    /// The same resize reaches the fresh editor when its staged replay is
    /// dropped after it was installed.
    #[test]
    fn a_resize_while_the_replacement_starts_reaches_it_when_its_replay_is_dropped() {
        resized_while_the_replacement_starts(true);
    }

    /// Resizes the terminal while a replacement attached on its spawn
    /// thread starts, dropping the replay with `<C-c>` before the spawn,
    /// or after the install when `staged`, and waits for the fresh editor
    /// to take the terminal's size.
    fn resized_while_the_replacement_starts(staged: bool) {
        in_a_recovered_session(
            &[],
            |rig, engine, respawn, (route, ai_route, executor), at| {
                let plan = rig.confirm_branch(at);
                let interrupt = Msg::Key(Key {
                    notation: "<C-c>".to_owned(),
                });
                if !staged {
                    let _ = view_core::update::update(&mut rig.model, interrupt.clone());
                }
                let mut flight = begin(engine, plan, &mut rig.copies, &rig.channels.msg);
                let deadline = std::time::Instant::now()
                    + view_test_support::host_deadline(std::time::Duration::from_secs(30));
                let mut resized = false;
                let fresh = loop {
                    if let Some(landed) = advance(
                        &mut flight,
                        engine,
                        respawn,
                        &mut rig.model,
                        &rig.channels,
                        (route, ai_route, executor),
                        &mut rig.copies,
                    ) {
                        break landed.expect("the replacement starts");
                    }
                    if flight.kept.is_some() && !resized {
                        assert!(flight.attached, "the replacement attaches on its thread");
                        rig.dispatch(
                            executor,
                            Msg::Resized {
                                width: 100,
                                height: 30,
                            },
                        );
                        resized = true;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "the branch never landed"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                assert!(resized, "the spawn answered before the resize");
                let fresh = rig.cut_over(fresh);
                if staged {
                    assert!(rig.model.dvr.has_replay(), "the replay is staged");
                    rig.dispatch(&fresh.executor, interrupt);
                    assert!(!rig.model.dvr.has_replay(), "the replay is dropped");
                }
                let (width, _) = rig.model.grid_target();
                rig.settle(
                    &fresh.engine,
                    &fresh.pump,
                    &fresh.executor,
                    "the fresh editor takes the terminal's size",
                    |_, e| eval(e, "nvim_list_uis()[0].width") == width.to_string(),
                );
            },
        );
    }

    /// A branch's thread that panics still wakes the loop, and the loop
    /// reads the branch as failed.
    #[test]
    fn a_branch_thread_that_panics_wakes_the_loop() {
        let (tx, rx) = mpsc::sync_channel(4);
        let wake = crate::wake::LoopSender::new(tx);
        let (stage_tx, stage) = mpsc::channel();
        run_off_loop("dvr-branch-test", &wake, stage_tx, || {
            std::panic::resume_unwind(Box::new("the work failed"))
        });
        let woke = rx.recv_timeout(view_test_support::host_deadline(
            std::time::Duration::from_secs(5),
        ));
        assert!(
            matches!(woke, Ok(Msg::DvrIo(DvrIoReply::Branching))),
            "{woke:?}"
        );
        assert!(matches!(stage.try_recv(), Err(TryRecvError::Disconnected)));
    }

    /// A replacement spawned and never installed when the loop quits is
    /// ended after the terminal is restored, whether its spawn had answered
    /// by then or answers later, and its job is gone when view's teardown
    /// returns.
    #[cfg(unix)]
    #[test]
    fn a_replacement_left_by_a_quit_ends_after_the_restore_with_its_jobs() {
        for late in [false, true] {
            let scratch = view_test_support::ScratchDir::new("dvr-branch-unused").unwrap();
            let replacement = Engine::spawn(EngineConfig::isolated()).unwrap();
            let job = start_job(
                &replacement,
                scratch.path(),
                "trap 'sleep 1; exit 0' TERM\n",
            );
            let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
            let engine_pid = engine.pid();
            let (tx, stage) = mpsc::channel();
            let (wake, _woken) = mpsc::sync_channel(4);
            let flight = InFlight {
                plan: None,
                stage,
                wake: crate::wake::LoopSender::new(wake),
                kept: Some(KeptSwaps::default()),
                attached: false,
                size: (0, 0),
            };
            let send = move || {
                let _ = tx.send(Stage::Started(Box::new(Ok(replacement))));
            };
            let sender = if late {
                Some(std::thread::spawn(move || {
                    // sent once the engine has ended, so the teardown is
                    // already waiting on the replacement when it arrives
                    let deadline = std::time::Instant::now()
                        + view_test_support::host_deadline(std::time::Duration::from_secs(10));
                    while view_test_support::pid_running(engine_pid)
                        && std::time::Instant::now() < deadline
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    send();
                }))
            } else {
                send();
                None
            };
            let mut running_at_restore = false;
            let code = crate::end_session(
                || {
                    running_at_restore = job
                        .pids
                        .iter()
                        .all(|pid| view_test_support::pid_running(*pid));
                },
                &mut engine,
                FlightSlot(Some(flight)),
                crate::reattach::Reattach::default(),
                7,
            );
            let [shell, _] = job.pids;
            let left = view_test_support::pid_running(shell);
            if let Some(sender) = sender {
                let _ = sender.join();
            }
            job.wait_gone();
            assert!(
                running_at_restore,
                "the replacement was ended before the terminal was restored"
            );
            assert!(
                !left,
                "view's teardown returned with the replacement's job running (late: {late})"
            );
            assert_eq!(code, 7, "a replacement's status is not view's");
        }
    }

    /// A panic unwinding past the branch in flight still ends the
    /// replacement its spawn sends afterwards, jobs first, before the
    /// unwind goes on.
    #[test]
    fn a_panic_during_a_branch_ends_a_replacement_sent_after_it() {
        let scratch = view_test_support::ScratchDir::new("dvr-branch-panic").unwrap();
        let replacement = Engine::spawn(EngineConfig::isolated()).unwrap();
        let job = start_job(
            &replacement,
            scratch.path(),
            "trap 'sleep 1; exit 0' TERM\n",
        );
        let (tx, stage) = mpsc::channel();
        let (wake, _woken) = mpsc::sync_channel(4);
        let flight = InFlight {
            plan: None,
            stage,
            wake: crate::wake::LoopSender::new(wake),
            kept: Some(KeptSwaps::default()),
            attached: false,
            size: (0, 0),
        };
        let (armed, unwinding) = mpsc::channel::<()>();
        let sender = std::thread::spawn(move || {
            let _ = unwinding.recv();
            let _ = tx.send(Stage::Started(Box::new(Ok(replacement))));
        });
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _slot = FlightSlot(Some(flight));
            // dropped first, so the send comes once the unwind has begun
            let _armed = armed;
            std::panic::resume_unwind(Box::new("a paint panicked"));
        }));
        let [shell, _] = job.pids;
        let left = view_test_support::pid_running(shell);
        let _ = sender.join();
        job.wait_gone();
        assert!(unwound.is_err(), "the panic went on past the slot");
        assert!(
            !left,
            "the unwind went on with the replacement's job running"
        );
    }

    /// The longest a branch can take from `y` to the end of its replay, as
    /// `docs/keymaps.md` states it, is the sum of [`BRANCH_BOUNDS`], and the
    /// page names each of them.
    #[test]
    fn the_documented_worst_case_of_a_branch_is_the_sum_of_its_bounds() {
        let parts = BRANCH_BOUNDS;
        let seconds = |bound: std::time::Duration| format!("{} seconds", bound.as_secs_f64());
        let page = include_str!("../../../../docs/keymaps.md").replace('\n', " ");
        let stated = page
            .split_once("A branch takes at most ")
            .and_then(|(_, rest)| rest.split_once("finish."))
            .map(|(sentence, _)| sentence)
            .expect("the page states the worst case");
        let total: std::time::Duration = parts.iter().sum();
        assert!(
            stated.starts_with(&format!("{} from `y`", seconds(total))),
            "the page states {stated:?} where the bounds add up to {total:?}"
        );
        for part in parts {
            assert!(
                stated.contains(&format!(" {}", seconds(part))),
                "the page leaves out {part:?}: {stated:?}"
            );
        }
    }

    /// A replacement slow to start holds up none of the loop's passes: each
    /// step of the branch returns at once, the frame stays on screen
    /// meanwhile, and a key typed then waits for the replay.
    #[test]
    fn a_slow_replacement_never_holds_up_the_loop() {
        let respawn = |_: &[String]| {
            EngineConfig::isolated()
                .with_arg("--cmd")
                .with_arg("lua vim.uv.sleep(1500)")
        };
        let mut rig = Rig::new();
        let (mut engine, pump, route, ai_route, executor) = rig.launch(EngineConfig::isolated());
        let mut hello = keys(&["i"]);
        hello.extend(chars("hello"));
        hello.push("<Esc>".to_owned());
        typed(&mut rig, &executor, &hello);
        rig.settle(&engine, &pump, &executor, "the session types", |_, e| {
            line(e, 1) == "hello" && eval(e, "mode()") == "n"
        });
        let at = rig.frames;

        let plan = rig.confirm_branch(at);
        let mut flight = begin(&engine, plan, &mut rig.copies, &rig.channels.msg);
        let step_bound = view_test_support::host_deadline(std::time::Duration::from_millis(250));
        let deadline = std::time::Instant::now()
            + view_test_support::host_deadline(std::time::Duration::from_secs(30));
        let mut longest = std::time::Duration::ZERO;
        let mut held = false;
        let fresh = loop {
            let step = std::time::Instant::now();
            let landed = advance(
                &mut flight,
                &mut engine,
                &respawn,
                &mut rig.model,
                &rig.channels,
                (&route, &ai_route, &executor),
                &mut rig.copies,
            );
            longest = longest.max(step.elapsed());
            if let Some(landed) = landed {
                break landed.expect("the replacement starts");
            }
            assert_eq!(
                rig.model.dvr.waiting_frame(),
                Some(at),
                "the frame stays on screen"
            );
            if !held {
                typed(&mut rig, &executor, &keys(&["a"]));
                assert_eq!(
                    rig.model.dvr.branch_wait(),
                    Some((BranchPhase::Starting, 1))
                );
                held = true;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the branch never landed"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(
            longest < step_bound,
            "a step of the branch held the loop for {longest:?}"
        );
        let fresh = rig.cut_over(fresh);
        rig.settle(
            &fresh.engine,
            &fresh.pump,
            &fresh.executor,
            "the replay runs, then the key",
            |r, e| {
                !r.model.dvr.owes_input()
                    && !r.model.dvr.draining()
                    && line(e, 1) == "hello"
                    && eval(e, "mode()") == "i"
            },
        );
        rig.answered_in_time();
    }
}
