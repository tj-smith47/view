//! Committed screen dumps of every native overlay at every terminal tier.
//!
//! A native overlay's frame is the part of `view` a user sees before they
//! see anything else, and it degrades in exactly one step: rounded
//! box-drawing wherever the terminal draws box-drawing glyphs, ASCII where
//! it does not. Each dump names both facts about the terminal it depicts --
//! its tier and whether its box-glyph probe came back -- because only the
//! second decides the frame; the tier legs are here so a charset that
//! started tracking color depth again parts two dumps that must not part.
//! The `full` and `standard` dumps are byte-identical by design -- a diff
//! that parts them is the regression this file exists to catch -- and
//! `a_terminals_tier_never_reaches_its_frame` holds the two crossings to
//! the same committed pictures without a fourth set of files. Unit
//! assertions on individual rows cannot say whether the whole picture is
//! right; a committed dump can, and reviewing a diff of one is how a change
//! to framing gets noticed instead of silently shipping.
//!
//! Rendered through `view_oracle::raster::screen_text`, the same pure
//! `Surface` -> text path the differential oracle compares against a
//! reference nvim, so a golden here and an oracle divergence there describe
//! the same rendering rather than two parallel ones.
//!
//! Regenerate with `VIEW_UPDATE_GOLDENS=1 cargo test -p view-oracle
//! --test native_overlay_goldens`, which writes every golden a test checks
//! and then fails that test once, naming the files it wrote. Read every
//! regenerated file before committing it: a golden accepted without being
//! read pins a bug.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use view_core::grid::Grid;
use view_core::model::{TermCaps, Tier};
use view_core::native::statusline::{SegmentUpdate, StatuslineState};
use view_core::native::views::{
    AiPanelView, PaletteRow, PaletteView, PickerView, PromptView, Span, StatuslineView, TreeRow,
    TreeView,
};
use view_surface::{Layer, LayerKind, Rect, Surface};

/// The env var that rewrites a golden instead of asserting against it.
const UPDATE: &str = "VIEW_UPDATE_GOLDENS";

/// Where the overlay is placed on the canvas. Non-zero on both axes so a
/// dump pins that the rows land at the layer's own rect rather than at the
/// canvas origin.
const AT_ROW: u16 = 1;
const AT_COL: u16 = 2;

/// A fixture terminal whose box-glyph probe came back saying it accounts
/// for `╭` as one cell, and one whose did not. Named rather than spelled
/// `true`/`false` at a call site, because the bit is what every dump in
/// this file actually varies over.
const DRAWS_BOX_GLYPHS: bool = true;
const NO_BOX_GLYPHS: bool = false;

/// Renders one framed overlay to a screen dump, at the layer's own rect
/// `(AT_ROW, AT_COL)` plus `width`/`height`: every overlay but the toast
/// corner family (which needs a rect per corner -- see [`dump_at`]) calls
/// this.
///
/// The surface is the overlay alone, with no engine grid under it: the
/// canvas is the union of the layer rects, so what a golden shows is
/// exactly the overlay plus the blank rows and columns its offset leaves
/// around it. Buffer text under an overlay is nvim's, covered by the
/// oracle's own differential legs, and putting it here would make every
/// golden churn on fixture changes that say nothing about framing.
fn dump(tier: Tier, unicode_boxes: bool, width: u16, height: u16, kind: LayerKind) -> String {
    dump_at(
        tier,
        unicode_boxes,
        Rect::new(AT_ROW, AT_COL, width, height),
        kind,
    )
}

/// [`dump`], taking the layer's rect directly with no derivation from
/// `(AT_ROW, AT_COL)` and a size: what the toast corner family needs, since
/// its whole subject is that the box's rect differs by corner.
fn dump_at(tier: Tier, unicode_boxes: bool, rect: Rect, kind: LayerKind) -> String {
    let probed = match tier {
        Tier::Full => TermCaps::from_probe(true, true, true),
        Tier::Standard => TermCaps::from_probe(false, true, false),
        _ => TermCaps::from_probe(false, false, false),
    };
    assert_eq!(probed.tier, tier, "fixture must land on the tier it names");
    let caps = probed.with_unicode_boxes(unicode_boxes);
    let layer = Layer::new(rect, kind, caps);
    view_oracle::raster::screen_text(&Surface::from_layers(vec![layer]), &Grid::new(), caps)
}

