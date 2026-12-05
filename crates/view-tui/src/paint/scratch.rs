//! Per-frame scratch state a plain frame's paint reuses across frames: the
//! pane list, the highlight-style memo, and grid 1's own damage.

use ratatui::style::Style;
use view_core::grid::registry::Pane;
use view_core::model::Model;
use view_core::native::geometry::NativeSurface;
use view_core::theme::Theme;

use super::{style_for, Damage, HlTable};

/// The buffers one composite reuses from the frame before it, so a plain
/// frame's paint allocates nothing once they have grown to the session's
/// shape.
#[derive(Debug, Default)]
pub(super) struct PaintScratch {
    /// The engine's panes in z order, built once per frame and read by both
    /// the damage pass and the compositor.
    pub(super) panes: Vec<Pane>,
    /// The tile name of each native surface among [`Self::panes`], built with
    /// them so the damage pass and the frame edges share one read per frame.
    pub(super) names: Vec<TileName>,
    /// Whether [`Self::panes`] was built for the frame being composed.
    pub(super) panes_fresh: bool,
    pub(super) styles: StyleCache,
    /// The global grid's own damage, with the rows a window covers taken
    /// out.
    pub(super) global: Damage,
}

impl PaintScratch {
    pub(super) fn build_panes(&mut self, model: &Model) {
        model
            .engine
            .painted_grids()
            .panes_in_z_order_into(&mut self.panes);
        // each slot's buffer is written in place, so a frame whose names
        // fit the buffers the last one grew allocates nothing for them. An
        // open media or browser tile's edge text is built from its spans,
        // a few short strings per frame for that one tile, which a frame
        // with neither tile open never builds
        let mut count = 0;
        for surface in self
            .panes
            .iter()
            .filter_map(|pane| pane.kind.native_surface())
        {
            if count == self.names.len() {
                self.names.push(TileName {
                    surface,
                    name: String::new(),
                    edge: String::new(),
                });
            }
            if let Some(slot) = self.names.get_mut(count) {
                slot.surface = surface;
                slot.name.clear();
                super::panes::frames::write_native_name(model, surface, &mut slot.name);
                slot.edge.clear();
                super::panes::frames::write_native_edge(model, surface, &mut slot.edge);
            }
            count += 1;
        }
        self.names.truncate(count);
        self.panes_fresh = true;
    }
}

/// The name a native surface's tile edge carries, and the status its
/// bottom edge carries beside its window's own segments.
#[derive(Debug)]
pub(super) struct TileName {
    pub(super) surface: NativeSurface,
    pub(super) name: String,
    pub(super) edge: String,
}

impl Clone for TileName {
    fn clone(&self) -> Self {
        Self {
            surface: self.surface,
            name: self.name.clone(),
            edge: self.edge.clone(),
        }
    }

    // `Vec::clone_from` copies element by element through this, so the
    // name's buffer is reused where the derive would allocate a new one
    fn clone_from(&mut self, source: &Self) {
        self.surface = source.surface;
        self.name.clone_from(&source.name);
        self.edge.clone_from(&source.edge);
    }
}

/// Highest `hl_id` the per-frame dense style cache will hold. nvim
/// allocates highlight ids as small dense integers, so real frames sit
/// far below this; an id past the cap (or a pathological huge id) simply
/// resolves uncached rather than growing an unbounded table.
const STYLE_CACHE_CAP: usize = 4096;

/// A per-frame memo of `hl_id -> ratatui::Style`, indexed directly by id.
/// `Theme::style_for` costs a `HashMap` probe per call, and a full-grid
/// composite makes one call per cell (4800 on a 120x40 frame) out of only
/// a handful of distinct ids; resolving each id once per frame removes
/// the probe from the per-cell path entirely. Emptied at the start of
/// every pane, so there is no invalidation to get wrong when the highlight
/// table or theme changes between frames or between one pane's theme and
/// the next; the table's capacity is what carries over.
#[derive(Debug, Default)]
pub(super) struct StyleCache {
    pub(super) dense: Vec<Option<Style>>,
}

impl StyleCache {
    pub(super) fn reset(&mut self) {
        self.dense.clear();
    }

    pub(super) fn get(&mut self, theme: &Theme, hl: &HlTable, hl_id: u64) -> Style {
        let Ok(index) = usize::try_from(hl_id) else {
            return style_for(theme, hl_id, hl);
        };
        if index >= STYLE_CACHE_CAP {
            return style_for(theme, hl_id, hl);
        }
        if self.dense.len() <= index {
            self.dense.resize(index + 1, None);
        }
        if let Some(style) = self.dense[index] {
            return style;
        }
        let style = style_for(theme, hl_id, hl);
        self.dense[index] = Some(style);
        style
    }
}
