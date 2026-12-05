//! The layers of a surface painted into the frame buffer in order.

use ratatui::buffer::Buffer;
use view_core::model::Model;
use view_core::theme::Theme;
use view_surface::{overlay::BorderSet, LayerKind, Surface};

use super::scratch::PaintScratch;
use super::{
    clip_to_frame, hints, image, paint_blank, paint_cmdline, paint_native_overlay, paint_popupmenu,
    paint_shell, paint_speculated, panes, pill, reset_damaged_rows, toast, Damage, OverlayShadow,
};

/// Paints every layer in `surface`, in order (z ascending), into `buf`,
/// clipping the engine grid to `damage`'s rows. Later layers overwrite the
/// cells of earlier ones within their own rect, which is the z-order
/// compositing contract.
///
/// `buf` is persistent across frames (it holds the last frame's content),
/// so a non-full `damage` repaints only its rows and leaves every other
/// cell as the previous frame painted it -- the compositor's half of the
/// terminal's own cell diff. A full `damage` repaints every cell, which is
/// what a fresh buffer needs.
///
/// `model` supplies the engine grid and highlight table backing the
/// [`LayerKind::EngineGrid`] layer: `Surface` describes where to paint and
/// what kind of content goes there, not the grid's (potentially large)
/// per-cell content itself, so painting reads that straight from `model`
/// rather than cloning it into every frame's `Surface`.
///
/// `view-surface`'s `render()` chose each layer's placement per the two
/// layout mechanisms nvim's full ext attach demands: the tabline reserves a
/// real row (`view_core::model::Model::chrome_rows`) so it is never in the
/// same rect as the `EngineGrid` layer, while cmdline/messages/popupmenu
/// are transient overlays that intentionally paint over grid content only
/// while their state is active, then vanish the frame it clears (their
/// `LayerKind` variant is simply absent from `surface.layers` that frame,
/// so the unconditional `EngineGrid` paint below is what restores the
/// resting text underneath).
pub fn composite_into(buf: &mut Buffer, model: &Model, surface: &Surface, damage: &Damage) {
    let mut scratch = PaintScratch::default();
    scratch.build_panes(model);
    composite_layers(buf, model, surface, damage, None, &mut scratch);
}

/// [`composite_into`], optionally spending overlay layouts a caller already
/// computed rather than laying the same layers out a second time.
///
/// `layouts` is only ever an optimisation: a layer it has no matching entry
/// for is laid out here, which is what keeps the equality guard's
/// from-scratch recomposite an independent answer.
pub(super) fn composite_layers(
    buf: &mut Buffer,
    model: &Model,
    surface: &Surface,
    damage: &Damage,
    layouts: Option<&OverlayShadow>,
    scratch: &mut PaintScratch,
) {
    let frame_area = buf.area;
    // Clear the rows this frame repaints before any layer paints, so each
    // layer writes over blank cells exactly as a full recomposite writes
    // over a fresh buffer. Without this, `buf` is persistent: a cell whose
    // new style leaves a field unset (grid text under a vanished overlay,
    // whose resolved style has no explicit fg) keeps the previous frame's
    // value, because `ratatui::buffer::Cell::set_style` *merges* rather than
    // replaces. Resetting the damaged rows makes the clipped path
    // byte-identical to the full path -- the property the equality test pins.
    reset_damaged_rows(buf, damage);
    // derived once per frame from the highlight table the screen is drawn
    // with: a lookup over already-decoded fields with no RPC behind it, so
    // re-deriving on every paint costs this struct copy alone
    let theme = Theme::from_hl(model.engine.painted_hl());
    let borders = BorderSet::for_caps(model.caps);
    for (index, layer) in surface.layers.iter().enumerate() {
        let area = clip_to_frame(layer.rect, frame_area);
        if area.width == 0 || area.height == 0 {
            continue;
        }
        // a layer with no damaged row under it draws what the buffer
        // already holds there, so it is skipped before it is laid out --
        // the grid painter clips itself, row by row, and is the one layer
        // whose rows are named by something other than this test
        if !matches!(layer.kind, LayerKind::EngineGrid) && !damage.covers_any(area) {
            continue;
        }
        // Past this gate a layer covers at least one damaged row, never
        // necessarily all of them, so every painter that can write more
        // than one row clips row by row on its own -- the cmdline and the
        // tabline are one row tall, which the gate above already names
        // exactly. A painter repainting its whole rect writes rows this
        // frame is not repainting, and a clipped layer above it never
        // paints back over them: a toast border left sitting in the
        // sidebar's top edge until something else damages that row.
        match &layer.kind {
            LayerKind::EngineGrid => {
                panes::paint_panes(model, &theme, borders, area, damage, scratch, buf);
            }
            LayerKind::Cmdline(state) => paint_cmdline(state, &theme, area, buf),
            LayerKind::Toast {
                lines,
                x_offset,
                left_corner,
                paused,
                ..
            } => {
                let skip = if *left_corner { *x_offset } else { 0 };
                toast::paint_toast(
                    lines,
                    toast::ToastFrame {
                        skip,
                        paused: *paused,
                    },
                    &theme,
                    borders,
                    area,
                    damage,
                    buf,
                );
            }
            LayerKind::Pill(view) => pill::paint_pill(view, &theme, area, buf),
            LayerKind::Popupmenu(state) => paint_popupmenu(state, &theme, area, damage, buf),
            LayerKind::Shell => paint_shell(
                &theme,
                model.look,
                model.statusline_rows(),
                borders,
                area,
                damage,
                buf,
            ),
            LayerKind::Speculated(cells) => {
                paint_speculated(cells, view_surface::grid_origin(model), damage, buf);
            }
            LayerKind::Gutter => paint_blank(area, ratatui::style::Style::default(), damage, buf),
            LayerKind::Image(i) => {
                image::paint(i.id, i, model.caps, theme.float_bg(), area, damage, buf);
            }
            LayerKind::Live(frame) => {
                let backdrop = theme.float_bg();
                image::paint(
                    frame.stream,
                    &frame.image,
                    model.caps,
                    backdrop,
                    area,
                    damage,
                    buf,
                );
            }
            LayerKind::Hints(marks) => hints::paint(marks, &theme, area, damage, buf),
            LayerKind::Palette(_) if model.palette_windowed_active() => {
                panes::frames::paint_windowed_palette(
                    layer,
                    &theme,
                    model.engine.painted_hl(),
                    borders,
                    area,
                    damage,
                    buf,
                );
            }
            LayerKind::Picker(_)
            | LayerKind::Tree(_)
            | LayerKind::Statusline(_)
            | LayerKind::Prompt(_)
            | LayerKind::Palette(_)
            | LayerKind::Stream(_)
            | LayerKind::Ai(_) => {
                let laid = layouts.and_then(|shadow| shadow.laid_for(index, layer));
                let hl = model.engine.painted_hl();
                paint_native_overlay(layer, laid, &theme, hl, area, damage, buf);
            }
            // LayerKind is #[non_exhaustive]: a future variant degrades to
            // painting nothing rather than failing to compile here
            _ => {}
        }
    }
}