fn golden_path(name: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push("tests");
    path.push("goldens");
    path.push(format!("{name}.txt"));
    path
}

/// The goldens one test checks. Each check asserts `actual` against the
/// committed golden `name`; under [`UPDATE`] it writes the golden instead,
/// and the guard fails the test once when it goes out of scope, naming
/// every file the test wrote. A run that rewrote goldens and passed would
/// let an exported variable turn every golden check into a write.
///
/// A missing golden fails rather than being written silently: an
/// unattended first run would otherwise commit whatever the code did on
/// that day as the definition of correct.
#[derive(Default)]
struct Goldens {
    written: std::cell::RefCell<Vec<PathBuf>>,
}

impl Goldens {
    fn check(&self, name: &str, actual: &str) {
        let path = golden_path(name);
        if std::env::var_os(UPDATE).is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("{actual}\n")).unwrap();
            self.written.borrow_mut().push(path);
            return;
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!(
                "golden {} is missing ({err}); regenerate with {UPDATE}=1 and read it before committing",
                path.display()
            )
        });
        assert_eq!(
            actual,
            expected.trim_end_matches('\n'),
            "golden {} diverged",
            path.display()
        );
    }
}

impl Drop for Goldens {
    fn drop(&mut self) {
        let written = self.written.get_mut();
        if written.is_empty() || std::thread::panicking() {
            return;
        }
        let names = written
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        panic!(
            "{UPDATE} is set, so {} golden(s) were written: {names}; read them, then run again \
             without {UPDATE}",
            written.len()
        );
    }
}

fn picker() -> LayerKind {
    LayerKind::Picker(
        PickerView::new("Files")
            .with_query("mai")
            .with_rows(vec![
                "src/main.rs".to_string(),
                "src/model.rs".to_string(),
                "src/domain.rs".to_string(),
            ])
            .with_selected(1),
    )
}

fn tree() -> LayerKind {
    LayerKind::Tree(
        TreeView::new("Explorer")
            .with_rows(vec![
                TreeRow::dir(0, "crates", true),
                TreeRow::dir(1, "view-core", false),
                TreeRow::dir(1, "view-tui", true),
                TreeRow::leaf(2, "paint.rs"),
                TreeRow::leaf(0, "Cargo.toml"),
            ])
            .with_selected(3),
    )
}

fn statusline() -> LayerKind {
    LayerKind::Statusline(StatuslineView::new(
        "NORMAL",
        "crates/view-tui/src/paint.rs",
        "12:4",
    ))
}

/// The width the `nvim`-mode bar is dumped at: wide enough for every
/// segment a session has at once, since the composer drops whole segments
/// to fit and a narrower dump would show the truncation.
const NVIM_BAR_WIDTH: u16 = 72;

/// The bar under `panes = "nvim"`, composed by [`StatuslineState`] itself
/// where [`statusline`] is written out span by span: what this dump
/// pins is the segments a real session gives the composer and the order and
/// widths it lays them out in, the filetype behind the file name included.
fn nvim_statusline() -> LayerKind {
    let mut state = StatuslineState::default();
    state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
    state.apply(SegmentUpdate::Buffer {
        name: "paint.rs".to_string(),
        modified: true,
        filetype: "rust".to_string(),
    });
    state.apply(SegmentUpdate::GitBranch("dev/p6-polish".to_string()));
    state.apply(SegmentUpdate::Diagnostics {
        errors: 2,
        warnings: 1,
    });
    state.apply(SegmentUpdate::Ruler("12:4".to_string()));
    LayerKind::Statusline(state.view(NVIM_BAR_WIDTH))
}

/// The pill spans the whole terminal row, so its dump is as wide as the
/// bar's and for the same reason: the two edges and the names between them
/// need room to land where a real session puts them.
const PILL_WIDTH: u16 = 72;

/// Opens `names` as tabpages through the same `update()` path a session
/// takes, because `TablineState` is non-exhaustive and cannot be built with
/// struct-literal syntax from outside `view-core`.
fn open_tabs(model: &mut view_core::model::Model, current: u64, names: &[&str]) {
    let _ = view_core::update::update(
        model,
        view_core::msg::Msg::Redraw(vec![view_core::events::UiEvent::TablineUpdate {
            current: view_core::events::TabHandle(current),
            tabs: names
                .iter()
                .enumerate()
                .map(|(index, name)| view_core::events::TabEntry {
                    tab: view_core::events::TabHandle(index as u64 + 1),
                    name: (*name).to_string(),
                })
                .collect(),
        }]),
    );
}

