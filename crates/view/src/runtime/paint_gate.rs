//! Whether the loop paints on this pass.

use std::time::Instant;

use view_core::model::Model;
use view_core::msg::Msg;
use view_tui::terminal::Term;

/// Whether paint waits on this pass: the terminal is lent to another
/// program, whose screen it shows, a branch's replay has not finished
/// running in nvim, or a tile that draws pictures or frames is settling in
/// nvim and nvim's last frame is one drawn in passing.
pub(super) fn held(model: &Model) -> bool {
    view_tui::input::is_lent() || model.dvr.holds_paint() || model.holds_tile_paint()
}

/// Parks the pictures due while paint is `held`, builds the ones the model
/// owes, and logs a picture that failed.
pub(super) fn pictures(term: &mut Term, model: &mut Model, held: bool) {
    term.park_pictures(held, Instant::now());
    term.owe_built_pictures(model);
    if let Some(why) = term.take_picture_failure() {
        crate::vlog::log("picture", &why);
    }
}

/// Hands the terminal the answer it gave to its last backlog question, and
/// answers the message that tells the model the rate the terminal takes
/// live pictures at, when that differs from the rate the model holds.
pub(super) fn live_rate(
    term: &mut Term,
    input: super::TermInput<'_>,
    model: &Model,
) -> Option<Msg> {
    let now = Instant::now();
    if let Some(at) = status_answer(input, term.status_asked(now)) {
        term.status_answered(at);
    }
    let fps = term.live_fps(now);
    (fps != model.live_fps).then_some(Msg::LiveRate(fps))
}

/// When the terminal answered view's last status question, if it has since
/// the last call.
#[cfg(unix)]
fn status_answer(input: &mut view_tui::input::InputSource, asked: bool) -> Option<Instant> {
    input.expect_status_answer(asked);
    input.take_status_answer()
}

/// Off unix the terminal's answers are read on a thread of their own,
/// which no status question is sent for.
#[cfg(not(unix))]
fn status_answer(_input: &mut (), _asked: bool) -> Option<Instant> {
    None
}

#[cfg(test)]
mod tests {
    /// Each of the three reasons holds paint.
    #[test]
    fn every_reason_holds_paint() {
        let source = include_str!("paint_gate.rs");
        let (body, _) = source.split_once("#[cfg(test)]").unwrap_or_default();
        assert!(
            body.contains(
                "view_tui::input::is_lent() || model.dvr.holds_paint() || model.holds_tile_paint()"
            ),
            "the loop paints over the screen of the program the terminal is \
             lent to, over a branch's replay before nvim has run it, or over \
             a frame nvim drew while a tile settles"
        );
    }
}
