//! The bin's own construction and driving of an [`AiSession`]: the piece
//! `view-ai` deliberately leaves outside its own boundary (it never
//! constructs a runtime for itself and never speaks for `[ai]` config), and
//! the piece `view-core` cannot own at all (it is pure, and provisioning
//! does real I/O).
//!
//! An [`AiWorker`] is a handle two things share: the AI-context worker
//! thread, which forwards every command through [`AiWorker::dispatch_to`],
//! and the background thread `dispatch_to` spawns the first time an agent
//! is asked for with nothing running. Every agent session the editor runs
//! has its own slot in the one worker, and every event a session emits
//! reaches the loop as [`Msg::AiFrom`], tagged with the agent it came from.
//! Nothing here touches the loop thread beyond a channel send and a mutex
//! lock around a handful of slot swaps, both of which are the same
//! non-blocking shape every other worker in this crate already uses
//! (`clipboard.rs`, `tree-scan` in `runtime.rs`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use view_ai::{
    AdapterSource, AgentLaunch, AgentSpec, AiError, AiSession, ClaudeCodeAdapter, ProvisionError,
    WatchHandle,
};
use view_core::msg::Msg;
use view_core::native::ai_event::{AgentId, AiCommand, AiEvent};
use view_engine::process::BundledEngine;

use crate::runtime::spawn_or_log;
use crate::wake::LoopSender;

/// Where one agent session stands. An agent with no slot is idle: never
/// asked for yet, or its last session ended or failed to start, and the
/// next prompt for it spawns from there.
///
/// `Spawning`'s `pending` is the only queue this module adds: once an
/// [`AiSession`] exists, its own `send` already queues onto an unbounded
/// channel the session task drains as soon as the protocol handshake lets
/// it, so nothing here duplicates that. What `AiSession::send` cannot help
/// with is the narrower window before that value exists at all --
/// provisioning and spawning run on a background thread precisely because
/// they can block on a download, so a command that arrives while that
/// thread is still working has nowhere else to wait.
///
/// `attempt` names the spawn that made the slot, and is the id of the
/// slot's hold on the shared watch.
enum AiSlot {
    /// A background thread is resolving the agent and spawning it.
    Spawning {
        attempt: u64,
        pending: Vec<AiCommand>,
    },
    /// A live session, taking every future command directly.
    Ready { attempt: u64, session: AiSession },
}

impl AiSlot {
    fn attempt(&self) -> u64 {
        match self {
            Self::Spawning { attempt, .. } | Self::Ready { attempt, .. } => *attempt,
        }
    }
}

/// Everything [`resolve_launch`] can fail with, folded into one type so
/// [`AiWorker::spawn_in_background`] has a single error to report through
/// [`AiEvent::SessionCrashed`] regardless of which stage failed.
#[derive(Debug, thiserror::Error)]
enum SpawnFailure {
    /// `[ai]` names an adapter id this build has no [`ClaudeCodeAdapter`]
    /// (or other) provisioner for.
    #[error("unknown AI agent id \"{0}\" (this build only knows \"claude-code\")")]
    UnknownAdapter(String),
    /// `[ai]` names an `agent = [...]` with nothing in it -- refused
    /// already by `AiConfig`'s own parse, so reaching this is a
    /// same-process config/spawn disagreement rather than a user error, and
    /// is reported the same way any other spawn failure is rather than
    /// unwrapped.
    #[error("the configured agent command has no program to run")]
    EmptyCommand,
    /// Downloading, verifying, or extracting the pinned adapter failed.
    #[error("could not provision the AI agent: {0}")]
    Provision(#[from] ProvisionError),
    /// The resolved command could not be started as a child process.
    #[error("{0}")]
    Session(#[from] AiError),
}

/// The step [`AiWorker::spawn_in_background`] calls through rather than
/// naming [`resolve_launch`] directly, so a test can replace it with a
/// fixture that genuinely blocks.
///
/// That indirection is what makes "provisioning never runs on the loop
/// thread" a falsifiable claim instead of one only true of today's
/// implementation: a resolver that sleeps for seconds, paired with an
/// assertion that `dispatch_to` still returns in milliseconds, fails the
/// moment the resolve-and-spawn step is inlined onto the calling thread --
/// a mutation a merely fast-failing fixture (a nonexistent program) cannot
/// distinguish from the real off-thread behavior it is supposed to prove.
type Resolver = Arc<dyn Fn(&AgentSpec, &Path) -> Result<AgentLaunch, SpawnFailure> + Send + Sync>;

/// The launch `resolver` answers for `spec`, carrying the worker's `home`.
fn launch_for(
    resolver: &Resolver,
    spec: &AgentSpec,
    cwd: &Path,
    home: Option<PathBuf>,
) -> Result<AgentLaunch, SpawnFailure> {
    resolver(spec, cwd).map(|launch| launch.with_home(home))
}

/// The step [`AiWorker::spawn_in_background`] calls through rather than
/// naming `spawn_or_log` directly, returning whether the OS accepted the
/// worker thread. Exists so a test can prove the thread-spawn-refusal path
/// (see that method's own doc) without needing to genuinely exhaust OS
/// threads in a test process -- there is no portable way to force
/// `std::thread::Builder::spawn` to fail otherwise.
type Spawner = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> bool + Send + Sync>;

/// The default [`Spawner`]: a real OS thread via `spawn_or_log`.
fn default_spawner() -> Spawner {
    Arc::new(|f| spawn_or_log("ai-spawn", f))
}

/// The folder a release ships its pinned adapter tarballs in, beside the
/// running binary in the layout the bundled engine is found in.
pub(crate) fn bundled_adapters() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(BundledEngine::libexec_from(&exe)?.join(view_ai::BUNDLED_ADAPTERS))
}

/// Resolves `spec` to something [`AiSession::spawn`] can run, doing whatever
/// I/O that requires: `ClaudeCodeAdapter::provisioned_from` may unpack the
/// release's bundled tarball or download one. The default [`Resolver`];
/// called only from the background thread [`AiWorker::spawn_in_background`]
/// spawns, never from the loop thread.
fn resolve_launch(spec: &AgentSpec, cwd: &Path) -> Result<AgentLaunch, SpawnFailure> {
    match spec {
        AgentSpec::Id(id) if id == "claude-code" => {
            let adapter = ClaudeCodeAdapter::provisioned_from(bundled_adapters().as_deref())?;
            Ok(AgentLaunch::from_adapter(&adapter, cwd))
        }
        AgentSpec::Id(id) => Err(SpawnFailure::UnknownAdapter(id.clone())),
        AgentSpec::Command(argv) => {
            let (program, args) = argv.split_first().ok_or(SpawnFailure::EmptyCommand)?;
            Ok(AgentLaunch::new(program.clone(), cwd).with_args(args.iter().cloned()))
        }
    }
}

/// How the first-run provisioning notice opens. Its own constant so the
/// acceptance leg that proves the notice reaches the screen reads the words
/// it greps for out of this file rather than restating them.
const PROVISION_NOTICE_PREFIX: &str = "Installing the AI agent";

/// What to tell the user before `resolver` runs, or `None` when there is
/// nothing to tell. Only the case that genuinely waits says anything, so
/// the notice stays a first-run event rather than a line on every session
/// start: a configured `agent = [...]` command spawns straight away, an id
/// this build has no pin for fails straight away, and a pinned adapter
/// already sitting complete in the cache is launched straight away. What is
/// left is the download and dependency install, minutes of it on a cold
/// cache, which is indistinguishable from a broken feature if nothing says
/// it is happening.
///
/// Called from the background thread, never the loop thread: reading the
/// cache to answer is filesystem work, and this crate's own rule about what
/// may run on the paint path does not except a cheap-looking check.
fn provisioning_notice(spec: &AgentSpec) -> Option<String> {
    let AgentSpec::Id(id) = spec else {
        return None;
    };
    let version = view_ai::pinned_version(id)?;
    if view_ai::adapter_is_ready(id) {
        return None;
    }
    first_run_notice(
        id,
        version,
        &view_ai::adapter_source(id, bundled_adapters().as_deref()),
    )
}

/// The first-run notice for the pinned adapter `id` at `version`, which is
/// yet to be installed, its tarball coming from `source`. A tarball already on the
/// machine (bundled, or cached on an earlier run) only has its packages
/// installed. `None` for an error: a refused bundle or a missing cache folder
/// stops the start, and that refusal is what the person sees.
fn first_run_notice(
    id: &str,
    version: &str,
    source: &Result<AdapterSource, ProvisionError>,
) -> Option<String> {
    let first_run = match source {
        Ok(AdapterSource::Bundled | AdapterSource::Cache) => "installs the packages it needs",
        Ok(_) => "downloads and installs it",
        Err(_) => return None,
    };
    Some(format!(
        "{PROVISION_NOTICE_PREFIX} {id} {version}. The first run {first_run}, which can take \
         a few minutes."
    ))
}

/// The out-of-band write watch every agent session of one worker shares.
/// It runs while at least one spawn attempt holds it.
///
/// A hold is taken by the attempt's id when its slot is made, and let go
/// when that session ends, fails to start or is shut down. A hold kept by
/// id is let go at most once, and a late one from a session that is
/// already gone touches nothing but its own hold. A
/// start that finds its own hold already let go tears the watch it just
/// made down, so a session that ends before its watch has started cannot
/// leave one running.
#[derive(Default)]
struct SharedWatch {
    handle: Option<WatchHandle>,
    holders: BTreeSet<u64>,
}

impl SharedWatch {
    /// Lets go of `attempt`'s hold, stopping the watch when no hold is left.
    fn drop_hold(&mut self, attempt: u64) {
        self.holders.remove(&attempt);
        if self.holders.is_empty() {
            if let Some(handle) = self.handle.take() {
                handle.stop();
            }
        }
    }