/// A pill on a remote session with three tabpages open and an agent
/// running: the destination at the left edge, the names centred with the
/// current one lit, and the agent's word at the right.
///
/// `boxes` is the tier's own box-glyph reading, which picks the ends when
/// `pill_caps` is left to derive them.
fn pill_tabs(boxes: bool, pill_caps: Option<view_core::native::pill::PillCaps>) -> LayerKind {
    let mut model = view_core::model::Model::with_term_size(PILL_WIDTH, 24)
        .with_remote(Some("deploy@prod-box".to_string()))
        .with_pill_caps(pill_caps);
    model.caps = model.caps.with_unicode_boxes(boxes);
    model.ai_trusted = true;
    model.ai_panel_mut().session_id = Some("s-1".to_string());
    model.ai_panel_mut().turn_in_flight = true;
    open_tabs(&mut model, 2, &["work", "docs", "notes"]);
    LayerKind::Pill(view_core::native::pill::PillView::from_model(&model))
}

/// The same row on a local session naming buffers instead, one of them
/// unsaved, while the agent waits on a permission.
fn pill_buffers(boxes: bool) -> LayerKind {
    let mut model = view_core::model::Model::with_term_size(PILL_WIDTH, 24)
        .with_tabline_shows(view_core::native::pill::TablineShows::Buffers);
    model.caps = model.caps.with_unicode_boxes(boxes);
    model.ai_panel_mut().pending_permission =
        Some(view_core::native::ai_panel::PermissionPrompt::new(
            1,
            "call-1",
            Some("run tests?".to_string()),
            None,
            Vec::new(),
        ));
    open_tabs(&mut model, 1, &["work"]);
    model.buffers = ["main.rs", "model.rs", "paint.rs"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            view_core::model::BufferEntry::new(
                index as u64 + 1,
                name.to_string(),
                name == "model.rs",
                index == 0,
            )
        })
        .collect();
    LayerKind::Pill(view_core::native::pill::PillView::from_model(&model))
}

#[test]
fn full_pill_tabs() {
    let goldens = Goldens::default();
    goldens.check(
        "full-pill-tabs",
        &dump(
            Tier::Full,
            DRAWS_BOX_GLYPHS,
            PILL_WIDTH,
            1,
            pill_tabs(DRAWS_BOX_GLYPHS, None),
        ),
    );
}

/// The full tier with `pill_caps = "flat"`: every pill keeps the columns
/// the round ends took, each end a blank in the pill's own colour.
#[test]
fn full_pill_flat_caps() {
    let goldens = Goldens::default();
    goldens.check(
        "full-pill-flat-caps",
        &dump(
            Tier::Full,
            DRAWS_BOX_GLYPHS,
            PILL_WIDTH,
            1,
            pill_tabs(
                DRAWS_BOX_GLYPHS,
                Some(view_core::native::pill::PillCaps::Flat),
            ),
        ),
    );
}

#[test]
fn standard_pill_tabs() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-pill-tabs",
        &dump(
            Tier::Standard,
            DRAWS_BOX_GLYPHS,
            PILL_WIDTH,
            1,
            pill_tabs(DRAWS_BOX_GLYPHS, None),
        ),
    );
}

#[test]
fn basic_pill_tabs() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-pill-tabs",
        &dump(
            Tier::Basic,
            NO_BOX_GLYPHS,
            PILL_WIDTH,
            1,
            pill_tabs(NO_BOX_GLYPHS, None),
        ),
    );
}

#[test]
fn full_pill_buffers() {
    let goldens = Goldens::default();
    goldens.check(
        "full-pill-buffers",
        &dump(
            Tier::Full,
            DRAWS_BOX_GLYPHS,
            PILL_WIDTH,
            1,
            pill_buffers(DRAWS_BOX_GLYPHS),
        ),
    );
}

#[test]
fn standard_pill_buffers() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-pill-buffers",
        &dump(
            Tier::Standard,
            DRAWS_BOX_GLYPHS,
            PILL_WIDTH,
            1,
            pill_buffers(DRAWS_BOX_GLYPHS),
        ),
    );
}

