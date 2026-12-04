//! What the engine said about its own leaving, recorded by the reader thread
//! as it arrives and read once the connection is gone.

use std::sync::{Mutex, PoisonError};

use rmpv::Value;
use view_core::msg::EngineLeave;

/// The most telling [`EngineLeave`] this connection has announced so far.
#[derive(Debug, Default)]
pub(crate) struct LeaveSlot {
    recorded: Mutex<Recorded>,
}

#[derive(Debug, Default)]
struct Recorded {
    kept: Option<EngineLeave>,
    /// The last `restart` event, which stands only once the quit after it
    /// is announced as a restart's: nvim sends the event ahead of a quit
    /// it can still refuse, and then goes on running.
    restart: Option<EngineLeave>,
    /// The quit announced was a restart's.
    restart_quit: bool,
    /// A quit arrived, whatever outranked it, which a `connect` kept over
    /// it still carries.
    quit_seen: bool,
    /// The status the quit announced it leaves with.
    quit_code: Option<i32>,
    /// View asked for the detach, as `:View session detach` does.
    detach_asked: bool,
}

impl LeaveSlot {
    /// Keeps `leave` when it outranks what is already recorded, by the
    /// precedence [`EngineLeave`] states. A restart is kept apart, and
    /// outranks the rest once its quit is announced
    /// ([`record_quit`](Self::record_quit)).
    pub(crate) fn record(&self, leave: EngineLeave) {
        let mut recorded = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
        let recorded = &mut *recorded;
        if matches!(leave, EngineLeave::Restarting { .. }) {
            recorded.restart = Some(leave);
            return;
        }
        if leave == EngineLeave::Quit {
            recorded.quit_seen = true;
        }
        keep_higher(&mut recorded.kept, leave);
        if let Some(EngineLeave::Connecting { quit_announced, .. }) = &mut recorded.kept {
            *quit_announced = recorded.quit_seen;
        }
    }

    /// Records the quit an announcement carries, with the status it
    /// leaves with when it names one, and whether it is a restart's.
    pub(crate) fn record_quit(&self, code: Option<i32>, restart: bool) {
        self.record(EngineLeave::Quit);
        let mut recorded = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
        recorded.quit_code = code;
        recorded.restart_quit = restart;
    }

    /// Records a detach view asked for.
    pub(crate) fn record_detach_asked(&self) {
        self.record(EngineLeave::Detached);
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .detach_asked = true;
    }

    /// Whether view asked for the detach.
    pub(crate) fn detach_asked(&self) -> bool {
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .detach_asked
    }

    /// The status the announced quit leaves with, when it named one.
    pub(crate) fn quit_code(&self) -> Option<i32> {
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .quit_code
    }

    /// What was recorded, or [`EngineLeave::Unannounced`] when nothing was:
    /// a restart whose quit was never announced as one is left out.
    pub(crate) fn leave(&self) -> EngineLeave {
        let recorded = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
        let restart = recorded.restart.as_ref().filter(|_| recorded.restart_quit);
        restart
            .or(recorded.kept.as_ref())
            .cloned()
            .unwrap_or(EngineLeave::Unannounced)
    }
}

impl LeaveSlot {
    /// The `restart` event of a connection that announced no quit at all,
    /// as a restart that ran no `VimLeavePre` leaves it, `None` when a quit
    /// or any other leave was announced.
    pub(crate) fn unannounced_restart(&self) -> Option<EngineLeave> {
        let recorded = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
        if recorded.kept.is_some() {
            return None;
        }
        recorded.restart.clone()
    }
}

fn keep_higher(kept: &mut Option<EngineLeave>, leave: EngineLeave) {
    if kept.as_ref().is_none_or(|kept| leave.rank() > kept.rank()) {
        *kept = Some(leave);
    }
}

/// The highest-ranked leave a raw `redraw` params array announces: a
/// `restart` or `connect` with its address, or an `error_exit` with code 0.
pub(crate) fn scan_lifecycle(params: &[Value]) -> Option<EngineLeave> {
    let mut found: Option<EngineLeave> = None;
    for batch in params {
        let Some((name, tuples)) = batch.as_array().and_then(|items| items.split_first()) else {
            continue;
        };
        let leave = match name.as_str() {
            Some("restart") => first_str(tuples).map(|listen| EngineLeave::Restarting { listen }),
            Some("connect") => first_str(tuples).map(|addr| EngineLeave::Connecting {
                addr,
                quit_announced: false,
            }),
            Some("error_exit") => tuples
                .iter()
                .any(|args| first_arg(args).and_then(Value::as_i64) == Some(0))
                .then_some(EngineLeave::Detached),
            _ => None,
        };
        if let Some(leave) = leave {
            keep_higher(&mut found, leave);
        }
    }
    found
}

