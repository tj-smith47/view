//! Attaching to the engine a typed `:detach`, `:restart` or `:connect` left
//! the session on, off the loop thread.
//!
//! The engine that left stays the loop's until the attach is done, so the
//! loop keeps painting its last frame, and the keys typed meanwhile wait for
//! the engine attached in its place. An attach that fails hands the stop
//! back to the loop, which then takes the path a stop took before: a
//! recovery from swap, or the end of the session.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Instant;

use view_core::model::Model;
use view_core::msg::{EngineLeave, Msg};
use view_core::native::supervision::{
    connect_notice, connect_unanswered_notice, left_engine_stopped_line, reattach_failed_notice,
};
use view_engine::process::{AttachTarget, EngineAddr};
use view_engine::{Engine, EngineConfig, EngineError, EngineHandle};

use crate::recovery::{forget_engine, install, Bound, LoopChannels, LoopState, Restarted};
use crate::runtime::Executor;
use crate::wake::LoopSender;

/// The reattaches of one session: the one in flight, the engines view
/// spawned and left running behind a `:connect`, and whether the engine the
/// session is on belongs to somebody else.
#[derive(Default)]
pub(crate) struct Reattach {
    flight: Option<Flight>,
    /// The engines view spawned that a `:connect` left running, ended when
    /// this drops and returned to by a `:connect` to their socket.
    parked: Vec<Parked>,
    /// The engine the session is on is a server a `:connect` reached,
    /// which view never ends.
    guest: bool,
    /// The unsaved files of the engine the next install replaces, when it
    /// is parked.
    park_next: Option<Vec<String>>,
    /// Whether the next install is this reattach's own.
    installing: bool,
    /// Input typed while an attach is in flight, in order.
    held: Vec<Msg>,
    /// The `:connect` notice still owed, once the engine it left has
    /// exited or outlived its bound.
    owed: Option<Owed>,
    /// The generation whose reattach failed, whose stop is the loop's.
    failed: Option<u64>,
}

/// An engine view spawned that a `:connect` left running.
struct Parked {
    engine: Engine,
    /// The files with unsaved text when the session left it.
    unsaved: Vec<String>,
}

/// Which typed command left the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leave {
    Detach,
    Restart,
    Connect,
}

/// An attach running on its thread.
struct Flight {
    stage: Receiver<Stage>,
    leave: Leave,
    /// The parked engine a `:connect` returns to.
    from: Option<Parked>,
    /// The files with unsaved text when the engine left.
    unsaved: Vec<String>,
    generation: u64,
    guest_after: bool,
    /// Whether the engine that left was a guest.
    left_guest: bool,
    /// Where the attach went.
    target: PathBuf,
    /// The notice the install raises.
    notice: Option<String>,
}

/// One attach to start: what left, where to attach, and what to say once
/// attached.
struct Plan {
    leave: Leave,
    sock: PathBuf,
    /// The pid that must not answer: the old server at a `:restart`.
    gone: Option<u32>,
    from: Option<Parked>,
    notice: Option<String>,
    generation: u64,
}

/// The `:connect` notice waiting on the engine it left.
struct Owed {
    stage: Receiver<Stage>,
    unsaved: Vec<String>,
    left_guest: bool,
}

/// What the attach thread answers.
enum Stage {
    Attached(Box<Result<Engine, EngineError>>),
    /// Whether the engine a `:connect` left exited within its bound.
    OldExited(bool),
}

/// The attach a reattach runs: [`Engine::attach_replacing`]'s shape.
type AttachFn = fn(&AttachTarget, &EngineConfig, Option<u32>) -> Result<Engine, EngineError>;

impl Reattach {
    /// Starts the attach `received` calls for, when it is the stop of
    /// `engine` after a typed `:detach`, `:restart` or `:connect`, and
    /// returns whether it did. The stop is then this reattach's, and the
    /// loop does not act on it.
    ///
    /// # Latency
    ///
    /// Returns at once: the connect, the handshake and the readying of the
    /// engine run on a thread, bounded by the handshake timeout.
    pub(crate) fn begin(
        &mut self,
        received: &Result<Msg, mpsc::RecvError>,
        engine: &mut Engine,
        model: &Model,
        wake: &LoopSender,
        state: &mut LoopState,
    ) -> bool {
        self.begin_with(
            received,
            engine,
            model,
            wake,
            state,
            Engine::attach_replacing as AttachFn,
        )
    }