#[test]
fn basic_pill_buffers() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-pill-buffers",
        &dump(
            Tier::Basic,
            NO_BOX_GLYPHS,
            PILL_WIDTH,
            1,
            pill_buffers(NO_BOX_GLYPHS),
        ),
    );
}

#[test]
fn full_nvim_statusline_bar() {
    let goldens = Goldens::default();
    goldens.check(
        "full-nvim-statusline-bar",
        &dump(
            Tier::Full,
            DRAWS_BOX_GLYPHS,
            NVIM_BAR_WIDTH,
            1,
            nvim_statusline(),
        ),
    );
}

#[test]
fn standard_nvim_statusline_bar() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-nvim-statusline-bar",
        &dump(
            Tier::Standard,
            DRAWS_BOX_GLYPHS,
            NVIM_BAR_WIDTH,
            1,
            nvim_statusline(),
        ),
    );
}

#[test]
fn basic_nvim_statusline_bar() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-nvim-statusline-bar",
        &dump(
            Tier::Basic,
            NO_BOX_GLYPHS,
            NVIM_BAR_WIDTH,
            1,
            nvim_statusline(),
        ),
    );
}

fn prompt() -> LayerKind {
    LayerKind::Prompt(
        PromptView::new("Confirm", "Overwrite paint.rs?")
            .with_input("y")
            .with_choices(vec!["Yes".to_string(), "No".to_string()])
            .with_selected(0),
    )
}

fn palette() -> LayerKind {
    LayerKind::Palette(
        PaletteView::new("Commands")
            .with_query("fi")
            .with_rows(vec![
                PaletteRow::new("Find File").with_binding("<C-p>"),
                PaletteRow::new("Find in Files").with_binding("<C-S-f>"),
                PaletteRow::new("Filter Buffers"),
            ])
            .with_selected(1),
    )
}

/// Empty: no session has ever streamed a chunk into this build's transcript,
/// since a real transcript row needs a live agent to produce one.
fn ai_panel() -> LayerKind {
    LayerKind::Ai(AiPanelView::new("AI Agent"))
}

/// A crashed session's panel-local banner, distinct from the empty panel
/// [`ai_panel`] dumps: the falsifiable check for "never stalls paint" is a
/// latency claim (`native_overlay_goldens` cannot measure that), but the
/// banner reaching the painted frame at every tier is a framing claim this
/// file's whole point is to pin.
fn crashed_ai_panel() -> LayerKind {
    LayerKind::Ai(
        AiPanelView::new("AI Agent").with_local_error(vec![vec![Span::plain(
            "Error: the agent exited (signal: 9)".to_string(),
        )]]),
    )
}

/// A picker is the widest and tallest of the five, so it is the one whose
/// scroll window and title inset a dump has room to show.
#[test]
fn full_picker() {
    let goldens = Goldens::default();
    goldens.check(
        "full-picker",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 34, 8, picker()),
    );
}

#[test]
fn standard_picker() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-picker",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 34, 8, picker()),
    );
}

#[test]
fn basic_picker() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-picker",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 34, 8, picker()),
    );
}

#[test]
fn full_tree() {
    let goldens = Goldens::default();
    goldens.check(
        "full-tree",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 30, 7, tree()),
    );
}

#[test]
fn standard_tree() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-tree",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 30, 7, tree()),
    );
}

#[test]
fn basic_tree() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-tree",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 30, 7, tree()),
    );
}

#[test]
fn full_statusline() {
    let goldens = Goldens::default();
    goldens.check(
        "full-statusline",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 46, 3, statusline()),
    );
}

#[test]
fn standard_statusline() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-statusline",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 46, 3, statusline()),
    );
}

#[test]
fn basic_statusline() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-statusline",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 46, 3, statusline()),
    );
}