impl super::EngineHandle {
    /// Detaches nvim from this connection: records the leave as a detach,
    /// then sends `:detach`, which closes the channel and leaves the server
    /// running.
    ///
    /// # Errors
    ///
    /// `EngineError::Closed` once the connection's writer has exited.
    pub fn detach(&self) -> Result<(), super::EngineError> {
        self.leave.record_detach_asked();
        self.notify("nvim_command", vec![Value::from("detach")])
    }

    /// Whether the detach this connection left by was [`detach`](Self::detach)'s,
    /// and not one typed in nvim.
    #[must_use]
    pub fn detach_asked(&self) -> bool {
        self.leave.detach_asked()
    }

    /// The [`EngineLeave::Restarting`] a `restart` event named on a
    /// connection that then closed announcing nothing, which a restart that
    /// ran no `VimLeavePre` leaves as a crash does. Whether it was one is
    /// told by whether a server other than this one answers at its address.
    #[must_use]
    pub fn unannounced_restart(&self) -> Option<EngineLeave> {
        self.leave.unannounced_restart()
    }

    /// The status nvim announced it leaves with, `None` before an announced
    /// quit or when it named none.
    #[must_use]
    pub fn quit_code(&self) -> Option<i32> {
        self.leave.quit_code()
    }
}

fn first_arg(args: &Value) -> Option<&Value> {
    args.as_array().and_then(|args| args.first())
}