    /// Whether `attempt` still holds the watch and nothing has started it.
    fn wants_start(&self, attempt: u64) -> bool {
        self.holders.contains(&attempt) && self.handle.is_none()
    }
}

/// Everything an [`AiWorker`] and its clones share, behind the one lock
/// this module takes. Nothing sends on the loop channel or waits on a
/// child while holding it.
#[derive(Default)]
struct WorkerState {
    agents: Vec<(AgentId, AiSlot)>,
    watch: SharedWatch,
    next_attempt: u64,
    /// Set by [`AiWorker::shutdown`]: no session starts after it.
    closed: bool,
}

impl WorkerState {
    fn slot_mut(&mut self, agent: AgentId) -> Option<&mut AiSlot> {
        self.agents
            .iter_mut()
            .find(|(id, _)| *id == agent)
            .map(|(_, slot)| slot)
    }

    fn remove(&mut self, agent: AgentId) -> Option<AiSlot> {
        let index = self.agents.iter().position(|(id, _)| *id == agent)?;
        Some(self.agents.swap_remove(index).1)
    }

    /// Makes `agent`'s slot for a new spawn that owes `first` a reply, and
    /// answers the attempt it holds the watch under.
    fn begin_spawn(&mut self, agent: AgentId, first: AiCommand) -> u64 {
        let attempt = self.next_attempt;
        self.next_attempt += 1;
        self.watch.holders.insert(attempt);
        self.agents.push((
            agent,
            AiSlot::Spawning {
                attempt,
                pending: vec![first],
            },
        ));
        attempt
    }

    /// Takes `agent`'s slot out while it is still spawning, answering the
    /// commands queued on it. A spawning slot is only ever taken by the
    /// thread spawning it, by `end` or by shutdown, so an agent has at most
    /// one.
    fn take_spawning(&mut self, agent: AgentId) -> Option<Vec<AiCommand>> {
        let index = self.agents.iter().position(|(id, _)| *id == agent)?;
        let AiSlot::Spawning { pending, .. } = &mut self.agents[index].1 else {
            return None;
        };
        let pending = std::mem::take(pending);
        self.agents.swap_remove(index);
        Some(pending)
    }
}

type Shared = Arc<Mutex<WorkerState>>;

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, WorkerState> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts the out-of-band write watcher over `cwd` for `attempt`, unless
/// the watch is already running or `attempt` no longer holds it.
///
/// The watcher starts outside the lock, so a hold let go meanwhile, or a
/// watch another attempt published first, is checked again before this
/// one is published; a watch that lost either race is stopped here.
/// `between` runs in that window, after the start and before the second
/// check.
///
/// Starting is best-effort in that a failure never fails the spawn: the
/// watcher is the safety net for a write path ACP itself cannot see or
/// route (an agent's own shell tool), not a precondition for the writes ACP
/// *can* route, which work with no watch running at all. It is not silent,
/// though -- `docs/ai.md` tells the user detection is on, so a session
/// running without it says so through `Msg::ExternalWatchDegraded`.
fn start_watch(
    shared: &Shared,
    attempt: u64,
    cwd: &Path,
    msg: &LoopSender,
    between: impl FnOnce(),
) {
    if !lock(shared).watch.wants_start(attempt) {
        return;
    }
    let emit = msg.clone();
    let handle = match view_ai::spawn_watch(cwd, move |m| {
        let _ = emit.send(m);
    }) {
        Ok(handle) => handle,
        Err(err) => {
            let _ = msg.send(Msg::ExternalWatchDegraded {
                reason: format!("{err}"),
            });
            return;
        }
    };
    between();
    let mut state = lock(shared);
    if !state.watch.wants_start(attempt) {
        drop(state);
        handle.stop();
        return;
    }
    state.watch.handle = Some(handle);
}

/// `msg` from `agent`'s session, its agent event tagged with `agent`.
fn tagged(agent: AgentId, msg: Msg) -> Msg {
    match msg {
        Msg::Ai(event) => Msg::AiFrom { agent, event },
        other => other,
    }
}

/// Whether `command` is view's own bookkeeping toward a session, which the
/// person never asked for: forgetting a proposal, answering a file
/// request, or a permission answer a review gave on the person's behalf.
fn housekeeping(command: &AiCommand) -> bool {
    matches!(
        command,
        AiCommand::DiscardProposal { .. }
            | AiCommand::FsReadReply { .. }
            | AiCommand::FsWriteReply { .. }
            | AiCommand::AnswerPermission { .. }
    )
}

/// The crash `agent` reports with `message`.
fn crashed(agent: AgentId, message: String) -> Msg {
    Msg::AiFrom {
        agent,
        event: AiEvent::SessionCrashed { message },
    }
}

/// The bin's handle on one project's agent sessions.
///
/// Cheap to clone (an `Arc` and a few owned small values): a restarted
/// engine gets a fresh [`crate::runtime::Executor`] wired to the same
/// worker, so a session already running (or already being spawned) survives
/// an engine restart exactly the way the clipboard and picker workers do --
/// see `LoopChannels`'s own doc.
#[derive(Clone)]
pub(crate) struct AiWorker {
    agent_spec: AgentSpec,
    cwd: PathBuf,
    /// The home directory each session writes paths under from `~`.
    home: Option<PathBuf>,
    msg: LoopSender,
    shared: Shared,
    resolver: Resolver,
    spawner: Spawner,
}

impl AiWorker {
    /// A worker for `agent_spec`, with no session running yet.
    pub(crate) fn new(agent_spec: AgentSpec, cwd: PathBuf, msg: LoopSender) -> Self {
        Self::with_seams(
            agent_spec,
            cwd,
            msg,
            Arc::new(resolve_launch),
            default_spawner(),
        )
    }

    fn with_seams(
        agent_spec: AgentSpec,
        cwd: PathBuf,
        msg: LoopSender,
        resolver: Resolver,
        spawner: Spawner,
    ) -> Self {
        Self {
            agent_spec,
            cwd,
            home: None,
            msg,
            shared: Shared::default(),
            resolver,
            spawner,
        }
    }

    /// The same worker, its sessions writing paths under `home` from `~`.
    pub(crate) fn with_home(mut self, home: Option<PathBuf>) -> Self {
        self.home = home;
        self
    }

    /// Same as [`Self::new`], with [`resolve_launch`] replaced by
    /// `resolver` -- the seam a test uses to prove the resolve-and-spawn
    /// step genuinely runs off the calling thread (see [`Resolver`]'s own
    /// doc).
    #[cfg(test)]
    fn new_with_resolver(
        agent_spec: AgentSpec,
        cwd: PathBuf,
        msg: LoopSender,
        resolver: Resolver,
    ) -> Self {
        Self::with_seams(agent_spec, cwd, msg, resolver, default_spawner())
    }

    /// Same as [`Self::new`], with the real OS-thread spawn replaced by
    /// `spawner` -- the seam a test uses to prove the thread-spawn-refusal
    /// path (see [`Spawner`]'s own doc).
    #[cfg(test)]
    fn new_with_spawner(
        agent_spec: AgentSpec,
        cwd: PathBuf,
        msg: LoopSender,
        spawner: Spawner,
    ) -> Self {
        Self::with_seams(agent_spec, cwd, msg, Arc::new(resolve_launch), spawner)
    }