    fn begin_with<A>(
        &mut self,
        received: &Result<Msg, mpsc::RecvError>,
        engine: &mut Engine,
        model: &Model,
        wake: &LoopSender,
        state: &mut LoopState,
        attach: A,
    ) -> bool
    where
        A: FnOnce(&AttachTarget, &EngineConfig, Option<u32>) -> Result<Engine, EngineError>
            + Send
            + 'static,
    {
        let Ok(Msg::EngineStopped { generation, .. }) = received else {
            return false;
        };
        if *generation != engine.generation()
            || self.failed == Some(*generation)
            || self.flight.is_some()
        {
            return false;
        }
        let Some(EngineAddr::Socket(own)) = engine.addr().cloned() else {
            return false;
        };
        let (leave, sock, gone) = match engine.handle.leave() {
            EngineLeave::Detached => (Leave::Detach, own, None),
            EngineLeave::Restarting { listen } => {
                // the restarted server binds the same socket, inside the
                // directory this engine removes once its child is reaped
                engine.hold_socket();
                (Leave::Restart, PathBuf::from(listen), Some(engine.pid()))
            }
            // a `:connect!` announces its quit after the channel closed, so
            // whether the old engine quit is read from its exit
            EngineLeave::Connecting { addr, .. } => (Leave::Connect, PathBuf::from(addr), None),
            _ => return false,
        };
        let from = (leave == Leave::Connect)
            .then(|| {
                let addr = EngineAddr::Socket(sock.clone());
                let at = self
                    .parked
                    .iter()
                    .position(|p| p.engine.addr() == Some(&addr))?;
                Some(self.parked.remove(at))
            })
            .flatten();
        let notice = (leave == Leave::Detach)
            .then(|| view_core::native::supervision::NOT_DETACHABLE_NOTICE.to_owned());
        let plan = Plan {
            leave,
            sock,
            gone,
            from,
            notice,
            generation: *generation,
        };
        self.launch(plan, engine, model, wake, state, attach);
        true
    }

    /// Starts `plan`'s attach on a thread.
    fn launch<A>(
        &mut self,
        plan: Plan,
        engine: &Engine,
        model: &Model,
        wake: &LoopSender,
        state: &mut LoopState,
        attach: A,
    ) where
        A: FnOnce(&AttachTarget, &EngineConfig, Option<u32>) -> Result<Engine, EngineError>
            + Send
            + 'static,
    {
        let Plan {
            leave,
            sock,
            gone,
            from,
            notice,
            generation,
        } = plan;
        let guest_after = match leave {
            Leave::Connect => from.is_none(),
            Leave::Detach | Leave::Restart => self.guest,
        };
        let target = AttachTarget::new(EngineAddr::Socket(sock.clone()), guest_after);
        let fuse = leave == Leave::Restart && !self.guest;
        let rows = model.grid_target().1;
        let old = engine.reaper();
        let bound = engine.shutdown_timeout();
        let work = move |tx: &Sender<Stage>, wake: &LoopSender| {
            let began = Instant::now();
            let cfg = EngineConfig::default();
            let attached = attach(&target, &cfg, gone).and_then(|fresh| {
                if leave != Leave::Restart {
                    // a window left out of the first redraw is a smaller
                    // loss than the reattach
                    if let Err(err) = fresh.drop_window_grids(rows, cfg.handshake_timeout) {
                        crate::vlog::log_with("engine", || {
                            format!("the window grids were kept: {err}")
                        });
                    }
                }
                fresh.handle.reattach(fresh.api_info.channel_id)?;
                // after the attach: until a UI is on the restarted server,
                // no autocommand of the fuse can run
                if fuse {
                    fresh.handle.arm_orphan_fuse()?;
                }
                Ok(fresh)
            });
            if leave == Leave::Restart {
                // the old child exits on its own; reaped here, its engine
                // drops on the loop without a wait
                let _ = old.exited_by(began + bound);
            }
            let _ = tx.send(Stage::Attached(Box::new(attached)));
            let _ = wake.send(Msg::EngineReady);
            if leave == Leave::Connect {
                let exited = old.exited_by(began + bound).unwrap_or(false);
                let _ = tx.send(Stage::OldExited(exited));
            }
        };
        let stage = run_off_loop(wake, work);
        self.flight = Some(Flight {
            stage,
            leave,
            from,
            unsaved: view_core::model::unsaved_files(&model.buffers),
            generation,
            guest_after,
            left_guest: self.guest,
            target: sock,
            notice,
        });
        state.reattaching = true;
        crate::vlog::log_with("engine", || format!("reattach after {leave:?} began"));
    }