/// The height the statusline actually ships at: `render()` sizes its layer
/// from `Model::statusline_rows()`, which is one row or none, so the box
/// the trio above dumps is a shape a user never sees. A rect with no room
/// for distinct edge cells lays out as content edge to edge -- the bar --
/// and that degrade is the thing worth a committed picture, since it is
/// the only overlay in the product that always takes it. The framed trio
/// stays: it is what pins the frame's own tier degradation for a rect that
/// does have room, which no other statusline dump would show.
///
/// All three tiers are dumped even though a bar has no border glyph to
/// degrade, and the three files are byte-identical on purpose: that
/// sameness is the claim -- the row a user actually gets must not start
/// varying with the terminal's capability tier.
#[test]
fn full_statusline_bar() {
    let goldens = Goldens::default();
    goldens.check(
        "full-statusline-bar",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 46, 1, statusline()),
    );
}

#[test]
fn standard_statusline_bar() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-statusline-bar",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 46, 1, statusline()),
    );
}

#[test]
fn basic_statusline_bar() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-statusline-bar",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 46, 1, statusline()),
    );
}

#[test]
fn full_prompt() {
    let goldens = Goldens::default();
    goldens.check(
        "full-prompt",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 32, 7, prompt()),
    );
}

#[test]
fn standard_prompt() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-prompt",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 32, 7, prompt()),
    );
}

#[test]
fn basic_prompt() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-prompt",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 32, 7, prompt()),
    );
}

#[test]
fn full_palette() {
    let goldens = Goldens::default();
    goldens.check(
        "full-palette",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 38, 8, palette()),
    );
}

#[test]
fn standard_palette() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-palette",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 38, 8, palette()),
    );
}

#[test]
fn basic_palette() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-palette",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 38, 8, palette()),
    );
}

/// The picture viewer: its titled frame, and the 2 by 2 quadrant picture
/// fitted inside the border as a layer of its own.
fn dump_picture_viewer(tier: Tier, unicode_boxes: bool) -> String {
    use std::sync::Arc;
    use view_core::model::{DecodedImage, OverlayKind};
    use view_core::native::geometry::OverlayBox;
    use view_core::native::image_view::ImageViewState;

    let probed = match tier {
        Tier::Full => TermCaps::from_probe(true, true, true),
        Tier::Standard => TermCaps::from_probe(false, true, false),
        _ => TermCaps::from_probe(false, false, false),
    };
    assert_eq!(probed.tier, tier, "fixture must land on the tier it names");
    // the half-block picture is the one these goldens grade, whatever a
    // later tier derivation says about the picture protocol
    let caps = probed
        .with_unicode_boxes(unicode_boxes)
        .with_kitty_graphics(false);
    let mut model = view_core::model::Model::with_term_size(30, 12);
    model.caps = caps;
    let mut state = ImageViewState::open(vec!["quadrants.png".into()]).unwrap();
    let image = DecodedImage {
        id: 1,
        width: 2,
        height: 2,
        rgba: Arc::new(vec![255; 16]),
    };
    assert!(state.decoded(state.generation(), Ok(std::sync::Arc::new(image))));
    model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Image(state));
    let viewer = view_surface::render(&model)
        .layers
        .into_iter()
        .filter(|layer| matches!(layer.kind, LayerKind::Stream(_) | LayerKind::Image(_)))
        .collect();
    view_oracle::raster::screen_text(&Surface::from_layers(viewer), &Grid::new(), caps)
}

#[test]
fn full_picture_viewer() {
    let goldens = Goldens::default();
    goldens.check(
        "full-picture-viewer",
        &dump_picture_viewer(Tier::Full, DRAWS_BOX_GLYPHS),
    );
}

#[test]
fn standard_picture_viewer() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-picture-viewer",
        &dump_picture_viewer(Tier::Standard, DRAWS_BOX_GLYPHS),
    );
}

#[test]
fn basic_picture_viewer() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-picture-viewer",
        &dump_picture_viewer(Tier::Basic, NO_BOX_GLYPHS),
    );
}