    /// Hands `command` to `agent`'s live session, buffers it for the one
    /// still being spawned, or starts a spawn and buffers it as the first
    /// command that spawn owes a reply to. Never blocks: the lock guards a
    /// handful of slot swaps and, at most, one unbounded-channel send
    /// ([`AiSession::send`]), none of which wait on the agent itself.
    ///
    /// Only [`AiCommand::Prompt`] for an idle agent starts a spawn: every
    /// other command has nothing to answer it yet, so provisioning an agent
    /// only to hand it a `Cancel` (or a permission answer to a request it
    /// never made) would be work with no purpose, paid for by whichever
    /// command happened to arrive first. Those commands instead surface "no
    /// active session" through the same [`AiEvent::SessionCrashed`] path a
    /// genuine crash reports through (see that event's own doc), rather
    /// than a silent no-op the user has no way to notice. After
    /// [`Self::shutdown`] every agent is idle and nothing spawns.
    ///
    /// A `Ready` session whose channel has already closed is removed and
    /// its watch hold let go, and the agent is then treated as idle: the
    /// next `Prompt` restarts it instead of vanishing into a session that
    /// is already gone. The session's channel closes before it reports its
    /// crash, and dropping the session cancels that report, so the hold is
    /// let go here as well as in the crash.
    pub(crate) fn dispatch_to(&self, agent: AgentId, command: AiCommand) {
        let mut state = lock(&self.shared);
        let mut ended = None;
        // a closed session may not have reported its crash yet, and dropping
        // it cancels that report, so its hold is let go here
        if matches!(state.slot_mut(agent), Some(AiSlot::Ready { session, .. }) if session.is_closed())
        {
            ended = state.remove(agent);
            if let Some(slot) = &ended {
                state.watch.drop_hold(slot.attempt());
            }
        }
        let closed = state.closed;
        let spawn = match state.slot_mut(agent) {
            Some(AiSlot::Ready { session, .. }) => {
                session.send(command);
                None
            }
            Some(AiSlot::Spawning { pending, .. }) => {
                pending.push(command);
                None
            }
            None if !closed && matches!(command, AiCommand::Prompt { .. }) => {
                Some(state.begin_spawn(agent, command))
            }
            // view's own bookkeeping toward a session already gone: nobody
            // asked for it, so nothing is reported
            None if housekeeping(&command) => {
                drop(state);
                drop(ended);
                return;
            }
            None => {
                drop(state);
                drop(ended);
                let _ = self.msg.send(crashed(
                    agent,
                    "no agent is running to take this command".to_string(),
                ));
                return;
            }
        };
        // outside the lock: dropping a session signals its child
        drop(state);
        drop(ended);
        if let Some(attempt) = spawn {
            self.spawn_in_background(agent, attempt);
        }
    }

    /// Ends `agent`'s session the way [`Self::shutdown`] ends every one:
    /// its child is signalled and collected off this thread, its watch
    /// hold is let go, and a spawn still running for it drops the session
    /// it makes. A later prompt to `agent` starts a fresh session.
    pub(crate) fn end(&self, agent: AgentId) {
        let mut state = lock(&self.shared);
        let ended = state.remove(agent);
        if let Some(slot) = &ended {
            state.watch.drop_hold(slot.attempt());
        }
        // outside the lock, as in `shutdown`
        drop(state);
        drop(ended);
    }

    /// Ends every session this worker holds, signalling each agent child
    /// before the caller leaves, stops the shared watch, and refuses every
    /// later spawn.
    ///
    /// Called from the loop thread on the way out rather than left to the
    /// `Arc`'s own refcount: `AiSession`'s `Drop` is what signals the child,
    /// and the last handle is not the loop's -- the AI-context worker thread
    /// holds a clone and only drops it after its job channel closes, which
    /// is strictly after the loop has already gone. `main` then reaches
    /// `std::process::exit`, destructors are skipped, and the adapter
    /// outlives the editor it was answering. That same thread can still
    /// dispatch a prompt it read context for after this ran, which is why
    /// nothing spawns afterwards; a spawn already running when this ran
    /// drops the session it made.
    ///
    /// One non-blocking kill syscall per session plus a background runtime
    /// shutdown (see [`AiSession`]'s own `Drop`), so it costs the exit
    /// nothing measurable and cannot hang it.
    pub(crate) fn shutdown(&self) {
        let mut state = lock(&self.shared);
        state.closed = true;
        let ended = std::mem::take(&mut state.agents);
        for (_, slot) in &ended {
            state.watch.drop_hold(slot.attempt());
        }
        // outside the lock: the session task's own paths take it, and there
        // is no reason to hold it across a syscall
        drop(state);
        drop(ended);
    }

    /// The first agent's live child process id, if its session is `Ready`
    /// and still holds one. Exists only for the restart-survival test in
    /// `recovery.rs`: proof, from outside the worker, that a session
    /// observed before some event and one observed after it are the same
    /// live child, not one that quietly restarted in between.
    #[cfg(all(test, unix))]
    pub(crate) fn ready_pid_for_test(&self) -> Option<u32> {
        self.ready_pid(AgentId::FIRST)
    }

    /// `agent`'s live child process id, if its session is `Ready` and
    /// still holds one.
    #[cfg(all(test, unix))]
    fn ready_pid(&self, agent: AgentId) -> Option<u32> {
        match lock(&self.shared).slot_mut(agent) {
            Some(AiSlot::Ready { session, .. }) => session.pid(),
            Some(AiSlot::Spawning { .. }) | None => None,
        }
    }

    /// Whether `self` and `other` share the same underlying spawn state --
    /// true only for clones of the same worker, never for two independently
    /// constructed ones that merely look alike. What a restart's re-wiring
    /// must preserve (see `LoopChannels::executor`'s own doc): a mutation
    /// that constructed a fresh `AiWorker` there instead of cloning the
    /// shared one compiles and would pass every test that never asks this
    /// question.
    #[cfg(all(test, unix))]
    pub(crate) fn is_same_worker_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// Whether an out-of-band write watch is currently published for this
    /// worker. The falsifiable handle on the watcher's own lifetime:
    /// "untrusted project, no watch", "a live session watches", "a crashed
    /// session does not", and "a restarted engine keeps the one it had" are
    /// all one question asked from outside the worker.
    #[cfg(test)]
    pub(crate) fn watch_is_running(&self) -> bool {
        lock(&self.shared).watch.handle.is_some()
    }

    /// How many spawn attempts hold the shared watch.
    #[cfg(test)]
    fn watch_holders(&self) -> usize {
        lock(&self.shared).watch.holders.len()
    }

