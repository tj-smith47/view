//! The layers that carry a decoded picture: the viewer's, the picker's
//! preview pane's, the tree's preview of its selection, and the media
//! and browser tiles' frames. Each is a
//! [`LayerKind::Image`], so every place a picture stands is drawn by the
//! one image painter. A picture replaced frame after frame is a
//! [`LayerKind::Live`], drawn by the same painter.

use std::sync::Arc;

use view_core::model::{LiveFrame, Model, OverlayKind};
use view_core::native::geometry::{interior_text_width, NativeSurface};
use view_core::native::tree::TreeState;
use view_core::native::views::PaletteView;

use crate::overlay::{interior_origin, picker_preview_columns};
use crate::{Layer, LayerKind, Rect};

/// The picture `kind` shows inside `frame`, fitted and centred in the room
/// it has there, or `None` for an overlay with no decoded picture to show.
/// The media tile's frame stands under its status line, and the browser
/// tile's fills its box, the address standing on the bottom edge.
pub(crate) fn picture_layer(model: &Model, kind: &OverlayKind, frame: &Layer) -> Option<Layer> {
    let (image, area) = match kind {
        OverlayKind::Image(state) => (Arc::clone(state.image()?), inside_border(frame.rect)),
        OverlayKind::Picker(state) => (
            Arc::clone(state.preview_image()?),
            picker_preview_area(frame.frame_rect())?,
        ),
        OverlayKind::Media(state) => {
            return live_layer(
                model,
                state.frame()?,
                below_status(inside_border(frame.rect)),
            );
        }
        OverlayKind::Browser(state) => {
            return live_layer(model, state.frame()?, inside_border(frame.rect));
        }
        _ => return None,
    };
    let fitted = fit_picture(&image, area);
    (fitted.width > 0).then(|| Layer::new(fitted, LayerKind::Image(image), model.caps))
}

/// The browser tile's link hints over its page, inside `frame`'s border,
/// or `None` when no label stands.
pub(crate) fn hints_layer(model: &Model, kind: &OverlayKind, frame: &Layer) -> Option<Layer> {
    let OverlayKind::Browser(state) = kind else {
        return None;
    };
    let marks = state.shown_hints();
    (!marks.is_empty()).then(|| {
        Layer::new(
            inside_border(frame.rect),
            LayerKind::Hints(marks),
            model.caps,
        )
    })
}

/// `frame` fitted and centred in `area`, or `None` when `area` has no room
/// for a cell of it.
#[must_use]
pub fn live_layer(model: &Model, frame: &LiveFrame, area: Rect) -> Option<Layer> {
    let fitted = fit_live(&frame.image, area, model.caps.picture_cell_px());
    (fitted.width > 0 && fitted.height > 0)
        .then(|| Layer::new(fitted, LayerKind::Live(frame.clone()), model.caps))
}

/// The tree's preview of its selection, beside the tree on the side with
/// more room and never over it: `frame` is the floating tree's own layer,
/// and a windowed tree is read off its pane.
pub(crate) fn tree_hover_layer(
    model: &Model,
    tree: &TreeState,
    frame: Option<&Layer>,
) -> Option<Layer> {
    let image = Arc::clone(tree.hover()?);
    let beside = match frame {
        Some(frame) => frame.rect,
        None => tree_pane(model)?,
    };
    let area = hover_area(model, beside)?;
    let mut fitted = fit_picture(&image, area);
    // against the tree's edge, so the eye stays where the selection is
    fitted.col = if area.col >= beside.col {
        area.col
    } else {
        area.col + area.width - fitted.width
    };
    (fitted.width > 0).then(|| Layer::new(fitted, LayerKind::Image(image), model.caps))
}

/// The cells a tree hover may take beside `tree`: the configured share of
/// the screen, one column clear of the tree, cut to the screen.
fn hover_area(model: &Model, tree: Rect) -> Option<Rect> {
    let pct = model.open.tree_hover_size;
    let share = |side: u16| u16::try_from(u32::from(side) * u32::from(pct) / 100).unwrap_or(side);
    let right = tree.col.saturating_add(tree.width).saturating_add(1);
    let room_right = model.term_width.saturating_sub(right);
    let room_left = tree.col.saturating_sub(1);
    let width = share(model.term_width).min(room_right.max(room_left));
    let col = if room_right >= room_left {
        right
    } else {
        room_left - width
    };
    let height = share(model.term_height).min(tree.height.max(1));
    let row = tree.row + (tree.height - height.min(tree.height)) / 2;
    (width > 0 && height > 0).then(|| Rect::new(row, col, width, height))
}

/// The box a windowed tree's frame is drawn on, on the screen, the way a
/// floating tree is measured by its frame layer.
fn tree_pane(model: &Model) -> Option<Rect> {
    let registry = model.engine.painted_grids();
    let win = registry.native_window(NativeSurface::Tree)?;
    let (top, left, width, height) = registry.window_filled(win)?;
    let (row, col) = crate::grid_origin(model);
    Some(Rect::new(row + top, col + left, width, height))
}

/// `rect` without its first row, where the media tile's status line stands.
fn below_status(rect: Rect) -> Rect {
    Rect::new(
        rect.row.saturating_add(1),
        rect.col,
        rect.width,
        rect.height.saturating_sub(1),
    )
}

fn inside_border(rect: Rect) -> Rect {
    Rect::new(
        rect.row.saturating_add(1),
        rect.col.saturating_add(1),
        rect.width.saturating_sub(2),
        rect.height.saturating_sub(2),
    )
}

