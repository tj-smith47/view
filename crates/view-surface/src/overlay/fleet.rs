//! The attention list, drawn in the agent panel in place of the
//! conversation: one row per agent session and the keys it answers.

use view_core::native::fleet::{keep_tail, row_spans};
use view_core::native::geometry::LIST_MARKER_COLS;
use view_core::native::text::text_width;
use view_core::native::views::AiPanelView;

use super::{plain_spans, Body, Line};

/// The keys the list answers, under its rows, in the order they are drawn.
/// The last is the way out, which [`legend`] always keeps.
pub(super) const LIST_KEYS: [&str; 4] = ["<CR> open", "x end", "j/k move", "q back"];

/// What separates two entries of a key legend.
const LEGEND_GAP: &str = "  ";

/// `entries` as one legend row of at most `room` cells: the last entry,
/// the way out, always, and before it as many of the others, first to
/// last, as fit whole. A dropped entry leaves no part of itself behind.
fn legend(entries: &[&str], room: u16) -> String {
    let Some((way_out, rest)) = entries.split_last() else {
        return String::new();
    };
    let gap = text_width(LEGEND_GAP);
    let mut used = text_width(way_out);
    let mut row = String::new();
    for entry in rest {
        let next = used.saturating_add(text_width(entry)).saturating_add(gap);
        if next > room {
            break;
        }
        used = next;
        row.push_str(entry);
        row.push_str(LEGEND_GAP);
    }
    row.push_str(way_out);
    row
}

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