    /// Runs [`resolve_launch`] and [`AiSession::spawn`] for `agent`'s
    /// `attempt` on their own thread, since provisioning may download an
    /// adapter and neither may ever run on the loop thread (see
    /// `AiSession::spawn`'s own latency doc, carried here for the resolve
    /// step ahead of it).
    ///
    /// On success, every command buffered while this ran is sent to the new
    /// session, in order, before the slot is published as `Ready` -- so
    /// nothing dispatched during the spawn is lost, and nothing sent after
    /// it publishes can overtake what arrived first. Every event the
    /// session emits reaches the loop tagged with `agent`.
    ///
    /// On failure, the slot is removed (the next command tries again
    /// rather than being permanently refused by one bad attempt), and the
    /// failure is reported as [`AiEvent::SessionCrashed`] -- the same event
    /// a session that started and later died reports, which already reads
    /// as both a panel-local error and a toast when no session ever became
    /// ready (see `update::ai::on_ai_event`). The commands buffered for a
    /// failed spawn are dropped along with it: there is no session left to
    /// hand them to, and the crash event is what tells the caller they were
    /// never carried out.
    ///
    /// If the OS itself refuses the worker thread (`self.spawner` returns
    /// `false`), nothing will ever drain the `Spawning` slot `dispatch_to`
    /// already published, so this removes it and reports `SessionCrashed`
    /// right here, on the calling thread -- unlike `Effect::TreeGitScan`'s
    /// own same-condition handling (`runtime.rs`), which leaves its state
    /// permanently frozen because nothing there depends on retrying; an AI
    /// turn a user is waiting on must not wedge silently the same way.
    ///
    /// ## The watcher's own lifetime
    ///
    /// A successful resolve also starts [`view_ai::spawn_watch`] over `cwd`
    /// when no other session already has -- `cwd` is already the trusted
    /// project root, since [`AiCommand::Prompt`] cannot reach this worker
    /// until `view-core`'s own trust gate has granted it (`update/mod.rs`'s
    /// `open_ai_trust_prompt` arm) -- so no separate trust check belongs
    /// here. The watch runs while any attempt holds it (see
    /// [`SharedWatch`]), and `attempt` lets go of its hold eagerly: inside
    /// the per-event closure the instant that session's own
    /// `SessionCrashed` is observed, on this thread if the spawn failed,
    /// when [`Self::dispatch_to`] drops a closed session, and in
    /// [`Self::shutdown`]. Leaving it to that drop alone would wait for the
    /// *next* command, which may be arbitrarily far in the future (or
    /// never), and a watcher left running past the last session's death
    /// would go on driving `checktime` (and popping conflict prompts) for
    /// writes no agent is left to have made.
    ///
    /// Registering the tree is not on this path at all: `spawn_watch`
    /// returns as soon as the backend and its thread exist and walks the
    /// project on that thread (see `view_ai::watch::spawn`), so the user's
    /// first prompt never waits on it.
    fn spawn_in_background(&self, agent: AgentId, attempt: u64) {
        let agent_spec = self.agent_spec.clone();
        let cwd = self.cwd.clone();
        let home = self.home.clone();
        let shared = Arc::clone(&self.shared);
        let msg = self.msg.clone();
        let resolver = Arc::clone(&self.resolver);
        let started = (self.spawner)(Box::new(move || {
            if let Some(detail) = provisioning_notice(&agent_spec) {
                let _ = msg.send(Msg::AiProvisioning { detail });
            }
            let result = launch_for(&resolver, &agent_spec, &cwd, home).and_then(|launch| {
                start_watch(&shared, attempt, &cwd, &msg, || {});
                let shared = Arc::clone(&shared);
                let emit_tx = msg.clone();
                AiSession::spawn(
                    launch,
                    Box::new(move |event| {
                        if matches!(&event, Msg::Ai(AiEvent::SessionCrashed { .. })) {
                            lock(&shared).watch.drop_hold(attempt);
                        }
                        let _ = emit_tx.send(tagged(agent, event));
                    }),
                )
                .map_err(SpawnFailure::from)
            });
            let mut state = lock(&shared);
            let pending = state.take_spawning(agent);
            match (result, pending) {
                (Ok(session), Some(pending)) => {
                    for command in pending {
                        session.send(command);
                    }
                    state
                        .agents
                        .push((agent, AiSlot::Ready { attempt, session }));
                }
                // the agent was ended or the worker shut down while this
                // spawn ran, and either let go of the spawn's watch hold
                (Ok(session), None) => {
                    drop(state);
                    drop(session);
                }
                (Err(err), _) => {
                    state.watch.drop_hold(attempt);
                    drop(state);
                    // The core adds "AI agent failed to start" where it shows this.
                    let _ = msg.send(crashed(agent, err.to_string()));
                }
            }
        }));
        if !started {
            let mut state = lock(&self.shared);
            let _ = state.take_spawning(agent);
            state.watch.drop_hold(attempt);
            drop(state);
            let _ = self.msg.send(crashed(
                agent,
                "the system refused a thread for the agent".to_string(),
            ));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use view_test_support::ScratchDir;

    /// An `AgentSpec::Command` naming a program that exits at once without
    /// speaking ACP, in the spelling the host has: the session task then
    /// ends on end-of-file and reports its own crash, which is the state
    /// these tests are about.
    ///
    /// `true` is a unix image and no Windows host resolves it, so a spec
    /// naming it there fails to spawn at all -- a different path, reaching
    /// the same crash event by never starting a session, which left one
    /// test asserting a `Ready` slot that could not appear and another
    /// passing on a teardown it never exercised.
    fn exits_at_once_spec() -> AgentSpec {
        #[cfg(unix)]
        {
            AgentSpec::Command(vec!["true".to_string()])
        }
        #[cfg(not(unix))]
        {
            AgentSpec::Command(vec![
                "cmd".to_string(),
                "/c".to_string(),
                "exit".to_string(),
            ])
        }
    }

    /// An `AgentSpec::Command` naming a program that does not exist:
    /// resolving it never touches the network, so this fixture spawns
    /// promptly and predictably fails, the same shape a genuinely offline
    /// provisioning attempt or a missing `claude-code` binary would leave
    /// the worker in.
    fn missing_program_spec() -> AgentSpec {
        AgentSpec::Command(vec![
            "view-ai-worker-test-nonexistent-program-xyz".to_string()
        ])
    }

    /// The notice is for a wait, so every spec that has no wait in it is
    /// silent. The one spec that does -- the pinned adapter against a cold
    /// cache -- is proven where the wait actually happens, in
    /// `scripts/acceptance/ai-conformance.sh`'s first leg, which provisions
    /// into a fresh cache directory by construction; asserting it here
    /// would only assert whatever this machine's own cache happens to hold.
    #[test]
    fn nothing_that_starts_without_waiting_announces_provisioning() {
        assert_eq!(provisioning_notice(&missing_program_spec()), None);
        assert_eq!(
            provisioning_notice(&AgentSpec::Id("no-such-adapter".to_string())),
            None
        );
    }

    /// What the notice says follows from where the tarball comes from: only
    /// a download is announced as one, and a refusal announces nothing.
    #[test]
    fn the_first_run_notice_says_what_the_source_leaves_to_do() {
        let notice = |source| first_run_notice("claude-code", "0.81.2", &source);
        let installs = "Installing the AI agent claude-code 0.81.2. The first run installs the \
             packages it needs, which can take a few minutes.";
        assert_eq!(
            notice(Ok(AdapterSource::Bundled)).as_deref(),
            Some(installs)
        );
        assert_eq!(notice(Ok(AdapterSource::Cache)).as_deref(), Some(installs));
        assert_eq!(
            notice(Ok(AdapterSource::Downloaded)).as_deref(),
            Some(
                "Installing the AI agent claude-code 0.81.2. The first run downloads and \
                 installs it, which can take a few minutes."
            )
        );
        let refused = ProvisionError::BundledRefused {
            path: PathBuf::from("/opt/view/libexec/view/adapters/a.tgz"),
            reason: "does not match the pinned checksum".to_owned(),
        };
        assert_eq!(notice(Err(refused)), None);
        assert_eq!(notice(Err(ProvisionError::NoCacheDir)), None);
    }

    fn worker_with(spec: AgentSpec) -> (AiWorker, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::sync_channel(8);
        let worker = AiWorker::new(spec, PathBuf::from("."), LoopSender::new(tx));
        (worker, rx)
    }

    /// Polls `cond` until it is true or `timeout` elapses, returning
    /// whichever comes first. Used only to wait for a background thread's
    /// state to settle before making the next assertion depend on it --
    /// the alternative, asserting straight off a channel receive, does not
    /// guarantee the mutex-guarded slot itself has been published yet (see
    /// callers for the specific race).
    fn wait_until<F: Fn() -> bool>(cond: F, timeout: Duration) -> bool {
        let start = Instant::now();
        loop {
            if cond() {
                return true;
            }
            if start.elapsed() >= timeout {
                return cond();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The falsifiable half of "the paint loop never awaits RPC" extended to
    /// agent traffic: `dispatch_to` returns to its caller immediately, on the
    /// calling thread, even for the very first command this worker has ever
    /// seen -- the one that has to start a spawn from nothing. A regression
    /// that resolved the agent or spawned the child inline, on this thread,
    /// would turn this call into the exact stall the contract forbids; nothing
    /// downstream of `dispatch_to` would ever observe the difference except a
    /// hang here.
    #[test]
    fn dispatching_the_first_command_returns_before_the_spawn_finishes() {
        let (worker, rx) = worker_with(missing_program_spec());

        let started = Instant::now();
        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );
        let dispatch_elapsed = started.elapsed();

        assert!(
            dispatch_elapsed < view_test_support::host_deadline(Duration::from_millis(50)),
            "dispatch must return before a background spawn resolves, took {dispatch_elapsed:?}"
        );

        // the background thread's own failure is measured separately, below
        // -- this assertion only pins that `dispatch_to` itself never becomes
        // the wait
        let _ = rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)));
    }

    /// A spawn that cannot start (an absent program, standing in for a
    /// missing agent binary or a failed provisioning download) never
    /// vanishes: it is reported as a crash event, and the slot is removed
    /// so the next command gets a fresh attempt rather than being
    /// permanently refused by one bad one.
    #[test]
    fn a_spawn_failure_is_reported_as_a_session_crashed_event_and_the_slot_recovers() {
        let (worker, rx) = worker_with(missing_program_spec());

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("a spawn failure must report SessionCrashed, not silently vanish");
        match msg {
            Msg::AiFrom {
                agent: AgentId::FIRST,
                event: AiEvent::SessionCrashed { message },
            } => {
                assert!(
                    !message.is_empty() && !message.contains("AI agent failed to start"),
                    "the reason alone, since the notice adds its own lead-in: {message:?}"
                );
            }
            other => panic!("expected SessionCrashed, got {other:?}"),
        }

        assert!(
            worker.is_idle(AgentId::FIRST),
            "a failed spawn must leave the slot ready to retry, not stuck"
        );
    }

    /// A command naming an unknown adapter id fails through the same
    /// `SessionCrashed` path as a provisioning or spawn failure, rather than
    /// panicking or hanging on a `ClaudeCodeAdapter` this build never
    /// intended to run.
    #[test]
    fn an_unknown_adapter_id_reports_session_crashed() {
        let (worker, rx) = worker_with(AgentSpec::Id("not-a-real-adapter".to_string()));

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("an unknown adapter id must still report SessionCrashed");
        assert!(
            matches!(&msg, Msg::AiFrom { agent: AgentId::FIRST, event: AiEvent::SessionCrashed { message } } if message.contains("unknown AI agent id")),
            "expected an unknown-adapter SessionCrashed, got {msg:?}"
        );
    }

    /// Only `Prompt` may start a spawn for an idle agent: `Cancel` for an
    /// agent with nothing running has no session to cancel, so it
    /// must surface "no active session" rather than provisioning an agent
    /// only to hand it a command that was never waiting on one. The
    /// message distinguishes this from a genuine spawn failure (which would
    /// say "AI agent failed to start") -- provoking one here would mean the
    /// bug this test guards against (spawning for a non-`Prompt` command)
    /// happened.
    #[test]
    fn a_non_prompt_command_against_an_idle_slot_never_spawns() {
        let (worker, rx) = worker_with(missing_program_spec());

        worker.dispatch_to(AgentId::FIRST, AiCommand::Cancel);

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("an idle Cancel must still report something visible");
        match msg {
            Msg::AiFrom {
                agent: AgentId::FIRST,
                event: AiEvent::SessionCrashed { message },
            } => {
                assert_eq!(
                    message, "no agent is running to take this command",
                    "an idle Cancel must not read as a spawn failure"
                );
            }
            other => panic!("expected SessionCrashed, got {other:?}"),
        }

        assert!(
            worker.is_idle(AgentId::FIRST),
            "a non-Prompt command for an idle agent must never start a spawn"
        );
    }

    /// A `Ready` session whose channel has already closed -- the session
    /// task exited and reported its own crash -- is not a permanent sink
    /// for every command sent to it afterward: the next `Prompt` restarts
    /// rather than silently vanishing into a channel nothing drains
    /// anymore.
    #[test]
    fn a_dead_ready_session_is_replaced_by_the_next_prompt() {
        let (worker, rx) = worker_with(exits_at_once_spec());

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "first".to_string(),
                context: Vec::new(),
            },
        );