/// The cells a framed picker's preview pane covers, or `None` when the
/// frame is too narrow to hold one.
fn picker_preview_area(rect: Rect) -> Option<Rect> {
    if rect.width < 2 || rect.height < 2 {
        return None;
    }
    let (top, left) = interior_origin(rect.width, rect.height);
    let (offset, width) = picker_preview_columns(interior_text_width(rect.width))?;
    Some(Rect::new(
        rect.row + top,
        rect.col + left + offset,
        width,
        rect.height - 2,
    ))
}

/// `image` scaled into `area` with its aspect kept, centred on both axes.
#[must_use]
pub fn fit_picture(image: &view_core::model::DecodedImage, area: Rect) -> Rect {
    let (width, height) = view_core::native::image_view::fit_cells(
        image.width,
        image.height,
        area.width,
        area.height,
    );
    Rect::new(
        area.row + (area.height - height) / 2,
        area.col + (area.width - width) / 2,
        width,
        height,
    )
}

/// A live frame's `image` in `area`, centred, one cell showing `cell`
/// pixels, each side rounded up: a frame drawn at its area's pixels takes
/// the whole area, and the terminal shows it at the size it was drawn.
#[must_use]
pub fn fit_live(image: &view_core::model::DecodedImage, area: Rect, cell: (u32, u32)) -> Rect {
    let (width, height) = view_core::native::image_view::fit_cells_covering(
        image.width,
        image.height,
        area.width,
        area.height,
        cell,
    );
    Rect::new(
        area.row + (area.height - height) / 2,
        area.col + (area.width - width) / 2,
        width,
        height,
    )
}

/// The picture viewer's frame: its title, and the reason in place of the
/// picture when it could not be decoded.
#[must_use]
pub fn picture_frame(view: &view_core::native::image_view::ImageView) -> PaletteView {
    let rows = view
        .error
        .iter()
        .map(|error| view_core::native::views::PaletteRow::new(error.clone()))
        .collect();
    PaletteView::new(view.title.clone()).with_rows(rows)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use view_core::model::{DecodedImage, TermCaps};

    use super::*;

    fn frame(width: u32, height: u32) -> LiveFrame {
        let image = DecodedImage {
            id: 9,
            width,
            height,
            rgba: Arc::new(vec![0; (width * height * 4) as usize]),
        };
        LiveFrame::new(9, 1, Arc::new(image))
    }

    /// While labels stand over the floating browser's page they are a layer
    /// of their own above its picture, inside the border the picture sits
    /// in, and they go with hint mode.
    #[test]
    fn hint_labels_stand_above_the_browser_page_inside_its_border() {
        use view_core::msg::{BrowserCall, Effect, Key, Msg};
        use view_core::native::browser_view::PageRect;
        use view_core::update::update;

        let mut model = Model::with_term_size(80, 24);
        let call = |effects: Vec<Effect>| {
            effects.into_iter().find_map(|effect| match effect {
                Effect::Browser(call) => Some(call),
                _ => None,
            })
        };
        let key = |notation: &str| {
            Msg::Key(Key {
                notation: notation.to_owned(),
            })
        };
        let opened = update(
            &mut model,
            Msg::FeatureInvoke {
                generation: None,
                feature: "browser".to_owned(),
                verb: "open docs.rs".to_owned(),
            },
        );
        let Some(BrowserCall::Start { generation, .. }) = call(opened) else {
            panic!("no browser started");
        };
        let _ = update(
            &mut model,
            Msg::BrowserFrame {
                generation,
                frame: frame(8, 8),
            },
        );
        let Some(BrowserCall::Hints { request, .. }) = call(update(&mut model, key("f"))) else {
            panic!("f asked for no hints");
        };
        let _ = update(
            &mut model,
            Msg::BrowserHints {
                generation,
                request,
                hints: Some(vec![view_core::native::browser_view::HintTarget::new(
                    0,
                    PageRect::new(0, 0, 2, 2),
                )]),
            },
        );
        let surface = crate::render(&model);
        let at = |pick: fn(&LayerKind) -> bool| surface.layers.iter().position(|l| pick(&l.kind));
        let live = at(|kind| matches!(kind, LayerKind::Live(_))).unwrap();
        let hints = at(|kind| matches!(kind, LayerKind::Hints(_))).unwrap();
        assert!(hints > live, "the labels are under the page");
        let framed = surface.layers[live - 1].rect;
        assert_eq!(surface.layers[hints].rect, inside_border(framed));
        let _ = update(&mut model, key("<Esc>"));
        let surface = crate::render(&model);
        assert!(!surface
            .layers
            .iter()
            .any(|l| matches!(l.kind, LayerKind::Hints(_))));
    }

    /// A live frame drawn at its area's pixels takes the whole area, on a
    /// terminal whose cell is not twice as tall as it is wide, in half
    /// blocks, and where no cell size is reported.
    #[test]
    fn a_live_frame_drawn_at_its_area_takes_the_whole_area() {
        let area = Rect::new(3, 4, 78, 21);
        let mut model = Model::with_term_size(100, 40);
        for (caps, cell) in [
            (
                TermCaps::default()
                    .with_kitty_graphics(true)
                    .with_cell_px(Some((9, 19))),
                (9, 19),
            ),
            (TermCaps::default().with_kitty_graphics(true), (10, 20)),
            (TermCaps::default(), (1, 2)),
        ] {
            model.caps = caps;
            let live = frame(78 * cell.0, 21 * cell.1);
            let layer = live_layer(&model, &live, area).unwrap();
            assert_eq!(layer.rect, area, "{cell:?}");
        }
    }
}
