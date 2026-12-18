//! The attention list, drawn in the agent panel in place of the
//! conversation: one row per agent session and the keys it answers.

use view_core::native::fleet::{keep_tail, row_spans};
use view_core::native::geometry::LIST_MARKER_COLS;
use view_core::native::text::legend;
use view_core::native::views::AiPanelView;

use super::{plain_spans, Body, Line};

/// The keys the list answers, under its rows, in the order they are drawn.
/// The last is the way out, which [`legend`] always keeps.
pub(super) const LIST_KEYS: [&str; 4] = ["<CR> open", "x end", "j/k move", "q back"];

/// The list's body at `text_width` cells: its rows with the selected one
/// marked, the selected agent's file and line on a line of their own, the
/// keys under them, and no caret.
pub(super) fn fleet_body(view: &AiPanelView, text_width: u16) -> Body {
    let width = text_width.saturating_sub(LIST_MARKER_COLS);
    // the plain layout draws no footer, and a row past the last agent is
    // one the selection never reaches
    let place = view
        .fleet_selected
        .and_then(|at| view.fleet.get(at))
        .filter(|row| !row.place.is_empty())
        .map(|row| Line::Text(plain_spans(keep_tail(&row.place, width))));
    let keys = Line::Text(plain_spans(legend(&LIST_KEYS, width)));
    Body {
        title: view.title.clone(),
        header: Vec::new(),
        items: view
            .fleet
            .iter()
            .map(|row| Line::Text(row_spans(row, width)))
            .chain(place)
            .chain(std::iter::once(keys))
            .collect(),
        selected: view.fleet_selected,
        in_view: None,
        header_keep_tail: false,
        header_first: false,
        rule: false,
        footer: Vec::new(),
    }
}