    /// Holds `msg` for the engine being attached when it is input and an
    /// attach is in flight, and hands every other message back.
    pub(crate) fn hold(&mut self, msg: Msg) -> Option<Msg> {
        if self.flight.is_some() && matches!(msg, Msg::Key(_) | Msg::Paste(_) | Msg::Mouse(_)) {
            self.held.push(msg);
            return None;
        }
        Some(msg)
    }

    /// Takes the reattach's next step once its thread has answered, and
    /// returns the engine attached in place of `engine`, ready for the
    /// loop to swap in, once it is. A failed attach returns nothing and
    /// puts the stop back at the front of `pending`, ahead of the input it
    /// held, so the loop resolves it as it resolved every stop before.
    ///
    /// # Latency
    ///
    /// A `try_recv` per pass while an attach is in flight, and nothing in a
    /// session that never left. The install is a restart's.
    pub(crate) fn advance(
        &mut self,
        engine: &mut Engine,
        model: &mut Model,
        channels: &LoopChannels,
        (route, ai_context_route, executor): Bound<'_>,
        state: &mut LoopState,
        pending: &mut VecDeque<Msg>,
    ) -> Option<Restarted> {
        self.settle_owed(model, executor);
        let attached = match self.flight.as_ref()?.stage.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Ok(Stage::Attached(attached)) => *attached,
            // the thread ended without answering: a panic, or a host that
            // refused the thread
            Ok(Stage::OldExited(_)) | Err(TryRecvError::Disconnected) => Err(EngineError::Closed),
        };
        let flight = self.flight.take()?;
        state.reattaching = false;
        let mut fresh = match attached {
            Ok(fresh) => fresh,
            Err(err) => {
                crate::vlog::log_with("engine", || format!("reattach failed: {err}"));
                self.parked.extend(flight.from);
                let own = match engine.addr() {
                    Some(EngineAddr::Socket(own)) => Some(own.clone()),
                    _ => None,
                };
                let left_running = !engine.reaper().exited_by(Instant::now()).unwrap_or(true);
                if let (Leave::Connect, true, Some(own)) = (flight.leave, left_running, own) {
                    // the engine a `:connect` left still serves, so the
                    // session goes back to it as a `:detach` does
                    let addr = flight.target.display().to_string();
                    let plan = Plan {
                        leave: Leave::Detach,
                        sock: own,
                        gone: None,
                        from: None,
                        notice: Some(connect_unanswered_notice(&addr)),
                        generation: flight.generation,
                    };
                    let wake = channels.msg.clone();
                    self.launch(plan, engine, model, &wake, state, Engine::attach_replacing);
                    return None;
                }
                let held = std::mem::take(&mut self.held);
                self.failed = Some(flight.generation);
                let why = err.to_string();
                // a restart has no engine left to recover from, and ends
                let reason = (flight.leave == Leave::Restart)
                    .then(|| format!("the restarted engine could not be attached: {why}"));
                notice(
                    model,
                    executor,
                    reattach_failed_notice(&why, reason.is_none()),
                );
                for msg in held.into_iter().rev() {
                    pending.push_front(msg);
                }
                pending.push_front(Msg::EngineStopped {
                    generation: flight.generation,
                    reason,
                });
                return None;
            }
        };
        let held = std::mem::take(&mut self.held);
        match flight.from {
            Some(mut from) => from.engine.hand_over(&mut fresh),
            None if flight.leave != Leave::Connect => engine.hand_over(&mut fresh),
            None => {}
        }
        for effect in view_core::update::prepare_reattach(model) {
            // a close owes only local work, which answers no flow of its own
            let _ = executor.run(effect);
        }
        forget_engine(model, executor);
        let restarted = install(fresh, model, channels, (route, ai_context_route), |_| {});
        if let Some(text) = flight.notice {
            notice(model, &restarted.executor, text);
        }
        self.guest = flight.guest_after;
        self.park_next =
            (flight.leave == Leave::Connect && !flight.left_guest).then(|| flight.unsaved.clone());
        self.installing = true;
        if flight.leave == Leave::Connect {
            self.owed = Some(Owed {
                stage: flight.stage,
                unsaved: flight.unsaved,
                left_guest: flight.left_guest,
            });
        }
        for msg in held.into_iter().rev() {
            pending.push_front(msg);
        }
        crate::vlog::log_with("engine", || format!("reattached after {:?}", flight.leave));
        Some(restarted)
    }

    /// Takes the engine an install replaced: parked when a `:connect` left
    /// view's own child running, dropped otherwise, on a thread of its own
    /// while its far side runs. An install this reattach did not make puts
    /// the session on an engine view spawned.
    pub(crate) fn retire(&mut self, old: Engine) {
        if !std::mem::take(&mut self.installing) {
            self.guest = false;
            self.park_next = None;
        }
        if let Some(unsaved) = self.park_next.take() {
            self.parked.push(Parked {
                engine: old,
                unsaved,
            });
        } else if !old.reaper().exited_by(Instant::now()).unwrap_or(false) {
            // a drop asks a live child to quit and waits out a grace before
            // it kills
            crate::runtime::spawn_or_log("view-retire", move || drop(old));
        }
    }

    /// Raises the `:connect` notice once the engine it left has answered.
    fn settle_owed(&mut self, model: &mut Model, executor: &Executor<EngineHandle>) {
        let Some(owed) = &self.owed else {
            return;
        };
        let exited = match owed.stage.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Stage::OldExited(exited)) => exited,
            Ok(Stage::Attached(_)) | Err(TryRecvError::Disconnected) => false,
        };
        // a guest left running is no engine of view's to stop
        if exited || !owed.left_guest {
            notice(model, executor, connect_notice(exited, &owed.unsaved));
        }
        self.owed = None;
    }
}