/// The floating media tile playing a video, on a terminal with no pictures:
/// the status line under the title, and the frame below it in half blocks.
fn dump_media_tile(tier: Tier, unicode_boxes: bool) -> String {
    use std::sync::Arc;
    use view_core::model::{DecodedImage, LiveFrame, OverlayKind};
    use view_core::native::geometry::OverlayBox;
    use view_core::native::media_view::{MediaStatus, MediaViewState};

    let probed = match tier {
        Tier::Full => TermCaps::from_probe(true, true, true),
        Tier::Standard => TermCaps::from_probe(false, true, false),
        _ => TermCaps::from_probe(false, false, false),
    };
    assert_eq!(probed.tier, tier, "fixture must land on the tier it names");
    let caps = probed
        .with_unicode_boxes(unicode_boxes)
        .with_kitty_graphics(false);
    let mut model = view_core::model::Model::with_term_size(30, 12);
    model.caps = caps;
    let mut state = MediaViewState::open(vec!["talk.mp4".into()]).unwrap();
    let mut status = MediaStatus::default();
    status.position_ms = 83_000;
    status.duration_ms = Some(296_000);
    status.volume = 80;
    status.count = 1;
    status.video = true;
    assert!(state.take_status(state.generation(), status));
    let image = DecodedImage {
        id: 9,
        width: 4,
        height: 2,
        rgba: Arc::new(vec![255; 32]),
    };
    let frame = LiveFrame::new(9, 1, Arc::new(image));
    assert!(state.take_frame(state.generation(), frame));
    model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Media(state));
    let tile = view_surface::render(&model)
        .layers
        .into_iter()
        .filter(|layer| matches!(layer.kind, LayerKind::Stream(_) | LayerKind::Live(_)))
        .collect();
    view_oracle::raster::screen_text(&Surface::from_layers(tile), &Grid::new(), caps)
}

#[test]
fn full_media_tile_shows_its_frame_half_block() {
    let goldens = Goldens::default();
    goldens.check(
        "full-media-tile-frame",
        &dump_media_tile(Tier::Full, DRAWS_BOX_GLYPHS),
    );
}

#[test]
fn standard_media_tile_shows_its_frame_half_block() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-media-tile-frame",
        &dump_media_tile(Tier::Standard, DRAWS_BOX_GLYPHS),
    );
}

#[test]
fn basic_media_tile_shows_its_frame_half_block() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-media-tile-frame",
        &dump_media_tile(Tier::Basic, NO_BOX_GLYPHS),
    );
}

#[test]
fn full_ai_panel() {
    let goldens = Goldens::default();
    goldens.check(
        "full-ai-panel",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 30, 7, ai_panel()),
    );
}

#[test]
fn standard_ai_panel() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-ai-panel",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 30, 7, ai_panel()),
    );
}

#[test]
fn basic_ai_panel() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-ai-panel",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 30, 7, ai_panel()),
    );
}

#[test]
fn full_crashed_ai_panel() {
    let goldens = Goldens::default();
    goldens.check(
        "full-crashed-ai-panel",
        &dump(Tier::Full, DRAWS_BOX_GLYPHS, 30, 7, crashed_ai_panel()),
    );
}

#[test]
fn standard_crashed_ai_panel() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-crashed-ai-panel",
        &dump(Tier::Standard, DRAWS_BOX_GLYPHS, 30, 7, crashed_ai_panel()),
    );
}

#[test]
fn basic_crashed_ai_panel() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-crashed-ai-panel",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 30, 7, crashed_ai_panel()),
    );
}

/// A review the agent opened on a file inside the workspace, and a second
/// one queued behind it outside the workspace under the home: the panel
/// names both relative to where the reader already is, and carries the
/// review's keys nowhere (they are on the hunk in the buffer).
///
/// The three goldens built on it hold Unix path spellings, so they are
/// graded off Windows, where the home-relative name is joined with `\`.
#[cfg(not(windows))]
fn reviewing_ai_panel(width: u16, height: u16) -> LayerKind {
    use view_core::native::ai_panel::{AiPanelState, DiffReviewState};
    let mut state = AiPanelState::new();
    state.set_workspace(
        PathBuf::from("/home/me/work"),
        Some(PathBuf::from("/home/me")),
    );
    state.agent_name = Some("Stub".to_string());
    let hunks = view_core::native::diff::hunk::diff(Some("alpha\nbeta\n"), "alpha\nBETA\n");
    let mut review = DiffReviewState::new(1, PathBuf::from("/home/me/work/src/main.rs"), 1, hunks);
    let rows = review.proposed_rows();
    let _ = review.bind(1, Some(view_core::msg::BufferHandle(9)), 1, &rows);
    state.pending_diff = Some(review);
    state.pending_diff_next = Some(DiffReviewState::new(
        2,
        PathBuf::from("/home/me/.cache/scratch.txt"),
        2,
        Vec::new(),
    ));
    LayerKind::Ai(state.view(usize::from(height), usize::from(width), false))
}

