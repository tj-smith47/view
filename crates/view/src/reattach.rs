//! Attaching to the engine a typed `:detach`, `:restart` or `:connect` left
//! the session on, off the loop thread.
//!
//! The engine that left stays the loop's until the attach is done, so the
//! loop keeps painting its last frame, and the keys typed meanwhile wait for
//! the engine attached in its place. An attach that fails hands the stop
//! back to the loop, which then takes the path a stop took before: a
//! recovery from swap, or the end of the session.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use view_core::model::Model;
use view_core::msg::{EngineLeave, Msg, Reattached, RpcCall};
use view_core::native::ext::Ext;
use view_core::native::submit_hold::replace;
use view_core::native::supervision::{
    connect_notice, connect_session_notice, connect_unanswered_notice, left_engine_stopped_line,
    reattach_failed_notice, restart_unanswered_notice, CONNECT_UNAVAILABLE_NOTICE,
    DETACH_UNAVAILABLE_NOTICE, FAR_CONNECT_RESTARTED_NOTICE, FAR_DETACH_NOTICE,
    LEFT_SERVER_RUNNING_NOTICE, RESTARTED_SERVER_LEFT_NOTICE, RESTART_UNANSWERED_FAMILY,
};
use view_engine::process::{
    remote_reconnect_backoff, AttachTarget, EngineAddr, REMOTE_RECONNECT_BACKOFF_BASE,
    REMOTE_RECONNECT_MAX_ATTEMPTS,
};
use view_engine::{Engine, EngineConfig, EngineError, EngineHandle};

use crate::recovery::{forget_engine, install, Bound, LoopChannels, LoopState, Restarted};
use crate::remote_guard::{FarRun, SSH_CLIENT_FAILURE};
use crate::runtime::Executor;
use crate::wake::LoopSender;

/// What a `:connect` typed in a session on another host says.
const FAR_CONNECT_NOTICE: &str =
    "The command :connect reaches a socket on this host, and this session runs on another, \
     so it stayed attached.";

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
    /// The engine the next install replaces, when it is parked.
    park_next: Option<Parking>,
    /// Whether the next install is this reattach's own.
    installing: bool,
    /// Input typed while an attach is in flight, in order.
    held: Vec<Msg>,
    /// The `:connect` notice still owed, once the engine it left has
    /// exited or outlived its bound.
    owed: Option<Owed>,
    /// The generation whose reattach failed, whose stop is the loop's.
    failed: Option<u64>,
    /// The restart a typed leave asked for where no engine can be attached.
    restart: Option<Restart>,
    /// Whether a restart's reattach failed, which ends the session.
    lost: bool,
}

/// A restart where no engine can be attached, owed once the stop of the
/// server a typed leave left running has answered, and held until the engine
/// of generation `left` has been replaced.
struct Restart {
    left: u64,
    /// The notice the restarted engine raises.
    notice: Option<&'static str>,
    /// Whether the stop, running on its thread, stopped the server.
    stop: Option<Receiver<bool>>,
    /// The notice raised in `notice`'s place when it did not.
    unstopped: &'static str,
    /// The restart was read from its event alone, so a server that does not
    /// answer the stop leaves the crash or the lost connection it was.
    probe: bool,
}

/// An engine view spawned that a `:connect` left running.
struct Parked {
    engine: Engine,
    /// The files with unsaved text when the session left it.
    unsaved: Vec<String>,
    /// The engine is a detachable session's server, which outlives view.
    session: bool,
}

/// What a `:connect` parks of the engine it leaves, once it is replaced.
struct Parking {
    unsaved: Vec<String>,
    session: bool,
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
    /// Dropped to end a restart's retries early, as the session ends.
    cancel: Sender<()>,
    leave: Leave,
    /// The parked engine a `:connect` returns to.
    from: Option<Parked>,
    /// The files with unsaved text when the engine left.
    unsaved: Vec<String>,
    generation: u64,
    guest_after: bool,
    /// Whether the engine that left was a guest.
    left_guest: bool,
    /// The socket the attach went to, on the host the engine runs on.
    target: PathBuf,
    /// The notice the install raises.
    notice: Option<String>,
    /// Whether the attach probes for a restart no quit announced.
    probe: bool,
}

/// One attach to start: what left, where to attach, and what to say once
/// attached.
struct Plan {
    leave: Leave,
    addr: EngineAddr,
    /// The pid that must not answer: the old server at a `:restart`.
    gone: Option<u32>,
    from: Option<Parked>,
    notice: Option<String>,
    generation: u64,
    /// The restart was read from its event alone, so a failed attach is the
    /// crash the stop would otherwise have been.
    probe: bool,
}

/// The `:connect` notice waiting on the engine it left.
struct Owed {
    stage: Receiver<Stage>,
    unsaved: Vec<String>,
    left_guest: bool,
}

/// What the attach thread answers.
enum Stage {
    /// The attach, and what became of a restarted editor no attempt
    /// reached.
    Attached(Box<Result<Engine, EngineError>>, Stranded),
    /// The restarted editor did not answer, and attempt `.0` follows.
    Retrying(u32),
    /// Whether the engine a `:connect` left exited within its bound.
    OldExited(bool),
}

/// What became of a restarted editor no attempt reached, looked at on the
/// attach thread once the last attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// off unix no editor is looked at, since none is ever reattached to there
#[cfg_attr(not(unix), allow(dead_code))]
enum Stranded {
    /// Nothing was found listening, or nothing was looked at.
    Unknown,
    /// An editor listens where the restart said it would, or a far one
    /// could not be reached to stop it.
    Listens,
    /// A far editor no name reaches was stopped.
    Stopped,
}

/// The attach a reattach runs: [`Engine::attach_replacing`]'s shape.
type AttachFn = fn(&AttachTarget, &EngineConfig, Option<u32>) -> Result<Engine, EngineError>;

impl Reattach {
    /// Starts the attach `received` calls for, when it is the stop of
    /// `engine` after a typed `:detach`, `:restart` or `:connect`, and
    /// returns whether it did. The stop is then this reattach's, and the
    /// loop does not act on it. On Windows, where no engine can be
    /// attached, and in a session on another host that is not detachable,
    /// whose engine is reached over its own ssh client alone, the stop asks
    /// for a restart instead (`restart_unattached`).
    ///
    /// # Latency
    ///
    /// Returns at once: the connect, the handshake and the readying of the
    /// engine run on a thread, bounded by the handshake timeout. So does the
    /// stop of the server a leave left running where none is attached,
    /// bounded by the engine's shutdown timeout, or by the handshake timeout
    /// where that server runs on a far host.
    pub(crate) fn begin(
        &mut self,
        received: &Result<Msg, mpsc::RecvError>,
        engine: &mut Engine,
        model: &Model,
        wake: &LoopSender,
        state: &mut LoopState,
    ) -> bool {
        self.begin_for(cfg!(windows), received, engine, model, wake, state)
    }

    /// [`begin`](Self::begin) on a platform that can attach to a running
    /// engine or, when `windows`, cannot.
    fn begin_for(
        &mut self,
        windows: bool,
        received: &Result<Msg, mpsc::RecvError>,
        engine: &mut Engine,
        model: &Model,
        wake: &LoopSender,
        state: &mut LoopState,
    ) -> bool {
        if windows || engine.is_remote() {
            return self.restart_unattached(windows, received, engine, state, wake);
        }
        self.begin_with(
            received,
            engine,
            model,
            wake,
            state,
            Engine::attach_replacing as AttachFn,
        )
    }

    /// [`begin`](Self::begin) where no engine can be attached: takes the
    /// stop `received` carries after a typed `:detach`, `:restart` or
    /// `:connect` and asks the loop to restart the engine, which recovers
    /// the text from swap, and returns whether it took the stop. The server
    /// a `:restart` started is stopped first, on a thread, over ssh where
    /// the engine is remote, and so is a far server a `:detach` or a
    /// `:connect` left, which no local kill reaches.
    ///
    /// # Latency
    ///
    /// Returns at once.
    fn restart_unattached(
        &mut self,
        windows: bool,
        received: &Result<Msg, mpsc::RecvError>,
        engine: &Engine,
        state: &mut LoopState,
        wake: &LoopSender,
    ) -> bool {
        let nvim = engine.command_line().first().cloned().unwrap_or_default();
        let remote = engine.remote().cloned();
        let stop = move |server: &Server, within: Duration| match (&remote, server) {
            (Some(remote), Server::Restarted(at)) => stop_far_restarted(remote, at, within),
            (Some(remote), Server::Left(at)) => end_far_left(remote, at, within),
            (None, Server::Restarted(at) | Server::Left(at)) => stop_restarted(&nvim, at, within),
        };
        self.restart_unattached_with(windows, received, engine, state, wake, stop)
    }

    /// [`restart_unattached`](Self::restart_unattached) with `stop` for
    /// the stop of the server left running, handed that server and its
    /// bound.
    fn restart_unattached_with<S>(
        &mut self,
        windows: bool,
        received: &Result<Msg, mpsc::RecvError>,
        engine: &Engine,
        state: &mut LoopState,
        wake: &LoopSender,
        stop: S,
    ) -> bool
    where
        S: FnOnce(&Server, Duration) -> std::io::Result<bool> + Send + 'static,
    {
        let Some(left) = self.takes(received, engine) else {
            return false;
        };
        let mut leave = engine.handle.leave();
        // a far restart that ran no `VimLeavePre` closes the channel as a
        // lost connection does, and the server it started tells them apart
        let probe = engine.is_remote() && leave == EngineLeave::Unannounced;
        if let (true, Some(restart)) = (probe, engine.handle.unannounced_restart()) {
            leave = restart;
        }
        let Some(route) = unattached(leave, windows, engine.far_listen()) else {
            return false;
        };
        let unstopped = match &route.stop {
            Some(Server::Left(_)) => LEFT_SERVER_RUNNING_NOTICE,
            _ => RESTARTED_SERVER_LEFT_NOTICE,
        };
        let stop = route.stop.map(|server| {
            let within = if engine.is_remote() {
                // the stop makes a connection of its own
                EngineConfig::default().handshake_timeout
            } else {
                engine.shutdown_timeout()
            };
            run_off_loop("engine-restart-stop", wake, move |tx, _| {
                let stopped = match stop(&server, within) {
                    Ok(true) => true,
                    Ok(false) => {
                        crate::vlog::log_with("engine", || {
                            format!("the stop of {server:?} outlived {within:?}")
                        });
                        false
                    }
                    Err(err) => {
                        crate::vlog::log_with("engine", || {
                            format!("{server:?} could not be stopped: {err}")
                        });
                        false
                    }
                };
                let _ = tx.send(stopped);
            })
        });
        // the restart waits for the stop: the server left running holds the
        // session's swap files
        if stop.is_some() {
            state.reattaching = true;
        } else {
            state.restart_requested = true;
        }
        self.restart = Some(Restart {
            left,
            notice: route.notice,
            stop,
            unstopped,
            probe,
        });
        crate::vlog::log("engine", "restarting: no engine can be attached here");
        true
    }