        // the spec exits at once without ever completing the ACP
        // handshake, so the session task ends on end-of-file and reports
        // its own crash -- this is what leaves the slot `Ready` with a
        // closed channel rather than ever reaching `SessionReady`.
        let first = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("the first session must report its own end");
        assert!(
            matches!(
                &first,
                Msg::AiFrom {
                    agent: AgentId::FIRST,
                    event: AiEvent::SessionCrashed { .. }
                }
            ),
            "expected the first session to crash, got {first:?}"
        );

        // the crash message and the spawn thread's own `*guard =
        // Ready(session)` race independently (they run on different
        // threads with no ordering between them), so receiving the
        // message alone does not guarantee the guard has been published
        // yet -- wait for the slot itself to settle before dispatching
        // again.
        let settled = wait_until(
            || {
                matches!(
                    lock(&worker.shared).slot_mut(AgentId::FIRST),
                    Some(AiSlot::Ready { session, .. }) if session.is_closed()
                )
            },
            Duration::from_secs(5),
        );
        assert!(
            settled,
            "the slot never settled into a dead Ready state after the crash"
        );

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "second".to_string(),
                context: Vec::new(),
            },
        );

        let second = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("a Prompt against a dead session must restart, not vanish");
        assert!(
            matches!(
                &second,
                Msg::AiFrom {
                    agent: AgentId::FIRST,
                    event: AiEvent::SessionCrashed { .. }
                }
            ),
            "expected the restarted session to also report its own end, got {second:?}"
        );
    }

    /// The OS refusing the spawn worker thread must not leave the slot
    /// wedged in `Spawning` forever: `dispatch_to` drives the real
    /// `spawn_in_background` through an injected [`Spawner`] that always
    /// refuses, and the slot must be removed with the refusal
    /// reported the same way any other spawn failure is.
    #[test]
    fn a_worker_thread_spawn_refusal_resets_the_slot_and_reports_a_crash() {
        let (tx, rx) = mpsc::sync_channel(8);
        let never_spawns: Spawner = Arc::new(|_f: Box<dyn FnOnce() + Send>| false);
        let worker = AiWorker::new_with_spawner(
            missing_program_spec(),
            PathBuf::from("."),
            LoopSender::new(tx),
            never_spawns,
        );

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("a thread-spawn refusal must still report SessionCrashed");
        assert!(
            matches!(&msg, Msg::AiFrom { agent: AgentId::FIRST, event: AiEvent::SessionCrashed { message } } if message.contains("refused a thread")),
            "expected a worker-thread SessionCrashed, got {msg:?}"
        );
        assert!(
            worker.is_idle(AgentId::FIRST),
            "a thread-spawn refusal must leave the slot ready to retry, not stuck in Spawning"
        );
    }

    /// The launch a session is spawned from carries the worker's home, so
    /// its rows write paths under it from `~`.
    #[test]
    fn the_launch_carries_the_workers_home() {
        let resolver: Resolver =
            Arc::new(|_spec: &AgentSpec, cwd: &Path| Ok(AgentLaunch::new("agent", cwd)));
        let home = PathBuf::from("home");
        let launch = launch_for(
            &resolver,
            &missing_program_spec(),
            Path::new("."),
            Some(home.clone()),
        );
        assert_eq!(launch.ok().and_then(|launch| launch.home), Some(home));
    }

    /// Windows keeps the home in `USERPROFILE` and usually sets no `HOME`.
    /// The home view reads at startup is that directory, and a path under
    /// it is written from `~` with the platform's separator.
    #[cfg(windows)]
    #[test]
    fn a_path_under_the_user_profile_is_written_from_the_tilde() {
        let profile = PathBuf::from(
            std::env::var_os("USERPROFILE").expect("Windows sets USERPROFILE for a login"),
        );
        let home = std::env::home_dir();
        assert_eq!(home.as_deref(), Some(profile.as_path()));
        let shown = view_core::native::ai_panel::display_path(
            &profile.join("notes").join("a.txt"),
            Path::new("C:\\elsewhere"),
            home.as_deref(),
        );
        assert_eq!(shown, "~\\notes\\a.txt");
    }

    /// The resolve-and-spawn step genuinely runs off the calling thread:
    /// `dispatch_to` returns in milliseconds even when the resolver itself
    /// blocks for seconds, which an inlined resolve+spawn (the mutation
    /// this guards against) cannot survive -- a merely fast-failing
    /// resolver, like `missing_program_spec`'s, cannot tell inline
    /// execution from backgrounded execution apart, since both return
    /// almost instantly either way.
    #[test]
    fn dispatch_returns_before_a_genuinely_slow_resolver_finishes() {
        let (tx, rx) = mpsc::sync_channel(8);
        let resolver: Resolver = Arc::new(|_spec: &AgentSpec, _cwd: &Path| {
            std::thread::sleep(Duration::from_secs(2));
            Err(SpawnFailure::EmptyCommand)
        });
        let worker = AiWorker::new_with_resolver(
            missing_program_spec(),
            PathBuf::from("."),
            LoopSender::new(tx),
            resolver,
        );

        let started = Instant::now();
        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );
        let dispatch_elapsed = started.elapsed();

        assert!(
            dispatch_elapsed < view_test_support::host_deadline(Duration::from_millis(50)),
            "dispatch must return before a genuinely slow resolver finishes, took {dispatch_elapsed:?}"
        );

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("the slow resolver's eventual failure must still be reported");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom {
                    agent: AgentId::FIRST,
                    event: AiEvent::SessionCrashed { .. }
                }
            ),
            "expected SessionCrashed once the slow resolver finally returns, got {msg:?}"
        );
    }

    /// A real, empty directory for a watch to run over -- `spawn_watch`
    /// needs a genuinely readable path, unlike every other test's `"."`
    /// stand-in (which happens to work too, but would leave a live watcher
    /// on this crate's own source tree for the duration of the test run).
    fn watch_tempdir(label: &str) -> ScratchDir {
        ScratchDir::resolved(&format!("ai-worker-watch-{label}")).unwrap()
    }

    /// A live session (one that never crashes) keeps its watch running --
    /// the positive half of the watcher's lifetime contract. `sleep 5`
    /// neither reads its stdin nor writes anything to stdout, so it never
    /// completes the ACP handshake, never triggers a decode failure the way
    /// a pass-through fixture like `cat` would (echoing the session's own
    /// handshake bytes back as a malformed reply), and does not exit for
    /// the whole assertion window -- unlike every other fixture in this
    /// module, which is deliberately chosen to fail fast.
    // `sleep` is the fixture, and there is no windows program with its
    // shape (start, hold stdin open, say nothing, outlive the window)
    #[cfg(unix)]
    #[test]
    fn a_ready_session_keeps_its_watch_running() {
        let dir = watch_tempdir("ready");
        let (tx, rx) = mpsc::sync_channel(8);
        let worker = AiWorker::new(
            AgentSpec::Command(vec!["sleep".to_string(), "5".to_string()]),
            dir.to_path_buf(),
            LoopSender::new(tx),
        );

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );

        let settled = wait_until(
            || {
                matches!(
                    lock(&worker.shared).slot_mut(AgentId::FIRST),
                    Some(AiSlot::Ready { session, .. }) if !session.is_closed()
                )
            },
            Duration::from_secs(3),
        );
        assert!(settled, "the session never reached a live Ready state");
        assert!(
            worker.watch_is_running(),
            "a live session's watch must be running"
        );

        drop(worker);
        drop(rx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A running watch survives an engine restart. The restart re-wires a
    /// fresh executor to a CLONE of the shared worker (`recovery.rs`
    /// asserts that reuse directly), so the property that matters here is
    /// that a clone observes the same live watch -- a worker rebuilt from
    /// scratch instead would leave the surviving agent's own shell writes
    /// unnoticed for the rest of the run, with nothing anywhere saying so.
    #[cfg(unix)]
    #[test]
    fn a_clone_of_a_running_worker_shares_its_live_watch() {
        let dir = watch_tempdir("restart");
        let (tx, rx) = mpsc::sync_channel(8);
        let worker = AiWorker::new(
            AgentSpec::Command(vec!["sleep".to_string(), "5".to_string()]),
            dir.to_path_buf(),
            LoopSender::new(tx),
        );

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );
        assert!(
            wait_until(|| worker.watch_is_running(), Duration::from_secs(3)),
            "the live session never started its watch"
        );

        let survivor = worker.clone();
        assert!(survivor.is_same_worker_as(&worker));
        assert!(
            survivor.watch_is_running(),
            "a restart's re-wired worker must keep the watch its session already had"
        );

        drop(worker);
        drop(survivor);
        drop(rx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hold let go BEFORE its own start still wins. This is the whole
    /// TOCTOU property, asked synchronously: no child process, no channel,
    /// no interleaving to be lucky about.
    #[test]
    fn a_watch_stopped_before_it_starts_never_ends_up_running() {
        let dir = watch_tempdir("stop-first");
        let (tx, _rx) = mpsc::sync_channel(8);
        let msg = LoopSender::new(tx);
        let shared = Shared::default();

        let attempt = lock(&shared).begin_spawn(AgentId::FIRST, AiCommand::Cancel);
        lock(&shared).watch.drop_hold(attempt);
        start_watch(&shared, attempt, &dir, &msg, || {});

        assert!(
            lock(&shared).watch.handle.is_none(),
            "a watch whose hold was already let go must not be left running"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A late release from a session that is already gone never tears down
    /// its successor's watch: the attempt is what tells the two apart, and
    /// without it a slow crash-forwarding closure silently disables
    /// detection for the session the user just started.
    #[test]
    fn a_stale_attempts_stop_leaves_the_current_watch_alone() {
        let dir = watch_tempdir("stale-stop");
        let (tx, _rx) = mpsc::sync_channel(8);
        let msg = LoopSender::new(tx);
        let shared = Shared::default();

        let first = lock(&shared).begin_spawn(AgentId::FIRST, AiCommand::Cancel);
        lock(&shared).watch.drop_hold(first);
        let second = lock(&shared).begin_spawn(AgentId::FIRST, AiCommand::Cancel);
        start_watch(&shared, second, &dir, &msg, || {});
        lock(&shared).watch.drop_hold(first);

        assert!(
            lock(&shared).watch.handle.is_some(),
            "a dead session's release must not reach the watch of the one that replaced it"
        );
        lock(&shared).watch.drop_hold(second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hold let go while its watcher is starting still wins: the watcher
    /// is torn down before it is published.
    #[test]
    fn a_watch_let_go_while_it_starts_is_torn_down() {
        let dir = watch_tempdir("let-go-mid-start");
        let (tx, _rx) = mpsc::sync_channel(8);
        let msg = LoopSender::new(tx);
        let shared = Shared::default();

        let attempt = lock(&shared).begin_spawn(AgentId::FIRST, AiCommand::Cancel);
        start_watch(&shared, attempt, &dir, &msg, || {
            lock(&shared).watch.drop_hold(attempt);
        });

        assert!(
            lock(&shared).watch.handle.is_none(),
            "a watch whose last hold went while it started must not be published"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A second agent's session reuses the watch the first one started
    /// instead of starting another.
    #[test]
    fn a_running_watch_is_shared_by_the_next_agent() {
        let dir = watch_tempdir("shared");
        let (tx, _rx) = mpsc::sync_channel(8);
        let msg = LoopSender::new(tx);
        let shared = Shared::default();

        let first = lock(&shared).begin_spawn(AgentId::FIRST, AiCommand::Cancel);
        let second = lock(&shared).begin_spawn(AgentId(1), AiCommand::Cancel);
        start_watch(&shared, first, &dir, &msg, || {});
        start_watch(&shared, second, &dir, &msg, || {
            panic!("a running watch must not be started a second time")
        });

        assert!(lock(&shared).watch.handle.is_some());
        lock(&shared).watch.drop_hold(first);
        assert!(
            lock(&shared).watch.handle.is_some(),
            "the second agent still holds the watch"
        );
        lock(&shared).watch.drop_hold(second);
        assert!(lock(&shared).watch.handle.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No watch without a session, and therefore none without trust: the
    /// only command that ever starts one is `Prompt`, which `view-core`'s
    /// own trust gate is what lets reach this worker at all. Asked here at
    /// the watcher level rather than inferred from the call chain, so a
    /// future caller that dispatched some other command into a spawn would
    /// fail this instead of quietly watching an untrusted root.
    #[test]
    fn a_command_that_starts_no_session_starts_no_watch() {
        let dir = watch_tempdir("untrusted");
        let (tx, rx) = mpsc::sync_channel(8);
        let worker = AiWorker::new(
            missing_program_spec(),
            dir.to_path_buf(),
            LoopSender::new(tx),
        );

        assert!(!worker.watch_is_running(), "an idle worker watches nothing");
        worker.dispatch_to(AgentId::FIRST, AiCommand::Cancel);
        let _ = rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)));

        assert!(
            !worker.watch_is_running(),
            "a command that starts no session must never start a watch"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The out-of-band write watcher must never outlive its own session's
    /// crash: this is the falsifiable half of
    /// [`AiWorker::spawn_in_background`]'s own "## The watcher's own
    /// lifetime" doc. A spec that exits at once ([`exits_at_once_spec`]) is
    /// gone as soon as its watch has started.
    #[test]
    fn a_watch_never_outlives_its_own_crashed_session() {
        let dir = watch_tempdir("crashed");
        let (tx, rx) = mpsc::sync_channel(8);
        let worker = AiWorker::new(exits_at_once_spec(), dir.to_path_buf(), LoopSender::new(tx));

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "hello".to_string(),
                context: Vec::new(),
            },
        );

        let msg = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("a fast-exiting child must still report its own crash");
        assert!(
            matches!(
                &msg,
                Msg::AiFrom {
                    agent: AgentId::FIRST,
                    event: AiEvent::SessionCrashed { .. }
                }
            ),
            "expected SessionCrashed, got {msg:?}"
        );

        // the crash-forwarding closure lets go of its hold strictly before
        // it sends this event (sequential code, same closure), so by the
        // time the message above has been received, `watch` is already
        // settled -- no `wait_until` needed
        assert!(
            !worker.watch_is_running(),
            "the watch must not outlive its own session's crash"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    impl AiWorker {
        /// Whether `agent` has no slot: never asked for, or its last session
        /// ended or failed to start.
        fn is_idle(&self, agent: AgentId) -> bool {
            lock(&self.shared).slot_mut(agent).is_none()
        }
    }

    fn prompt() -> AiCommand {
        AiCommand::Prompt {
            text: "hello".to_string(),
            context: Vec::new(),
        }
    }

    fn next_msg(rx: &mpsc::Receiver<Msg>) -> Msg {
        rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("the worker must report within the deadline")
    }

    fn assert_crashed(msg: &Msg, from: AgentId) {
        assert!(
            matches!(msg, Msg::AiFrom { agent, event: AiEvent::SessionCrashed { .. } } if *agent == from),
            "expected a SessionCrashed from {from:?}, got {msg:?}"
        );
    }

    /// A resolver answering each spawn, in the order the spawns resolve,
    /// with the next command line in `launches`, or a failure for `None`.
    #[cfg(unix)]
    fn scripted(launches: Vec<Option<&'static [&'static str]>>) -> Resolver {
        let queue = Mutex::new(std::collections::VecDeque::from(launches));
        Arc::new(move |_spec: &AgentSpec, cwd: &Path| {
            match queue.lock().unwrap().pop_front().flatten() {
                Some([program, args @ ..]) => {
                    Ok(AgentLaunch::new(*program, cwd).with_args(args.iter().copied()))
                }
                Some([]) | None => Err(SpawnFailure::EmptyCommand),
            }
        })
    }

    #[cfg(unix)]
    fn scripted_worker(
        dir: &Path,
        launches: Vec<Option<&'static [&'static str]>>,
    ) -> (AiWorker, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::sync_channel(8);
        let worker = AiWorker::with_seams(
            missing_program_spec(),
            dir.to_path_buf(),
            LoopSender::new(tx),
            scripted(launches),
            default_spawner(),
        );
        (worker, rx)
    }

    /// Spawns `agent` and waits until its session is live.
    #[cfg(unix)]
    fn start_live(worker: &AiWorker, agent: AgentId) -> u32 {
        worker.dispatch_to(agent, prompt());
        assert!(
            wait_until(
                || worker.ready_pid(agent).is_some(),
                view_test_support::host_deadline(Duration::from_secs(5)),
            ),
            "{agent:?} never reached a live session"
        );
        worker.ready_pid(agent).unwrap()
    }

    /// Ends the agent child `pid` the way a crash would, with SIGKILL.
    #[cfg(unix)]
    fn end_abruptly(pid: u32) {
        let status = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "signalling {pid} failed: {status:?}");
    }

    #[cfg(unix)]
    const LIVES: &[&str] = &["sleep", "30"];

    /// The tag goes on an agent event and nowhere else.
    #[test]
    fn only_an_agent_event_is_tagged() {
        let event = || AiEvent::TurnEnded {
            stop_reason: view_core::native::ai_event::StopReason::EndTurn,
        };
        assert!(matches!(
            tagged(AgentId(2), Msg::Ai(event())),
            Msg::AiFrom {
                agent: AgentId(2),
                event: AiEvent::TurnEnded { .. }
            }
        ));
        assert!(matches!(
            tagged(
                AgentId(2),
                Msg::AiProvisioning {
                    detail: "d".to_string()
                }
            ),
            Msg::AiProvisioning { .. }
        ));
    }

    /// Two agents each sent a prompt answer on their own ids: every event
    /// reaches the loop tagged with the agent whose session sent it.
    #[test]
    fn two_agents_answer_on_their_own_ids() {
        let (worker, rx) = worker_with(exits_at_once_spec());

        worker.dispatch_to(AgentId::FIRST, prompt());
        worker.dispatch_to(AgentId(1), prompt());

        let mut from = [next_msg(&rx), next_msg(&rx)]
            .iter()
            .map(|msg| match msg {
                Msg::AiFrom {
                    agent,
                    event: AiEvent::SessionCrashed { message },
                } => {
                    assert!(
                        !message.contains("failed to start"),
                        "each session must start and end on its own, got {message:?}"
                    );
                    *agent
                }
                other => panic!("expected a tagged SessionCrashed, got {other:?}"),
            })
            .collect::<Vec<_>>();
        from.sort();
        assert_eq!(from, [AgentId::FIRST, AgentId(1)]);
    }

    /// View's own bookkeeping toward a session already gone is dropped
    /// without a word, so the reason that session died stays on screen.
    #[test]
    fn housekeeping_for_a_session_already_gone_reports_nothing() {
        let (worker, rx) = worker_with(missing_program_spec());

        worker.dispatch_to(AgentId::FIRST, AiCommand::DiscardProposal { request_id: 4 });
        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::FsWriteReply {
                request_id: 5,
                result: Ok(()),
            },
        );
        // an idle agent's report is sent inside the dispatch, so an empty
        // channel here is the whole of the answer
        assert!(rx.try_recv().is_err(), "bookkeeping reported something");
        worker.dispatch_to(AgentId::FIRST, AiCommand::Cancel);

        let msg = next_msg(&rx);
        assert!(
            matches!(
                &msg,
                Msg::AiFrom { event: AiEvent::SessionCrashed { message }, .. }
                    if message == "no agent is running to take this command"
            ),
            "the first report is the person's own cancel, got {msg:?}"
        );
        assert!(worker.is_idle(AgentId::FIRST));
    }

    /// A command for an agent with nothing running reports against that
    /// agent.
    #[test]
    fn a_command_for_an_idle_agent_names_that_agent() {
        let (worker, rx) = worker_with(missing_program_spec());

        worker.dispatch_to(AgentId(3), AiCommand::Cancel);

        let msg = next_msg(&rx);
        assert!(
            matches!(
                &msg,
                Msg::AiFrom { agent: AgentId(3), event: AiEvent::SessionCrashed { message } }
                    if message == "no agent is running to take this command"
            ),
            "expected agent 3's idle SessionCrashed, got {msg:?}"
        );
        assert!(worker.is_idle(AgentId(3)));
    }

    /// The watch every agent shares runs until the last of them ends: the
    /// first agent crashing leaves the second one's watch running, and the
    /// second one ending stops it.
    #[cfg(unix)]
    #[test]
    fn the_watch_outlives_the_first_agent_to_end() {
        let dir = watch_tempdir("outlives");
        let (worker, rx) = scripted_worker(&dir, vec![Some(LIVES), Some(&["sh", "-c", "exit 3"])]);
        let second = start_live(&worker, AgentId(1));

        worker.dispatch_to(AgentId::FIRST, prompt());
        assert_crashed(&next_msg(&rx), AgentId::FIRST);
        assert_eq!(worker.watch_holders(), 1);
        assert!(
            worker.watch_is_running(),
            "the second agent still needs the watch"
        );

        end_abruptly(second);
        assert_crashed(&next_msg(&rx), AgentId(1));
        assert_eq!(worker.watch_holders(), 0);
        assert!(
            !worker.watch_is_running(),
            "no agent is left to need the watch"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An agent whose program exits by itself, with success, lets go of the
    /// watch the way a crashed one does.
    #[cfg(unix)]
    #[test]
    fn an_agent_that_exits_cleanly_lets_go_of_the_watch() {
        let dir = watch_tempdir("clean-end");
        let (worker, rx) = scripted_worker(&dir, vec![Some(LIVES), Some(&["true"])]);
        start_live(&worker, AgentId::FIRST);

        worker.dispatch_to(AgentId(1), prompt());
        assert_crashed(&next_msg(&rx), AgentId(1));
        assert_eq!(worker.watch_holders(), 1);
        assert!(worker.watch_is_running());

        worker.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Shutdown ends every agent's session and stops the watch they shared.
    #[cfg(unix)]
    #[test]
    fn shutdown_ends_every_agent_and_stops_the_watch() {
        let dir = watch_tempdir("shutdown");
        let (worker, _rx) = scripted_worker(&dir, vec![Some(LIVES), Some(LIVES)]);
        start_live(&worker, AgentId::FIRST);
        start_live(&worker, AgentId(1));
        assert_eq!(worker.watch_holders(), 2);

        worker.shutdown();

        assert!(worker.is_idle(AgentId::FIRST) && worker.is_idle(AgentId(1)));
        assert_eq!(worker.watch_holders(), 0);
        assert!(!worker.watch_is_running());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ending one agent kills its child and lets go of its hold, and leaves
    /// the other agent and the watch they shared running.
    #[cfg(unix)]
    #[test]
    fn end_stops_one_agent_and_leaves_the_rest_running() {
        let dir = watch_tempdir("end-one");
        let (worker, _rx) = scripted_worker(&dir, vec![Some(LIVES), Some(LIVES)]);
        let pid = start_live(&worker, AgentId::FIRST);
        start_live(&worker, AgentId(1));

        worker.end(AgentId::FIRST);

        assert!(worker.is_idle(AgentId::FIRST));
        assert!(!worker.is_idle(AgentId(1)));
        assert_eq!(worker.watch_holders(), 1);
        assert!(worker.watch_is_running());
        let deadline = view_test_support::host_deadline(Duration::from_secs(5));
        assert!(
            wait_until(|| !view_test_support::pid_running(pid), deadline),
            "the ended agent's child {pid} is still running"
        );
        worker.end(AgentId(1));
        assert_eq!(worker.watch_holders(), 0);
        assert!(!worker.watch_is_running());
        worker.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ending an agent whose spawn is still resolving leaves nothing of it
    /// once the spawn finishes, and the worker still starts agents after.
    #[cfg(unix)]
    #[test]
    fn end_during_a_spawn_drops_the_session_it_makes() {
        let dir = watch_tempdir("end-spawning");
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate = Mutex::new(gate_rx);
        let resolver: Resolver = Arc::new(move |_spec: &AgentSpec, cwd: &Path| {
            let _ = gate.lock().unwrap().recv();
            Ok(AgentLaunch::new("sleep", cwd).with_args(["30"]))
        });
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let spawner: Spawner = Arc::new(move |f: Box<dyn FnOnce() + Send>| {
            let done = done_tx.clone();
            spawn_or_log("ai-spawn-test", move || {
                f();
                let _ = done.send(());
            })
        });
        let (tx, _rx) = mpsc::sync_channel(8);
        let worker = AiWorker::with_seams(
            missing_program_spec(),
            dir.to_path_buf(),
            LoopSender::new(tx),
            resolver,
            spawner,
        );

        worker.dispatch_to(AgentId::FIRST, prompt());
        worker.end(AgentId::FIRST);
        gate_tx.send(()).unwrap();
        done_rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("the spawn thread must finish");

        assert!(worker.is_idle(AgentId::FIRST));
        assert_eq!(worker.watch_holders(), 0);
        assert!(!worker.watch_is_running());
        worker.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A spawn that fails beside a live agent lets go of its own hold and
    /// leaves the live agent's watch running.
    #[cfg(unix)]
    #[test]
    fn a_failed_spawn_lets_go_of_its_hold() {
        let dir = watch_tempdir("failed-spawn");
        let (worker, rx) = scripted_worker(&dir, vec![Some(LIVES), None]);
        start_live(&worker, AgentId::FIRST);

        worker.dispatch_to(AgentId(1), prompt());
        let msg = next_msg(&rx);
        assert!(
            matches!(
                &msg,
                Msg::AiFrom { agent: AgentId(1), event: AiEvent::SessionCrashed { message } }
                    if !message.is_empty() && !message.contains("AI agent failed to start")
            ),
            "expected agent 2's start failure, got {msg:?}"
        );
        assert!(worker.is_idle(AgentId(1)));
        assert_eq!(worker.watch_holders(), 1);
        assert!(worker.watch_is_running());

        worker.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The OS refusing the spawn thread lets go of the hold the spawn took,
    /// and reports against the agent that asked.
    #[test]
    fn a_refused_worker_thread_lets_go_of_its_hold() {
        let (tx, rx) = mpsc::sync_channel(8);
        let never_spawns: Spawner = Arc::new(|_f: Box<dyn FnOnce() + Send>| false);
        let worker = AiWorker::new_with_spawner(
            missing_program_spec(),
            PathBuf::from("."),
            LoopSender::new(tx),
            never_spawns,
        );

        worker.dispatch_to(AgentId(2), prompt());

        assert_crashed(&next_msg(&rx), AgentId(2));
        assert!(worker.is_idle(AgentId(2)));
        assert_eq!(worker.watch_holders(), 0);
    }

    /// A spawn still resolving when the worker shuts down leaves nothing
    /// running once it finishes: no slot, no hold, no watch.
    #[cfg(unix)]
    #[test]
    fn a_spawn_finishing_after_shutdown_leaves_nothing_running() {
        let dir = watch_tempdir("late-spawn");
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate = Mutex::new(gate_rx);
        let resolver: Resolver = Arc::new(move |_spec: &AgentSpec, cwd: &Path| {
            let _ = gate.lock().unwrap().recv();
            Ok(AgentLaunch::new("sleep", cwd).with_args(["30"]))
        });
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let spawner: Spawner = Arc::new(move |f: Box<dyn FnOnce() + Send>| {
            let done = done_tx.clone();
            spawn_or_log("ai-spawn-test", move || {
                f();
                let _ = done.send(());
            })
        });
        let (tx, _rx) = mpsc::sync_channel(8);
        let worker = AiWorker::with_seams(
            missing_program_spec(),
            dir.to_path_buf(),
            LoopSender::new(tx),
            resolver,
            spawner,
        );

        worker.dispatch_to(AgentId::FIRST, prompt());
        worker.shutdown();
        gate_tx.send(()).unwrap();
        done_rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(5)))
            .expect("the spawn thread must finish");

        assert!(worker.is_idle(AgentId::FIRST));
        assert_eq!(worker.watch_holders(), 0);
        assert!(!worker.watch_is_running());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A closed session dropped by the next command lets go of its hold even
    /// when its own crash was never reported: dropping the session cancels
    /// the task that would have reported it. The session here is spawned
    /// with an `emit` that reports nothing, which is that state exactly.
    #[test]
    fn a_closed_session_dropped_before_its_crash_lets_go_of_its_hold() {
        let dir = watch_tempdir("closed-unreported");
        let (tx, rx) = mpsc::sync_channel(8);
        let worker = AiWorker::new(
            missing_program_spec(),
            dir.to_path_buf(),
            LoopSender::new(tx),
        );
        let launch = resolve_launch(&exits_at_once_spec(), &dir).unwrap();
        let session = AiSession::spawn(launch, Box::new(|_| {})).unwrap();
        let deadline = view_test_support::host_deadline(Duration::from_secs(5));
        assert!(
            wait_until(|| session.is_closed(), deadline),
            "the session never closed"
        );
        let attempt = lock(&worker.shared).begin_spawn(AgentId::FIRST, prompt());
        *lock(&worker.shared).slot_mut(AgentId::FIRST).unwrap() =
            AiSlot::Ready { attempt, session };
        start_watch(&worker.shared, attempt, &dir, &worker.msg, || {});
        assert!(worker.watch_is_running());

        worker.dispatch_to(AgentId::FIRST, AiCommand::Cancel);

        assert_crashed(&next_msg(&rx), AgentId::FIRST);
        assert!(worker.is_idle(AgentId::FIRST));
        assert_eq!(worker.watch_holders(), 0, "the dropped session's hold");
        assert!(!worker.watch_is_running());
        worker.shutdown();
        assert_eq!(worker.watch_holders(), 0);
        assert!(!worker.watch_is_running());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Commands sent while an agent's spawn is in flight reach its session
    /// in the order they were sent, once the session is published. The
    /// spawner hook holds the spawn until both are queued. The agent is a
    /// shell that answers the handshake and then records every line it
    /// reads.
    #[cfg(unix)]
    #[test]
    fn commands_sent_during_a_spawn_reach_the_session_in_order() {
        const AGENT: &str = r#"read -r l
printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}\n'
read -r l
printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}\n'
cat >"$0""#;
        let dir = watch_tempdir("queued");
        let record = dir.join("received");
        let script = record.to_string_lossy().into_owned();
        let resolver: Resolver = Arc::new(move |_spec: &AgentSpec, cwd: &Path| {
            Ok(AgentLaunch::new("sh", cwd).with_args(["-c", AGENT, script.as_str()]))
        });
        let (held_tx, held) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let spawner: Spawner = Arc::new(move |f| held_tx.send(f).is_ok());
        let (tx, _rx) = mpsc::sync_channel(64);
        let worker = AiWorker::with_seams(
            missing_program_spec(),
            dir.to_path_buf(),
            LoopSender::new(tx),
            resolver,
            spawner,
        );

        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "first".to_string(),
                context: Vec::new(),
            },
        );
        worker.dispatch_to(
            AgentId::FIRST,
            AiCommand::Prompt {
                text: "second".to_string(),
                context: Vec::new(),
            },
        );
        worker.dispatch_to(AgentId::FIRST, AiCommand::Cancel);
        let spawn = held.try_recv().expect("the spawn was handed to the hook");
        spawn();

        let received = || {
            std::fs::read_to_string(&record)
                .unwrap_or_default()
                .lines()
                .map(|line| {
                    if line.contains("session/cancel") {
                        "cancel"
                    } else if line.contains(r#""text":"first""#) {
                        "first"
                    } else if line.contains(r#""text":"second""#) {
                        "second"
                    } else {
                        "other"
                    }
                })
                .collect::<Vec<_>>()
        };
        wait_until(
            || received().len() >= 3,
            view_test_support::host_deadline(Duration::from_secs(5)),
        );
        assert_eq!(received(), ["first", "second", "cancel"]);
        worker.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No agent starts after shutdown.
    #[test]
    fn a_prompt_after_shutdown_starts_no_agent() {
        let (tx, rx) = mpsc::sync_channel(8);
        let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&spawns);
        let spawner: Spawner = Arc::new(move |_f: Box<dyn FnOnce() + Send>| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        });
        let worker = AiWorker::new_with_spawner(
            missing_program_spec(),
            PathBuf::from("."),
            LoopSender::new(tx),
            spawner,
        );

        worker.shutdown();
        worker.dispatch_to(AgentId(1), prompt());

        assert_crashed(&next_msg(&rx), AgentId(1));
        assert_eq!(spawns.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(worker.is_idle(AgentId(1)));
    }
}