#[cfg(not(windows))]
#[test]
fn full_agent_review_relative_path() {
    let goldens = Goldens::default();
    goldens.check(
        "full-agent-review-relative-path",
        &dump(
            Tier::Full,
            DRAWS_BOX_GLYPHS,
            44,
            8,
            reviewing_ai_panel(44, 8),
        ),
    );
}

#[cfg(not(windows))]
#[test]
fn basic_agent_review_relative_path() {
    let goldens = Goldens::default();
    goldens.check(
        "basic-agent-review-relative-path",
        &dump(Tier::Basic, NO_BOX_GLYPHS, 44, 8, reviewing_ai_panel(44, 8)),
    );
}

#[cfg(not(windows))]
#[test]
fn standard_agent_review_relative_path() {
    let goldens = Goldens::default();
    goldens.check(
        "standard-agent-review-relative-path",
        &dump(
            Tier::Standard,
            DRAWS_BOX_GLYPHS,
            44,
            8,
            reviewing_ai_panel(44, 8),
        ),
    );
}

/// The two crossings the committed dumps do not have files for: a `basic`
/// terminal whose box-glyph probe came back, and a `full` one whose did
/// not. Each is asserted against the same-fixture dump of the tier that
/// does have a file, so both pictures are the committed ones without a
/// fourth and fifth set of goldens to review. Re-point the charset at the
/// tier and every row of this table fails.
#[test]
fn a_terminals_tier_never_reaches_its_frame() {
    let fixtures: Vec<(&str, u16, u16, LayerKind)> = vec![
        ("picker", 34, 8, picker()),
        ("tree", 30, 7, tree()),
        ("statusline", 46, 3, statusline()),
        ("statusline-bar", 46, 1, statusline()),
        ("nvim-statusline-bar", NVIM_BAR_WIDTH, 1, nvim_statusline()),
        (
            "pill-tabs",
            PILL_WIDTH,
            1,
            pill_tabs(DRAWS_BOX_GLYPHS, None),
        ),
        (
            "pill-buffers",
            PILL_WIDTH,
            1,
            pill_buffers(DRAWS_BOX_GLYPHS),
        ),
        ("prompt", 32, 7, prompt()),
        ("palette", 38, 8, palette()),
        ("ai-panel", 30, 7, ai_panel()),
        ("crashed-ai-panel", 30, 7, crashed_ai_panel()),
    ];
    for (name, width, height, kind) in fixtures {
        assert_eq!(
            dump(Tier::Basic, DRAWS_BOX_GLYPHS, width, height, kind.clone()),
            dump(Tier::Full, DRAWS_BOX_GLYPHS, width, height, kind.clone()),
            "{name}: a 16-color terminal that draws box glyphs is framed like any other"
        );
        assert_eq!(
            dump(Tier::Full, NO_BOX_GLYPHS, width, height, kind.clone()),
            dump(Tier::Basic, NO_BOX_GLYPHS, width, height, kind),
            "{name}: a terminal that cannot draw box glyphs is framed in ASCII, whatever its colors"
        );
    }
}

/// Walks the committed dumps rather than naming them: a `standard-` golden
/// added for a surface invented later joins this pin by existing, and the
/// day a tier is allowed to change corner glyphs again, every pair fails
/// here at once instead of one dump quietly diverging.
#[test]
fn every_standard_golden_is_byte_identical_to_its_full_sibling() {
    let dir = golden_path("full-picker")
        .parent()
        .expect("goldens live in a directory")
        .to_path_buf();
    let mut pairs = 0;
    for entry in std::fs::read_dir(&dir).expect("goldens directory is readable") {
        let path = entry.expect("a readable directory entry").path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(rest) = name.strip_prefix("standard-") else {
            continue;
        };
        let full = dir.join(format!("full-{rest}"));
        assert_eq!(
            std::fs::read_to_string(&path).expect("standard golden is readable"),
            std::fs::read_to_string(&full)
                .unwrap_or_else(|err| panic!("{} has no full sibling: {err}", path.display())),
            "{name} parts from its full sibling; corner glyphs are font coverage, not a tier"
        );
        pairs += 1;
    }
    assert!(pairs >= 8, "only {pairs} standard goldens were walked");
}