impl Reattach {
    /// Ends the engines this session holds, and returns a line for each
    /// engine a `:connect` left that had to be stopped holding unsaved
    /// text, for after the terminal is restored.
    pub(crate) fn finish(mut self) -> Vec<String> {
        self.end()
    }

    fn end(&mut self) -> Vec<String> {
        if let Some(flight) = self.flight.take() {
            // an engine the attach brought back ends with this session
            drop(flight.stage.recv());
        }
        let mut lines = Vec::new();
        for Parked {
            mut engine,
            unsaved,
        } in self.parked.drain(..)
        {
            let killed = engine.quit_through_socket().unwrap_or(true);
            if let (true, false, Some(EngineAddr::Socket(at))) =
                (killed, unsaved.is_empty(), engine.addr())
            {
                let at = at.display().to_string();
                lines.push(left_engine_stopped_line(&at, &unsaved));
            }
        }
        lines
    }
}

impl Drop for Reattach {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// Records `text` on the notice surface.
fn notice(model: &mut Model, executor: &Executor<EngineHandle>, text: String) {
    model.dirty = true;
    for effect in model.engine.record_native_notice(text, false) {
        let _ = executor.run(effect);
    }
}

/// Runs `work` on a thread, waking the loop when it ends however it ends,
/// and returns the receiver of its answers.
fn run_off_loop<W>(wake: &LoopSender, work: W) -> Receiver<Stage>
where
    W: FnOnce(&Sender<Stage>, &LoopSender) + Send + 'static,
{
    hand_off(wake, work, |run| {
        crate::runtime::spawn_or_log("view-reattach", run)
    })
}

/// [`run_off_loop`] through `spawn`, which runs the closure it is handed on
/// a thread or drops it. A host that refuses the thread drops `work` unrun,
/// so its receiver reads as ended without an answer, which fails the attach,
/// and the loop is woken to see it.
fn hand_off<W, S>(wake: &LoopSender, work: W, spawn: S) -> Receiver<Stage>
where
    W: FnOnce(&Sender<Stage>, &LoopSender) + Send + 'static,
    S: FnOnce(Box<dyn FnOnce() + Send>) -> bool,
{
    let (tx, rx) = mpsc::channel();
    let end = WakeOnEnd(wake.clone());
    let _ = spawn(Box::new(move || work(&tx, &end.0)));
    rx
}

/// Wakes the loop when the attach thread ends, a panic included.
struct WakeOnEnd(LoopSender);

impl Drop for WakeOnEnd {
    fn drop(&mut self) {
        let _ = self.0.send(Msg::EngineReady);
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;
    use view_core::msg::Key;

    fn wait_until(what: &str, mut probe: impl FnMut() -> bool) {
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(30));
        while !probe() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn key(notation: &str) -> Msg {
        Msg::Key(Key {
            notation: notation.to_owned(),
        })
    }

    /// A loop's worth of state around a real engine whose UI has just
    /// typed `:detach`, and the stop its reader posted for it.
    struct Fixture {
        engine: Engine,
        model: Model,
        state: LoopState,
        channels: LoopChannels,
        msg_rx: mpsc::Receiver<Msg>,
        route: crate::clipboard::ReplyRoute<EngineHandle>,
        ai_route: crate::ai_context_worker::OpsRoute<EngineHandle>,
        executor: Executor<EngineHandle>,
        _jobs: Box<dyn std::any::Any>,
        _pump: view_engine::DamagePump,
    }

    impl Fixture {
        fn new() -> Self {
            let (msg_tx, msg_rx) = mpsc::sync_channel(256);
            let (clipboard, clipboard_jobs) = mpsc::channel();
            let (osc52, osc52_jobs) = mpsc::channel();
            let (picker, picker_requests) = mpsc::channel();
            let (ai_context, ai_context_jobs) = mpsc::channel();
            let msg = LoopSender::new(msg_tx);
            let channels = LoopChannels {
                clipboard,
                osc52,
                picker,
                ai_context,
                loans: mpsc::channel().0,
                // a real child that stays alive, standing for an agent
                // session whose process must outlive the reattach
                ai: crate::ai_worker::AiWorker::new(
                    view_ai::AgentSpec::Command(vec!["cat".to_owned()]),
                    PathBuf::from("."),
                    msg.clone(),
                ),
                msg,
            };
            let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
            engine
                .handle
                .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
                .unwrap();
            let (pump, _) = engine.start_pump(channels.msg.clone());
            let route = crate::clipboard::ReplyRoute::new(engine.handle.clone());
            let ai_route = crate::ai_context_worker::OpsRoute::new(engine.handle.clone());
            let executor = channels.executor(engine.handle.clone(), route.epoch());
            Self {
                engine,
                model: Model::with_term_size(80, 24),
                state: LoopState::default(),
                channels,
                msg_rx,
                route,
                ai_route,
                executor,
                _jobs: Box::new((clipboard_jobs, osc52_jobs, picker_requests, ai_context_jobs)),
                _pump: pump,
            }
        }

        /// Types `:detach` on the engine and returns the stop it posts.
        fn detach(&mut self) -> Result<Msg, mpsc::RecvError> {
            self.stop_after("detach")
        }

        /// Types `command` on the engine and returns the stop it posts.
        fn stop_after(&mut self, command: &str) -> Result<Msg, mpsc::RecvError> {
            let _ = self.engine.handle.command(command);
            let ours = self.engine.generation();
            let deadline =
                Instant::now() + view_test_support::host_deadline(Duration::from_secs(30));
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.msg_rx.recv_timeout(left) {
                    Ok(stop @ Msg::EngineStopped { generation, .. }) if generation == ours => {
                        return Ok(stop)
                    }
                    Ok(_) => {}
                    Err(err) => panic!("the engine posted no stop after {command}: {err}"),
                }
            }
        }

        /// Swaps in an engine view spawned, as a recovery or a branch
        /// installs one, and returns the engine it replaced.
        fn replace_engine(&mut self) -> Engine {
            let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
            engine
                .handle
                .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
                .unwrap();
            let (pump, _) = engine.start_pump(self.channels.msg.clone());
            self._pump = pump;
            self.executor = self
                .channels
                .executor(engine.handle.clone(), self.route.epoch());
            std::mem::replace(&mut self.engine, engine)
        }

        fn advance(
            &mut self,
            reattach: &mut Reattach,
            pending: &mut VecDeque<Msg>,
        ) -> Option<Restarted> {
            reattach.advance(
                &mut self.engine,
                &mut self.model,
                &self.channels,
                (&self.route, &self.ai_route, &self.executor),
                &mut self.state,
                pending,
            )
        }

        /// Advances until the attach is installed, and swaps it in as the
        /// loop does.
        fn installed(&mut self, reattach: &mut Reattach, pending: &mut VecDeque<Msg>) {
            let mut restarted = None;
            wait_until("the reattach installs an engine", || {
                restarted = self.advance(reattach, pending);
                restarted.is_some()
            });
            let restarted = restarted.unwrap();
            let replaced = std::mem::replace(&mut self.engine, restarted.engine);
            reattach.retire(replaced);
            self.executor = restarted.executor;
            self._pump = restarted.pump;
        }
    }

