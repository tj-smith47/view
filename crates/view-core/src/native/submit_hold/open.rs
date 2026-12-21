//! The hold behind a request that puts nvim's cursor in another window: an
//! open of a picked file or buffer, and an entry into a surface's window.

use super::{arm, Armed, SubmitHold};
use crate::model::{Focus, Model};
use crate::msg::Effect;
use crate::native::geometry::NativeSurface;
use crate::native::speculate::cmdline_backstop;

impl SubmitHold {
    /// Notes nvim's answer to the open carrying `generation`, which left
    /// the cursor in `lands_in`'s window, `None` for an ordinary one.
    pub(crate) fn note_open_answered(&mut self, generation: u64, lands_in: Option<NativeSurface>) {
        if let Some((Armed::Open { answered }, _)) = &mut self.held {
            if generation == self.generation {
                *answered = Some(lands_in);
            }
        }
    }

    /// Notes a request entering `surface`'s window, whose placement the
    /// keys typed behind it wait for (see [`hold_for_window`]).
    pub(crate) fn note_entering(&mut self, surface: NativeSurface) {
        self.entering = Some(surface);
    }

    /// Notes that nvim refused to open `surface`'s window, so the keys
    /// waiting for it go where focus stands now, `now_in` the surface whose
    /// window that is.
    pub(crate) fn note_entry_failed(
        &mut self,
        surface: NativeSurface,
        now_in: Option<NativeSurface>,
    ) {
        if self.entering == Some(surface) {
            self.entering = None;
        }
        if let Some((Armed::Open { answered }, _)) = &mut self.held {
            if *answered == Some(Some(surface)) {
                *answered = Some(now_in);
            }
        }
    }
}

/// Whether the hold an open armed ends with the message just applied: nvim
/// has answered the open, and view's focus agrees with the window the
/// answer says the cursor is in. nvim reports the cursor's new window on
/// the flush after its answer, and the keys are routed by where view last
/// read the cursor, so either can arrive last. An overlay holding the
/// keyboard takes the keys wherever the cursor is, and so does nvim's
/// message area (`in_messages`), where nvim reads the next key as a
/// prompt's answer.
#[must_use]
pub(crate) fn released_by_open(model: &Model, in_messages: fn(&Model) -> bool) -> bool {
    let Some((
        Armed::Open {
            answered: Some(lands_in),
        },
        _,
    )) = model.submit_hold.held
    else {
        return false;
    };
    match model.focus() {
        Focus::Pane(surface) => lands_in == Some(surface),
        Focus::Engine => lands_in.is_none() || in_messages(model),
        Focus::Native(_) => true,
    }
}

/// Holds the input that follows an open of a picked file or buffer until
/// nvim answers the open, on [`arm`]'s bound. Returns the generation the
/// open carries to nvim and the effect arming the bound.
pub(crate) fn hold_for_open(model: &mut Model) -> (u64, Vec<Effect>) {
    let effects = arm(
        model,
        Armed::Open { answered: None },
        cmdline_backstop(model),
    );
    (model.submit_hold.generation, effects)
}

/// Holds the input behind a request entering a surface's window until
/// view's focus is in that window, on [`arm`]'s bound. The window is view's
/// own, so a key nvim read there would reach a scratch buffer in place of
/// the surface. Where another hold stands the entry waits for it to end,
/// and the keys it releases are held again here.
pub(crate) fn hold_for_window(model: &mut Model) -> Vec<Effect> {
    if model.submit_hold.held.is_some() {
        return Vec::new();
    }
    let Some(surface) = model.submit_hold.entering.take() else {
        return Vec::new();
    };
    arm(
        model,
        Armed::Open {
            answered: Some(Some(surface)),
        },
        cmdline_backstop(model),
    )
}

impl SubmitHold {
    /// The number for a `ConfirmWindowLeave` about to go out, which nvim
    /// answers once everything sent ahead of it has run.
    pub(crate) fn next_leave(&mut self) -> u64 {
        self.leaves_sent = self.leaves_sent.saturating_add(1);
        self.leaves_sent
    }

    /// Keeps `effects`, keys an update sent behind a leave, to go out when
    /// the hold that leave arms ends.
    pub(crate) fn defer(&mut self, effects: Vec<Effect>) {
        self.deferred.extend(effects);
    }

    /// The keys kept behind a leave, once no hold stands, marking them as
    /// read in the window nvim moved to.
    pub(crate) fn take_deferred(&mut self) -> Vec<Effect> {
        if self.held.is_some() {
            return Vec::new();
        }
        if !self.deferred.is_empty() {
            self.leave_unflushed = true;
        }
        std::mem::take(&mut self.deferred)
    }

    /// Notes nvim's answer to the `ConfirmWindowLeave` numbered `seq`,
    /// which answers every one sent before it too.
    pub(crate) fn note_leave_answered(&mut self, seq: u64) {
        self.leaves_answered = self.leaves_answered.max(seq);
    }

    /// Notes that the `ConfirmWindowLeave` numbered `seq` goes out behind
    /// a leave that hands the keyboard off.
    pub(crate) fn note_hand_off(&mut self, seq: u64) {
        self.hand_off_leave = seq;
    }

    /// Whether nvim's answer numbered `seq` was read after the leave that
    /// last handed the keyboard off, and so says where that leave put the
    /// cursor.
    pub(crate) fn settles_hand_off(&self, seq: u64) -> bool {
        seq >= self.hand_off_leave
    }

    /// The number the newest `ConfirmWindowLeave` went out with.
    #[cfg(test)]
    pub(crate) fn newest_leave(&self) -> u64 {
        self.leaves_sent
    }
}

/// Holds the input behind a request that moves nvim's cursor to another
/// window, or closes the window it is in, until nvim answers the
/// `ConfirmWindowLeave` sent behind it, on [`arm`]'s bound. Where another
/// hold stands the leave waits for it to end (see [`hold_for_owed_leave`]).
pub(crate) fn hold_for_leave(model: &mut Model) -> Vec<Effect> {
    if model.submit_hold.held.is_some() {
        model.submit_hold.leaving = true;
        return Vec::new();
    }
    model.submit_hold.leave_owed = model.submit_hold.leaves_sent;
    arm(model, Armed::Leave, cmdline_backstop(model))
}

/// Holds again, behind a leave that went out while the hold just ended
/// stood, the keys that hold released, while nvim still owes its answer.
pub(crate) fn hold_for_owed_leave(model: &mut Model) -> Vec<Effect> {
    let hold = &mut model.submit_hold;
    if hold.held.is_some()
        || !std::mem::take(&mut hold.leaving)
        || hold.leaves_answered >= hold.leaves_sent
    {
        return Vec::new();
    }
    hold.leave_owed = hold.leaves_sent;
    arm(model, Armed::Leave, cmdline_backstop(model))
}
