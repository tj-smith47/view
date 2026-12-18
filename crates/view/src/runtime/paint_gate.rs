//! Whether the loop paints on this pass.

use std::time::Instant;

use view_core::model::Model;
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