    #[test]
    fn paint_continues_while_reattaching() {
        let mut f = Fixture::new();
        let pid = f.engine.pid();
        let stop = f.detach();
        let barrier = Arc::new(Barrier::new(2));
        let gate = Arc::clone(&barrier);
        let mut reattach = Reattach::default();
        let began = reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &f.channels.msg.clone(),
            &mut f.state,
            move |target, cfg, gone| {
                gate.wait();
                Engine::attach_replacing(target, cfg, gone)
            },
        );
        // read before the barrier opens and asserted after, so a failure
        // leaves no attach thread parked on it
        let reattaching = f.state.reattaching;
        let mut pending = VecDeque::new();
        let painted_on = f.advance(&mut reattach, &mut pending).is_none();
        let key_held = reattach.hold(key("a")).is_none();
        let other_passed = reattach.hold(Msg::EngineReady).is_some();
        let again = reattach.begin(
            &stop,
            &mut f.engine,
            &f.model,
            &f.channels.msg.clone(),
            &mut f.state,
        );
        barrier.wait();
        assert!(!again, "a stop seen again while attaching starts nothing");
        assert!(began, "a typed :detach starts a reattach");
        assert!(reattaching);
        assert!(
            painted_on,
            "the loop goes on to paint while the attach is held"
        );
        assert!(key_held, "input waits for the attach");
        assert!(other_passed, "only input waits");
        f.installed(&mut reattach, &mut pending);
        assert!(!f.state.reattaching);
        assert_eq!(f.engine.pid(), pid, "the same server, reattached");
        assert!(
            matches!(pending.front(), Some(Msg::Key(k)) if k.notation == "a"),
            "the held key goes to the attached engine first: {pending:?}"
        );
        assert!(reattach.hold(key("b")).is_some(), "nothing is held after");
    }

