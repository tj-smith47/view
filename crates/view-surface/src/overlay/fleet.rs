//! The attention list, drawn in the agent panel in place of the
//! conversation: one row per agent session and the keys it answers.

use view_core::native::views::AiPanelView;

use super::{plain_spans, Body, Line};

/// The keys the list answers, under its rows.
const LIST_KEYS: &str = "<CR> open  j/k move  q back";

/// The list's body: its rows with the selected one marked, the keys under
/// them, and no caret.
pub(super) fn fleet_body(view: &AiPanelView) -> Body {
    // the plain layout draws no footer, and a row past the last agent is
    // one the selection never reaches
    let keys = Line::Text(plain_spans(LIST_KEYS.to_owned()));
    Body {
        title: view.title.clone(),
        header: Vec::new(),
        items: view
            .fleet
            .iter()
            .cloned()
            .map(Line::Text)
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