    /// Requests the restart once the stop it waits for has answered, and
    /// raises its notice and hands the input held for it back once the
    /// engine has been replaced.
    fn advance_restart(
        &mut self,
        engine: &Engine,
        model: &mut Model,
        executor: &Executor<EngineHandle>,
        wake: &LoopSender,
        state: &mut LoopState,
        pending: &mut VecDeque<Msg>,
    ) {
        let Some(restart) = self.restart.as_mut() else {
            return;
        };
        if let Some(stop) = &restart.stop {
            let stopped = match stop.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(stopped) => stopped,
                // the thread ended without answering: a panic, or a host
                // that refused the thread
                Err(TryRecvError::Disconnected) => false,
            };
            restart.stop = None;
            state.reattaching = false;
            if !stopped && restart.probe {
                let generation = restart.left;
                self.restart = None;
                self.failed = Some(generation);
                for msg in std::mem::take(&mut self.held).into_iter().rev() {
                    pending.push_front(msg);
                }
                pending.push_front(Msg::EngineStopped {
                    generation,
                    reason: None,
                });
                return;
            }
            if !stopped {
                restart.notice = Some(restart.unstopped);
            }
            state.restart_requested = true;
            // this pass has read the wake the stop sent, and the restart
            // starts at the top of the next one
            let _ = wake.send(Msg::EngineReady);
            return;
        }
        if engine.generation() == restart.left {
            return;
        }
        let text = restart.notice;
        self.restart = None;
        if let Some(text) = text {
            notice(model, executor, text.to_owned());
        }
        let held = replace::keep_for_replacement(model, std::mem::take(&mut self.held));
        for msg in held.into_iter().rev() {
            pending.push_front(msg);
        }
    }

    /// The generation of the engine whose stop `received` is, when that
    /// stop is this reattach's to take.
    fn takes(&self, received: &Result<Msg, mpsc::RecvError>, engine: &Engine) -> Option<u64> {
        let Ok(Msg::EngineStopped { generation, .. }) = received else {
            return None;
        };
        let ours = *generation == engine.generation()
            && self.failed != Some(*generation)
            && self.flight.is_none();
        ours.then_some(*generation)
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
        A: FnMut(&AttachTarget, &EngineConfig, Option<u32>) -> Result<Engine, EngineError>
            + Send
            + 'static,
    {
        let Some(generation) = self.takes(received, engine) else {
            return false;
        };
        let Some(own) = engine.addr().cloned() else {
            return false;
        };
        let detachable = model.supervision.detachable_session().is_some();
        let mut leave = engine.handle.leave();
        // a restart that ran no `VimLeavePre` closes the channel as a crash
        // does, and the server it started is what tells the two apart
        let probe = leave == EngineLeave::Unannounced;
        if let (true, Some(restart)) = (probe, engine.handle.unannounced_restart()) {
            leave = restart;
        }
        if detachable && leave == EngineLeave::Detached {
            // the session's own server is left running and view exits, as
            // after `:View session detach` on a guest; a detach typed on a
            // guest goes back to the session's server
            if !self.guest || engine.handle.detach_asked() {
                return false;
            }
            if let Some(plan) = self.back_to_session(generation) {
                self.launch(plan, engine, model, wake, state, attach);
                return true;
            }
        }
        // a guest that quit or died ends nothing of the session; a `:cq N`
        // ends view with its status and leaves the session running
        let ended = match leave {
            EngineLeave::Quit => matches!(engine.handle.quit_code(), None | Some(0)),
            EngineLeave::Unannounced => true,
            _ => false,
        };
        if ended && self.returns_to_session() && self.session_runs() {
            if let Some(plan) = self.back_to_session(generation) {
                self.launch(plan, engine, model, wake, state, attach);
                return true;
            }
        }
        let (leave, addr, gone, notice) = match (leave, &own) {
            (EngineLeave::Detached, _) => (
                Leave::Detach,
                own,
                None,
                Some(view_core::native::supervision::NOT_DETACHABLE_NOTICE),
            ),
            // the restarted server listens on the same host as the old one
            (EngineLeave::Restarting { listen }, EngineAddr::Forwarded { remote, .. }) => {
                let addr = EngineAddr::forwarded(remote.clone(), PathBuf::from(listen));
                (Leave::Restart, addr, Some(engine.pid()), None)
            }
            (EngineLeave::Restarting { listen }, _) => {
                // the restarted server binds the same socket, inside the
                // directory this engine removes once its child is reaped
                engine.hold_socket();
                let addr = EngineAddr::Socket(PathBuf::from(listen));
                (Leave::Restart, addr, Some(engine.pid()), None)
            }
            // the path names a socket on this host, which no server of a
            // far session can hand its view over to
            (EngineLeave::Connecting { .. }, EngineAddr::Forwarded { .. }) => {
                (Leave::Detach, own, None, Some(FAR_CONNECT_NOTICE))
            }
            // a `:connect!` announces its quit after the channel closed, so
            // whether the old engine quit is read from its exit
            (EngineLeave::Connecting { addr, .. }, _) => (
                Leave::Connect,
                EngineAddr::Socket(PathBuf::from(addr)),
                None,
                None,
            ),
            _ => return false,
        };
        let from = (leave == Leave::Connect)
            .then(|| {
                let at = self
                    .parked
                    .iter()
                    .position(|p| p.engine.addr() == Some(&addr))?;
                Some(self.parked.remove(at))
            })
            .flatten();
        let notice = notice.map(str::to_owned);
        let plan = Plan {
            leave,
            addr,
            gone,
            from,
            notice,
            generation,
            probe,
        };
        self.launch(plan, engine, model, wake, state, attach);
        true
    }

    /// Whether the engine the session is on is a guest a `:connect` reached
    /// from a detachable session's own server, so a quit or a death of the
    /// guest goes back to that server.
    fn returns_to_session(&self) -> bool {
        self.guest && self.parked.last().is_some_and(|parked| parked.session)
    }

    /// Whether the last engine parked still runs.
    fn session_runs(&self) -> bool {
        self.parked
            .last()
            .is_some_and(|parked| !has_exited(&parked.engine))
    }

    /// Takes a restart the loop owes as a return to the session's own
    /// server when the engine the session is on is a guest that would go
    /// back to it, and returns whether it did. A restart there would start
    /// the session again under its name, which the parked server still
    /// serves.
    pub(crate) fn restart_to_session(
        &mut self,
        engine: &Engine,
        model: &Model,
        wake: &LoopSender,
        state: &mut LoopState,
    ) -> bool {
        if self.flight.is_some() || !self.returns_to_session() || !self.session_runs() {
            return false;
        }
        let Some(plan) = self.back_to_session(engine.generation()) else {
            return false;
        };
        self.launch(plan, engine, model, wake, state, Engine::attach_replacing);
        true
    }

    /// The attach back to the detachable session's own server, the one
    /// engine of view's own a `:connect` parks there, `None` when none is
    /// parked.
    fn back_to_session(&mut self, generation: u64) -> Option<Plan> {
        let addr = self.parked.last()?.engine.addr().cloned()?;
        Some(Plan {
            leave: Leave::Connect,
            addr,
            gone: None,
            from: self.parked.pop(),
            notice: None,
            generation,
            probe: false,
        })
    }

    /// Starts `plan`'s attach on a thread.
    fn launch<A>(
        &mut self,
        plan: Plan,
        engine: &Engine,
        model: &Model,
        wake: &LoopSender,
        state: &mut LoopState,
        mut attach: A,
    ) where
        A: FnMut(&AttachTarget, &EngineConfig, Option<u32>) -> Result<Engine, EngineError>
            + Send
            + 'static,
    {
        let Plan {
            leave,
            addr,
            gone,
            from,
            notice,
            generation,
            probe,
        } = plan;
        let guest_after = match leave {
            Leave::Connect => from.is_none(),
            Leave::Detach | Leave::Restart => self.guest,
        };
        // a detachable session's servers outlive view as a guest does
        let detachable = model.supervision.detachable_session().is_some();
        let sock = match &addr {
            EngineAddr::Forwarded { far, .. } => far.clone(),
            EngineAddr::Socket(sock) => sock.clone(),
            _ => PathBuf::new(),
        };
        let kept = guest_after || detachable;
        let target = AttachTarget::new(addr, kept);
        let fuse = leave == Leave::Restart && !self.guest;
        let rows = model.grid_target().1;
        let old = engine.reaper();
        let bound = engine.shutdown_timeout();
        // a restarted server waits for its UI before it runs anything, so
        // one a slow link kept from answering is tried again, on the
        // schedule a lost connection is
        let retries = leave == Leave::Restart && !probe;
        let (cancel, cancelled) = mpsc::channel::<()>();
        let work = move |tx: &Sender<Stage>, wake: &LoopSender| {
            let began = Instant::now();
            let cfg = EngineConfig::default();
            let mut attempt = 1;
            let mut ended = false;
            let attached = loop {
                let attached = attach_once(&mut attach, &target, &cfg, gone, (leave, rows, fuse));
                if attached.is_ok() || !retries || attempt >= REMOTE_RECONNECT_MAX_ATTEMPTS {
                    break attached;
                }
                let _ = tx.send(Stage::Retrying(attempt + 1));
                let _ = wake.send(Msg::EngineReady);
                let wait = remote_reconnect_backoff(REMOTE_RECONNECT_BACKOFF_BASE, attempt);
                if !matches!(cancelled.recv_timeout(wait), Err(RecvTimeoutError::Timeout)) {
                    ended = true;
                    break attached;
                }
                attempt += 1;
            };
            let stranded = if attached.is_err() && retries && !ended {
                stranded(&target, !kept, cfg.handshake_timeout)
            } else {
                Stranded::Unknown
            };
            if leave == Leave::Restart {
                // the old child exits on its own; reaped here, its engine
                // drops on the loop without a wait
                let _ = old.exited_by(began + bound);
            }
            let _ = tx.send(Stage::Attached(Box::new(attached), stranded));
            let _ = wake.send(Msg::EngineReady);
            if leave == Leave::Connect {
                let exited = old.exited_by(began + bound).unwrap_or(false);
                let _ = tx.send(Stage::OldExited(exited));
            }
        };
        let stage = run_off_loop("view-reattach", wake, work);
        self.flight = Some(Flight {
            stage,
            cancel,
            leave,
            from,
            unsaved: view_core::model::unsaved_files(&model.buffers),
            generation,
            guest_after,
            left_guest: self.guest,
            target: sock,
            notice,
            probe,
        });
        state.reattaching = true;
        crate::vlog::log_with("engine", || format!("reattach after {leave:?} began"));
    }

    /// Holds `msg` for the engine being attached or restarted when it is
    /// input and an attach or a restart is in flight, and hands every other
    /// message back.
    pub(crate) fn hold(&mut self, msg: Msg) -> Option<Msg> {
        let waiting = self.flight.is_some() || self.restart.is_some();
        if waiting && matches!(msg, Msg::Key(_) | Msg::Paste(_) | Msg::Mouse(_)) {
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
        self.advance_restart(engine, model, executor, &channels.msg, state, pending);
        self.settle_owed(model, executor);
        state.returns_to_session = self.returns_to_session();
        let attached = match self.flight.as_ref()?.stage.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Ok(Stage::Retrying(attempt)) => {
                let text = restart_unanswered_notice(attempt, REMOTE_RECONNECT_MAX_ATTEMPTS);
                let family = RESTART_UNANSWERED_FAMILY;
                // keys typed behind the restart stay held through every
                // attempt, and reach the editor that answers whole
                let rearmed = replace::rearm_replacement(model);
                for effect in rearmed
                    .into_iter()
                    .chain(model.engine.record_native_notice_once(family, text))
                {
                    let _ = executor.run(effect);
                }
                model.dirty = true;
                // a pass of `update`, which wraps the notice for its column
                pending.push_front(Msg::EngineReady);
                return None;
            }
            Ok(Stage::Attached(attached, stranded)) => (*attached, stranded),
            // the thread ended without answering: a panic, or a host that
            // refused the thread
            Ok(Stage::OldExited(_)) | Err(TryRecvError::Disconnected) => {
                (Err(EngineError::Closed), Stranded::Unknown)
            }
        };
        let (attached, stranded) = attached;
        let flight = self.flight.take()?;
        state.reattaching = false;
        model.dirty |= model
            .engine
            .withdraw_native_notice(RESTART_UNANSWERED_FAMILY);
        let mut fresh = match attached {
            Ok(fresh) => fresh,
            Err(err) => {
                crate::vlog::log_with("engine", || format!("reattach failed: {err}"));
                self.parked
                    .extend(flight.from.filter(|from| !has_exited(&from.engine)));
                let own = engine.addr().cloned();
                let left_running = !engine.reaper().exited_by(Instant::now()).unwrap_or(true);
                if let (Leave::Connect, true, Some(own)) = (flight.leave, left_running, own) {
                    // the engine a `:connect` left still serves, so the
                    // session goes back to it as a `:detach` does
                    let addr = flight.target.display().to_string();
                    let plan = Plan {
                        leave: Leave::Detach,
                        addr: own,
                        gone: None,
                        from: None,
                        notice: Some(connect_unanswered_notice(&addr)),
                        generation: flight.generation,
                        probe: false,
                    };
                    let wake = channels.msg.clone();
                    self.launch(plan, engine, model, &wake, state, Engine::attach_replacing);
                    return None;
                }
                let mut held = std::mem::take(&mut self.held);
                self.failed = Some(flight.generation);
                let why = err.to_string();
                // a restart has no engine left to recover from, and ends
                let mut reason = (flight.leave == Leave::Restart && !flight.probe)
                    .then(|| format!("the restarted editor did not connect: {why}"));
                if let Some(said) = reason.as_mut() {
                    self.lost = true;
                    note_stranded(model, engine, &flight.target, stranded);
                    // no editor is left to take what was typed behind the
                    // restart, and view says so as it exits
                    let mut dropped = std::mem::take(&mut held);
                    if model.submit_hold.holds_replacement() {
                        dropped.extend(model.submit_hold.take_held());
                    }
                    if !dropped.is_empty() {
                        said.push_str(&undelivered(dropped.len()));
                    }
                }
                if !flight.probe {
                    notice(
                        model,
                        executor,
                        reattach_failed_notice(&why, reason.is_none()),
                    );
                }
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
        let reattached = match flight.leave {
            Leave::Restart => Reattached::Restart,
            Leave::Connect => Reattached::Connect,
            Leave::Detach => Reattached::Detach,
        };
        // the input held here waits behind the replacement's `VimEnter`, and
        // is dropped where the editor that left took keys sent ahead of it
        let lost = replace::leave_lost_keys(model, replace::LeftBy::Key);
        for effect in replace::hold_for_replacement(model, lost) {
            let _ = executor.run(effect);
        }
        let held = replace::keep_for_replacement(model, held);
        for effect in view_core::update::prepare_reattach_after(model, reattached) {
            // a close owes only local work, which answers no flow of its own
            let _ = executor.run(effect);
        }
        forget_engine(model, executor);
        // a restarted server runs no startup until a UI attaches, and its
        // own `VimEnter` then takes it over, as a spawn's does
        if flight.leave == Leave::Restart {
            attach_restarted(&fresh, model.takes_attach());
        }
        let restarted = install(fresh, model, channels, (route, ai_context_route), |_| {});
        if let Some(text) = flight.notice {
            notice(model, &restarted.executor, text);
        }
        self.guest = flight.guest_after;
        self.park_next = (flight.leave == Leave::Connect && !flight.left_guest).then(|| Parking {
            unsaved: flight.unsaved.clone(),
            session: model.supervision.detachable_session().is_some(),
        });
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
    /// while its far side runs, and sets `state`'s flag for a guest that
    /// goes back to the session. An install this reattach did not make puts
    /// the session on an engine view spawned.
    pub(crate) fn retire(&mut self, old: Engine, state: &mut LoopState) {
        if !std::mem::take(&mut self.installing) {
            self.guest = false;
            self.park_next = None;
        }
        let parking = self.park_next.take();
        if has_exited(&old) {
            drop(old);
        } else if let Some(Parking { unsaved, session }) = parking {
            self.parked.push(Parked {
                engine: old,
                unsaved,
                session,
            });
        } else {
            // a drop asks a live child to quit and waits out a grace before
            // it kills
            crate::runtime::spawn_or_log("view-retire", move || drop(old));
        }
        state.returns_to_session = self.returns_to_session();
    }

    /// Raises the `:connect` notice once the engine it left has answered.
    fn settle_owed(&mut self, model: &mut Model, executor: &Executor<EngineHandle>) {
        let Some(owed) = &self.owed else {
            return;
        };
        let exited = match owed.stage.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Stage::OldExited(exited)) => exited,
            Ok(Stage::Attached(..) | Stage::Retrying(_)) | Err(TryRecvError::Disconnected) => false,
        };
        if exited && !owed.left_guest {
            // the engine view left quit, as `:connect!` quits it: there is
            // no session left to go back to or to start again
            model.supervision.session_ended();
        }
        let session = model.supervision.detachable_session().map(str::to_owned);
        match (exited, owed.left_guest, session) {
            (false, false, Some(name)) => notice(model, executor, connect_session_notice(&name)),
            // a guest left running is no engine of view's to stop
            (false, true, _) => {}
            _ => notice(model, executor, connect_notice(exited, &owed.unsaved)),
        }
        self.owed = None;
    }
}

impl Reattach {
    /// Owes the shell the line a detach prints when a detachable session's
    /// server is parked and still runs, which view leaves running.
    pub(crate) fn note_kept_session(&self, model: &mut Model) {
        let kept = |parked: &Parked| parked.session && !has_exited(&parked.engine);
        if self.parked.iter().any(kept) {
            model.supervision.note_left_running();
        }
    }

    /// Ends the engines this session holds, a detachable session's server
    /// excepted, and returns a line for each engine a `:connect` left that
    /// had to be stopped holding unsaved text, for after the terminal is
    /// restored.
    pub(crate) fn finish(mut self) -> Vec<String> {
        self.end()
    }

    /// Whether a restart's reattach failed, ending the session as a
    /// failure.
    pub(crate) fn lost_restart(&self) -> bool {
        self.lost
    }

    fn end(&mut self) -> Vec<String> {
        if let Some(Flight { stage, cancel, .. }) = self.flight.take() {
            drop(cancel);
            // an engine the attach brought back ends with this session
            while let Ok(Stage::Retrying(_)) = stage.recv() {}
        }
        let mut lines = Vec::new();
        for Parked {
            mut engine,
            unsaved,
            session,
        } in self.parked.drain(..)
        {
            // a session's server is left running, its link closing the
            // channel and signalling nothing, and an engine that already
            // quit was stopped by nobody
            if session || has_exited(&engine) {
                drop(engine);
                continue;
            }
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

/// A server a typed leave left running, by the address it listens on.
#[derive(Debug, PartialEq, Eq)]
enum Server {
    /// The one a `:restart` started, which has opened no file yet.
    Restarted(String),
    /// The far one a `:detach` or a `:connect` left, which holds the
    /// session's text.
    Left(String),
}

/// What a typed leave asks of a session where view cannot attach to a
/// running engine: the engine is restarted, once the server at `stop` is
/// stopped, and the restarted engine raises `notice`.
#[derive(Debug, PartialEq, Eq)]
struct Unattached {
    stop: Option<Server>,
    notice: Option<&'static str>,
}

/// The restart a typed `leave` takes where no engine can be attached, on
/// Windows or in a far session of any other host, and `None` for a leave no
/// typed command made. `far` is where the engine that left listens on its
/// far host: a local one is a child the restart ends itself.
fn unattached(leave: EngineLeave, windows: bool, far: Option<&str>) -> Option<Unattached> {
    let left = far.map(|at| Server::Left(at.to_owned()));
    let (detached, connected) = if windows {
        (DETACH_UNAVAILABLE_NOTICE, CONNECT_UNAVAILABLE_NOTICE)
    } else {
        (FAR_DETACH_NOTICE, FAR_CONNECT_RESTARTED_NOTICE)
    };
    let (stop, notice) = match leave {
        EngineLeave::Detached => (left, Some(detached)),
        EngineLeave::Restarting { listen } => (Some(Server::Restarted(listen)), None),
        EngineLeave::Connecting { .. } => (left, Some(connected)),
        _ => return None,
    };
    Some(Unattached { stop, notice })
}

/// How often [`stop_restarted`] looks for its client's exit.
const STOP_STEP: Duration = Duration::from_millis(10);

/// Stops the server listening at `listen` with one
/// `nvim --headless --server ADDR --remote-expr "execute('qa!')"` run
/// through `nvim`, and returns whether that client exited within `within`.
/// A client still running then is killed. The client listens in a socket
/// directory of its own, removed once it is reaped, where one can be made.
///
/// # Errors
///
/// The spawn's, a look for the exit that failed, which signals nothing, and
/// the kill's.
fn stop_restarted(nvim: &OsStr, listen: &str, within: Duration) -> std::io::Result<bool> {
    let socket = view_engine::SocketDir::create();
    let mut command = std::process::Command::new(nvim);
    // without a UI of its own: on Windows that UI is drawn on the console
    // the client inherits, which is the terminal view paints, and it waits
    // out the terminal queries no console there answers
    command.args(["--headless", "--server", listen]);
    if let Some(socket) = &socket {
        // nvim takes the rest of the command line after a `--remote` flag as
        // the request's own arguments
        command.arg("--listen").arg(socket.socket());
    }
    command
        .args(["--remote-expr", "execute('qa!')"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = view_proc::spawn_tied_to_this_process(command)?;
    let deadline = Instant::now() + within;
    loop {
        if view_proc::try_wait(&mut child)?.is_some() {
            return Ok(true);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(STOP_STEP));
    }
    child.kill()?;
    view_proc::wait(&mut child)?;
    Ok(false)
}

/// The quit [`stop_far_restarted`] asks for. It runs from a timer, so the
/// server answers before it ends and the client exits 0. A client whose
/// server ends under it exits with the status of one that reached no server.
///
/// nvim announces a `:restart` before it refuses it over unsaved text, with
/// the address of the editor that goes on running, and that event is still
/// kept when the connection is lost later. So the quit is an error, which the
/// client exits 2 on, at the editor view started, which carries the mark
/// `RELEASE_STDERR_CHUNK` sets, and at any editor holding unsaved text.
const FAR_QUIT: &str = "exists('g:view_far_engine') || !empty(getbufinfo({'bufmodified': 1})) \
     ? execute('throw \"in use\"') : timer_start(0, {-> execute('qa!')})";

/// Stops the server listening at `listen` on the host `remote` names, with
/// one `nvim --headless --server ADDR --remote-expr` sent there over ssh,
/// and returns whether that came back within `within`.
///
/// # Errors
///
/// A line that could not be built, a client that could not be run, and any
/// answer but the server's own that it will quit.
fn stop_far_restarted(
    remote: &view_engine::RemoteSpec,
    listen: &str,
    within: Duration,
) -> std::io::Result<bool> {
    match ask_far(remote, listen, FAR_QUIT, within)? {
        FarRun::Exited { code: 0, .. } => Ok(true),
        other => unstopped(other),
    }
}

/// The end [`end_far_left`] asks for. nvim answers the signal by writing its
/// swap files and leaving them on disk, where the restarted engine finds the
/// unsaved text; a `qa!` removes them. An editor that opens a file ahead of
/// that shows it without the text, so the request lasts until the server
/// closes its socket under it, which the client exits 2 on. An answer means
/// the server is still running, whether the signal was not sent or the wait,
/// kept under the bound of the whole request, ran out.
const FAR_END: &str = "[luaeval('pcall(function() local uv = vim.uv or vim.loop \
     uv.kill(uv.os_getpid(), \"sigterm\") end)'), wait(4000, {-> 0})]";

/// The exit statuses a shell gives a program it found but could not run, and
/// one it did not find.
const NOT_RUN: [i32; 2] = [126, 127];

/// Ends the server listening at `listen` on the host `remote` names, keeping
/// its swap files, and returns once it has ended. A server that no longer
/// answers there has ended, as one a `:connect!` left does.
///
/// # Errors
///
/// A line that could not be built, a client that could not be run here or an
/// editor that could not be run there, a connection that failed, and a server
/// still running at the end of the wait.
fn end_far_left(
    remote: &view_engine::RemoteSpec,
    listen: &str,
    within: Duration,
) -> std::io::Result<bool> {
    match ask_far(remote, listen, FAR_END, within)? {
        FarRun::Exited { code: 0, .. } => Err(std::io::Error::other("the editor is still running")),
        FarRun::Exited { code, .. } if code != SSH_CLIENT_FAILURE && !NOT_RUN.contains(&code) => {
            Ok(true)
        }
        other => unstopped(other),
    }
}

/// Has the server listening at `listen` on the host `remote` names evaluate
/// `expr`, over ssh within `within`.
fn ask_far(
    remote: &view_engine::RemoteSpec,
    listen: &str,
    expr: &str,
    within: Duration,
) -> std::io::Result<FarRun> {
    let line = remote
        .editor_line(&["--headless", "--server", listen, "--remote-expr", expr])
        .map_err(std::io::Error::other)?;
    Ok(crate::remote_guard::run_far(remote, &line, within, 0))
}

/// What a far run that stopped no server reads as: `false` for one that
/// outlived its bound, and an error for every other.
fn unstopped(run: FarRun) -> std::io::Result<bool> {
    match run {
        FarRun::Exited { code, detail, .. } => Err(std::io::Error::other(format!(
            "the ssh client exited {code}: {}",
            detail.unwrap_or_default()
        ))),
        FarRun::Signalled => Err(std::io::Error::other("the ssh client ended on a signal")),
        FarRun::Silent => Ok(false),
        FarRun::NotRun(err) => Err(err),
    }
}

/// Whether `engine`'s far side has exited.
fn has_exited(engine: &Engine) -> bool {
    engine.reaper().exited_by(Instant::now()).unwrap_or(false)
}

/// Records `text` on the notice surface.
fn notice(model: &mut Model, executor: &Executor<EngineHandle>, text: String) {
    model.dirty = true;
    for effect in model.engine.record_native_notice(text, false) {
        let _ = executor.run(effect);
    }
}

/// One attach to `target` through `attach`, readied as the leave asks: the
/// window grids dropped unless it is a restart's, the UI attached, and the
/// orphan fuse armed when `fuse`.
fn attach_once<A>(
    attach: &mut A,
    target: &AttachTarget,
    cfg: &EngineConfig,
    gone: Option<u32>,
    (leave, rows, fuse): (Leave, u16, bool),
) -> Result<Engine, EngineError>
where
    A: FnMut(&AttachTarget, &EngineConfig, Option<u32>) -> Result<Engine, EngineError>,
{
    let fresh = attach(target, cfg, gone)?;
    if leave != Leave::Restart {
        // a window left out of the first redraw is a smaller loss than the
        // reattach
        if let Err(err) = fresh.drop_window_grids(rows, cfg.handshake_timeout) {
            crate::vlog::log_with("engine", || format!("the window grids were kept: {err}"));
        }
    }
    fresh.handle.reattach(fresh.api_info.channel_id)?;
    // after the attach: until a UI is on the restarted server, no
    // autocommand of the fuse can run
    if fuse {
        fresh.handle.arm_orphan_fuse()?;
    }
    Ok(fresh)
}

/// Looks at what listens where `target` points once the last attempt to
/// reach a restarted editor there failed, and first stops a far one when
/// `stop`, since no name reaches it and it has opened no file yet. A far
/// look is bounded by `handshake` and the far side's own waits.
fn stranded(target: &AttachTarget, stop: bool, handshake: Duration) -> Stranded {
    #[cfg(unix)]
    match target.addr() {
        EngineAddr::Socket(sock) => {
            let wait = view_engine::sessions::PROBE_WAIT;
            if view_engine::sessions::probe_at(sock, wait).is_some() {
                return Stranded::Listens;
            }
        }
        EngineAddr::Forwarded { remote, far } => {
            use view_engine::sessions::{far_waiting, FarWaiting};
            return match far_waiting(remote, far, stop, handshake) {
                Ok(FarWaiting::Stopped) => Stranded::Stopped,
                Ok(FarWaiting::Listens) => Stranded::Listens,
                Ok(_) => Stranded::Unknown,
                Err(err) => {
                    crate::vlog::log_with("engine", || format!("the far look failed: {err}"));
                    // a stop that could not reach the host leaves the
                    // editor where it may still wait
                    if stop {
                        Stranded::Listens
                    } else {
                        Stranded::Unknown
                    }
                }
            };
        }
        _ => {}
    }
    let _ = (target, stop, handshake);
    Stranded::Unknown
}

/// Owes the shell the line that says what became of the restarted editor
/// at `target` that no attempt reached, as `stranded` found it.
fn note_stranded(model: &mut Model, engine: &Engine, target: &std::path::Path, stranded: Stranded) {
    let session = model.supervision.detachable_session().is_some();
    match (engine.addr(), stranded) {
        (_, Stranded::Unknown) => {}
        (Some(EngineAddr::Socket(_)), _) => {
            let socket = target.display().to_string();
            model.supervision.note_restart_waiting(Some(socket));
        }
        (_, _) if session => model.supervision.note_restart_waiting(None),
        (Some(EngineAddr::Forwarded { remote, .. }), Stranded::Stopped) => {
            model.supervision.note_far_restart(None, &remote.target);
        }
        (Some(EngineAddr::Forwarded { remote, .. }), _) => {
            let at = target.display().to_string();
            model
                .supervision
                .note_far_restart(Some(&at), &remote.target);
        }
        _ => {}
    }
}

/// The clause a failed restart's exit line adds for the `count` inputs
/// typed behind it that no editor took.
fn undelivered(count: usize) -> String {
    let inputs = if count == 1 { "input" } else { "inputs" };
    format!("; the {count} {inputs} typed after it reached no editor")
}

/// Runs `work` on a thread named `label`, waking the loop when it ends
/// however it ends, and returns the receiver of its answers.
fn run_off_loop<T, W>(label: &'static str, wake: &LoopSender, work: W) -> Receiver<T>
where
    T: Send + 'static,
    W: FnOnce(&Sender<T>, &LoopSender) + Send + 'static,
{
    hand_off(wake, work, |run| crate::runtime::spawn_or_log(label, run))
}

/// [`run_off_loop`] through `spawn`, which runs the closure it is handed on
/// a thread or drops it. A host that refuses the thread drops `work` unrun,
/// so its receiver reads as ended without an answer, which fails the attach
/// or the stop, and the loop is woken to see it.
fn hand_off<T, W, S>(wake: &LoopSender, work: W, spawn: S) -> Receiver<T>
where
    T: Send + 'static,
    W: FnOnce(&Sender<T>, &LoopSender) + Send + 'static,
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

/// Sends `attach`, the attach the session owes, to the restarted server
/// `engine` reached, without waiting for its answer: the server's redraw
/// is the answer, and a server that never gives one is reported through
/// the pump's own stopped path.
fn attach_restarted(engine: &Engine, attach: Option<RpcCall>) {
    let Some(RpcCall::UiAttach {
        width,
        height,
        surfaces,
        stdin_relay,
    }) = attach
    else {
        return;
    };
    let names: Vec<&str> = surfaces.iter().copied().map(Ext::as_str).collect();
    if let Err(err) = engine
        .handle
        .ui_attach_notify(width, height, &names, stdin_relay)
    {
        crate::vlog::log_with("engine", || format!("the restart attach failed: {err}"));
    }
}

#[cfg(test)]
mod unattached_tests {
    use super::*;

    #[test]
    fn each_typed_leave_restarts_where_no_engine_can_be_attached() {
        let pipe = r"\\.\pipe\nvim.1234.0";
        let restart = EngineLeave::Restarting {
            listen: pipe.to_owned(),
        };
        let unattached = |leave| super::unattached(leave, true, None);
        assert_eq!(
            unattached(EngineLeave::Detached),
            Some(Unattached {
                stop: None,
                notice: Some(DETACH_UNAVAILABLE_NOTICE),
            })
        );
        assert_eq!(
            unattached(restart),
            Some(Unattached {
                stop: Some(Server::Restarted(pipe.to_owned())),
                notice: None,
            }),
            "a typed restart stops the server it started, then restarts"
        );
        for quit_announced in [false, true] {
            let connect = EngineLeave::Connecting {
                addr: "other".to_owned(),
                quit_announced,
            };
            assert_eq!(
                unattached(connect),
                Some(Unattached {
                    stop: None,
                    notice: Some(CONNECT_UNAVAILABLE_NOTICE),
                })
            );
        }
        for leave in [EngineLeave::Quit, EngineLeave::Unannounced] {
            assert_eq!(unattached(leave), None, "no typed leave");
        }
    }

    /// A far server a leave left is stopped too, since ending the ssh client
    /// ends nothing on its host, and off Windows no notice names Windows.
    #[test]
    fn a_far_leave_stops_the_server_it_left() {
        let far = "/run/user/0/view/7/nvim.sock";
        let connect = EngineLeave::Connecting {
            addr: "other".to_owned(),
            quit_announced: false,
        };
        for (leave, on_windows, elsewhere) in [
            (
                EngineLeave::Detached,
                DETACH_UNAVAILABLE_NOTICE,
                FAR_DETACH_NOTICE,
            ),
            (
                connect,
                CONNECT_UNAVAILABLE_NOTICE,
                FAR_CONNECT_RESTARTED_NOTICE,
            ),
        ] {
            for (windows, notice) in [(true, on_windows), (false, elsewhere)] {
                assert_eq!(
                    unattached(leave.clone(), windows, Some(far)),
                    Some(Unattached {
                        stop: Some(Server::Left(far.to_owned())),
                        notice: Some(notice),
                    }),
                    "windows: {windows}"
                );
            }
        }
    }

    #[test]
    fn begin_asks_the_build_whether_it_is_for_windows() {
        let source = include_str!("reattach.rs");
        let body = source
            .split("pub(crate) fn begin(")
            .nth(1)
            .and_then(|rest| rest.split("\n    }\n").next())
            .unwrap_or_default();
        assert!(
            body.contains("self.begin_for(cfg!(windows),"),
            "begin decides the platform itself: {body}"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;
    use view_core::msg::Key;
    use view_test_support::reap::{ChildGuard, Stray};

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
        /// Every server that listened on a socket of this fixture's: the
        /// server a `:restart` starts takes its predecessor's socket and is
        /// no child of the test.
        servers: Vec<Stray>,
    }

    /// The socket `engine`'s editor says it listens on, which a remote
    /// engine's own address leaves out.
    fn servername(engine: &Engine) -> String {
        let name = engine
            .handle
            .request("nvim_get_vvar", vec!["servername".into()])
            .unwrap();
        name.as_str().unwrap().to_owned()
    }

    /// A spawned engine with a UI and the bridge view registers, whose
    /// `VimLeavePre` hook says a quit is a restart's, and a guard on its
    /// socket, made before a restart can start a server there.
    fn bridged_spawn(cfg: EngineConfig) -> (Engine, Stray) {
        let engine = Engine::spawn(cfg).unwrap();
        let guard = Stray::holding(servername(&engine));
        guard.assert_held();
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .unwrap();
        engine
            .handle
            .register_bridge(engine.api_info.channel_id)
            .unwrap();
        (engine, guard)
    }

    impl Fixture {
        fn spawned() -> Self {
            Self::spawned_from(EngineConfig::isolated())
        }

        fn spawned_from(cfg: EngineConfig) -> Self {
            let (msg_tx, msg_rx) = mpsc::sync_channel(256);
            let (clipboard, clipboard_jobs) = mpsc::channel();
            let (osc52, osc52_jobs) = mpsc::channel();
            let (picker, picker_requests) = mpsc::channel();
            let (ai_context, ai_context_jobs) = mpsc::channel();
            let msg = LoopSender::new(msg_tx);
            let channels = LoopChannels {
                clipboard,
                osc52,
                tmux_copies: false,
                picker,
                ai_context,
                loans: mpsc::channel().0,
                // a real child that stays alive and never answers, standing
                // for an agent session whose process must outlive the
                // reattach; one that echoed the handshake would be refused
                // and stopped
                ai: crate::ai_worker::AiWorker::new(
                    view_ai::AgentSpec::Command(vec!["sleep".to_owned(), "600".to_owned()]),
                    PathBuf::from("."),
                    msg.clone(),
                ),
                msg,
            };
            let (mut engine, server) = bridged_spawn(cfg);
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
                servers: vec![server],
            }
        }

        /// Types `:detach` on the engine and returns the stop it posts.
        fn detach(&mut self) -> Result<Msg, mpsc::RecvError> {
            self.stop_after("detach")
        }

        /// Types `command` on the engine and returns the stop it posts.
        fn stop_after(&mut self, command: &str) -> Result<Msg, mpsc::RecvError> {
            let _ = self.engine.handle.command(command);
            self.posted_stop(command)
        }

        /// The stop the engine posts after `cause`.
        fn posted_stop(&mut self, cause: &str) -> Result<Msg, mpsc::RecvError> {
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
                    Err(err) => panic!("the engine posted no stop after {cause}: {err}"),
                }
            }
        }

        /// Swaps in an engine view spawned, as a recovery or a branch
        /// installs one, and returns the engine it replaced.
        fn replace_engine(&mut self) -> Engine {
            let (mut engine, server) = bridged_spawn(EngineConfig::isolated());
            self.servers.push(server);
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
            reattach.retire(replaced, &mut self.state);
            self.executor = restarted.executor;
            self._pump = restarted.pump;
        }
    }

    /// The editor of this test runs the cleaner's `rmdir` on its own socket
    /// folder before it listens there.
    #[test]
    fn a_cleaner_of_empty_folders_leaves_a_starting_editor_its_socket_folder() {
        let scratch = view_test_support::ScratchDir::new("reattach-folder-gone").unwrap();
        let log = scratch.path().join("starts");
        let nvim = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures/nvim-unbindable");
        let cfg = EngineConfig::isolated()
            .with_nvim_bin(&nvim)
            .with_env("VIEW_UNBINDABLE_NVIM", "nvim")
            .with_env("VIEW_UNBINDABLE_ADDRESS", "emptied")
            .with_env("VIEW_UNBINDABLE_LOG", &log);
        let engine = Engine::spawn(cfg).unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap_or_default(),
            "listen\n",
            "the editor started once, on the address it was handed"
        );
        let sock = socket_of(&engine);
        assert!(
            sock.starts_with(view_engine::env::isolated_socket_root()),
            "the editor listens at {}",
            sock.display()
        );
    }

    #[test]
    fn paint_continues_while_reattaching() {
        let mut f = Fixture::spawned();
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
            !pending.iter().any(|msg| matches!(msg, Msg::Key(_))),
            "the held key waits behind the model's hold: {pending:?}"
        );
        let held = f.model.submit_hold.take_held();
        assert!(
            matches!(held.first(), Some(Msg::Key(k)) if k.notation == "a"),
            "the held key goes to the attached engine first: {held:?}"
        );
        assert!(reattach.hold(key("b")).is_some(), "nothing is held after");
    }

    /// The keys of `effects` sent to nvim, in order.
    fn inputs(effects: &[view_core::msg::Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                view_core::msg::Effect::Rpc(RpcCall::Input { notation }) => Some(notation.clone()),
                _ => None,
            })
            .collect()
    }

    /// Detaches, holds `typed` while the attach runs, and installs the
    /// attach, whose held input moves into the model's hold.
    fn reattached_holding(f: &mut Fixture, typed: &[&str]) {
        let stop = f.detach();
        let mut reattach = Reattach::default();
        assert!(reattach.begin(
            &stop,
            &mut f.engine,
            &f.model,
            &f.channels.msg.clone(),
            &mut f.state,
        ));
        for notation in typed {
            assert!(reattach.hold(key(notation)).is_none());
        }
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        assert!(
            !pending.iter().any(|msg| matches!(msg, Msg::Key(_))),
            "the held keys stay behind the model's hold: {pending:?}"
        );
        for msg in pending.drain(..) {
            let early = view_core::update::update(&mut f.model, msg);
            assert_eq!(inputs(&early), Vec::<String>::new(), "{early:?}");
        }
    }

    /// [`reattached_holding`], then the cutover in the order it runs: the
    /// attached engine's staged `VimEnter`, the attach, and the resize
    /// behind them. Returns the keys the model sends, with nothing sent
    /// before the resize.
    fn keys_after_reattach(f: &mut Fixture, typed: &[&str]) -> Vec<String> {
        reattached_holding(f, typed);
        let vim_enter = view_core::msg::EngineRequest::VimEnter {
            token: view_core::msg::ReplyToken { msgid: 1 },
            leader: view_core::msg::DEFAULT_MAPLEADER.to_owned(),
        };
        let mut early = view_core::update::update(&mut f.model, Msg::EngineRequest(vim_enter));
        early.extend(view_core::update::update(&mut f.model, Msg::EngineAttached));
        assert_eq!(inputs(&early), Vec::<String>::new(), "{early:?}");
        let resized = Msg::Resized {
            width: 80,
            height: 24,
        };
        inputs(&view_core::update::update(&mut f.model, resized))
    }

    /// Sends `keys` to nvim, none of which it answers.
    fn send_unanswered(f: &mut Fixture, keys: &[&str]) {
        for (notation, at) in keys.iter().zip(1..) {
            for effect in view_core::update::update(&mut f.model, key(notation)) {
                if let view_core::msg::Effect::Rpc(call) = &effect {
                    let stamp =
                        view_core::native::speculate::SpecStamp::new(Duration::from_millis(at));
                    view_core::native::speculate::fold_engine_call(&mut f.model, call, stamp);
                }
            }
        }
    }

    #[test]
    fn keys_typed_during_a_reattach_wait_for_the_attached_engines_vim_enter() {
        let mut f = Fixture::spawned();
        f.model.engine.mode.current = "normal".to_owned();
        let typed = ["i", "h", "i", "<Esc>"];
        assert_eq!(keys_after_reattach(&mut f, &typed), typed);
    }

    #[test]
    fn keys_typed_during_a_reattach_are_dropped_where_the_engine_took_keys_before_them() {
        let mut f = Fixture::spawned();
        f.model.engine.mode.current = "normal".to_owned();
        send_unanswered(&mut f, &["i", "h"]);
        assert_eq!(
            keys_after_reattach(&mut f, &["i", "<Esc>"]),
            Vec::<String>::new()
        );
        let told = format!("{:?}", f.model.engine.messages.entries);
        let notice = view_core::native::submit_hold::replace::dropped_input_notice(2);
        assert!(told.contains(&notice), "{told}");
    }

    /// A prompt in the attached engine's startup ends the hold before its
    /// `VimEnter`, and the keys typed during the attach are still dropped
    /// where the engine that left took keys before them.
    #[test]
    fn a_startup_prompt_ending_the_hold_keeps_the_drop_of_the_keys_held_by_the_reattach() {
        let mut f = Fixture::spawned();
        f.model.engine.mode.current = "normal".to_owned();
        send_unanswered(&mut f, &["i", "h"]);
        reattached_holding(&mut f, &["i", "<Esc>"]);
        let _ = view_core::update::update(&mut f.model, Msg::EngineAttached);
        let prompt = Msg::Redraw(vec![view_core::events::UiEvent::CmdlineShow {
            content: Vec::new(),
            pos: 0,
            firstc: String::new(),
            prompt: "Name: ".to_owned(),
            indent: 0,
            level: 1,
        }]);
        let released = view_core::update::update(&mut f.model, prompt);
        assert_eq!(inputs(&released), Vec::<String>::new(), "{released:?}");
        let told = format!("{:?}", f.model.engine.messages.entries);
        let notice = view_core::native::submit_hold::replace::dropped_input_notice(2);
        assert!(told.contains(&notice), "{told}");
    }

    /// A restart whose restarted editor does not answer at first is tried
    /// again, says so in the standing notice while it waits, and attaches
    /// once the editor answers.
    #[test]
    fn a_restart_the_editor_does_not_answer_yet_is_tried_again() {
        let mut f = Fixture::spawned();
        let stop = f.stop_after("restart");
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        let mut tries = 0;
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            move |target, cfg, gone| {
                tries += 1;
                if tries == 1 {
                    return Err(EngineError::Closed);
                }
                Engine::attach_replacing(target, cfg, gone)
            },
        ));
        let mut pending = VecDeque::new();
        let before = toast_text(&f.model);
        let mut shown = Vec::new();
        wait_until("the retry is told", || {
            let _ = f.advance(&mut reattach, &mut pending);
            shown = toast_text(&f.model);
            shown != before
        });
        let told = "The restarted editor does not answer yet. Reconnecting (2/5).";
        assert!(shown.iter().any(|line| line == told), "{shown:?}");
        assert!(
            matches!(pending.pop_front(), Some(Msg::EngineReady)),
            "no pass of update wraps the notice"
        );
        f.installed(&mut reattach, &mut pending);
        assert!(
            !toast_text(&f.model).iter().any(|line| line == told),
            "the notice outlived the attach"
        );
    }

    /// A session that ends while a restart waits out a retry ends the
    /// retries with it, so no attempt follows the end.
    #[test]
    fn a_session_ending_mid_retry_makes_no_further_attempt() {
        let mut f = Fixture::spawned();
        let stop = f.stop_after("restart");
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        let tries = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counted = Arc::clone(&tries);
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            move |_, _, _| {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(EngineError::Closed)
            },
        ));
        let mut pending = VecDeque::new();
        wait_until("the retry is told", || {
            let _ = f.advance(&mut reattach, &mut pending);
            pending.iter().any(|msg| matches!(msg, Msg::EngineReady))
        });
        drop(reattach);
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Keys typed behind a restart stay held while its reattach retries past
    /// the bound the hold was armed with, and reach the restarted editor
    /// ahead of the keys typed during the retries.
    #[test]
    fn keys_typed_behind_a_restart_outlast_its_retries() {
        let mut f = Fixture::spawned();
        f.model.engine.mode.current = "normal".to_owned();
        let armed = replace::hold_for_replacement(&mut f.model, false);
        let first = armed.iter().find_map(|effect| match effect {
            view_core::msg::Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
            _ => None,
        });
        let first = first.expect("the hold armed no bound");
        let early = view_core::update::update(&mut f.model, key("i"));
        assert_eq!(inputs(&early), Vec::<String>::new(), "{early:?}");
        let stop = f.stop_after("restart");
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        let mut tries = 0;
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            move |target, cfg, gone| {
                tries += 1;
                if tries == 1 {
                    return Err(EngineError::Closed);
                }
                Engine::attach_replacing(target, cfg, gone)
            },
        ));
        let mut pending = VecDeque::new();
        wait_until("the retry is told", || {
            let _ = f.advance(&mut reattach, &mut pending);
            pending.iter().any(|msg| matches!(msg, Msg::EngineReady))
        });
        let spent =
            view_core::update::update(&mut f.model, Msg::SubmitHoldExpired { generation: first });
        assert_eq!(
            inputs(&spent),
            Vec::<String>::new(),
            "the first bound released"
        );
        assert!(reattach.hold(key("h")).is_none());
        f.installed(&mut reattach, &mut pending);
        for msg in pending.drain(..) {
            let early = view_core::update::update(&mut f.model, msg);
            assert_eq!(inputs(&early), Vec::<String>::new(), "{early:?}");
        }
        let vim_enter = view_core::msg::EngineRequest::VimEnter {
            token: view_core::msg::ReplyToken { msgid: 1 },
            leader: view_core::msg::DEFAULT_MAPLEADER.to_owned(),
        };
        let mut early = view_core::update::update(&mut f.model, Msg::EngineRequest(vim_enter));
        early.extend(view_core::update::update(&mut f.model, Msg::EngineAttached));
        assert_eq!(inputs(&early), Vec::<String>::new(), "{early:?}");
        let resized = Msg::Resized {
            width: 80,
            height: 24,
        };
        let sent = inputs(&view_core::update::update(&mut f.model, resized));
        assert_eq!(sent, ["i", "h"]);
    }

    /// A restart's reattach that failed for good ends the session as a
    /// failure, names the editor left waiting only where one was found
    /// listening, and says how many inputs typed after it reached no
    /// editor.
    #[test]
    fn a_failed_restart_says_what_became_of_the_restarted_editor() {
        let waiting = "the restarted editor is still running; reattach with view --connect \
                       /run/w.sock";
        for (stranded, note) in [
            (Stranded::Unknown, None),
            (Stranded::Listens, Some(waiting)),
        ] {
            let mut f = Fixture::spawned();
            let mut reattach = Reattach::default();
            let _ = replace::hold_for_replacement(&mut f.model, false);
            let early = view_core::update::update(&mut f.model, key("i"));
            assert_eq!(inputs(&early), Vec::<String>::new(), "{early:?}");
            let (answers, stage) = mpsc::channel();
            let failed = Stage::Attached(Box::new(Err(EngineError::Closed)), stranded);
            answers.send(failed).unwrap();
            let (cancel, _cancelled) = mpsc::channel();
            reattach.flight = Some(Flight {
                stage,
                cancel,
                leave: Leave::Restart,
                from: None,
                unsaved: Vec::new(),
                generation: f.engine.generation(),
                guest_after: false,
                left_guest: false,
                target: PathBuf::from("/run/w.sock"),
                notice: None,
                probe: false,
            });
            assert!(reattach.hold(key("h")).is_none());
            let mut pending = VecDeque::new();
            assert!(f.advance(&mut reattach, &mut pending).is_none());
            assert_eq!(f.model.supervision.take_exit_note().as_deref(), note);
            assert!(
                reattach.lost_restart(),
                "{stranded:?}: the session ends well"
            );
            let Some(Msg::EngineStopped {
                reason: Some(reason),
                ..
            }) = pending.pop_front()
            else {
                panic!("{stranded:?}: no stop with a reason");
            };
            let told = "; the 2 inputs typed after it reached no editor";
            assert!(reason.ends_with(told), "{reason}");
            assert!(pending.is_empty(), "input left for the loop: {pending:?}");
        }
    }

    /// The look after the last failed attempt finds an editor listening on
    /// this host, and nothing where none listens.
    #[test]
    fn the_look_after_a_failed_restart_finds_what_listens_here() {
        let dir = view_test_support::ScratchDir::for_sockets("reattach-look").unwrap();
        let sock = dir.path().join("w.sock");
        let target = AttachTarget::new(EngineAddr::Socket(sock.clone()), false);
        let handshake = Duration::from_secs(5);
        assert_eq!(stranded(&target, false, handshake), Stranded::Unknown);
        let _listens = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        assert_eq!(stranded(&target, false, handshake), Stranded::Listens);
    }

    /// The text of every notice standing in `model`.
    fn toast_text(model: &Model) -> Vec<String> {
        let entries = &model.engine.messages.entries;
        entries.iter().flat_map(|entry| entry.lines()).collect()
    }

    #[test]
    fn the_restart_attach_waits_for_no_answer() {
        let mut f = Fixture::spawned();
        let stop = f.stop_after("restart");
        let (tx, rx) = mpsc::channel();
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            move |target, cfg, gone| {
                let fresh = Engine::attach_replacing(target, cfg, gone)?;
                // a stopped server reads nothing and answers nothing
                let stopped = std::process::Command::new("kill")
                    .args(["-STOP", &fresh.pid().to_string()])
                    .status()
                    .is_ok_and(|status| status.success());
                let _ = tx.send((fresh.pid(), stopped));
                Ok(fresh)
            },
        ));
        let (pid, stopped) = rx
            .recv_timeout(view_test_support::host_deadline(Duration::from_secs(30)))
            .unwrap();
        assert!(stopped, "the restarted server {pid} was stopped");
        let mut pending = VecDeque::new();
        let mut longest = Duration::ZERO;
        wait_until("the restarted server is installed", || {
            let began = Instant::now();
            let restarted = f.advance(&mut reattach, &mut pending);
            longest = longest.max(began.elapsed());
            restarted.is_some()
        });
        let took = longest;
        assert!(
            took < view_test_support::host_deadline(Duration::from_millis(500)),
            "the restart attach held the loop for {took:?}"
        );
    }

    /// The engine a restart left keeps the socket the restarted server
    /// listens on when it is reaped, and the server is then attached.
    #[test]
    fn the_engine_a_restart_left_keeps_its_socket_past_the_reap() {
        let mut f = Fixture::spawned();
        let Some(EngineAddr::Socket(sock)) = f.engine.addr().cloned() else {
            panic!("a spawned engine listens on a socket");
        };
        let stop = f.stop_after("restart");
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state));
        let _ = f.engine.kill_exit();
        assert!(
            sock.exists(),
            "the reap removed the socket the restarted server listens on"
        );
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
    }

    /// A server whose startup waits for a UI, as an `--embed` spawn's
    /// restart does, is attached and runs its startup.
    #[test]
    fn a_restarted_server_waiting_for_its_ui_runs_its_startup() {
        let mut f = Fixture::spawned();
        let stop = f.stop_after("restart");
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state));
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        let entered = || {
            f.engine
                .handle
                .eval_str("v:vim_did_enter")
                .is_ok_and(|entered| entered == "1")
        };
        wait_until("the restarted server never finished its startup", entered);
    }

    #[test]
    fn agent_sessions_outlive_a_reattach() {
        let mut f = Fixture::spawned();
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
    fn a_detach_from_a_detachable_session_is_left_to_the_loop() {
        let mut f = Fixture::spawned();
        f.model.supervision.mark_detachable("notes".into());
        let stop = f.detach();
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(
            !reattach.begin_with(
                &stop,
                &mut f.engine,
                &f.model,
                &wake,
                &mut f.state,
                |_, _, _| Err(EngineError::Closed),
            ),
            "view reattached to a session it detached from"
        );
        assert!(!f.state.reattaching);
    }

    /// A `:restart` that runs no `VimLeavePre` announces no quit, and the
    /// server it started is found at the address its event named.
    #[test]
    fn a_restart_that_announced_no_quit_is_found_and_attached() {
        let mut f = Fixture::spawned();
        let old = f.engine.pid();
        let Some(EngineAddr::Socket(sock)) = f.engine.addr().cloned() else {
            panic!("a spawned engine listens on a socket");
        };
        let stop = f.stop_after("noautocmd restart");
        assert_eq!(f.engine.handle.leave(), EngineLeave::Unannounced);
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(
            reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state),
            "the restart was read as a crash"
        );
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        assert_ne!(f.engine.pid(), old, "the restarted server is attached");
        let probe = Engine::attach(
            &AttachTarget::new(EngineAddr::Socket(sock), true),
            &EngineConfig::default(),
        )
        .unwrap();
        assert_eq!(
            probe.pid(),
            f.engine.pid(),
            "at the address the event named"
        );
    }

    /// A server that died after a refused `:restart` left the event and no
    /// quit, and nothing answers at its address: the stop is a crash's.
    #[test]
    fn a_crash_after_a_refused_restart_is_handed_back_as_a_crash() {
        let mut f = Fixture::spawned();
        let generation = f.engine.generation();
        let _ = f
            .engine
            .handle
            .command("call setline(1, 'unsaved') | restart");
        let pid = f.engine.pid();
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .is_ok_and(|status| status.success());
        assert!(killed);
        let stop = loop {
            match f
                .msg_rx
                .recv_timeout(view_test_support::host_deadline(Duration::from_secs(30)))
            {
                Ok(stop @ Msg::EngineStopped { generation: g, .. }) if g == generation => {
                    break Ok(stop)
                }
                Ok(_) => {}
                Err(err) => panic!("the engine posted no stop: {err}"),
            }
        };
        assert_eq!(f.engine.handle.leave(), EngineLeave::Unannounced);
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(
            reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state),
            "the address the event named was not probed"
        );
        let mut pending = VecDeque::new();
        wait_until("the probe gives up", || {
            assert!(f.advance(&mut reattach, &mut pending).is_none());
            !pending.is_empty()
        });
        assert!(
            matches!(pending.pop_front(), Some(Msg::EngineStopped { generation: g, reason: None }) if g == generation),
            "the crash is the loop's to recover: {pending:?}"
        );
        assert_eq!(
            notices(&f.model),
            Vec::<String>::new(),
            "no reattach notice"
        );
    }

    #[test]
    fn a_failed_reattach_hands_the_stop_back_ahead_of_the_held_input() {
        let mut f = Fixture::spawned();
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
        let mut f = Fixture::spawned();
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
        reattach.retire(replaced, &mut f.state);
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

    #[test]
    fn an_engine_retired_with_its_child_running_is_dropped_off_the_loop() {
        let mut f = Fixture::spawned();
        let old = f.engine.pid();
        let Some(EngineAddr::Socket(sock)) = f.engine.addr().cloned() else {
            panic!("a spawned engine listens on a socket");
        };
        let held = Stray::new(old, sock.to_string_lossy());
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
        reattach.retire(replaced, &mut f.state);
        let took = began.elapsed();
        assert!(
            took < view_test_support::host_deadline(Duration::from_millis(50)),
            "the retirement of a live engine held the loop for {took:?}"
        );
        drop(held);
    }

    #[test]
    fn a_failed_window_grid_pass_still_reattaches() {
        let mut f = Fixture::spawned();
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
        let mut f = Fixture::spawned();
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

    /// The texts the notice history holds.
    fn notices(model: &Model) -> Vec<String> {
        model
            .engine
            .toast_history
            .entries()
            .flat_map(|entry| entry.content().iter().map(|(_, text)| text.clone()))
            .collect()
    }

    /// Asserts that the stop `typed` posts, taken where no engine can be
    /// attached, asks for a restart and starts no attach, and that
    /// `notice` waits for the restarted engine.
    fn restarts_unattached(f: &mut Fixture, typed: &str, notice: Option<&str>) {
        let stop = f.stop_after(typed);
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(
            reattach.restart_unattached(true, &stop, &f.engine, &mut f.state, &wake),
            "a typed {typed} is taken"
        );
        assert!(f.state.restart_requested, "a typed {typed} restarts");
        assert!(!f.state.reattaching, "a typed {typed} attaches nothing");
        let mut pending = VecDeque::new();
        assert!(f.advance(&mut reattach, &mut pending).is_none());
        assert!(
            notices(&f.model).is_empty(),
            "the notice waits for the restarted engine: {:?}",
            notices(&f.model)
        );
        let replaced = f.replace_engine();
        reattach.retire(replaced, &mut f.state);
        assert!(f.advance(&mut reattach, &mut pending).is_none());
        let expected: Vec<String> = notice.iter().map(|&n| n.to_owned()).collect();
        assert_eq!(notices(&f.model), expected);
        assert!(pending.is_empty(), "nothing is handed back: {pending:?}");
    }

    #[test]
    fn a_typed_detach_restarts_with_a_notice_where_no_engine_can_be_attached() {
        let mut f = Fixture::spawned();
        restarts_unattached(&mut f, "detach", Some(DETACH_UNAVAILABLE_NOTICE));
    }

    #[test]
    fn a_typed_connect_restarts_with_a_notice_where_no_engine_can_be_attached() {
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let Some(EngineAddr::Socket(sock)) = other.addr().cloned() else {
            panic!("a spawned engine listens on a socket");
        };
        for bang in ["", "!"] {
            let mut f = Fixture::spawned();
            let typed = format!("connect{bang} {}", sock.display());
            restarts_unattached(&mut f, &typed, Some(CONNECT_UNAVAILABLE_NOTICE));
        }
    }

    /// Whether `pid` names a running process.
    fn alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Types `:restart` on the engine, and returns the stop it posts and the
    /// pid of the server the restart started, which the fixture guards.
    fn typed_restart(f: &mut Fixture) -> (Result<Msg, mpsc::RecvError>, u32) {
        let addr = EngineAddr::Socket(PathBuf::from(servername(&f.engine)));
        let stop = f.stop_after("restart");
        // a detachable attach leaves the server running when it drops
        let successor =
            Engine::attach(&AttachTarget::new(addr, true), &EngineConfig::default()).unwrap();
        let pid = successor.pid();
        drop(successor);
        assert_ne!(pid, f.engine.pid(), "the restarted server answers");
        (stop, pid)
    }

    /// Advances until the stop has answered and the restart is requested.
    fn restart_requested(f: &mut Fixture, reattach: &mut Reattach, pending: &mut VecDeque<Msg>) {
        wait_until("the restart is requested", || {
            assert!(f.advance(reattach, pending).is_none());
            f.state.restart_requested
        });
    }

    /// Swaps in the restarted engine and returns the notices raised once it
    /// is in.
    fn notices_after_restart(
        f: &mut Fixture,
        reattach: &mut Reattach,
        pending: &mut VecDeque<Msg>,
    ) -> Vec<String> {
        let replaced = f.replace_engine();
        reattach.retire(replaced, &mut f.state);
        assert!(f.advance(reattach, pending).is_none());
        notices(&f.model)
    }

    #[test]
    fn a_typed_restart_stops_the_restarted_server_where_no_engine_can_be_attached() {
        let mut f = Fixture::spawned();
        let (stop, pid) = typed_restart(&mut f);
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(reattach.restart_unattached(true, &stop, &f.engine, &mut f.state, &wake));
        let mut pending = VecDeque::new();
        restart_requested(&mut f, &mut reattach, &mut pending);
        wait_until("the restarted server exits", || !alive(pid));
        assert_eq!(
            notices_after_restart(&mut f, &mut reattach, &mut pending),
            Vec::<String>::new(),
            "a server stopped needs no word"
        );
    }

    /// The committed stand-in `name` of an ssh client.
    fn ssh_client(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures")
            .join(name)
            .canonicalize()
            .expect("the test fixtures are committed alongside the crate")
    }

    /// The far side of both cases is this host, reached through a link to a
    /// stand-in client. The second case points the link at a client that
    /// refuses the connection once the session is up.
    #[test]
    fn a_far_restarted_server_is_stopped_over_ssh_or_a_notice_says_it_was_not() {
        for reached in [true, false] {
            let dir = view_test_support::ScratchDir::new("reattach-far-stop").unwrap();
            let client = dir.path().join("ssh");
            std::os::unix::fs::symlink(ssh_client("fake-ssh"), &client).unwrap();
            let remote = view_engine::RemoteSpec::new("view-test-host").with_ssh_bin(&client);
            let mut f = Fixture::spawned_from(
                EngineConfig::isolated()
                    .with_remote(remote)
                    .with_handshake_timeout(Duration::from_secs(10)),
            );
            assert!(f.engine.is_remote());
            let (stop, pid) = typed_restart(&mut f);
            if !reached {
                std::fs::remove_file(&client).unwrap();
                std::os::unix::fs::symlink(ssh_client("fake-ssh-reject"), &client).unwrap();
            }
            let wake = f.channels.msg.clone();
            let mut reattach = Reattach::default();
            assert!(reattach.begin_for(true, &stop, &mut f.engine, &f.model, &wake, &mut f.state));
            assert!(!f.state.restart_requested, "the restart waits for the stop");
            let mut pending = VecDeque::new();
            restart_requested(&mut f, &mut reattach, &mut pending);
            if reached {
                wait_until("the far restarted server exits", || !alive(pid));
            } else {
                assert!(alive(pid), "a refused connection stops nothing");
            }
            let expected: &[&str] = if reached {
                &[]
            } else {
                &[RESTARTED_SERVER_LEFT_NOTICE]
            };
            assert_eq!(
                notices_after_restart(&mut f, &mut reattach, &mut pending),
                expected
            );
        }
    }

    /// The far side's sshd keeps the connection open for as long as any
    /// process holds the editor's standard error, which the server a restart
    /// started inherits. Every typed leave still ends the connection, and
    /// leaves no editor running on the far host.
    #[test]
    fn every_leave_of_a_far_session_is_seen_and_leaves_no_far_editor() {
        let nowhere = "/nonexistent/view-test.sock";
        let connect = format!("connect {nowhere}");
        for (typed, notice) in [
            ("restart", None),
            ("noautocmd restart", None),
            ("detach", Some(FAR_DETACH_NOTICE)),
            (connect.as_str(), Some(FAR_CONNECT_RESTARTED_NOTICE)),
        ] {
            let remote =
                view_engine::RemoteSpec::new("view-test-sshd").with_ssh_bin(ssh_client("fake-ssh"));
            let mut f = Fixture::spawned_from(
                EngineConfig::isolated()
                    .with_remote(remote)
                    .with_handshake_timeout(Duration::from_secs(10)),
            );
            let far = f.engine.far_listen().unwrap().to_owned();
            assert_eq!(far, servername(&f.engine));
            let old: u32 = f
                .engine
                .handle
                .eval_str("string(getpid())")
                .unwrap()
                .parse()
                .unwrap();
            let stop = f.stop_after(typed);
            let addr = EngineAddr::Socket(PathBuf::from(&far));
            let left =
                Engine::attach(&AttachTarget::new(addr, true), &EngineConfig::default()).unwrap();
            let pid = left.pid();
            drop(left);
            assert_eq!(pid == old, notice.is_some(), "{typed}: {pid} after {old}");
            let wake = f.channels.msg.clone();
            let mut reattach = Reattach::default();
            assert!(
                reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state),
                "{typed} is taken"
            );
            let mut pending = VecDeque::new();
            restart_requested(&mut f, &mut reattach, &mut pending);
            wait_until("the far editor exits", || !alive(pid));
            wait_until("the editor left exits", || !alive(old));
            let expected: Vec<String> = notice.iter().map(|&n: &&str| n.to_owned()).collect();
            assert_eq!(
                notices_after_restart(&mut f, &mut reattach, &mut pending),
                expected,
                "{typed}"
            );
            assert!(pending.is_empty(), "{typed}: {pending:?}");
        }
    }

    /// The restarted engine finds the unsaved text of the far editor it
    /// replaces in the swap file that editor leaves.
    #[test]
    fn ending_a_far_editor_keeps_its_unsaved_text_in_the_swap_file() {
        let dir = view_test_support::ScratchDir::new("reattach-far-swap").unwrap();
        let remote =
            view_engine::RemoteSpec::new("view-test-sshd").with_ssh_bin(ssh_client("fake-ssh"));
        let f = Fixture::spawned_from(EngineConfig::isolated().with_remote(remote.clone()));
        let eval = |expr: &str| f.engine.handle.eval_str(expr).unwrap();
        let at = dir.path().display();
        for line in [
            format!("set updatecount=200 swapfile directory={at}"),
            format!("edit {at}/notes.txt"),
            "call setline(1, 'unsaved words')".to_owned(),
        ] {
            f.engine.handle.command(&line).unwrap();
        }
        let swap = PathBuf::from(eval("fnamemodify(swapname('%'), ':p')"));
        let pid: u32 = eval("string(getpid())").parse().unwrap();
        let far = f.engine.far_listen().unwrap();
        assert!(end_far_left(&remote, far, Duration::from_secs(10)).unwrap());
        wait_until("the far editor exits", || !alive(pid));
        let kept = std::fs::read(&swap).unwrap();
        assert!(
            kept.windows(13).any(|seen| seen == b"unsaved words"),
            "{} holds no unsaved text",
            swap.display()
        );
    }

    /// A stop no server answers leaves the lost connection it was, and the
    /// loop gets it back with the input typed behind it.
    #[test]
    fn a_far_restart_nothing_answers_for_goes_back_to_the_loop() {
        let remote =
            view_engine::RemoteSpec::new("view-test-sshd").with_ssh_bin(ssh_client("fake-ssh"));
        let mut f = Fixture::spawned_from(EngineConfig::isolated().with_remote(remote));
        let stop = f.stop_after("noautocmd restart");
        let generation = f.engine.generation();
        let wake = f.channels.msg.clone();
        let mut reattach = Reattach::default();
        let refused = |_: &Server, _: Duration| Err(std::io::Error::other("no server"));
        assert!(reattach.restart_unattached_with(
            true,
            &stop,
            &f.engine,
            &mut f.state,
            &wake,
            refused
        ));
        assert!(reattach.hold(key("a")).is_none());
        let mut pending = VecDeque::new();
        wait_until("the stop is handed back", || {
            assert!(f.advance(&mut reattach, &mut pending).is_none());
            !pending.is_empty()
        });
        assert!(!f.state.restart_requested && !f.state.reattaching);
        let back = pending.pop_front().unwrap();
        assert!(
            matches!(&back, Msg::EngineStopped { generation: g, reason: None } if *g == generation),
            "{back:?}"
        );
        assert!(matches!(pending.pop_front(), Some(Msg::Key(k)) if k.notation == "a"));
        assert!(
            !reattach.begin(&Ok(back), &mut f.engine, &f.model, &wake, &mut f.state),
            "the loop resolves the stop it was handed"
        );
        assert!(notices(&f.model).is_empty());
    }

    /// The connection is lost, with the far editor still running, after a
    /// `:restart` it refused over unsaved text. The event of that `:restart`
    /// names the editor itself, which keeps running with its text.
    #[test]
    fn a_connection_lost_after_a_refused_restart_ends_no_far_editor() {
        let dir = view_test_support::ScratchDir::new("reattach-far-refused").unwrap();
        let remote = view_engine::RemoteSpec::new("view-test-host")
            .with_ssh_bin(ssh_client("fake-ssh-lost"));
        let mut f = Fixture::spawned_from(EngineConfig::isolated().with_remote(remote));
        let at = dir.path().display();
        for line in [
            format!("set updatecount=200 swapfile directory={at}"),
            format!("edit {at}/notes.txt"),
            "call setline(1, 'unsaved words')".to_owned(),
        ] {
            f.engine.handle.command(&line).unwrap();
        }
        let eval = |expr: &str| f.engine.handle.eval_str(expr).unwrap();
        let swap = PathBuf::from(eval("fnamemodify(swapname('%'), ':p')"));
        let far: u32 = eval("string(getpid())").parse().unwrap();
        assert_ne!(far, f.engine.pid(), "the client is a process of its own");
        let refused = f.engine.handle.command("restart");
        assert!(refused.is_err(), "unsaved text refuses the restart");
        wait_until("the event of the refused restart is kept", || {
            f.engine.handle.unannounced_restart().is_some()
        });
        eval("execute('preserve')");
        let killed = std::process::Command::new("kill")
            .args(["-9", &f.engine.pid().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        let stop = f.posted_stop("the connection was lost");
        let wake = f.channels.msg.clone();
        let mut reattach = Reattach::default();
        assert!(reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state));
        let mut pending = VecDeque::new();
        wait_until("the far stop answers", || {
            assert!(f.advance(&mut reattach, &mut pending).is_none());
            f.state.restart_requested || !pending.is_empty()
        });
        assert!(
            !f.state.restart_requested,
            "the stop of a restarted server was reported"
        );
        assert!(matches!(
            pending.pop_front(),
            Some(Msg::EngineStopped { reason: None, .. })
        ));
        // the editor still answers, so no quit is waiting to run in it
        let addr = EngineAddr::Socket(PathBuf::from(f.engine.far_listen().unwrap()));
        let left =
            Engine::attach(&AttachTarget::new(addr, true), &EngineConfig::default()).unwrap();
        assert_eq!(left.handle.eval_str("getline(1)").unwrap(), "unsaved words");
        assert!(alive(far));
        let kept = std::fs::read(&swap).unwrap();
        assert!(kept.windows(13).any(|seen| seen == b"unsaved words"));
    }

    /// The stop of a restarted server quits one with nothing unsaved that
    /// view did not start, and no other.
    #[test]
    fn a_far_stop_refuses_the_editor_view_started_and_one_with_unsaved_text() {
        let remote =
            view_engine::RemoteSpec::new("view-test-host").with_ssh_bin(ssh_client("fake-ssh"));
        let bound = view_test_support::host_deadline(Duration::from_secs(10));
        let f = Fixture::spawned_from(EngineConfig::isolated().with_remote(remote.clone()));
        let far = f.engine.far_listen().unwrap();
        assert!(stop_far_restarted(&remote, far, bound).is_err());
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let at = servername(&other);
        other.handle.command("call setline(1, 'unsaved')").unwrap();
        assert!(stop_far_restarted(&remote, &at, bound).is_err());
        assert_eq!(other.handle.eval_str("getline(1)").unwrap(), "unsaved");
        other.handle.command("set nomodified").unwrap();
        assert!(stop_far_restarted(&remote, &at, bound).unwrap());
        assert_eq!(f.engine.handle.eval_str("1 + 1").unwrap(), "2");
    }

    /// The end is over only once the server is, and one that outlives the
    /// wait is an error.
    #[test]
    fn a_far_end_lasts_until_the_server_ended_or_is_an_error() {
        let remote =
            view_engine::RemoteSpec::new("view-test-host").with_ssh_bin(ssh_client("fake-ssh"));
        let bound = view_test_support::host_deadline(Duration::from_secs(10));
        for ends in [true, false] {
            let other = Engine::spawn(EngineConfig::isolated()).unwrap();
            let at = servername(&other);
            let mark = if ends {
                // the socket outlives the signal by this autocommand
                "autocmd VimLeave * sleep 700m"
            } else {
                "lua local uv = vim.uv or vim.loop uv.kill = function() end"
            };
            other.handle.command(mark).unwrap();
            let began = Instant::now();
            let ended = end_far_left(&remote, &at, bound);
            let took = began.elapsed();
            if ends {
                assert!(matches!(ended, Ok(true)), "{ended:?}");
                assert!(!std::path::Path::new(&at).exists(), "after {took:?}");
            } else {
                assert!(ended.is_err(), "{ended:?} after {took:?}");
                assert_eq!(other.handle.eval_str("1 + 1").unwrap(), "2");
            }
        }
    }

    /// A far editor that cannot be asked, or never answers, was not stopped.
    #[test]
    fn a_far_stop_no_server_answered_is_no_stop() {
        let dir = view_test_support::ScratchDir::for_sockets("reattach-far-gone").unwrap();
        let gone = dir.path().join("s.sock");
        let gone = gone.to_str().unwrap();
        let through = |client| {
            view_engine::RemoteSpec::new("view-test-host").with_ssh_bin(ssh_client(client))
        };
        let bound = view_test_support::host_deadline(Duration::from_secs(10));
        let unanswered = stop_far_restarted(&through("fake-ssh"), gone, bound);
        assert!(unanswered.is_err(), "{unanswered:?}");
        let silent =
            stop_far_restarted(&through("fake-ssh-hang"), gone, Duration::from_millis(300));
        assert!(matches!(silent, Ok(false)), "{silent:?}");
        // the editor a `:connect!` left has quit by itself, and a refused
        // connection says nothing about it
        let ended = end_far_left(&through("fake-ssh"), gone, bound);
        assert!(matches!(ended, Ok(true)), "{ended:?}");
        let refused = end_far_left(&through("fake-ssh-reject"), gone, bound);
        assert!(refused.is_err(), "{refused:?}");
        for nvim in ["/nonexistent/nvim", "/dev/null"] {
            let not_run =
                end_far_left(&through("fake-ssh").with_remote_nvim_bin(nvim), gone, bound);
            assert!(not_run.is_err(), "{nvim}: {not_run:?}");
        }
    }

    #[test]
    fn the_stop_of_the_restarted_server_holds_neither_the_loop_nor_the_input() {
        let mut f = Fixture::spawned();
        let (stop, _successor) = typed_restart(&mut f);
        let dir = view_test_support::ScratchDir::for_sockets("reattach-stop-off-loop").unwrap();
        let hang = dir.path().join("nvim.hang").to_str().unwrap().to_owned();
        let client = format!("{hang}.pid");
        let stand_in = remote_quit_stand_in();
        let bound = Duration::from_millis(300);
        let wake = f.channels.msg.clone();
        let mut reattach = Reattach::default();
        let began = Instant::now();
        let taken = reattach.restart_unattached_with(
            true,
            &stop,
            &f.engine,
            &mut f.state,
            &wake,
            move |_, _| stop_restarted(stand_in.as_os_str(), &hang, bound),
        );
        let took = began.elapsed();
        assert!(taken);
        assert!(
            took < view_test_support::host_deadline(Duration::from_millis(50)),
            "the stop held the loop for {took:?}"
        );
        assert!(!f.state.restart_requested, "the restart waits for the stop");
        assert!(f.state.reattaching, "the engine stopped on purpose");
        assert!(
            reattach.hold(key("a")).is_none(),
            "input waits for the restarted engine"
        );
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(30));
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match f.msg_rx.recv_timeout(left) {
                Ok(Msg::EngineReady) => break,
                Ok(_) => {}
                Err(err) => panic!("the stop never woke the loop: {err}"),
            }
        }
        while f.msg_rx.try_recv().is_ok() {}
        let mut pending = VecDeque::new();
        assert!(f.advance(&mut reattach, &mut pending).is_none());
        assert!(f.state.restart_requested, "the restart follows the stop");
        assert!(!f.state.reattaching);
        // the stand-in never returns, so its client is gone only once the
        // stop reached its bound and killed it
        let client: u32 = std::fs::read_to_string(&client)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!alive(client), "the restart was requested before the bound");
        assert!(
            std::iter::from_fn(|| f.msg_rx.try_recv().ok()).any(|m| matches!(m, Msg::EngineReady)),
            "the loop is woken to start the restart"
        );
        assert_eq!(
            notices_after_restart(&mut f, &mut reattach, &mut pending),
            vec![RESTARTED_SERVER_LEFT_NOTICE.to_owned()]
        );
        assert!(
            matches!(pending.front(), Some(Msg::Key(k)) if k.notation == "a"),
            "the held key goes to the restarted engine: {pending:?}"
        );
        assert!(reattach.hold(key("b")).is_some(), "nothing is held after");
    }

    #[test]
    fn a_stop_that_could_not_run_leaves_a_notice() {
        let failed = |_: &Server, _: Duration| Err(std::io::Error::other("no such program"));
        let panicked = |_: &Server, _: Duration| -> std::io::Result<bool> {
            panic!("the stop thread ended without answering")
        };
        let stops: [fn(&Server, Duration) -> std::io::Result<bool>; 2] = [failed, panicked];
        for stop_server in stops {
            let mut f = Fixture::spawned();
            let (stop, _successor) = typed_restart(&mut f);
            let wake = f.channels.msg.clone();
            let mut reattach = Reattach::default();
            assert!(reattach.restart_unattached_with(
                true,
                &stop,
                &f.engine,
                &mut f.state,
                &wake,
                stop_server
            ));
            let mut pending = VecDeque::new();
            restart_requested(&mut f, &mut reattach, &mut pending);
            assert_eq!(
                notices_after_restart(&mut f, &mut reattach, &mut pending),
                vec![RESTARTED_SERVER_LEFT_NOTICE.to_owned()]
            );
        }
    }

    #[test]
    fn begin_restarts_on_windows_and_attaches_elsewhere() {
        for windows in [true, false] {
            let mut f = Fixture::spawned();
            let stop = f.detach();
            let wake = f.channels.msg.clone();
            let mut reattach = Reattach::default();
            assert!(reattach.begin_for(
                windows,
                &stop,
                &mut f.engine,
                &f.model,
                &wake,
                &mut f.state
            ));
            assert_eq!(f.state.restart_requested, windows, "windows: {windows}");
            assert_eq!(f.state.reattaching, !windows, "windows: {windows}");
            if !windows {
                let mut pending = VecDeque::new();
                f.installed(&mut reattach, &mut pending);
            }
        }
    }

    /// The committed stand-in for the client a remote quit runs.
    fn remote_quit_stand_in() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures/nvim-remote-quit")
            .canonicalize()
            .expect("the test fixtures are committed alongside the crate")
    }

    #[test]
    fn the_restarted_server_is_stopped_with_one_remote_quit() {
        let dir = view_test_support::ScratchDir::for_sockets("reattach-remote-quit").unwrap();
        let addr = dir.path().join("nvim.sock");
        let listen = addr.to_str().unwrap();
        let bound = view_test_support::host_deadline(Duration::from_secs(10));
        let stopped = stop_restarted(remote_quit_stand_in().as_os_str(), listen, bound);
        assert!(matches!(stopped, Ok(true)), "{stopped:?}");
        let argv = std::fs::read_to_string(format!("{listen}.argv")).unwrap();
        let args: Vec<&str> = argv.lines().collect();
        let [headless, server, at, own, socket, remote, expr] = args[..] else {
            panic!("one headless remote quit with a socket of its own: {args:?}");
        };
        assert_eq!(
            [headless, server, at, own, remote, expr],
            [
                "--headless",
                "--server",
                listen,
                "--listen",
                "--remote-expr",
                "execute('qa!')"
            ]
        );
        assert!(
            std::path::Path::new(socket).ends_with("nvim.sock"),
            "the client listens in a socket directory of its own: {socket}"
        );
    }

    #[test]
    fn a_remote_quit_that_does_not_return_is_ended_at_its_bound() {
        let dir = view_test_support::ScratchDir::for_sockets("reattach-remote-quit-hangs").unwrap();
        let addr = dir.path().join("nvim.hang");
        let listen = addr.to_str().unwrap();
        let began = Instant::now();
        let stopped = stop_restarted(
            remote_quit_stand_in().as_os_str(),
            listen,
            Duration::from_millis(300),
        );
        let took = began.elapsed();
        assert!(matches!(stopped, Ok(false)), "{stopped:?}");
        assert!(
            took < view_test_support::host_deadline(Duration::from_secs(10)),
            "the stop outlived its bound: {took:?}"
        );
        let pid = std::fs::read_to_string(format!("{listen}.pid")).unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .status()
            .unwrap();
        assert!(!alive.success(), "the client was left running");
    }

    /// Set on the re-executed copy of this binary to the stop case it runs.
    const STOP_CASE: &str = "VIEW_REATTACH_STOP_CASE";

    /// The re-executed half of the live stop tests, a no-op in an ordinary
    /// run. The client's socket directory is picked from this process's
    /// runtime directory, so each case runs in a copy with one of its own.
    #[test]
    fn the_stopping_view() {
        let Some(case) = std::env::var_os(STOP_CASE) else {
            return;
        };
        let answers = match case.to_str() {
            Some("answers") => true,
            Some("stopped") => false,
            other => panic!("no case {other:?}"),
        };
        let dir = view_test_support::ScratchDir::for_sockets("reattach-stop-server").unwrap();
        let sock = dir.path().join("s.sock");
        let child = std::process::Command::new("nvim")
            .args(["--headless", "--clean", "-n", "--listen"])
            .arg(&sock)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut server = ChildGuard::new(child, sock.to_string_lossy());
        wait_until("the server listens", || {
            std::os::unix::net::UnixStream::connect(&sock).is_ok()
        });
        if !answers {
            let stopped = std::process::Command::new("kill")
                .args(["-STOP", &server.id().to_string()])
                .status()
                .unwrap();
            assert!(stopped.success());
        }
        let bound = if answers {
            view_test_support::host_deadline(Duration::from_secs(10))
        } else {
            Duration::from_millis(300)
        };
        let stopped = stop_restarted(OsStr::new("nvim"), sock.to_str().unwrap(), bound);
        assert!(
            matches!(stopped, Ok(done) if done == answers),
            "{case:?}: {stopped:?}"
        );
        if answers {
            wait_until("the server exits", || {
                server.child().try_wait().is_ok_and(|exit| exit.is_some())
            });
        }
    }

    /// Runs `case` of [`the_stopping_view`] in a copy of this binary with a
    /// runtime directory of its own, and returns what the stop left there:
    /// nvim's default addresses and the socket directories view made.
    fn left_by_the_stop(case: &str) -> Vec<PathBuf> {
        let runtime = view_test_support::ScratchDir::for_sockets("reattach-stop-rt").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "reattach::tests::the_stopping_view",
                "--nocapture",
            ])
            .env(STOP_CASE, case)
            .env("XDG_RUNTIME_DIR", runtime.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{case}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let entries = |dir: &std::path::Path| -> Vec<PathBuf> {
            std::fs::read_dir(dir)
                .map(|read| read.flatten().map(|entry| entry.path()).collect())
                .unwrap_or_default()
        };
        let mut left: Vec<PathBuf> = entries(runtime.path())
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.starts_with("nvim.") && name.ends_with(".0"))
            })
            .collect();
        left.extend(entries(&runtime.path().join("view")));
        left
    }

    #[test]
    fn a_remote_quit_stops_the_server_and_leaves_no_socket() {
        assert_eq!(left_by_the_stop("answers"), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_remote_quit_killed_at_its_bound_leaves_no_socket() {
        assert_eq!(left_by_the_stop("stopped"), Vec::<PathBuf>::new());
    }

    /// The socket `engine` listens on.
    fn socket_of(engine: &Engine) -> PathBuf {
        let Some(EngineAddr::Socket(sock)) = engine.addr().cloned() else {
            panic!("a spawned engine listens on a socket");
        };
        sock
    }

    /// Marks the fixture's session detachable and types `:connect` to
    /// `guest` there, up to the stop it posts, and returns the pid of the
    /// engine the session left.
    fn connect_from_a_session(
        f: &mut Fixture,
        reattach: &mut Reattach,
        guest: &Engine,
    ) -> (Result<Msg, mpsc::RecvError>, u32) {
        f.model.supervision.mark_detachable("notes".into());
        let session = f.engine.pid();
        let stop = f.stop_after(&format!("connect {}", socket_of(guest).display()));
        let wake = f.channels.msg.clone();
        assert!(reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state));
        (stop, session)
    }

    /// Kills `pid`, a child of this test, and waits for its engine's reaper
    /// to see it gone.
    fn kill_and_reap(engine: &Engine) {
        let pid = engine.pid().to_string();
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid])
            .status()
            .is_ok_and(|status| status.success());
        assert!(killed, "pid {pid} could not be killed");
        let reaper = engine.reaper();
        wait_until("the killed engine is reaped", || {
            reaper.exited_by(Instant::now()).unwrap_or(false)
        });
    }

    /// The loop's flag for a guest whose quit goes back to the session is
    /// set as the `:connect` is retired, read on every pass, and cleared by
    /// the return and by an install another path makes.
    #[test]
    fn the_flag_for_a_return_follows_the_session_left() {
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let mut f = Fixture::spawned();
        let mut reattach = Reattach::default();
        let (_, session) = connect_from_a_session(&mut f, &mut reattach, &other);
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        assert!(
            f.state.returns_to_session,
            "the install that put the session on the guest left the flag unset"
        );
        assert!(f.advance(&mut reattach, &mut pending).is_none());
        assert!(f.state.returns_to_session, "a pass cleared the flag");
        let stop = f.stop_after("qa!");
        let wake = f.channels.msg.clone();
        assert!(
            reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state),
            "a quit on the guest did not go back to the session"
        );
        f.installed(&mut reattach, &mut pending);
        assert_eq!(f.engine.pid(), session, "view is not on the session");
        assert!(!f.state.returns_to_session, "the return left the flag set");

        let third = Engine::spawn(EngineConfig::isolated()).unwrap();
        let mut f = Fixture::spawned();
        let mut reattach = Reattach::default();
        let _ = connect_from_a_session(&mut f, &mut reattach, &third);
        f.installed(&mut reattach, &mut pending);
        let replaced = f.replace_engine();
        reattach.retire(replaced, &mut f.state);
        assert!(
            !f.state.returns_to_session,
            "an engine another path installed is no guest"
        );
    }

    /// A quit on the guest goes back to the session only while the
    /// session's server runs.
    #[test]
    fn a_quit_on_a_guest_stays_once_the_session_is_gone() {
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let mut f = Fixture::spawned();
        let mut reattach = Reattach::default();
        let _ = connect_from_a_session(&mut f, &mut reattach, &other);
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        kill_and_reap(&reattach.parked[0].engine);
        let stop = f.stop_after("qa!");
        let wake = f.channels.msg.clone();
        assert!(
            !reattach.begin(&stop, &mut f.engine, &f.model, &wake, &mut f.state),
            "a quit on the guest went back to a session that is gone"
        );
    }

    /// An engine that exited before its retirement is not parked, so
    /// nothing goes back to it.
    #[test]
    fn an_engine_that_exited_is_never_parked() {
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let mut f = Fixture::spawned();
        let mut reattach = Reattach::default();
        let _ = connect_from_a_session(&mut f, &mut reattach, &other);
        let mut pending = VecDeque::new();
        let mut restarted = None;
        wait_until("the guest is installed", || {
            restarted = f.advance(&mut reattach, &mut pending);
            restarted.is_some()
        });
        kill_and_reap(&f.engine);
        let restarted = restarted.unwrap();
        let replaced = std::mem::replace(&mut f.engine, restarted.engine);
        reattach.retire(replaced, &mut f.state);
        f.executor = restarted.executor;
        f._pump = restarted.pump;
        assert!(reattach.parked.is_empty(), "an exited engine was parked");
        assert!(f.advance(&mut reattach, &mut pending).is_none());
        assert!(!f.state.returns_to_session);
    }

    /// A return to the session that fails once its server has exited keeps
    /// nothing to go back to.
    #[test]
    fn a_failed_attach_drops_a_session_that_exited() {
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let mut f = Fixture::spawned();
        let mut reattach = Reattach::default();
        let _ = connect_from_a_session(&mut f, &mut reattach, &other);
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        let pid = reattach.parked[0].engine.pid().to_string();
        let reaper = reattach.parked[0].engine.reaper();
        let stop = f.stop_after("qa!");
        let wake = f.channels.msg.clone();
        assert!(reattach.begin_with(
            &stop,
            &mut f.engine,
            &f.model,
            &wake,
            &mut f.state,
            |_, _, _| Err(EngineError::Closed),
        ));
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid])
            .status()
            .is_ok_and(|status| status.success());
        assert!(killed);
        wait_until("the session's server is reaped", || {
            reaper.exited_by(Instant::now()).unwrap_or(false)
        });
        wait_until("the attach fails", || {
            let _ = f.advance(&mut reattach, &mut pending);
            reattach.flight.is_none()
        });
        assert!(
            reattach.parked.is_empty(),
            "the failed attach parked a session that exited"
        );
    }

    /// A restart the loop owes on a guest of a detachable session goes back
    /// to the session's server, and elsewhere is left to the loop.
    #[test]
    fn a_restart_on_a_guest_of_a_session_goes_back_to_it() {
        let mut f = Fixture::spawned();
        let mut reattach = Reattach::default();
        let wake = f.channels.msg.clone();
        assert!(
            !reattach.restart_to_session(&f.engine, &f.model, &wake, &mut f.state),
            "a restart of view's own engine was taken"
        );
        let other = Engine::spawn(EngineConfig::isolated()).unwrap();
        let (_, session) = connect_from_a_session(&mut f, &mut reattach, &other);
        let mut pending = VecDeque::new();
        f.installed(&mut reattach, &mut pending);
        let (_answers, stage) = mpsc::channel();
        let (cancel, _cancelled) = mpsc::channel();
        reattach.flight = Some(Flight {
            stage,
            cancel,
            leave: Leave::Connect,
            from: None,
            unsaved: Vec::new(),
            generation: f.engine.generation(),
            guest_after: true,
            left_guest: true,
            target: PathBuf::new(),
            notice: None,
            probe: false,
        });
        assert!(
            !reattach.restart_to_session(&f.engine, &f.model, &wake, &mut f.state),
            "a return began while another attach is in flight"
        );
        reattach.flight = None;
        assert!(
            reattach.restart_to_session(&f.engine, &f.model, &wake, &mut f.state),
            "a restart on the guest started the session again"
        );
        f.installed(&mut reattach, &mut pending);
        assert_eq!(f.engine.pid(), session, "view is not on the session");
    }

    /// An engine a `:connect` left that quit on its own is not reported as
    /// one view stopped at exit.
    #[test]
    fn an_engine_that_quit_is_not_reported_as_stopped() {
        let left = Engine::spawn(EngineConfig::isolated()).unwrap();
        kill_and_reap(&left);
        let mut reattach = Reattach::default();
        reattach.parked.push(Parked {
            engine: left,
            unsaved: vec!["notes.txt".to_owned()],
            session: false,
        });
        assert_eq!(reattach.finish(), Vec::<String>::new());
    }
}