    #[test]
    fn agent_sessions_outlive_a_reattach() {
        let mut f = Fixture::new();
        f.channels.ai.dispatch_to(
            view_core::native::ai_event::AgentId::FIRST,
            view_core::native::ai_event::AiCommand::Prompt {
                text: "hello".to_owned(),
                context: Vec::new(),
            },
        );
        wait_until("the agent session has a live child", || {
            f.channels.ai.ready_pid_for_test().is_some()
        });
        let agent = f.channels.ai.ready_pid_for_test();
        let stop = f.detach();
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state));
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        assert_eq!(
            f.channels.ai.ready_pid_for_test(),
            agent,
            "the agent session is view's and the reattach leaves it running"
        );
    }

    #[test]
    fn a_failed_reattach_hands_the_stop_back_ahead_of_the_held_input() {
        let mut f = Fixture::new();
        let generation = f.engine.generation();
        let stop = f.detach();
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            |_, _, _| Err(EngineError::Closed),
        ));
        assert!(reattach.hold(key("a")).is_none());
        let mut pending = VecDeque::new();
        wait_until("the failed attach hands the stop back", || {
            assert!(f.advance(&mut reattach, &mut pending).is_none());
            !pending.is_empty()
        });
        assert!(!f.state.reattaching);
        assert!(
            matches!(pending.pop_front(), Some(Msg::EngineStopped { generation: g, reason: None }) if g == generation),
            "the stop comes back first, for the loop to resolve"
        );
        assert!(matches!(pending.pop_front(), Some(Msg::Key(_))));
        assert!(
            !reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state),
            "the stop handed back is the loop's"
        );
    }

    #[test]
    fn an_install_the_reattach_did_not_make_leaves_no_guest_behind() {
        let mut f = Fixture::new();
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let Some(EngineAddr::Socket(sock)) = other.addr().cloned() else {
            panic!("a spawned engine listens on a socket");
        };
        let stop = f.stop_after(&format!("connect {}", sock.display()));
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state));
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        assert_eq!(f.engine.pid(), other.pid(), "the session is on the guest");
        let replaced = f.replace_engine();
        reattach.retire(replaced);
        let stop = f.stop_after("restart");
        let (tx, rx) = mpsc::channel();
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            move |target, cfg, gone| {
                let _ = tx.send(target.detachable());
                Engine::attach_replacing(target, cfg, gone)
            },
        ));
        let detachable = rx.recv_timeout(view_test_support::host_deadline(Duration::from_secs(30)));
        f.installed(&mut reattach, &mut pending);
        // a restarted server no UI holds is stopped by the fuse, which a
        // restart of view's own engine arms and of a guest's does not
        assert_eq!(
            detachable,
            Ok(false),
            "the restart of view's own engine is attached as a guest's"
        );
    }

    /// Kills, by pid, a child the test stopped, whoever holds it.
    struct Stopped(u32);

    impl Drop for Stopped {
        fn drop(&mut self) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &self.0.to_string()])
                .status();
        }
    }

    #[test]
    fn an_engine_retired_with_its_child_running_is_dropped_off_the_loop() {
        let mut f = Fixture::new();
        let old = f.engine.pid();
        let held = Stopped(old);
        // a stopped child answers no quit, so a drop of its engine waits
        // out the whole grace before it kills
        let stopped = std::process::Command::new("kill")
            .args(["-STOP", &old.to_string()])
            .status()
            .unwrap();
        assert!(stopped.success());
        let mut reattach = Reattach::default();
        let replaced = f.replace_engine();
        let began = Instant::now();
        reattach.retire(replaced);
        let took = began.elapsed();
        assert!(
            took < view_test_support::host_deadline(Duration::from_millis(50)),
            "the retirement of a live engine held the loop for {took:?}"
        );
        drop(held);
    }

    #[test]
    fn a_failed_window_grid_pass_still_reattaches() {
        let mut f = Fixture::new();
        let pid = f.engine.pid();
        let stop = f.detach();
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            |target, cfg, gone| {
                let fresh = Engine::attach_replacing(target, cfg, gone)?;
                // with the socket gone, the pass that frees the window
                // grids cannot connect
                if let EngineAddr::Socket(sock) = target.addr() {
                    std::fs::remove_file(sock).unwrap();
                }
                Ok(fresh)
            },
        ));
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        assert_eq!(f.engine.pid(), pid, "the same server, reattached");
    }

    #[test]
    fn a_stop_of_another_connection_starts_nothing() {
        let mut f = Fixture::new();
        let _ = f.detach();
        let stale = Ok(Msg::EngineStopped {
            generation: f.engine.generation().wrapping_add(1),
            reason: None,
        });
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(
            !reattach.begin(&stale, &mut f.engine, &f.model, &wake, &mut f.state),
            "a stop from a connection the session no longer runs started a reattach"
        );
    }

    #[test]
    fn a_refused_thread_fails_the_attach_and_wakes_the_loop() {
        let (tx, rx) = mpsc::sync_channel(4);
        let wake = LoopSender::new(tx);
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let work_ran = Arc::clone(&ran);
        let stage = hand_off(
            &wake,
            move |_: &Sender<Stage>, _: &LoopSender| {
                work_ran.store(true, std::sync::atomic::Ordering::SeqCst);
            },
            |run| {
                drop(run);
                false
            },
        );
        assert!(
            !ran.load(std::sync::atomic::Ordering::SeqCst),
            "the attach ran on the loop thread"
        );
        assert!(
            matches!(stage.try_recv(), Err(TryRecvError::Disconnected)),
            "the attach reads as ended without an answer"
        );
        assert!(
            matches!(rx.try_recv(), Ok(Msg::EngineReady)),
            "the loop is woken to see it"
        );
    }
}