fn first_str(tuples: &[Value]) -> Option<String> {
    tuples
        .first()
        .and_then(first_arg)
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn batch(name: &str, args: Vec<Value>) -> Value {
        Value::Array(vec![Value::from(name), Value::Array(args)])
    }

    fn restart(addr: &str) -> EngineLeave {
        EngineLeave::Restarting {
            listen: addr.to_string(),
        }
    }

    fn connect(quit_announced: bool) -> EngineLeave {
        EngineLeave::Connecting {
            addr: "/s/other.sock".to_string(),
            quit_announced,
        }
    }

    #[test]
    fn an_empty_slot_reads_unannounced() {
        assert_eq!(LeaveSlot::default().leave(), EngineLeave::Unannounced);
    }

    /// `:restart` sends its event, then `VimLeavePre` announces a quit.
    #[test]
    fn restart_outranks_a_quit_announced_after_it() {
        let slot = LeaveSlot::default();
        slot.record(restart("/s/nvim.sock"));
        slot.record_quit(None, true);
        assert_eq!(slot.leave(), restart("/s/nvim.sock"));
    }

    /// The event alone is kept for a probe of its address, and any leave
    /// announced after it takes it away.
    #[test]
    fn a_restart_event_with_nothing_announced_is_kept_for_a_probe() {
        let slot = LeaveSlot::default();
        assert_eq!(slot.unannounced_restart(), None);
        slot.record(restart("/s/nvim.sock"));
        assert_eq!(slot.unannounced_restart(), Some(restart("/s/nvim.sock")));
        slot.record_quit(None, false);
        assert_eq!(slot.unannounced_restart(), None);
        let detached = LeaveSlot::default();
        detached.record(restart("/s/nvim.sock"));
        detached.record(EngineLeave::Detached);
        assert_eq!(detached.unannounced_restart(), None);
    }

    /// nvim sends the event ahead of the quit, which it refuses over
    /// unsaved text and goes on running.
    #[test]
    fn a_restart_whose_quit_never_came_stands_for_nothing() {
        let slot = LeaveSlot::default();
        slot.record(restart("/s/nvim.sock"));
        assert_eq!(slot.leave(), EngineLeave::Unannounced);
        slot.record(EngineLeave::Detached);
        assert_eq!(slot.leave(), EngineLeave::Detached);
    }

    #[test]
    fn a_plain_quit_after_a_refused_restart_reads_as_the_quit() {
        let slot = LeaveSlot::default();
        slot.record(restart("/s/nvim.sock"));
        slot.record_quit(Some(0), false);
        assert_eq!(slot.leave(), EngineLeave::Quit);
    }

    #[test]
    fn a_restart_after_a_refused_one_is_the_one_kept() {
        let slot = LeaveSlot::default();
        slot.record(restart("/s/first.sock"));
        slot.record(restart("/s/second.sock"));
        slot.record_quit(None, true);
        assert_eq!(slot.leave(), restart("/s/second.sock"));
    }

    /// `:connect` sends its event, then `error_exit 0`.
    #[test]
    fn connect_outranks_the_error_exit_sent_after_it() {
        let slot = LeaveSlot::default();
        slot.record(connect(false));
        slot.record(EngineLeave::Detached);
        assert_eq!(slot.leave(), connect(false));
    }

    #[test]
    fn a_quit_before_a_connect_is_carried_by_it() {
        let slot = LeaveSlot::default();
        slot.record(EngineLeave::Quit);
        slot.record(connect(false));
        assert_eq!(slot.leave(), connect(true));
    }

    #[test]
    fn a_quit_after_a_connect_is_carried_by_it() {
        let slot = LeaveSlot::default();
        slot.record(connect(false));
        slot.record(EngineLeave::Detached);
        slot.record(EngineLeave::Quit);
        assert_eq!(slot.leave(), connect(true));
    }

    #[test]
    fn a_quit_outranks_an_error_exit_zero() {
        for order in [
            [EngineLeave::Quit, EngineLeave::Detached],
            [EngineLeave::Detached, EngineLeave::Quit],
        ] {
            let slot = LeaveSlot::default();
            for leave in order {
                slot.record(leave);
            }
            assert_eq!(slot.leave(), EngineLeave::Quit);
        }
    }

    #[test]
    fn an_error_exit_zero_alone_reads_detached() {
        let slot = LeaveSlot::default();
        slot.record(EngineLeave::Detached);
        assert_eq!(slot.leave(), EngineLeave::Detached);
    }

    #[test]
    fn the_first_of_two_equal_ranks_is_kept() {
        let slot = LeaveSlot::default();
        let to = |addr: &str| EngineLeave::Connecting {
            addr: addr.to_string(),
            quit_announced: false,
        };
        slot.record(to("/s/first.sock"));
        slot.record(to("/s/second.sock"));
        assert_eq!(slot.leave(), to("/s/first.sock"));
    }

    #[test]
    fn scan_finds_restart_in_a_mixed_batch() {
        let params = [
            batch("grid_cursor_goto", vec![1.into(), 0.into(), 0.into()]),
            batch("restart", vec![Value::from("/s/nvim.sock")]),
            batch("flush", vec![]),
        ];
        assert_eq!(scan_lifecycle(&params), Some(restart("/s/nvim.sock")));
    }

    #[test]
    fn scan_reads_connect_with_its_address() {
        let params = [batch("connect", vec![Value::from("/s/other.sock")])];
        assert_eq!(scan_lifecycle(&params), Some(connect(false)));
    }

    #[test]
    fn scan_ranks_connect_over_an_error_exit_in_the_same_batch() {
        let params = [
            batch("connect", vec![Value::from("/s/other.sock")]),
            batch("error_exit", vec![0.into()]),
        ];
        assert_eq!(scan_lifecycle(&params), Some(connect(false)));
    }

    #[test]
    fn scan_reads_error_exit_zero_as_detached_and_any_other_code_as_nothing() {
        assert_eq!(
            scan_lifecycle(&[batch("error_exit", vec![0.into()])]),
            Some(EngineLeave::Detached)
        );
        assert_eq!(scan_lifecycle(&[batch("error_exit", vec![1.into()])]), None);
    }

    #[test]
    fn scan_ignores_an_event_with_no_address() {
        assert_eq!(scan_lifecycle(&[batch("restart", vec![1.into()])]), None);
        assert_eq!(scan_lifecycle(&[batch("connect", vec![])]), None);
    }

    #[test]
    fn scan_ignores_ordinary_batches() {
        let params = [
            batch("grid_cursor_goto", vec![1.into(), 0.into(), 0.into()]),
            batch("set_title", vec![Value::from("restart")]),
            batch("flush", vec![]),
        ];
        assert_eq!(scan_lifecycle(&params), None);
    }
}
