//! The hold behind a request that puts nvim's cursor in another window: an
//! open of a picked file or buffer, and an entry into a surface's window.

use super::{arm, Armed, SubmitHold};
use crate::model::{Focus, Model};
use crate::msg::Effect;
use crate::native::geometry::NativeSurface;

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
    let effects = arm(model, Armed::Open { answered: None });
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
    )
}