/// The box a single settled toast paints, wide enough for its own text plus
/// the border on both edges.
const TOAST_WIDTH: u16 = 15;
const TOAST_HEIGHT: u16 = 3;

/// The reference canvas the four corner scenes place their box on: wide and
/// tall enough that a corner's own near-edge margin (`AT_ROW`/`AT_COL`,
/// matching what [`dump`] already pins for every other family: a nonzero
/// offset from the canvas origin, so a golden proves the box lands at its
/// own rect, away from `(0, 0)`) still leaves each corner's box at a
/// distinct rect from every other corner's -- a canvas sized tight to
/// `TOAST_WIDTH`/`TOAST_HEIGHT` plus twice the margin would solve the same
/// column for both the left and the right corner.
const CORNER_CANVAS_WIDTH: u16 = 40;
const CORNER_CANVAS_HEIGHT: u16 = 10;

/// One toast, settled (no exit slide in flight), the subject a corner
/// golden pins: the box's own framing. The stack's slide is pinned end to
/// end by `notifications_corner_scenes` in `view-tui`.
fn notification_corner(left_corner: bool) -> LayerKind {
    LayerKind::Toast {
        lines: vec![vec![Span::plain("3 files saved".to_string())]],
        slot: 0,
        x_offset: 0,
        left_corner,
        paused: false,
    }
}

/// The toast box's rect for one named corner, mirroring the placement
/// `view-surface::toast_layer` and its `to_row` closure compute for a real
/// session (`crates/view-surface/src/lib.rs:733-739` for the row, `:841-847`
/// for the column): a left corner sits flush against column 0 and a top
/// corner against row 0 in production, generalized here to `AT_COL`/
/// `AT_ROW` margins so the pin (see [`dump`]) still holds.
fn corner_rect(left_corner: bool, top_corner: bool) -> Rect {
    let row = if top_corner {
        AT_ROW
    } else {
        CORNER_CANVAS_HEIGHT - AT_ROW - TOAST_HEIGHT
    };
    let col = if left_corner {
        AT_COL
    } else {
        CORNER_CANVAS_WIDTH - AT_COL - TOAST_WIDTH
    };
    Rect::new(row, col, TOAST_WIDTH, TOAST_HEIGHT)
}

/// Every corner a settled toast's own framing is pinned at -- name,
/// `left_corner`, `top_corner` -- the one table both
/// `notifications_corner_scenes` (which writes each corner's golden) and
/// `every_overlay_scene_has_a_golden_at_every_tier` (which checks every one
/// of them exists at every tier) read. A corner added here is a stem both
/// tests already know about: the writer generates its golden and the
/// coverage check demands it, with no second, hand-kept stem list that
/// could fall out of step with the scenes that actually run.
const CORNERS: [(&str, bool, bool); 4] = [
    ("top-left", true, true),
    ("top-right", false, true),
    ("bottom-left", true, false),
    ("bottom-right", false, false),
];

/// The four committed pictures of one toast, one per named corner, three
/// tiers each.
#[test]
fn notifications_corner_scenes() {
    let goldens = Goldens::default();
    let tiers = [
        (Tier::Full, "full", DRAWS_BOX_GLYPHS),
        (Tier::Standard, "standard", DRAWS_BOX_GLYPHS),
        (Tier::Basic, "basic", NO_BOX_GLYPHS),
    ];
    for (name, left_corner, top_corner) in CORNERS {
        for (tier, tier_name, unicode_boxes) in tiers {
            goldens.check(
                &format!("{tier_name}-notifications-corner-{name}"),
                &dump_at(
                    tier,
                    unicode_boxes,
                    corner_rect(left_corner, top_corner),
                    notification_corner(left_corner),
                ),
            );
        }
    }
}

#[test]
fn every_overlay_scene_has_a_golden_at_every_tier() {
    let dir = golden_path("full-picker")
        .parent()
        .expect("goldens live in a directory")
        .to_path_buf();
    for (name, ..) in CORNERS {
        let stem = format!("notifications-corner-{name}");
        for tier_name in ["full", "standard", "basic"] {
            let path = dir.join(format!("{tier_name}-{stem}.txt"));
            assert!(
                path.exists(),
                "{stem} has no {tier_name} golden at {}",
                path.display()
            );
        }
    }
}
